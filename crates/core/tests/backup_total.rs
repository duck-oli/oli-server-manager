//! One limit for the backups of all servers: what goes for it, and what never does.
//! No server is started here.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use mcsm_core::backup::keep::{Weighed, over_total};
use mcsm_core::backup::service::{Options, Step};
use mcsm_core::backup::{Auto, Backups, Cause, PieceId, Tab};
use mcsm_core::catalog::Catalog;
use mcsm_core::http::Http;
use mcsm_core::java::JavaStore;
use mcsm_core::jobs::Jobs;
use mcsm_core::model::{JavaChoice, LaunchSpec, ServerConfig, ServerKind};
use mcsm_core::paths::Paths;
use mcsm_core::plans::{BackupPlan, PlanStore};
use mcsm_core::run::Supervisor;
use mcsm_core::store::{AppSettings, Store};
use mcsm_core::{CoreCtx, Error};
use tempfile::TempDir;

/// How long a test waits for what has to happen.
const PATIENCE: Duration = Duration::from_secs(30);
const EVERY: Cause = Cause::Every { minutes: 180 };
const HOUR: Duration = Duration::from_secs(3600);
/// What each backup of `World::fill` adds.
const REGION: usize = 20_000;

fn hour(number: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(1_700_000_000) + HOUR * number as u32
}

fn weighed(id: &str, at: SystemTime, kept: bool, pieces: &[(&str, u64)]) -> Weighed {
    Weighed {
        id: id.to_string(),
        at,
        kept,
        pieces: pieces
            .iter()
            .map(|(name, bytes)| (PieceId::of(name.as_bytes()), *bytes))
            .collect(),
    }
}

fn gone(all: &[(String, Vec<Weighed>)], other: u64, limit: u64) -> Vec<String> {
    let gone = over_total(all, other, limit).into_iter();
    gone.map(|(server, backup)| format!("{server}/{backup}"))
        .collect()
}

#[test]
fn the_oldest_of_all_servers_go_first() {
    let all = [
        (
            "a".to_string(),
            vec![
                weighed("a3", hour(9), false, &[("a3", 100)]),
                weighed("a1", hour(0), false, &[("a1", 100)]),
                weighed("a2", hour(4), false, &[("a2", 100)]),
            ],
        ),
        (
            "b".to_string(),
            vec![
                weighed("b1", hour(2), false, &[("b1", 100)]),
                weighed("b2", hour(3), false, &[("b2", 100)]),
                weighed("b3", hour(5), false, &[("b3", 100)]),
            ],
        ),
    ];
    assert!(gone(&all, 0, 600).is_empty());
    assert!(gone(&all, 400, 1000).is_empty());
    assert_eq!(gone(&all, 0, 599), ["a/a1"]);
    assert_eq!(gone(&all, 0, 400), ["a/a1", "b/b1"]);
    assert_eq!(gone(&all, 100, 400), ["a/a1", "b/b1", "b/b2"]);
    // No more than may go, however much is over.
    assert_eq!(gone(&all, 5000, 0), ["a/a1", "b/b1", "b/b2", "a/a2"]);
    assert!(gone(&[], 10, 0).is_empty());
}

#[test]
fn the_newest_of_each_server_the_kept_and_the_manual_stay() {
    let all = [
        (
            "a".to_string(),
            vec![
                weighed("a1", hour(0), true, &[("a1", 100)]),
                weighed("a2", hour(1), false, &[("a2", 100)]),
            ],
        ),
        // Its only one is older than all of the other.
        (
            "b".to_string(),
            vec![weighed("b1", hour(0) - HOUR, false, &[("b1", 100)])],
        ),
        ("c".to_string(), Vec::new()),
    ];
    // The manual ones are among what is not theirs.
    assert!(gone(&all, 10_000, 0).is_empty());

    // A piece is of the server it is in: two that have the same have it twice.
    let twice = [
        (
            "a".to_string(),
            vec![
                weighed("a1", hour(0), false, &[("same", 100)]),
                weighed("a2", hour(1), false, &[("same", 100)]),
                weighed("a3", hour(5), false, &[("a3", 10)]),
            ],
        ),
        (
            "b".to_string(),
            vec![
                weighed("b1", hour(2), false, &[("same", 100)]),
                weighed("b2", hour(6), false, &[("b2", 10)]),
            ],
        ),
    ];
    assert!(gone(&twice, 0, 220).is_empty());
    // That of `a` is gone only with the last of `a` that uses it.
    assert_eq!(gone(&twice, 0, 219), ["a/a1", "a/a2"]);
    assert_eq!(gone(&twice, 0, 119), ["a/a1", "a/a2", "b/b1"]);
}

/// Servers that are off, and the backups of all of them.
struct World {
    ctx: CoreCtx,
    paths: Paths,
    backups: Arc<Backups>,
    /// Whether the list of an automatic backup cannot be put on the disk.
    unsettled: Arc<AtomicBool>,
    /// Where a change of the folder is held, once.
    held: Arc<std::sync::Mutex<Option<Held>>>,
    dir: TempDir,
}

/// Tells that it is reached, and then waits.
type Held = (mpsc::Sender<()>, mpsc::Receiver<()>);

impl World {
    /// The limit counts in bytes here.
    fn new() -> World {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::with_roots(&dir.path().join("home"), &dir.path().join("local"));
        let http = Arc::new(Http::new(&paths).unwrap());
        let nowhere = "http://127.0.0.1:1";
        let ctx = CoreCtx {
            paths: paths.clone(),
            store: Arc::new(Store::open(&paths).unwrap()),
            java: Arc::new(JavaStore::new(&paths).with_sources(nowhere, nowhere)),
            catalog: Catalog::open(&paths, http.clone()),
            jobs: Arc::new(Jobs::new()),
            plans: Arc::new(PlanStore::open(&paths)),
            http,
        };
        let unsettled = Arc::new(AtomicBool::new(false));
        let held: Arc<std::sync::Mutex<Option<Held>>> = Arc::default();
        let (fails, holds) = (unsettled.clone(), held.clone());
        let options = Options {
            gigabyte: 1,
            free_disk: Arc::new(|_| Some(1 << 40)),
            settle_auto: Arc::new(move |file| match fails.load(Ordering::Relaxed) {
                true => Err(std::io::Error::other("the list is not on the disk")),
                false => file.sync_all(),
            }),
            on_step: Arc::new(move |step| {
                let held = match step {
                    Step::Moved => holds.lock().unwrap().take(),
                    _ => None,
                };
                if let Some((tell, opened)) = held {
                    tell.send(()).unwrap();
                    // Also opened when the test fails and lets go of it.
                    let _ = opened.recv();
                }
            }),
            ..Options::default()
        };
        let supervisor = Supervisor::new(ctx.clone());
        World {
            backups: Backups::with_options(ctx.clone(), supervisor, options),
            ctx,
            paths,
            unsettled,
            held,
            dir,
        }
    }

    /// A server that is off and has a small world. Only the limit of all takes
    /// from its backups.
    fn add(&self, id: &str) -> PathBuf {
        let dir = self.paths.servers.join(id);
        self.ctx.store.add(&dir, &config(id)).unwrap();
        fs::create_dir(dir.join("world")).unwrap();
        fs::write(dir.join("world/level.dat"), id).unwrap();
        let changed = self.ctx.plans.change(id, |plans| {
            plans.backup.limit_gb = None;
            plans.backup.keep_days = None;
            Ok(())
        });
        changed.unwrap();
        dir
    }

    /// A server with this many automatic backups, the newest first.
    async fn fill(&self, id: &str, count: u64) -> Vec<String> {
        static SEED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let dir = self.add(id);
        let mut made = Vec::new();
        for _ in 0..count {
            let seed = SEED.fetch_add(1, Ordering::Relaxed);
            fs::write(dir.join("world/region"), noise(seed, REGION)).unwrap();
            made.push(self.make(id, EVERY).await);
        }
        made.reverse();
        made
    }

    async fn make(&self, id: &str, cause: Cause) -> String {
        match self.backups.auto(id, cause).await.unwrap() {
            Auto::Made(info) => info.id,
            Auto::Nobody => panic!("nobody was there"),
        }
    }

    /// The automatic backups of a server, the newest first.
    async fn ids(&self, id: &str) -> Vec<String> {
        let listing = self.backups.overview(id).await.unwrap().auto;
        listing.backups.into_iter().map(|one| one.id).collect()
    }

    /// How many automatic backups these servers have.
    async fn count(&self, ids: &[&str]) -> usize {
        let mut count = 0;
        for id in ids {
            count += self.ids(id).await.len();
        }
        count
    }

    fn limit(&self, limit: Option<u32>) {
        let settings = AppSettings {
            backups_limit_gb: limit,
            ..self.ctx.store.settings()
        };
        self.ctx.store.save_settings(&settings).unwrap();
    }

    fn backups_of(&self, id: &str) -> PathBuf {
        self.ctx.plans.get(id).unwrap().backup.dir.unwrap()
    }

    /// The backup after which what is over goes: the first one of a new server,
    /// which takes next to nothing.
    async fn trigger(&self, id: &str) {
        self.add(id);
        self.make(id, EVERY).await;
    }
}

fn config(id: &str) -> ServerConfig {
    ServerConfig {
        schema: 1,
        id: id.to_string(),
        name: format!("서버 {id}"),
        kind: ServerKind::Paper,
        loader: None,
        game: "26.4.1".to_string(),
        build: "7".to_string(),
        java: JavaChoice::Auto,
        java_major: 25,
        memory_mb: 2048,
        jvm_args: String::new(),
        launch: LaunchSpec::Jar {
            file: "server.jar".to_string(),
        },
        color: 0,
        settings_ready: false,
    }
}

fn noise(seed: u64, length: usize) -> Vec<u8> {
    let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    let mut next = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state >> 24) as u8
    };
    (0..length).map(|_| next()).collect()
}

fn files_in(dir: &Path) -> usize {
    let entries = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().path());
    entries
        .map(|path| match path.is_dir() {
            true => files_in(&path),
            false => 1,
        })
        .sum()
}

#[tokio::test]
async fn a_server_that_is_busy_or_away_is_neither_counted_nor_touched() {
    let world = World::new();
    for id in ["a", "busy", "away", "torn", "open"] {
        world.fill(id, 3).await;
    }
    let all = world.backups.total_bytes().await;
    let one = all / 5;
    assert!(one > 3 * REGION as u64, "{all}");

    // Its backups are being taken to another folder.
    let (tell, reached) = mpsc::channel();
    let (open, opened) = mpsc::channel();
    *world.held.lock().unwrap() = Some((tell, opened));
    let plan = BackupPlan {
        dir: Some(world.dir.path().join("elsewhere")),
        ..world.ctx.plans.get("busy").unwrap().backup
    };
    let backups = world.backups.clone();
    let moving = tokio::spawn(async move { backups.set_plan("busy", plan, true).await });
    let start = Instant::now();
    while reached.try_recv().is_err() {
        assert!(start.elapsed() < PATIENCE, "it does not come there");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    // Its drive is not there.
    let away = world.backups_of("away");
    let aside = world.dir.path().join("aside");
    fs::rename(&away, &aside).unwrap();
    // Something among its lists is none.
    let torn = world.backups_of("torn").join("auto/lists/torn.json");
    fs::write(&torn, "{").unwrap();

    // A backup was being put back into its folder when the app ended: what was
    // there may be only in its backups.
    let record = world.paths.state.join("restoring/open.json");
    fs::create_dir_all(record.parent().unwrap()).unwrap();
    let unfinished = r#"{"schema":1,"id":"8e5a4b0e-3f0b-4c57-9d0c-6a1f5a1f0c11","done":false,"units":[],"files":[]}"#;
    fs::write(&record, unfinished).unwrap();

    // All five are over this, but what can be counted is not.
    let limit = u32::try_from(one + one / 2).unwrap();
    assert_eq!(world.backups.total_deletes(limit).await.unwrap(), 0);
    world.limit(Some(limit));
    world.make("a", EVERY).await;
    assert_eq!(world.ids("a").await.len(), 4);

    // And of what is over only theirs go that can be.
    assert_eq!(world.backups.total_deletes(0).await.unwrap(), 3);
    world.limit(Some(0));
    let newest = world.make("a", EVERY).await;
    assert_eq!(world.ids("a").await, [newest]);

    open.send(()).unwrap();
    moving.await.unwrap().unwrap();
    fs::rename(&aside, &away).unwrap();
    fs::remove_file(&torn).unwrap();
    fs::remove_file(&record).unwrap();
    assert_eq!(world.count(&["busy", "away", "torn", "open"]).await, 12);
    // Now they are counted, and theirs go as well.
    assert_eq!(world.backups.total_deletes(0).await.unwrap(), 8);
}

#[tokio::test]
async fn nothing_goes_after_a_backup_that_failed() {
    let world = World::new();
    world.fill("a", 3).await;
    world.fill("b", 3).await;
    world.limit(Some(0));
    assert_eq!(world.backups.total_deletes(0).await.unwrap(), 4);

    // The list of this one may not be on the disk.
    world.unsettled.store(true, Ordering::Relaxed);
    let failed = world.backups.auto("a", EVERY).await;
    assert!(
        matches!(failed, Err(Error::BackupUnsettled(_))),
        "{failed:?}"
    );
    world.unsettled.store(false, Ordering::Relaxed);
    assert_eq!(world.count(&["a", "b"]).await, 7);

    // There is nothing to back up.
    let dir = world.add("empty");
    fs::remove_dir_all(dir.join("world")).unwrap();
    let failed = world.backups.auto("empty", EVERY).await;
    assert!(matches!(failed, Err(Error::NoWorld)), "{failed:?}");
    assert_eq!(world.count(&["a", "b"]).await, 7);

    // What is made before something is put back takes none away either.
    world.make("b", Cause::BeforeRestore).await;
    assert_eq!(world.count(&["a", "b"]).await, 8);

    // The next one that is made does, but not that one, the newest of its kind.
    let before = world.ids("b").await[0].clone();
    world.limit(None);
    world.make("b", EVERY).await;
    world.limit(Some(0));
    world.fill("c", 1).await;
    let (a, b) = (world.ids("a").await, world.ids("b").await);
    assert_eq!((a.len(), b.len()), (1, 2), "{a:?} {b:?}");
    assert_eq!(b[1], before);
}

#[tokio::test]
async fn total_deletes_tells_what_then_goes() {
    let world = World::new();
    let servers = ["a", "b", "c"];
    let mut kept = Vec::new();
    for id in servers {
        let made = world.fill(id, 5).await;
        // The oldest of each stays whatever it takes.
        let oldest = made.last().unwrap();
        world.backups.keep(id, oldest, true).await.unwrap();
        kept.push(oldest.clone());
    }
    world.backups.manual("a", "").await.unwrap();
    let whole = world.backups.overview("a").await.unwrap().manual;

    let region = REGION as u64;
    let mut said_each = Vec::new();
    // So far from where one more or less would go that the small backup after
    // which they go does not matter.
    for (number, over) in [-1, 1, 7, 200].into_iter().enumerate() {
        let all = world.backups.total_bytes().await;
        let limit = all.saturating_add_signed(-over * REGION as i64 / 2);
        let limit = u32::try_from(limit).unwrap();
        let before = world.count(&servers).await;
        let said = world.backups.total_deletes(limit).await.unwrap();
        // Asking changes nothing, and neither does the limit by itself.
        world.limit(Some(limit));
        assert_eq!(world.count(&servers).await, before);
        assert_eq!(world.backups.total_bytes().await, all);
        world.trigger(&format!("new-{number}")).await;
        let after = world.count(&servers).await;
        assert_eq!(said, before - after, "{over}");
        said_each.push(said);
    }
    // The last time all that may go.
    assert_eq!(said_each, [0, 1, 4, 4]);
    for (id, kept) in servers.iter().zip(&kept) {
        let left = world.ids(id).await;
        assert_eq!(left.len(), 2, "{left:?}");
        assert_eq!(&left[1], kept);
    }
    assert_eq!(world.backups.overview("a").await.unwrap().manual, whole);
    // What they used went too.
    let all = world.backups.total_bytes().await;
    assert!(all < whole.bytes + 7 * region, "{all}");
    assert!(world.backups.total_deletes(0).await.unwrap() == 0);
}

#[tokio::test]
async fn without_a_limit_nothing_changes() {
    let world = World::new();
    // What was written before there was one has none.
    assert_eq!(world.ctx.store.settings().backups_limit_gb, None);
    let old = r#"{"servers_dir":"","close":"background","look_seconds":5}"#;
    let settings: AppSettings = serde_json::from_str(old).unwrap();
    assert_eq!(settings.backups_limit_gb, None);

    world.fill("a", 4).await;
    world.fill("b", 4).await;
    let pieces = files_in(&world.backups_of("a").join("auto/pieces"));
    world.make("a", EVERY).await;
    assert_eq!(world.count(&["a", "b"]).await, 9);
    assert_eq!(files_in(&world.backups_of("a").join("auto/pieces")), pieces);

    // One that is deleted is no longer counted.
    let all = world.backups.total_bytes().await;
    let oldest = world.ids("b").await.pop().unwrap();
    world.backups.delete("b", Tab::Auto, &oldest).await.unwrap();
    let now = world.backups.total_bytes().await;
    assert!(now + REGION as u64 <= all, "{now} of {all}");
}
