//! One limit for the backups of all servers: what goes for it, and what never does.
//! No server is started here.

use std::fs;
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use mcsm_core::backup::keep::{Weighed, over_total};
use mcsm_core::backup::place::Home;
use mcsm_core::backup::service::{Options, Step};
use mcsm_core::backup::{Auto, Backups, Cause, PieceId, Progress, Tab, world};
use mcsm_core::catalog::Catalog;
use mcsm_core::http::Http;
use mcsm_core::java::JavaStore;
use mcsm_core::jobs::Jobs;
use mcsm_core::model::{JavaChoice, LaunchSpec, ServerConfig, ServerKind};
use mcsm_core::paths::Paths;
use mcsm_core::plans::{BackupPlan, PlanStore};
use mcsm_core::run::Supervisor;
use mcsm_core::store::{AppSettings, Listed, Store};
use mcsm_core::{CoreCtx, Error};
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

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
        number: None,
        kept,
        clean: true,
        looked: true,
        damaged: false,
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
fn of_one_moment_the_id_of_the_server_decides() {
    let both = |first: &str, second: &str| {
        [first, second].map(|server| {
            let backups = vec![
                weighed("x1", hour(0), false, &[("x1", 100)]),
                weighed("x2", hour(5), false, &[("x2", 100)]),
            ];
            (server.to_string(), backups)
        })
    };
    // Whatever order they are counted in, which changes while they are deleted.
    assert_eq!(gone(&both("a", "b"), 0, 399), ["a/x1"]);
    assert_eq!(gone(&both("b", "a"), 0, 399), ["a/x1"]);
    assert_eq!(gone(&both("b", "a"), 0, 0), ["a/x1", "b/x1"]);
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

#[test]
fn the_one_made_last_stays_whatever_the_clock_said() {
    let numbered = |id: &str, at: SystemTime, number: u64| Weighed {
        number: Some(number),
        ..weighed(id, at, false, &[(id, 100)])
    };
    // The clock was set back before the last one was made. One is from before
    // they were counted: it was made before all that are. Which of the two that
    // may be the last one is, nobody knows: both stay.
    let all = [(
        "a".to_string(),
        vec![
            numbered("a1", hour(12), 1),
            numbered("a2", hour(10), 2),
            weighed("a0", hour(11), false, &[("a0", 100)]),
            numbered("a3", hour(9), 1),
        ],
    )];
    assert_eq!(gone(&all, 5000, 0), ["a/a3", "a/a0"]);
}

/// By the clock it is the latest, but there is nothing in it to stay for.
#[test]
fn a_damaged_one_does_not_stay_as_the_latest() {
    let of = |number: u64, at: u64, damaged: bool| Weighed {
        number: Some(number),
        looked: number == 3,
        damaged,
        ..weighed(
            &format!("{number}"),
            hour(at),
            false,
            &[(&format!("{number}"), 10)],
        )
    };
    let all = [of(1, 1, false), of(2, 9, true), of(3, 3, false)];
    let all = [("a".to_string(), all.to_vec())];
    assert_eq!(gone(&all, 0, 1), ["a/1", "a/2"]);
}

#[test]
fn numbers_that_were_counted_elsewhere_do_not_take_the_latest_away() {
    let numbered = |id: &str, at: SystemTime, number: u64| Weighed {
        number: Some(number),
        ..weighed(id, at, false, &[(id, 100)])
    };
    // Backups of another folder, which had counted further, were taken along
    // into the one of the last two. The clock was always right.
    let all = [(
        "a".to_string(),
        vec![
            numbered("x49", hour(1), 49),
            numbered("x50", hour(2), 50),
            numbered("y4", hour(8), 4),
            numbered("y5", hour(9), 5),
        ],
    )];
    assert_eq!(gone(&all, 5000, 0), ["a/x49", "a/y4"]);
}

#[tokio::test]
async fn the_limit_of_all_leaves_the_last_good_one_of_each_server() {
    let world = World::new();
    let made = world.fill("a", 2).await;
    let dir = world.paths.servers.join("a");
    let mut bad = Vec::new();
    for seed in 900..904 {
        fs::write(dir.join("world/region"), noise(seed, REGION)).unwrap();
        match world.backups.auto_unclean("a", Cause::OnStop).await {
            Ok(Auto::Made(made)) => bad.insert(0, made.id),
            other => panic!("{other:?}"),
        }
    }
    world.limit(Some(1));
    // After a backup of another server.
    world.trigger("b").await;
    bad.truncate(3);
    assert_eq!(world.ids("a").await, [&bad[..], &made[..1]].concat());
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
    /// Called before the backups of each server go for the limit of all.
    deleting: Arc<std::sync::Mutex<Option<Hook>>>,
    dir: TempDir,
}

type Hook = Arc<dyn Fn() + Send + Sync>;

/// Tells that it is reached, and then waits.
type Held = (mpsc::Sender<()>, mpsc::Receiver<()>);

impl World {
    /// The limit counts in bytes here.
    fn new() -> World {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::with_roots(&dir.path().join("home"), &dir.path().join("local"));
        let http = Arc::new(Http::new(&paths).unwrap());
        let nowhere = "http://127.0.0.1:1";
        let store = Arc::new(Store::open(&paths).unwrap());
        let ctx = CoreCtx {
            paths: paths.clone(),
            contents: mcsm_core::content::Contents::new(
                &paths,
                store.clone(),
                http.clone(),
                mcsm_core::content::modrinth::Modrinth::at(
                    http.clone(),
                    "http://127.0.0.1:1".into(),
                ),
            ),
            store,
            java: Arc::new(JavaStore::new(&paths).with_sources(nowhere, nowhere)),
            catalog: Catalog::open(&paths, http.clone()),
            jobs: Arc::new(Jobs::new()),
            plans: Arc::new(PlanStore::open(&paths)),
            cores: mcsm_core::cores::Cores::open(&paths),
            reach: mcsm_core::reach::Reach::open(&paths),
            layout: Arc::new(mcsm_core::layout::LayoutStore::open(&paths)),
            http,
        };
        let unsettled = Arc::new(AtomicBool::new(false));
        let held: Arc<std::sync::Mutex<Option<Held>>> = Arc::default();
        let deleting: Arc<std::sync::Mutex<Option<Hook>>> = Arc::default();
        let (fails, holds, hooked) = (unsettled.clone(), held.clone(), deleting.clone());
        let options = Options {
            gigabyte: 1,
            free_disk: Arc::new(|_| Some(1 << 40)),
            settle_auto: Arc::new(move |file| match fails.load(Ordering::Relaxed) {
                true => Err(std::io::Error::other("the list is not on the disk")),
                false => file.sync_all(),
            }),
            on_step: Arc::new(move |step| {
                // Not kept locked: it can wait, and two can be in it.
                let hook = match step {
                    Step::Deleting => hooked.lock().unwrap().clone(),
                    _ => None,
                };
                if let Some(hook) = hook {
                    hook();
                }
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
            deleting,
            dir,
        }
    }

    /// The backups as another run of the app has them.
    fn next_run(&self) -> Arc<Backups> {
        let options = Options {
            gigabyte: 1,
            free_disk: Arc::new(|_| Some(1 << 40)),
            ..Options::default()
        };
        Backups::with_options(self.ctx.clone(), Supervisor::new(self.ctx.clone()), options)
    }

    fn on_deleting(&self, hook: impl Fn() + Send + Sync + 'static) {
        *self.deleting.lock().unwrap() = Some(Arc::new(hook));
    }

    /// One more automatic backup of a server, dated `at`.
    fn make_at(&self, id: &str, cause: Cause, at: SystemTime) -> String {
        let home = Home::open(&self.backups_of(id), id).unwrap();
        let servers = self.ctx.store.servers().into_iter();
        let mut servers = servers.filter_map(|listed| match listed {
            Listed::Ok(server) if server.config.id == id => Some(server),
            _ => None,
        });
        let server = servers.next().unwrap();
        let worlds = world::find(&server.dir, "world").unwrap();
        let cancel = CancellationToken::new();
        let progress = Progress {
            on: &|_, _| {},
            cancel: &cancel,
        };
        let made = home.back_up(&server, &worlds, cause, at, &progress);
        assert_eq!(home.look_at_all().unwrap(), 0);
        made.unwrap().info.id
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
        let made = self.backups.auto(id, cause).await.unwrap();
        // What goes for it goes behind it.
        self.looked_at().await;
        match made {
            Auto::Made(info) => info.id,
            Auto::Nobody => panic!("nobody was there"),
        }
    }

    async fn looked_at(&self) {
        let looked = self.backups.all_looked_at();
        tokio::time::timeout(PATIENCE, looked).await.unwrap();
    }

    /// The automatic backups of a server, the newest first.
    async fn ids(&self, id: &str) -> Vec<String> {
        self.looked_at().await;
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
    for id in ["a", "busy", "away", "torn", "open", "gone"] {
        world.fill(id, 3).await;
    }
    let all = world.backups.total_bytes().await;
    let one = all / 6;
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
    // And into the folder of this one, which is on a drive that is not there now.
    let record_gone = record.with_file_name("gone.json");
    fs::write(&record_gone, unfinished).unwrap();
    let (gone, kept) = (
        world.paths.servers.join("gone"),
        world.dir.path().join("kept"),
    );
    fs::rename(&gone, &kept).unwrap();

    // All six are over this, but what can be counted is not.
    let limit = u32::try_from(one + one / 2).unwrap();
    assert_eq!(world.backups.total_deletes(limit).await.unwrap(), 0);
    world.limit(Some(limit));
    world.make("a", EVERY).await;
    assert_eq!(world.ids("a").await.len(), 4);

    // And of what is over only theirs go that can be.
    assert_eq!(world.backups.total_deletes(1).await.unwrap(), 3);
    world.limit(Some(1));
    let newest = world.make("a", EVERY).await;
    assert_eq!(world.ids("a").await, [newest]);

    // Those that were moved are looked at again, which tidies up.
    world.limit(None);
    open.send(()).unwrap();
    moving.await.unwrap().unwrap();
    fs::rename(&aside, &away).unwrap();
    fs::remove_file(&torn).unwrap();
    fs::remove_file(&record).unwrap();
    fs::remove_file(&record_gone).unwrap();
    fs::rename(&kept, &gone).unwrap();
    let others = ["busy", "away", "torn", "open", "gone"];
    assert_eq!(world.count(&others).await, 15);
    // Now they are counted, and theirs go as well.
    assert_eq!(world.backups.total_deletes(1).await.unwrap(), 10);
}

/// In a new run of the app nothing is known of the backups of any server. Of one that
/// has more than the limit leaves it the newest is read first, and only then some go.
#[tokio::test]
async fn in_a_new_run_the_newest_is_read_before_others_go_for_the_limit() {
    for is_bad in [false, true] {
        let world = World::new();
        world.fill("a", 3).await;
        world.limit(Some(1));
        let ids = world.ids("a").await;
        let pieces = world.backups_of("a").join("auto/pieces");
        if is_bad {
            // The one that all of them share.
            let shards = fs::read_dir(&pieces).unwrap().flatten();
            let all = shards.flat_map(|shard| fs::read_dir(shard.path()).unwrap().flatten());
            let small = all.min_by_key(|piece| piece.metadata().unwrap().len());
            fs::write(small.unwrap().path(), b"\0another").unwrap();
        }
        fs::remove_dir_all(world.paths.servers.join("a/world")).unwrap();
        let next = world.next_run();
        // What would go is told without reading them.
        assert_eq!(next.total_deletes(1).await.unwrap(), 2);
        next.look_again().await;
        next.all_looked_at().await;
        let count = async || next.overview("a").await.unwrap().auto.backups.len();
        assert_eq!(count().await, 3);
        world.add("new");
        next.auto("new", EVERY).await.unwrap();
        next.all_looked_at().await;
        assert_eq!(
            count().await,
            if is_bad { 3 } else { 1 },
            "{is_bad} {ids:?}"
        );
    }
}

/// As if that server had left what is over there, as it will once it can be read.
#[tokio::test]
async fn others_do_not_go_for_what_only_waits_until_it_was_read() {
    let world = World::new();
    world.fill("a", 3).await;
    world.fill("b", 3).await;
    // Two of the first and one of the second are over.
    let limit = world.backups.total_bytes().await - 5 * REGION as u64 / 2;
    world.limit(Some(u32::try_from(limit).unwrap()));
    let held = hold_all_in(&world.backups_of("a").join("auto/pieces"));
    let next = world.next_run();
    assert_eq!(
        next.total_deletes(u32::try_from(limit).unwrap())
            .await
            .unwrap(),
        3
    );
    next.auto("b", EVERY).await.unwrap();
    next.all_looked_at().await;
    let count = async |id: &str| next.overview(id).await.unwrap().auto.backups.len();
    assert_eq!((count("a").await, count("b").await), (3, 3));
    drop(held);
}

/// Such as after a power cut: it may be the very one for which others would go.
#[tokio::test]
async fn while_a_list_is_damaged_the_plan_is_said_to_take_none() {
    let world = World::new();
    world.add("a");
    world.make("a", EVERY).await;
    let day = 24 * HOUR;
    for days in [9, 8, 7] {
        world.make_at("a", EVERY, SystemTime::now() - days * day);
    }
    let last = world.make_at("a", EVERY, SystemTime::now());
    let plan = BackupPlan {
        keep_days: Some(1),
        ..world.ctx.plans.get("a").unwrap().backup
    };
    let next = world.next_run();
    assert_eq!(next.would_delete("a", &plan).await.unwrap(), 3);
    let list = world
        .backups_of("a")
        .join(format!("auto/lists/{last}.json"));
    fs::write(list, "{").unwrap();
    assert_eq!(next.would_delete("a", &plan).await.unwrap(), 0);
}

/// Nobody else can read these files while this is there.
fn hold_all_in(pieces: &Path) -> Vec<fs::File> {
    let shards = fs::read_dir(pieces).unwrap().flatten();
    let files = shards.flat_map(|shard| fs::read_dir(shard.path()).unwrap().flatten());
    let hold = |file: fs::DirEntry| {
        let mut options = fs::OpenOptions::new();
        options.read(true).share_mode(0).open(file.path()).unwrap()
    };
    files.map(hold).collect()
}

/// Reading it may take minutes, and other servers are backed up all the time. It is tried
/// again later by itself.
#[tokio::test]
async fn a_newest_that_cannot_be_read_is_not_read_again_for_each_backup_of_others() {
    let world = World::new();
    world.fill("a", 3).await;
    world.limit(Some(1));
    let held = hold_all_in(&world.backups_of("a").join("auto/pieces"));
    let next = world.next_run();
    let count = async || next.overview("a").await.unwrap().auto.backups.len();
    world.add("new");
    next.auto("new", EVERY).await.unwrap();
    next.all_looked_at().await;
    assert_eq!(count().await, 3);
    drop(held);
    next.auto("new", EVERY).await.unwrap();
    next.all_looked_at().await;
    assert_eq!(count().await, 3);
    // A backup of its own has it looked at.
    next.auto("a", EVERY).await.unwrap();
    next.all_looked_at().await;
    assert_eq!(count().await, 1);
}

#[tokio::test]
async fn nothing_goes_after_a_backup_that_failed() {
    let world = World::new();
    world.fill("a", 3).await;
    world.fill("b", 3).await;
    world.limit(Some(1));
    assert_eq!(world.backups.total_deletes(1).await.unwrap(), 4);

    // The list of this one may not be on the disk.
    world.unsettled.store(true, Ordering::Relaxed);
    let failed = world.backups.auto("a", EVERY).await;
    assert!(
        matches!(failed, Err(Error::BackupUnsettled(_))),
        "{failed:?}"
    );
    world.unsettled.store(false, Ordering::Relaxed);
    assert_eq!(world.count(&["a", "b"]).await, 7);
    let of_a = world.ids("a").await;
    let unsettled = of_a[0].clone();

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
    world.limit(Some(1));
    world.fill("c", 1).await;
    let (a, b) = (world.ids("a").await, world.ids("b").await);
    // The one whose list was not on the disk stands for those before it only now, as it
    // was put there and read back first.
    assert_eq!((a.len(), b.len()), (1, 2), "{a:?} {b:?}");
    assert_eq!(a, [unsettled]);
    assert_eq!(b[1], before);
}

/// Which of which server, the oldest first: just those go.
#[tokio::test]
async fn total_doomed_names_what_then_goes() {
    let world = World::new();
    let servers = ["a", "b"];
    for id in servers {
        world.fill(id, 4).await;
    }
    let all = world.backups.total_bytes().await;
    // Between where two go and where three do: the small backup after which
    // they go does not matter.
    let limit = u32::try_from(all - 3 * REGION as u64 / 2).unwrap();
    let doomed = world.backups.total_doomed(limit).await.unwrap();
    assert!(!doomed.is_empty());
    assert!(doomed.windows(2).all(|two| two[0].at <= two[1].at));
    assert_eq!(
        doomed.len(),
        world.backups.total_deletes(limit).await.unwrap()
    );
    let before: Vec<_> = [world.ids("a").await, world.ids("b").await].concat();
    assert!(doomed.iter().all(|one| before.contains(&one.id)));

    world.limit(Some(limit));
    world.trigger("new").await;
    for one in &doomed {
        let left = world.ids(&one.server).await;
        assert!(!left.contains(&one.id), "{one:?} is left");
    }
    assert_eq!(world.count(&servers).await, before.len() - doomed.len());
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
        // Not 0, which is no limit.
        let limit = u32::try_from(limit.max(1)).unwrap();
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
    assert!(world.backups.total_deletes(1).await.unwrap() == 0);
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

#[tokio::test]
async fn nothing_goes_of_a_server_with_a_backup_from_later_than_now() {
    let world = World::new();
    world.fill("a", 3).await;
    world.fill("b", 3).await;
    // The clock was set back since: which of them is the newest, or the one made
    // before the last restore, their dates do not tell.
    world.make_at("a", EVERY, SystemTime::now() + 24 * HOUR);

    // What `a` takes is counted: `b` alone would be under this.
    let b = world.backups.overview("b").await.unwrap().auto.bytes;
    let limit = u32::try_from(b + 1).unwrap();
    assert_eq!(world.backups.total_deletes(limit).await.unwrap(), 2);
    world.limit(Some(limit));
    world.trigger("new").await;
    assert_eq!(world.ids("a").await.len(), 4);
    assert_eq!(world.ids("b").await.len(), 1);
}

#[tokio::test]
async fn the_last_made_stay_after_the_clock_was_set_back() {
    let world = World::new();
    // One of today, which is later than all that follow say they are.
    let today = world.fill("a", 1).await.remove(0);
    let dir = world.paths.servers.join("a");
    let mut seed = 100;
    let mut make = |cause: Cause, at: SystemTime| {
        seed += 1;
        fs::write(dir.join("world/region"), noise(seed, REGION)).unwrap();
        world.make_at("a", cause, at)
    };
    // What was there before a restore, then the clock is set back, and what was
    // there before the next restore, which is the only copy of it. And two more.
    let first = make(Cause::BeforeRestore, hour(12));
    let between = make(EVERY, hour(8));
    let second = make(Cause::BeforeRestore, hour(10));
    let last = make(EVERY, hour(9));

    // Of each kind the one with the highest number stays and the one with the
    // latest time: which of them was made last, nobody knows for sure.
    world.limit(Some(1));
    world.trigger("new").await;
    let mut left = world.ids("a").await;
    left.sort();
    let mut expected = [today, first, second, last];
    expected.sort();
    assert_eq!(left, expected, "{between} may go");
}

#[tokio::test]
async fn only_one_tidying_of_all_servers_goes_on_at_a_time() {
    let world = World::new();
    world.fill("a", 3).await;
    world.fill("b", 3).await;
    world.limit(Some(1));
    world.add("x");
    world.add("y");

    // Each waits before it deletes. Another one that had counted by then would
    // be here at the same time.
    let (inside, most) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
    let (now, seen) = (inside.clone(), most.clone());
    world.on_deleting(move || {
        seen.fetch_max(now.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(300));
        now.fetch_sub(1, Ordering::SeqCst);
    });
    let (x, y) = tokio::join!(
        world.backups.auto("x", EVERY),
        world.backups.auto("y", EVERY)
    );
    x.unwrap();
    y.unwrap();
    world.looked_at().await;
    assert_eq!(most.load(Ordering::SeqCst), 1);
    assert_eq!(world.count(&["a", "b"]).await, 2);
}

#[tokio::test]
async fn a_limit_that_is_taken_away_meanwhile_deletes_nothing_more() {
    for none in [None, Some(0)] {
        let world = World::new();
        world.fill("a", 3).await;
        world.fill("b", 3).await;
        world.limit(Some(1));

        // The user takes it away when the first backup is gone: the second of
        // that server stays too.
        let (store, going) = (world.ctx.store.clone(), AtomicUsize::new(0));
        world.on_deleting(move || {
            if going.fetch_add(1, Ordering::SeqCst) == 1 {
                let backups_limit_gb = none;
                let settings = AppSettings {
                    backups_limit_gb,
                    ..store.settings()
                };
                store.save_settings(&settings).unwrap();
            }
        });
        world.trigger("new").await;
        assert_eq!(world.count(&["a", "b"]).await, 5, "{none:?}");
    }
}

#[tokio::test]
async fn zero_is_no_limit() {
    let world = World::new();
    world.fill("a", 3).await;
    assert_eq!(world.backups.total_deletes(0).await.unwrap(), 0);
    world.limit(Some(0));
    world.trigger("new").await;
    assert_eq!(world.ids("a").await.len(), 3);
}
