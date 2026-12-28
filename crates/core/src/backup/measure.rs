//! How long the looks at many automatic backups of a large world take, and how
//! much memory. The lists are made up: no world of that size is written.
//!
//!     cargo test -p mcsm-core --release --lib -- --ignored --nocapture many_lists

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime};

use windows_sys::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

use super::place::Home;
use super::service::Options;
use super::{Auto, Backups, Cause, PieceId};
use crate::CoreCtx;
use crate::catalog::Catalog;
use crate::http::Http;
use crate::java::JavaStore;
use crate::jobs::Jobs;
use crate::layout::LayoutStore;
use crate::model::{JavaChoice, LaunchSpec, ServerConfig, ServerKind};
use crate::paths::Paths;
use crate::plans::PlanStore;
use crate::run::Supervisor;
use crate::store::{AppSettings, Store};

const SERVERS: usize = 4;
const LISTS: u64 = 100;
/// A world of 10 GB: files of 8 MB, which are 32 pieces each.
const FILES: u64 = 1280;
const PIECES_OF_FILE: u64 = 32;
/// How many files are others in each backup than in the one before.
const CHANGED: u64 = 8;
/// The limit of all servers: more than the lists take, so that nothing goes.
const LIMIT_GB: u32 = 8;
const HOUR: Duration = Duration::from_secs(3600);

/// What this program has asked of Windows for itself, in bytes.
fn committed() -> u64 {
    let mut counters = PROCESS_MEMORY_COUNTERS::default();
    let size = size_of_val(&counters) as u32;
    // SAFETY: the handle is this program's own, and the counters are as large
    // as is said.
    unsafe { GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, size) };
    counters.PagefileUsage as u64
}

/// Runs `work` and prints how long it took and how much more memory was in use
/// at the most than before it.
async fn measured<T>(what: &str, work: impl Future<Output = T>) -> T {
    let before = committed();
    let (stop, most) = (
        Arc::new(AtomicBool::new(false)),
        Arc::new(AtomicU64::new(0)),
    );
    let (stopped, seen) = (stop.clone(), most.clone());
    let watch = std::thread::spawn(move || {
        while !stopped.load(Ordering::Relaxed) {
            seen.fetch_max(committed(), Ordering::Relaxed);
            std::thread::sleep(Duration::from_millis(1));
        }
    });
    let start = Instant::now();
    let done = work.await;
    let took = start.elapsed();
    stop.store(true, Ordering::Relaxed);
    watch.join().unwrap();
    let more = most.load(Ordering::Relaxed).saturating_sub(before);
    println!(
        "{what}: {:.2} s, {:.0} MB more at the most",
        took.as_secs_f64(),
        more as f64 / (1 << 20) as f64
    );
    done
}

fn config(id: &str) -> ServerConfig {
    ServerConfig {
        schema: 1,
        id: id.to_string(),
        name: id.to_string(),
        kind: ServerKind::Paper,
        loader: None,
        game: "26.4.1".to_string(),
        build: String::new(),
        java: JavaChoice::Auto,
        java_major: 25,
        memory_mb: 1024,
        jvm_args: String::new(),
        launch: LaunchSpec::Jar {
            file: "server.jar".to_string(),
        },
        color: 0,
        settings_ready: true,
    }
}

/// The lists of one server: each differs from the one before in a few files.
fn make_up(home: &Home, server: usize, now: SystemTime) {
    let piece = |file: u64, version: u64, number: u64| {
        PieceId::of(format!("{server} {file} {version} {number}").as_bytes())
    };
    let mut versions = vec![0; FILES as usize];
    for list in 0..LISTS {
        for changed in 0..CHANGED {
            versions[((list * CHANGED + changed) % FILES) as usize] = list;
        }
        let files = (0..FILES).map(|file| {
            let version = versions[file as usize];
            let pieces: Vec<PieceId> = (0..PIECES_OF_FILE)
                .map(|number| piece(file, version, number))
                .collect();
            if version == list {
                pieces.iter().for_each(|id| home.make_up_piece(*id));
            }
            (format!("world/region/r.{file}.0.mca"), pieces)
        });
        // The newest is three hours old, the oldest less than 14 days.
        let at = now - HOUR * 3 * (LISTS - list) as u32;
        home.make_up(at, list + 1, files.collect());
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "writes 1.2 GB of lists and takes minutes"]
async fn many_lists_of_a_large_world() {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::with_roots(&dir.path().join("home"), &dir.path().join("local"));
    let http = Arc::new(Http::new(&paths).unwrap());
    let nowhere = "http://127.0.0.1:1";
    let store = Arc::new(Store::open(&paths).unwrap());
    let ctx = CoreCtx {
        paths: paths.clone(),
        contents: crate::content::Contents::new(
            &paths,
            store.clone(),
            http.clone(),
            crate::content::modrinth::Modrinth::at(http.clone(), "http://127.0.0.1:1".into()),
        ),
        store,
        java: Arc::new(JavaStore::new(&paths).with_sources(nowhere, nowhere)),
        catalog: Catalog::open(&paths, http.clone()),
        jobs: Arc::new(Jobs::new()),
        plans: Arc::new(PlanStore::open(&paths)),
        layout: Arc::new(LayoutStore::open(&paths)),
        cores: crate::cores::Cores::open(&paths),
        reach: crate::reach::Reach::open(&paths),
        http,
    };
    let options = Options {
        free_disk: Arc::new(|_| Some(1 << 50)),
        ..Options::default()
    };
    let backups = Backups::with_options(ctx.clone(), Supervisor::new(ctx.clone()), options);
    let now = SystemTime::now();
    let start = Instant::now();
    let ids: Vec<String> = (0..SERVERS).map(|server| format!("s{server}")).collect();
    for (server, id) in ids.iter().enumerate() {
        let folder = paths.servers.join(id);
        ctx.store.add(&folder, &config(id)).unwrap();
        std::fs::create_dir_all(folder.join("world/region")).unwrap();
        std::fs::write(folder.join("world/level.dat"), id).unwrap();
        std::fs::write(folder.join("world/region/r.0.0.mca"), vec![7; 300_000]).unwrap();
        let place = dir.path().join("backups").join(id);
        let listed = ctx.store.with_server(id, |server| Ok(server.clone()));
        let home = Home::create(&place, &listed.unwrap()).unwrap();
        make_up(&home, server, now);
        drop(home);
        // The limits of a server are as they are at first: 14 days and 20 GB.
        let planned = ctx.plans.change(id, |plans| {
            plans.backup.dir = Some(place.clone());
            Ok(())
        });
        planned.unwrap();
    }
    println!(
        "{SERVERS} servers with {LISTS} lists each made up in {:.0} s, {:.1} MB a list",
        start.elapsed().as_secs_f64(),
        size_of_lists(&dir.path().join("backups").join("s0")) as f64 / LISTS as f64 / 1e6
    );

    let first = &ids[0];
    let overview = measured("one overview", backups.overview(first)).await;
    assert_eq!(overview.unwrap().auto.backups.len(), LISTS as usize);

    let cause = Cause::Every { minutes: 180 };
    let made = measured("one automatic backup", backups.auto(first, cause)).await;
    assert!(matches!(made, Ok(Auto::Made(_))), "{made:?}");
    let overview = backups.overview(first).await.unwrap();
    assert_eq!(overview.auto.backups.len(), LISTS as usize + 1);

    let asked = measured("the limit of all servers", backups.total_deletes(LIMIT_GB)).await;
    assert_eq!(asked.unwrap(), 0);

    // As after each automatic backup once that limit is set.
    let settings = AppSettings {
        backups_limit_gb: Some(LIMIT_GB),
        ..ctx.store.settings()
    };
    ctx.store.save_settings(&settings).unwrap();
    let cause = Cause::Every { minutes: 180 };
    std::fs::write(paths.servers.join(first).join("world/level.dat"), "new").unwrap();
    let made = measured("one more with that limit", backups.auto(first, cause)).await;
    assert!(matches!(made, Ok(Auto::Made(_))), "{made:?}");
    for id in &ids[1..] {
        let overview = backups.overview(id).await.unwrap();
        assert_eq!(overview.auto.backups.len(), LISTS as usize);
    }
}

fn size_of_lists(home: &Path) -> u64 {
    let lists = std::fs::read_dir(home.join("auto/lists")).unwrap();
    lists
        .map(|entry| entry.unwrap().metadata().unwrap().len())
        .sum()
}
