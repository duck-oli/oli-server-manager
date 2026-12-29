//! The lists that are there at once, with sources faked from the provider
//! fixtures.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use mcsm_core::catalog::{Catalog, bundle, check};
use mcsm_core::http::Fetch;
use mcsm_core::model::{ArclightLoader, ServerKind};
use mcsm_core::paths::Paths;
use mcsm_core::provider::{Channel, GameVersion, default_build, provider};
use mcsm_core::{Error, Result};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::sync::oneshot;

const MANIFEST: &str = "https://piston-meta.mojang.com/mc/game/version_manifest_v2.json";
const PAPER: &str = "https://fill.papermc.io/v3/projects/paper";
const GRAPHQL: &str = "https://fill.papermc.io/graphql";
const PURPUR: &str = "https://api.purpurmc.org/v2/purpur";
const ARCLIGHT: &str = "https://api.github.com/repos/IzzelAliz/Arclight/releases?per_page=100";
const FABRIC: &str = "https://meta.fabricmc.net/v2/versions";
const QUILT: &str = "https://meta.quiltmc.org/v3/versions";
const FORGE: &str = "https://files.minecraftforge.net/net/minecraftforge/forge";
const NEOFORGE: &str =
    "https://maven.neoforged.net/api/maven/versions/releases/net/neoforged/neoforge";
const SPIGOT: &str = "https://hub.spigotmc.org/versions/";

/// Every list there is: one for each kind, and one per loader of Arclight.
const LISTS: [(ServerKind, Option<ArclightLoader>); 11] = [
    (ServerKind::Vanilla, None),
    (ServerKind::Paper, None),
    (ServerKind::Purpur, None),
    (ServerKind::Arclight, Some(ArclightLoader::Forge)),
    (ServerKind::Arclight, Some(ArclightLoader::NeoForge)),
    (ServerKind::Arclight, Some(ArclightLoader::Fabric)),
    (ServerKind::Fabric, None),
    (ServerKind::Forge, None),
    (ServerKind::NeoForge, None),
    (ServerKind::Quilt, None),
    (ServerKind::Spigot, None),
];

/// How a fake source answers the addresses it has no body for.
#[derive(Clone, Copy)]
enum Otherwise {
    Status(u16),
    Offline,
    /// The answer never comes.
    Silence,
}

/// An answer that is still on its way.
type Held = oneshot::Receiver<Result<Vec<u8>>>;

struct Source {
    answers: HashMap<String, Vec<u8>>,
    otherwise: Otherwise,
    /// Addresses that start with one of these get status 500.
    broken: Vec<&'static str>,
    asked: Mutex<Vec<String>>,
    /// The bodies that were posted.
    posted: Mutex<Vec<Value>>,
    /// Answers that come when the test sends them, taken in this order by the
    /// requests for their address.
    held: Mutex<Vec<(String, Held)>>,
    /// Requests for one Purpur version that are in flight, and the most there
    /// were.
    running: AtomicUsize,
    most_at_once: AtomicUsize,
}

fn fixture(file: &str) -> Vec<u8> {
    let path = format!("{}/tests/fixtures/{file}", env!("CARGO_MANIFEST_DIR"));
    std::fs::read(&path).expect(&path)
}

impl Source {
    fn empty(otherwise: Otherwise) -> Source {
        Source {
            answers: HashMap::new(),
            otherwise,
            broken: Vec::new(),
            asked: Mutex::new(Vec::new()),
            posted: Mutex::new(Vec::new()),
            held: Mutex::new(Vec::new()),
            running: AtomicUsize::new(0),
            most_at_once: AtomicUsize::new(0),
        }
    }

    /// Every list the kinds read, cut from real answers.
    fn fixtures() -> Source {
        let mut source = Source::empty(Otherwise::Status(404));
        let mut add = |url: String, file: &str| {
            source.answers.insert(url, fixture(file));
        };
        add(MANIFEST.into(), "mojang_manifest.json");
        let manifest: Value = serde_json::from_slice(&fixture("mojang_manifest.json")).unwrap();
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
        add(
            format!("{PAPER}/versions/26.4.1/builds"),
            "paper_26.4.1_builds.json",
        );
        add(GRAPHQL.into(), "paper_graphql.json");
        add(PURPUR.into(), "purpur_project.json");
        for game in ["26.4.1", "1.21.1"] {
            add(
                format!("{PURPUR}/{game}?detailed=true"),
                &format!("purpur_{game}.json"),
            );
        }
        add(ARCLIGHT.into(), "arclight_releases.json");
        for (meta, name) in [(FABRIC, "fabric"), (QUILT, "quilt")] {
            for list in ["game", "loader"] {
                add(format!("{meta}/{list}"), &format!("{name}_{list}.json"));
            }
        }
        add(
            format!("{FORGE}/maven-metadata.json"),
            "forge_metadata.json",
        );
        add(
            format!("{FORGE}/promotions_slim.json"),
            "forge_promotions.json",
        );
        add(NEOFORGE.into(), "neoforge_versions.json");
        add(SPIGOT.into(), "spigot_index.html");
        for game in ["26.4.1", "1.12.2", "1.8"] {
            add(
                format!("{SPIGOT}{game}.json"),
                &format!("spigot_{game}.json"),
            );
        }
        source
    }

    fn with(mut self, url: &str, body: &str) -> Source {
        self.answers.insert(url.into(), body.as_bytes().to_vec());
        self
    }

    fn broken(mut self, prefix: &'static str) -> Source {
        self.broken.push(prefix);
        self
    }

    /// Holds back the answer to the next request for `url` that has none held.
    fn hold(&self, url: &str) -> oneshot::Sender<Result<Vec<u8>>> {
        let (send, receive) = oneshot::channel();
        self.held.lock().unwrap().push((url.to_string(), receive));
        send
    }

    /// Waits until `url` was asked `count` times.
    async fn until_asked(&self, url: &str, count: usize) {
        let asked = || self.asked().iter().filter(|a| *a == url).count();
        let wait = async {
            while asked() < count {
                tokio::task::yield_now().await;
            }
        };
        let wait = tokio::time::timeout(Duration::from_secs(5), wait);
        wait.await.unwrap_or_else(|_| panic!("{url} was not asked"));
    }

    fn asked(&self) -> Vec<String> {
        self.asked.lock().unwrap().clone()
    }

    async fn answer(&self, url: &str) -> Result<Vec<u8>> {
        self.asked.lock().unwrap().push(url.to_string());
        if url.starts_with(PURPUR) && url.ends_with("?detailed=true") {
            let now = self.running.fetch_add(1, Ordering::SeqCst) + 1;
            self.most_at_once.fetch_max(now, Ordering::SeqCst);
            // Lets the other requests start before this one is over.
            for _ in 0..20 {
                tokio::task::yield_now().await;
            }
            self.running.fetch_sub(1, Ordering::SeqCst);
        }
        let held = {
            let mut held = self.held.lock().unwrap();
            let next = held.iter().position(|(address, _)| address == url);
            next.map(|index| held.remove(index).1)
        };
        if let Some(answer) = held {
            return answer.await.expect("a held answer");
        }
        if self.broken.iter().any(|prefix| url.starts_with(prefix)) {
            return Err(Error::HttpStatus(500));
        }
        match (self.answers.get(url), self.otherwise) {
            (Some(body), _) => Ok(body.clone()),
            (None, Otherwise::Status(status)) => Err(Error::HttpStatus(status)),
            (None, Otherwise::Offline) => Err(Error::Offline),
            (None, Otherwise::Silence) => std::future::pending().await,
        }
    }
}

#[async_trait]
impl Fetch for Source {
    async fn get(&self, url: &str) -> Result<Vec<u8>> {
        self.answer(url).await
    }

    async fn post_json(&self, url: &str, body: &Value) -> Result<Vec<u8>> {
        self.posted.lock().unwrap().push(body.clone());
        self.answer(url).await
    }
}

fn setup() -> (TempDir, Paths) {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::with_roots(&dir.path().join("home"), &dir.path().join("local"));
    (dir, paths)
}

fn offline() -> Arc<Source> {
    Arc::new(Source::empty(Otherwise::Offline))
}

/// What a first launch without a network shows.
fn bundled() -> Arc<Catalog> {
    let (_dir, paths) = setup();
    Catalog::open(&paths, offline())
}

fn ids(versions: &[GameVersion]) -> Vec<&str> {
    versions.iter().map(|v| v.id.as_str()).collect()
}

fn build_ids(catalog: &Catalog, kind: ServerKind, game: &str) -> Vec<String> {
    let builds = catalog.builds(kind, None, game).expect(game);
    builds.items.into_iter().map(|b| b.id).collect()
}

fn disk_file(paths: &Paths, name: &str) -> PathBuf {
    paths.cache.join("catalog").join(format!("{name}.json"))
}

fn write_disk(paths: &Paths, name: &str, body: &str) {
    std::fs::create_dir_all(paths.cache.join("catalog")).unwrap();
    std::fs::write(disk_file(paths, name), body).unwrap();
}

/// A saved Paper list of one version with one build.
fn saved_paper(schema: u32, fetched_at: u64) -> Value {
    json!({
        "schema": schema,
        "fetched_at": fetched_at,
        "versions": [["9.9.9", true]],
        "lists": [[["7", 0]]],
        "builds": {"9.9.9": [0, fetched_at]},
    })
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

#[test]
fn first_launch_offline_has_every_kind() {
    let catalog = bundled();
    for (kind, loader) in LISTS {
        let versions = catalog.versions(kind, loader);
        assert!(!versions.items.is_empty(), "{kind:?} {loader:?}");
        assert!(versions.fetched_at > UNIX_EPOCH, "{kind:?} {loader:?}");
        let newest = &versions.items[0].id;
        let builds = catalog.builds(kind, loader, newest);
        let builds = builds.unwrap_or_else(|| panic!("{kind:?} {loader:?} {newest}"));
        assert!(!builds.items.is_empty(), "{kind:?} {loader:?} {newest}");
    }
}

#[test]
fn bundled_list_is_compact() {
    let file = concat!(env!("CARGO_MANIFEST_DIR"), "/assets/catalog.json");
    let size = std::fs::metadata(file).unwrap().len();
    assert!(size < 1_000_000, "{size}");
}

#[test]
fn what_was_never_seen_is_none() {
    let catalog = bundled();
    assert!(catalog.builds(ServerKind::Paper, None, "0.0.0").is_none());
    let arclight = catalog.versions(ServerKind::Arclight, None);
    assert!(arclight.items.is_empty());
    assert_eq!(arclight.fetched_at, UNIX_EPOCH);
}

#[tokio::test]
async fn reading_never_waits() {
    let (_dir, paths) = setup();
    let source = Arc::new(Source::empty(Otherwise::Silence));
    let catalog = Catalog::open(&paths, source.clone());
    let refresh = tokio::spawn({
        let catalog = catalog.clone();
        async move { catalog.refresh_all().await }
    });
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(!source.asked().is_empty());
    for (kind, loader) in LISTS {
        let newest = catalog.versions(kind, loader).items.remove(0).id;
        assert!(catalog.builds(kind, loader, &newest).is_some());
    }
    assert!(!refresh.is_finished());
    refresh.abort();
}

#[tokio::test]
async fn refresh_updates_and_notifies() {
    let (_dir, paths) = setup();
    let catalog = Catalog::open(&paths, Arc::new(Source::fixtures()));
    let before = catalog.versions(ServerKind::Paper, None);
    let changed = catalog.changed();
    let seen = *changed.borrow();
    catalog.refresh_all().await;
    assert!(*changed.borrow() > seen);
    assert!(changed.has_changed().unwrap());

    let after = catalog.versions(ServerKind::Paper, None);
    assert_ne!(after.items, before.items);
    assert!(after.fetched_at > before.fetched_at);
    assert_eq!(build_ids(&catalog, ServerKind::Paper, "26.4.1")[0], "90");

    let again = Catalog::open(&paths, offline());
    for (kind, loader) in LISTS {
        let (new, saved) = (catalog.versions(kind, loader), again.versions(kind, loader));
        assert_eq!(saved.items, new.items, "{kind:?} {loader:?}");
        for game in ids(&new.items) {
            let items = |c: &Catalog| c.builds(kind, loader, game).map(|b| b.items);
            assert_eq!(items(&again), items(&catalog), "{kind:?} {loader:?} {game}");
        }
    }
}

#[tokio::test]
async fn refreshed_builds_agree_with_the_provider() {
    let (_dir, paths) = setup();
    let source = Arc::new(Source::fixtures());
    let catalog = Catalog::open(&paths, source.clone());
    catalog.refresh_all().await;
    for (kind, loader) in LISTS {
        let newest = catalog.versions(kind, loader).items.remove(0).id;
        let listed = catalog.builds(kind, loader, &newest).unwrap().items;
        let asked = provider(kind, loader)
            .builds(source.as_ref(), &newest)
            .await
            .unwrap_or_else(|error| panic!("{kind:?} {loader:?} {newest}: {error}"));
        // Paper's refresh reads the newest builds only, so older known ones
        // stay behind them.
        let listed = match kind {
            ServerKind::Paper => &listed[..asked.len()],
            _ => &listed[..],
        };
        assert_eq!(listed, asked, "{kind:?} {loader:?} {newest}");
    }
}

#[tokio::test]
async fn refresh_fetches_each_list_once() {
    let (_dir, paths) = setup();
    let source = Arc::new(Source::fixtures());
    let catalog = Catalog::open(&paths, source.clone());
    catalog.refresh_all().await;
    let mut asked = source.asked();
    asked.sort();
    let mut once = asked.clone();
    once.dedup();
    assert_eq!(asked, once);
}

#[tokio::test]
async fn a_refresh_reads_only_the_index_of_spigot() {
    let (_dir, paths) = setup();
    let source = Arc::new(Source::fixtures());
    let catalog = Catalog::open(&paths, source.clone());
    catalog.refresh_all().await;
    let asked = source.asked().into_iter();
    let spigot: Vec<String> = asked.filter(|url| url.starts_with(SPIGOT)).collect();
    assert_eq!(spigot, [SPIGOT]);
    assert_eq!(build_ids(&catalog, ServerKind::Spigot, "1.8"), ["1.8"]);
}

#[tokio::test]
async fn one_failure_does_not_stop_others() {
    let (_dir, paths) = setup();
    let source = Arc::new(Source::fixtures().broken(PURPUR));
    let catalog = Catalog::open(&paths, source);
    let before: Vec<_> = LISTS
        .map(|(kind, loader)| catalog.versions(kind, loader))
        .into();
    let purpur_builds = catalog.builds(ServerKind::Purpur, None, "26.4.1");
    catalog.refresh_all().await;
    let fixtures = Source::fixtures();
    for ((kind, loader), before) in LISTS.into_iter().zip(before) {
        let after = catalog.versions(kind, loader);
        if kind == ServerKind::Purpur {
            assert_eq!(after, before);
            continue;
        }
        assert!(after.fetched_at > before.fetched_at, "{kind:?} {loader:?}");
        let listed = provider(kind, loader).versions(&fixtures).await.unwrap();
        assert_ne!(listed, before.items, "{kind:?} {loader:?}");
        assert_eq!(after.items, listed, "{kind:?} {loader:?}");
    }
    assert_eq!(
        catalog.builds(ServerKind::Purpur, None, "26.4.1"),
        purpur_builds
    );
}

#[tokio::test]
async fn broken_build_lists_keep_the_old_builds() {
    let (_dir, paths) = setup();
    let source = Arc::new(Source::fixtures().broken(GRAPHQL));
    let catalog = Catalog::open(&paths, source);
    let builds = catalog.builds(ServerKind::Paper, None, "26.4.1");
    let versions = catalog.versions(ServerKind::Paper, None);
    catalog.refresh_all().await;
    assert!(catalog.versions(ServerKind::Paper, None).fetched_at > versions.fetched_at);
    assert_eq!(catalog.builds(ServerKind::Paper, None, "26.4.1"), builds);
}

/// What `tracing` wrote while this was the subscriber's writer.
#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Log {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn the_log_has_nothing_of_a_broken_answer() {
    let (_dir, paths) = setup();
    let source = Source::fixtures()
        .with(MANIFEST, r#"{"versions":"their words"}"#)
        .with(GRAPHQL, r#"{"data":"their words"}"#);
    let catalog = Catalog::open(&paths, Arc::new(source));
    // Without a subscriber for the other tests' threads, one of them that
    // reaches a line first can switch it off for this one too.
    let nowhere = tracing_subscriber::fmt()
        .with_writer(std::io::sink)
        .finish();
    let _ = tracing::subscriber::set_global_default(nowhere);
    let log = Log::default();
    let writer = log.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .finish();
    let guard = tracing::subscriber::set_default(subscriber);

    catalog.refresh_all().await;

    drop(guard);
    let log = String::from_utf8(log.0.lock().unwrap().clone()).unwrap();
    for said in ["the version list", "all build lists", "bad answer"] {
        assert!(log.contains(said), "{said}: {log}");
    }
    for kept_out in ["their words", "http", "mojang.com"] {
        assert!(!log.contains(kept_out), "{kept_out}: {log}");
    }
}

#[tokio::test]
async fn an_empty_answer_keeps_the_old_list() {
    let (_dir, paths) = setup();
    let source = Source::fixtures()
        .with(GRAPHQL, r#"{"data":{"project":{"versions":{"nodes":[]}}}}"#)
        .with(NEOFORGE, r#"{"versions":[]}"#);
    let catalog = Catalog::open(&paths, Arc::new(source));
    let paper = catalog.builds(ServerKind::Paper, None, "26.4.1");
    let neoforge = catalog.versions(ServerKind::NeoForge, None);
    catalog.refresh_all().await;
    assert_eq!(catalog.builds(ServerKind::Paper, None, "26.4.1"), paper);
    assert_eq!(catalog.versions(ServerKind::NeoForge, None), neoforge);
}

#[tokio::test]
async fn a_second_refresh_asks_nothing_while_one_runs() {
    let (_dir, paths) = setup();
    let source = Arc::new(Source::empty(Otherwise::Silence));
    let catalog = Catalog::open(&paths, source.clone());
    let start = || {
        let catalog = catalog.clone();
        tokio::spawn(async move { catalog.refresh_all().await })
    };
    let first = start();
    tokio::time::sleep(Duration::from_millis(50)).await;
    let one_set = source.asked();
    // Every source is asked at once; Arclight's three lists share a request.
    assert_eq!(one_set.len(), 9, "{one_set:?}");
    let second = start();
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(source.asked(), one_set);
    first.abort();
    second.abort();
}

#[tokio::test]
async fn refresh_builds_updates_one_version() {
    let (_dir, paths) = setup();
    let body = r#"[{"id":999,"channel":"STABLE","downloads":{"server:default":{"name":"a.jar","size":1,"url":"https://x/a.jar","checksums":{"sha256":"0000000000000000000000000000000000000000000000000000000000000000"}}}}]"#;
    let source = Source::fixtures().with(&format!("{PAPER}/versions/26.4.1/builds"), body);
    let catalog = Catalog::open(&paths, Arc::new(source));
    let versions = catalog.versions(ServerKind::Paper, None);
    let other = catalog.builds(ServerKind::Paper, None, &versions.items[1].id);
    let changed = catalog.changed();
    catalog
        .refresh_builds(ServerKind::Paper, None, "26.4.1")
        .await
        .unwrap();
    assert!(changed.has_changed().unwrap());
    assert_eq!(build_ids(&catalog, ServerKind::Paper, "26.4.1"), ["999"]);
    assert_eq!(catalog.versions(ServerKind::Paper, None), versions);
    assert_eq!(
        catalog.builds(ServerKind::Paper, None, &versions.items[1].id),
        other
    );
    let again = Catalog::open(&paths, offline());
    assert_eq!(build_ids(&again, ServerKind::Paper, "26.4.1"), ["999"]);
}

#[tokio::test]
async fn refresh_builds_reports_what_went_wrong() {
    let (_dir, paths) = setup();
    let catalog = Catalog::open(&paths, offline());
    let builds = catalog.builds(ServerKind::Paper, None, "26.4.1");
    let changed = catalog.changed();
    let failed = catalog
        .refresh_builds(ServerKind::Paper, None, "26.4.1")
        .await;
    assert!(matches!(failed, Err(Error::Offline)), "{failed:?}");
    let failed = catalog
        .refresh_builds(ServerKind::Arclight, None, "1.21.1")
        .await;
    assert!(matches!(failed, Err(Error::MissingLoader)), "{failed:?}");
    assert!(!changed.has_changed().unwrap());
    assert_eq!(catalog.builds(ServerKind::Paper, None, "26.4.1"), builds);
}

#[test]
fn damaged_disk_copy_falls_back() {
    let expected = bundled().versions(ServerKind::Paper, None);
    let later = now() + 60;
    let with = |field: &str, value: Value| {
        let mut saved = saved_paper(1, later);
        saved[field] = value;
        saved.to_string()
    };
    let cases = [
        "not json".to_string(),
        String::new(),
        saved_paper(2, later).to_string(),
        with("versions", json!([])),
        with("versions", json!([["", true]])),
        with("lists", json!([[["", 0]]])),
        with("lists", json!([[["7", 9]]])),
        with("builds", json!({"9.9.9": [1, later]})),
        with("builds", json!({"9.9.9": [0, u64::MAX]})),
        with("fetched_at", json!(u64::MAX)),
    ];
    for body in cases {
        let (_dir, paths) = setup();
        write_disk(&paths, "paper", &body);
        let catalog = Catalog::open(&paths, offline());
        assert_eq!(
            catalog.versions(ServerKind::Paper, None),
            expected,
            "{body}"
        );
    }
    // The same file without the damage is read.
    let (_dir, paths) = setup();
    write_disk(&paths, "paper", &saved_paper(1, later).to_string());
    let catalog = Catalog::open(&paths, offline());
    assert_eq!(
        ids(&catalog.versions(ServerKind::Paper, None).items),
        ["9.9.9"]
    );
    assert_eq!(build_ids(&catalog, ServerKind::Paper, "9.9.9"), ["7"]);
}

#[test]
fn the_newer_of_disk_and_bundled_wins() {
    let expected = bundled().versions(ServerKind::Paper, None);
    // Saved before the app was built, as after an update of the app.
    let (_dir, paths) = setup();
    write_disk(&paths, "paper", &saved_paper(1, 1).to_string());
    let catalog = Catalog::open(&paths, offline());
    assert_eq!(catalog.versions(ServerKind::Paper, None), expected);

    let later = now() + 60;
    write_disk(&paths, "paper", &saved_paper(1, later).to_string());
    let catalog = Catalog::open(&paths, offline());
    let versions = catalog.versions(ServerKind::Paper, None);
    assert_eq!(ids(&versions.items), ["9.9.9"]);
    assert_eq!(versions.fetched_at, UNIX_EPOCH + Duration::from_secs(later));
}

/// A build list that was asked for on its own stays when the bundled list is
/// otherwise the newer one.
#[test]
fn a_newer_saved_build_list_survives_a_newer_bundled_list() {
    let newest = bundled()
        .versions(ServerKind::Paper, None)
        .items
        .remove(0)
        .id;
    let (_dir, paths) = setup();
    let mut saved = saved_paper(1, 1);
    saved["versions"] = json!([[newest, true]]);
    let mut builds = serde_json::Map::new();
    builds.insert(newest.clone(), json!([0, now() + 60]));
    saved["builds"] = Value::Object(builds);
    write_disk(&paths, "paper", &saved.to_string());
    let catalog = Catalog::open(&paths, offline());
    assert_eq!(build_ids(&catalog, ServerKind::Paper, &newest), ["7"]);
}

#[tokio::test]
async fn paper_uses_one_request() {
    let source = Source::fixtures();
    let all = provider(ServerKind::Paper, None)
        .all_builds(&source)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(source.asked(), [GRAPHQL]);
    assert_eq!(
        *source.posted.lock().unwrap(),
        [
            json!({"query": "{project(key:\"paper\"){versions(last:100){nodes{key java{version{minimum}} builds(last:20){nodes{number channel}}}}}}"})
        ]
    );
    let builds = &all["26.4.1"];
    assert_eq!(
        (builds[0].id.as_str(), builds[0].channel),
        ("90", Channel::Test)
    );
    assert_eq!(builds.len(), 4);
    assert_eq!(default_build(&all["1.21.11"]).id, "133");
}

#[tokio::test]
async fn broken_paper_graphql_answers_are_errors() {
    for body in [
        "<html></html>",
        r#"{"errors":[{"message":"no"}]}"#,
        r#"{"data":{"project":{"versions":{"nodes":[null,{"key":"1.0"}]}}}}"#,
    ] {
        let source = Source::fixtures().with(GRAPHQL, body);
        let all = provider(ServerKind::Paper, None).all_builds(&source).await;
        assert!(matches!(all, Err(Error::BadAnswer { .. })), "{all:?}");
    }
}

/// A Purpur project of `count` versions the app has never seen, oldest first,
/// with a build each.
fn purpur(count: usize) -> Source {
    let games: Vec<String> = (1..=count).map(|n| format!("90.{n}")).collect();
    let mut source = Source::fixtures().with(PURPUR, &json!({"versions": games}).to_string());
    for game in games {
        let builds = json!({"builds": {"all": [
            {"build": "1", "result": "SUCCESS", "metadata": {"type": null}}
        ]}});
        source = source.with(
            &format!("{PURPUR}/{game}?detailed=true"),
            &builds.to_string(),
        );
    }
    source
}

fn purpur_requests(source: &Source) -> Vec<String> {
    let asked = source.asked().into_iter();
    asked.filter(|url| url.starts_with(PURPUR)).collect()
}

#[tokio::test]
async fn purpur_is_limited() {
    let (_dir, paths) = setup();
    let source = Arc::new(purpur(12));
    let catalog = Catalog::open(&paths, source.clone());
    catalog.refresh_all().await;
    assert_eq!(purpur_requests(&source).len(), 13);
    assert_eq!(source.most_at_once.load(Ordering::SeqCst), 4);
    for n in 1..=12 {
        let game = format!("90.{n}");
        assert_eq!(build_ids(&catalog, ServerKind::Purpur, &game), ["1"]);
    }
}

#[tokio::test]
async fn purpur_asks_again_only_for_the_newest_and_the_unseen() {
    let (_dir, paths) = setup();
    let source = Arc::new(purpur(12));
    let catalog = Catalog::open(&paths, source.clone());
    catalog.refresh_all().await;
    assert_eq!(purpur_requests(&source).len(), 13);
    source.asked.lock().unwrap().clear();
    catalog.refresh_all().await;
    let mut asked = purpur_requests(&source);
    asked.sort();
    let newest = |n| format!("{PURPUR}/90.{n}?detailed=true");
    assert_eq!(
        asked,
        [
            PURPUR.to_string(),
            newest(10),
            newest(11),
            newest(12),
            newest(9)
        ]
    );
}

/// Fixtures of which every list can be read in full.
fn whole() -> Source {
    Source::fixtures().with(PURPUR, r#"{"versions":["1.21.1","26.4.1"]}"#)
}

#[tokio::test]
async fn bundle_keeps_the_newest_builds_and_the_ones_to_take() {
    // Fabric recommends its oldest loader.
    let fabric: Vec<Value> = (1..=30)
        .rev()
        .map(|n| json!({"version": format!("0.1.{n}"), "stable": n == 1}))
        .collect();
    // Quilt's newest stable loader is older than all of its betas.
    let quilt: Vec<Value> = (1..=25)
        .map(|n| json!({"version": format!("0.31.0-beta.{n}")}))
        .chain([json!({"version": "0.30.1"}), json!({"version": "0.30.0"})])
        .collect();
    let source = whole()
        .with(&format!("{FABRIC}/loader"), &json!(fabric).to_string())
        .with(&format!("{QUILT}/loader"), &json!(quilt).to_string());
    let bytes = bundle(&source).await.unwrap().bytes;
    let saved: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(saved.as_object().unwrap().len(), LISTS.len());
    let builds = |kind: &str| -> Vec<String> {
        let list = &saved[kind];
        let index = list["builds"]["26.4.1"][0].as_u64().unwrap() as usize;
        let builds = list["lists"][index].as_array().unwrap();
        builds
            .iter()
            .map(|b| b[0].as_str().unwrap().to_string())
            .collect()
    };
    let fabric = builds("fabric");
    assert_eq!(fabric.len(), 21);
    assert_eq!(
        (&*fabric[0], &*fabric[19], &*fabric[20]),
        ("0.1.30", "0.1.11", "0.1.1")
    );
    let quilt = builds("quilt");
    assert_eq!(quilt.len(), 21);
    assert_eq!(
        (&*quilt[0], &*quilt[19], &*quilt[20]),
        ("0.31.0-beta.25", "0.31.0-beta.6", "0.30.1")
    );
    // Versions with the same builds share one list.
    assert_eq!(saved["fabric"]["lists"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn bundle_fails_when_any_list_cannot_be_read() {
    for url in [PURPUR, GRAPHQL, NEOFORGE, SPIGOT] {
        let result = bundle(&whole().broken(url)).await;
        assert!(
            matches!(result, Err(Error::HttpStatus(500))),
            "{url}: {result:?}"
        );
    }
}

/// Paper's builds of one version as its own endpoint lists them, all stable.
fn paper_builds(ids: &[u32]) -> Vec<u8> {
    let builds: Vec<Value> = ids
        .iter()
        .map(|id| {
            json!({"id": id, "channel": "STABLE", "downloads": {"server:default": {
                "name": "a.jar", "size": 1, "url": "https://x/a.jar",
                "checksums": {"sha256": "0".repeat(64)},
            }}})
        })
        .collect();
    json!(builds).to_string().into_bytes()
}

/// Paper's GraphQL answer about one version, newest build last.
fn paper_graph(game: &str, ids: &[u32]) -> String {
    let builds: Vec<Value> = ids
        .iter()
        .map(|id| json!({"number": id, "channel": "STABLE"}))
        .collect();
    let node = json!({"key": game, "builds": {"nodes": builds}});
    json!({"data": {"project": {"versions": {"nodes": [node]}}}}).to_string()
}

const PAPER_BUILDS: &str = "https://fill.papermc.io/v3/projects/paper/versions/26.4.1/builds";

fn start_refresh_builds(
    catalog: &Arc<Catalog>,
    kind: ServerKind,
    game: &'static str,
) -> tokio::task::JoinHandle<Result<()>> {
    let catalog = catalog.clone();
    tokio::spawn(async move { catalog.refresh_builds(kind, None, game).await })
}

#[tokio::test]
async fn an_earlier_request_that_ends_last_changes_nothing() {
    let (_dir, paths) = setup();
    let source = Arc::new(Source::fixtures());
    let catalog = Catalog::open(&paths, source.clone());
    let (first, second) = (source.hold(PAPER_BUILDS), source.hold(PAPER_BUILDS));
    let earlier = start_refresh_builds(&catalog, ServerKind::Paper, "26.4.1");
    source.until_asked(PAPER_BUILDS, 1).await;
    let later = start_refresh_builds(&catalog, ServerKind::Paper, "26.4.1");
    source.until_asked(PAPER_BUILDS, 2).await;
    second.send(Ok(paper_builds(&[2]))).unwrap();
    later.await.unwrap().unwrap();
    let changed = catalog.changed();
    first.send(Ok(paper_builds(&[1]))).unwrap();
    earlier.await.unwrap().unwrap();
    assert_eq!(build_ids(&catalog, ServerKind::Paper, "26.4.1"), ["2"]);
    assert!(!changed.has_changed().unwrap());
    let again = Catalog::open(&paths, offline());
    assert_eq!(build_ids(&again, ServerKind::Paper, "26.4.1"), ["2"]);
}

#[tokio::test]
async fn a_refresh_of_one_version_that_began_before_a_refresh_of_all_changes_nothing() {
    let (_dir, paths) = setup();
    let graph = paper_graph("26.4.1", &[95]);
    let source = Arc::new(Source::fixtures().with(GRAPHQL, &graph));
    let catalog = Catalog::open(&paths, source.clone());
    let held = source.hold(PAPER_BUILDS);
    let one = start_refresh_builds(&catalog, ServerKind::Paper, "26.4.1");
    source.until_asked(PAPER_BUILDS, 1).await;
    catalog.refresh_all().await;
    let all = catalog.builds(ServerKind::Paper, None, "26.4.1");
    assert_eq!(all.as_ref().unwrap().items[0].id, "95");
    held.send(Ok(paper_builds(&[1]))).unwrap();
    one.await.unwrap().unwrap();
    assert_eq!(catalog.builds(ServerKind::Paper, None, "26.4.1"), all);
    let again = Catalog::open(&paths, offline());
    assert_eq!(build_ids(&again, ServerKind::Paper, "26.4.1")[0], "95");
}

#[tokio::test]
async fn a_refresh_of_all_that_began_before_a_refresh_of_one_version_keeps_the_latter() {
    let (_dir, paths) = setup();
    let source = Arc::new(Source::fixtures().with(PAPER_BUILDS, "[]"));
    let catalog = Catalog::open(&paths, source.clone());
    let held = source.hold(GRAPHQL);
    let all = tokio::spawn({
        let catalog = catalog.clone();
        async move { catalog.refresh_all().await }
    });
    source.until_asked(GRAPHQL, 1).await;
    let one = source.hold(PAPER_BUILDS);
    let targeted = start_refresh_builds(&catalog, ServerKind::Paper, "26.4.1");
    source.until_asked(PAPER_BUILDS, 1).await;
    one.send(Ok(paper_builds(&[99]))).unwrap();
    targeted.await.unwrap().unwrap();
    held.send(Ok(paper_graph("26.4.1", &[95]).into_bytes()))
        .unwrap();
    all.await.unwrap();
    assert_eq!(build_ids(&catalog, ServerKind::Paper, "26.4.1"), ["99"]);
}

/// A Purpur answer in which every build failed.
const NO_PURPUR_BUILD: &str =
    r#"{"builds":{"all":[{"build":"1","result":"FAILURE","metadata":{}}]}}"#;

fn purpur_version(game: &str) -> String {
    format!("{PURPUR}/{game}?detailed=true")
}

#[tokio::test]
async fn a_version_with_nothing_to_install_loses_its_builds() {
    let (_dir, paths) = setup();
    let source = Source::fixtures().with(&purpur_version("26.4.1"), NO_PURPUR_BUILD);
    let catalog = Catalog::open(&paths, Arc::new(source));
    assert!(!build_ids(&catalog, ServerKind::Purpur, "26.4.1").is_empty());
    catalog.refresh_all().await;
    assert!(build_ids(&catalog, ServerKind::Purpur, "26.4.1").is_empty());
    let again = Catalog::open(&paths, offline());
    assert!(build_ids(&again, ServerKind::Purpur, "26.4.1").is_empty());
}

#[tokio::test]
async fn a_version_that_could_not_be_asked_keeps_its_builds() {
    let (_dir, paths) = setup();
    let source = Source::fixtures().broken("https://api.purpurmc.org/v2/purpur/26.4.1?");
    let catalog = Catalog::open(&paths, Arc::new(source));
    let builds = catalog.builds(ServerKind::Purpur, None, "26.4.1");
    catalog.refresh_all().await;
    assert_eq!(catalog.builds(ServerKind::Purpur, None, "26.4.1"), builds);
}

#[tokio::test]
async fn refresh_builds_drops_builds_only_when_the_source_says_there_are_none() {
    let (_dir, paths) = setup();
    let url = purpur_version("26.4.1");
    let source = Arc::new(Source::fixtures().with(&url, NO_PURPUR_BUILD));
    let catalog = Catalog::open(&paths, source.clone());
    let builds = catalog.builds(ServerKind::Purpur, None, "26.4.1");

    let held = source.hold(&url);
    held.send(Err(Error::Offline)).unwrap();
    let failed = catalog
        .refresh_builds(ServerKind::Purpur, None, "26.4.1")
        .await;
    assert!(matches!(failed, Err(Error::Offline)), "{failed:?}");
    assert_eq!(catalog.builds(ServerKind::Purpur, None, "26.4.1"), builds);

    let changed = catalog.changed();
    let none = catalog
        .refresh_builds(ServerKind::Purpur, None, "26.4.1")
        .await;
    assert!(matches!(none, Err(Error::NoBuild(_))), "{none:?}");
    assert!(changed.has_changed().unwrap());
    assert!(build_ids(&catalog, ServerKind::Purpur, "26.4.1").is_empty());
    let again = Catalog::open(&paths, offline());
    assert!(build_ids(&again, ServerKind::Purpur, "26.4.1").is_empty());
}

#[tokio::test]
async fn a_version_paper_lists_without_builds_loses_them() {
    let (_dir, paths) = setup();
    let source = Source::fixtures().with(GRAPHQL, &paper_graph("26.4.1", &[]));
    let catalog = Catalog::open(&paths, Arc::new(source));
    catalog.refresh_all().await;
    assert!(build_ids(&catalog, ServerKind::Paper, "26.4.1").is_empty());
}

#[tokio::test]
async fn a_refresh_of_the_newest_builds_keeps_the_older_known_ones() {
    let (_dir, paths) = setup();
    let source = Source::fixtures().with(GRAPHQL, &paper_graph("26.4.1", &[89, 91]));
    let catalog = Catalog::open(&paths, Arc::new(source));
    let before = catalog.builds(ServerKind::Paper, None, "26.4.1").unwrap();
    assert_eq!(
        (before.items[0].id.as_str(), before.items[0].channel),
        ("90", Channel::Test)
    );
    catalog.refresh_all().await;
    let after = build_ids(&catalog, ServerKind::Paper, "26.4.1");
    // The fresh ones, then those known to be older than all of them. Build 90
    // is not older than 89, and the source no longer lists it.
    let older: Vec<&str> = before
        .items
        .iter()
        .map(|b| b.id.as_str())
        .skip_while(|id| *id != "89")
        .skip(1)
        .collect();
    assert!(older.len() > 10);
    assert_eq!(after, [vec!["91", "89"], older].concat());
    // The fresh entry wins: 89 was a beta in the bundled list.
    let builds = catalog.builds(ServerKind::Paper, None, "26.4.1").unwrap();
    assert_eq!(builds.items[1].channel, Channel::Stable);
    let again = Catalog::open(&paths, offline());
    assert_eq!(build_ids(&again, ServerKind::Paper, "26.4.1"), after);
}

#[tokio::test]
async fn a_failed_answer_is_shared_within_a_refresh() {
    let (_dir, paths) = setup();
    let source = Arc::new(Source::fixtures().broken(ARCLIGHT));
    let catalog = Catalog::open(&paths, source.clone());
    catalog.refresh_all().await;
    let asked = source.asked().into_iter();
    assert_eq!(asked.filter(|url| url == ARCLIGHT).count(), 1);
}

fn bundled_json() -> Value {
    let file = concat!(env!("CARGO_MANIFEST_DIR"), "/assets/catalog.json");
    serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap()
}

#[track_caller]
fn assert_refused<T: std::fmt::Debug>(result: Result<T>, kind: &str, reason: &str) {
    match result {
        Err(Error::BadBundle {
            kind: refused,
            reason: why,
        }) => assert_eq!((refused, why.as_str()), (kind, reason)),
        other => panic!("{other:?}"),
    }
}

#[test]
fn the_bundled_file_can_come_with_the_app() {
    check(bundled_json().to_string().as_bytes()).unwrap();
}

#[test]
fn the_check_names_the_kind_and_the_version_that_is_missing() {
    let refused = |change: &dyn Fn(&mut Value)| {
        let mut lists = bundled_json();
        change(&mut lists);
        check(lists.to_string().as_bytes())
    };
    let newest = bundled_json()["paper"]["versions"][0][0]
        .as_str()
        .unwrap()
        .to_string();
    let missing = format!("no build for {newest}");

    assert_refused(check(b"{}"), "vanilla", "no list");
    let without_quilt = refused(&|lists| {
        lists.as_object_mut().unwrap().remove("quilt");
    });
    assert_refused(without_quilt, "quilt", "no list");
    let without_builds = refused(&|lists| {
        let builds = lists["paper"]["builds"].as_object_mut().unwrap();
        builds.remove(&newest);
    });
    assert_refused(without_builds, "paper", &missing);
    let with_none = refused(&|lists| {
        let paper = &mut lists["paper"];
        let empty = paper["lists"].as_array().unwrap().len();
        paper["lists"].as_array_mut().unwrap().push(json!([]));
        paper["builds"][&newest][0] = json!(empty);
    });
    assert_refused(with_none, "paper", &missing);
    // A trial version in front, with builds, does not stand in for the newest
    // stable one.
    let stable_without = refused(&|lists| {
        let paper = &mut lists["paper"];
        let entry = paper["builds"][&newest].clone();
        paper["builds"]["99-rc-1"] = entry;
        let versions = paper["versions"].as_array_mut().unwrap();
        versions.insert(0, json!(["99-rc-1", false]));
        paper["builds"].as_object_mut().unwrap().remove(&newest);
    });
    assert_refused(stable_without, "paper", &missing);
}

/// `whole`, with a Paper version that only just came out.
fn whole_with_new_paper(graph: &str) -> Source {
    whole()
        .with(PAPER, r#"{"versions":{"26.5":["26.5"],"26.4":["26.4.1"]}}"#)
        .with(GRAPHQL, graph)
}

#[tokio::test]
async fn bundle_leaves_out_a_new_version_that_has_no_build_yet() {
    let graph = json!({"data": {"project": {"versions": {"nodes": [
        {"key": "26.4.1", "builds": {"nodes": [{"number": 90, "channel": "BETA"}]}},
        {"key": "26.5", "builds": {"nodes": []}},
    ]}}}});
    let source = whole_with_new_paper(&graph.to_string())
        .with(PURPUR, r#"{"versions":["1.21.1","26.4.1","26.5"]}"#)
        .with(&purpur_version("26.5"), NO_PURPUR_BUILD);
    let made = bundle(&source).await.unwrap();
    assert_eq!(
        made.left_out,
        [
            ("paper", "26.5".to_string()),
            ("purpur", "26.5".to_string())
        ]
    );
    let saved: Value = serde_json::from_slice(&made.bytes).unwrap();
    assert_eq!(saved["paper"]["versions"], json!([["26.4.1", true]]));
    assert_eq!(
        saved["purpur"]["versions"],
        json!([["26.4.1", true], ["1.21.1", true]])
    );
}

#[tokio::test]
async fn bundle_makes_nothing_when_a_new_version_got_no_list() {
    // The GraphQL answer does not have the new version at all.
    let source = whole_with_new_paper(&paper_graph("26.4.1", &[90]));
    assert_refused(bundle(&source).await, "paper", "no build for 26.5");
}

#[tokio::test]
async fn a_late_answer_does_not_bring_back_a_version_the_list_dropped() {
    let (_dir, paths) = setup();
    let source = Source::fixtures()
        .with(PAPER, r#"{"versions":{"26.5":["26.5"]}}"#)
        .with(GRAPHQL, &paper_graph("26.5", &[1]));
    let source = Arc::new(source);
    let catalog = Catalog::open(&paths, source.clone());
    let held = source.hold(PAPER_BUILDS);
    let one = start_refresh_builds(&catalog, ServerKind::Paper, "26.4.1");
    source.until_asked(PAPER_BUILDS, 1).await;
    catalog.refresh_all().await;
    assert!(catalog.builds(ServerKind::Paper, None, "26.4.1").is_none());
    let saved = std::fs::read(disk_file(&paths, "paper")).unwrap();
    let changed = catalog.changed();
    held.send(Ok(paper_builds(&[90]))).unwrap();
    one.await.unwrap().unwrap();
    assert!(catalog.builds(ServerKind::Paper, None, "26.4.1").is_none());
    assert!(!changed.has_changed().unwrap());
    assert_eq!(std::fs::read(disk_file(&paths, "paper")).unwrap(), saved);
    let again = Catalog::open(&paths, offline());
    assert!(again.builds(ServerKind::Paper, None, "26.4.1").is_none());
}

/// What the files of the lists are by now: their bytes and when they were written.
fn list_files(paths: &Paths) -> Vec<(String, Vec<u8>, SystemTime)> {
    let mut files: Vec<_> = std::fs::read_dir(paths.cache.join("catalog"))
        .unwrap()
        .map(|entry| entry.unwrap())
        .filter(|entry| entry.file_name() != "asked.json")
        .map(|entry| {
            let written = entry.metadata().unwrap().modified().unwrap();
            let name = entry.file_name().to_string_lossy().into_owned();
            (name, std::fs::read(entry.path()).unwrap(), written)
        })
        .collect();
    files.sort();
    files
}

/// Sources that say what they said before: nobody is told, no list is written
/// again, and when they were asked is known all the same, also after a restart.
#[tokio::test]
async fn lists_that_did_not_change_are_neither_told_nor_written_again() {
    let (_dir, paths) = setup();
    let source = Arc::new(Source::fixtures());
    let catalog = Catalog::open(&paths, source.clone());
    catalog.refresh_all().await;
    let mut changed = catalog.changed();
    changed.mark_unchanged();
    let files = list_files(&paths);
    assert_eq!(files.len(), LISTS.len());
    let first = LISTS.map(|(kind, loader)| catalog.versions(kind, loader));
    let asked = source.asked.lock().unwrap().len();

    // The times are saved in seconds.
    tokio::time::sleep(Duration::from_millis(1100)).await;
    catalog.refresh_all().await;
    assert!(source.asked.lock().unwrap().len() > asked, "asked again");
    assert!(!changed.has_changed().unwrap(), "told of nothing new");
    assert_eq!(list_files(&paths), files, "a list was written again");

    let again = Catalog::open(&paths, offline());
    for ((kind, loader), first) in LISTS.into_iter().zip(first) {
        let now = catalog.versions(kind, loader);
        assert_eq!(now.items, first.items);
        assert!(now.fetched_at > first.fetched_at, "{kind:?} {loader:?}");
        let saved = again.versions(kind, loader);
        let seconds = |time: SystemTime| time.duration_since(UNIX_EPOCH).unwrap().as_secs();
        assert_eq!(seconds(saved.fetched_at), seconds(now.fetched_at));
        for game in ids(&now.items) {
            let builds = |c: &Catalog| {
                let builds = c.builds(kind, loader, game)?;
                Some((builds.items, seconds(builds.fetched_at)))
            };
            assert_eq!(
                builds(&again),
                builds(&catalog),
                "{kind:?} {loader:?} {game}"
            );
        }
    }
}

/// When a list was asked for is noted of what it held then. A file that holds
/// something else, as one written after the clock was set back, has its own date.
#[tokio::test]
async fn a_date_does_not_count_for_other_contents() {
    let (_dir, paths) = setup();
    let catalog = Catalog::open(&paths, Arc::new(Source::fixtures()));
    catalog.refresh_all().await;
    tokio::time::sleep(Duration::from_millis(1100)).await;
    // Nothing new: only when they were asked is noted.
    catalog.refresh_all().await;
    let asked = catalog.versions(ServerKind::Paper, None).fetched_at;
    drop(catalog);

    // Later than the list that comes with the app, and before that.
    let own = now() - 5;
    assert!(UNIX_EPOCH + Duration::from_secs(own) < asked);
    write_disk(&paths, "paper", &saved_paper(1, own).to_string());
    let again = Catalog::open(&paths, offline());
    let versions = again.versions(ServerKind::Paper, None);
    assert_eq!(ids(&versions.items), ["9.9.9"]);
    assert_eq!(versions.fetched_at, UNIX_EPOCH + Duration::from_secs(own));
}
