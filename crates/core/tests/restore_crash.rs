//! The program ends at a bad moment of bringing a backup back, or of taking back
//! one that was broken off. This very program, started again as a child, is the
//! one that ends.

// Not all of it is for these tests.
#[allow(dead_code)]
mod restore;

use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};

use mcsm_core::Error;
use mcsm_core::backup::moment::{self, Moment};
use mcsm_core::backup::{Auto, Cause, Tab, What};
use mcsm_core::model::{JavaChoice, LaunchSpec, ServerConfig, ServerKind};
use mcsm_core::run::StartError;
use tokio::runtime::Runtime;
use windows_sys::Win32::System::Threading::{GetCurrentProcess, TerminateProcess};

use restore::{Place, Snapshot, all_in, differences, noise, write};

const WHERE: &str = "MCSM_TEST_CRASH_DIR";
/// What the child does, at which moment it ends and at which time that comes.
const WHEN: &str = "MCSM_TEST_CRASH_AT";
/// Instead: the child takes back, and ends at the first of these moments.
const AMONG: &str = "MCSM_TEST_CRASH_AMONG";
/// The file in which a child that ends so says at which of them.
const ENDED_AT: &str = "ended-at";
const BACKUP: &str = "MCSM_TEST_CRASH_BACKUP";
/// Whether the child puts back all of the server.
const WHOLE: &str = "MCSM_TEST_CRASH_WHOLE";
/// How the child ends, unlike a test that passes or fails.
const ENDED: u32 = 77;
/// What the app makes in the folder of a server while it puts a backup back.
const SCRATCH: &str = ".mcsm-restore";

/// What a child does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Task {
    Restore,
    Recover,
}

/// How the folder is to be once all is taken back or finished.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Left {
    AsBefore,
    AsTheBackup,
}

type End = (Task, Moment, u32);

/// Three worlds are exchanged or taken away, which is five times that something
/// is moved.
const MOVES: u32 = 5;
/// Of the whole server it is the plugins, two files and two worlds that are
/// exchanged, and one world that is taken away.
const WHOLE_MOVES: u32 = 11;
/// How many things of `.mcsm-restore` go, one after the other, once that is done.
const CLEARED: u32 = 7;

/// Ends this process where it stands. Unlike `abort` it leaves no report of a
/// crash with Windows, which would be in the profile of whoever runs the tests.
fn end() -> ! {
    // SAFETY: the handle is that of this process and needs no closing.
    unsafe { TerminateProcess(GetCurrentProcess(), ENDED) };
    unreachable!("the process has ended")
}

fn config() -> ServerConfig {
    ServerConfig {
        schema: 1,
        id: "a".to_string(),
        name: "oak".to_string(),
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

#[test]
#[ignore = "is started by the other test, to be ended"]
fn child() {
    let Some(root) = std::env::var_os(WHERE) else {
        return;
    };
    if let Ok(among) = std::env::var(AMONG) {
        static AMONG_THESE: std::sync::OnceLock<(String, std::path::PathBuf)> =
            std::sync::OnceLock::new();
        let told = Path::new(&root).join(ENDED_AT);
        AMONG_THESE.set((among, told)).unwrap();
        moment::watch(|reached| {
            let (among, told) = AMONG_THESE.get().unwrap();
            let reached = format!("{reached:?}");
            if among.split(' ').any(|moment| moment == reached) {
                std::fs::write(told, reached).unwrap();
                end();
            }
        });
        // To its end, if none of them comes any more.
        Place::open(Path::new(&root), |_| {}).backups.recover();
        return;
    }
    let when = std::env::var(WHEN).unwrap();
    let mut when = when.split(' ');
    let (task, awaited) = (when.next().unwrap(), when.next().unwrap());
    let count: u32 = when.next().unwrap().parse().unwrap();
    static AWAITED: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    static LEFT: AtomicU32 = AtomicU32::new(0);
    LEFT.store(count, Ordering::SeqCst);
    AWAITED.set(awaited.to_string()).unwrap();
    moment::watch(|reached| {
        let is_awaited = AWAITED.get() == Some(&format!("{reached:?}"));
        if is_awaited && LEFT.fetch_sub(1, Ordering::SeqCst) == 1 {
            end();
        }
    });

    let place = Place::open(Path::new(&root), |_| {});
    if task == format!("{:?}", Task::Recover) {
        place.backups.recover();
    } else {
        let backup = std::env::var(BACKUP).unwrap();
        let (tab, what) = kind(std::env::var_os(WHOLE).is_some());
        let restoring = place.backups.restore("a", tab, &backup, what, true);
        Runtime::new().unwrap().block_on(restoring).unwrap();
    }
    panic!("the moment never came");
}

/// Where a backup of the worlds, or of the whole server, is and what is put back
/// of it.
fn kind(whole: bool) -> (Tab, What) {
    match whole {
        true => (Tab::Manual, What::Whole),
        false => (Tab::Auto, What::World),
    }
}

/// A server with a backup of two worlds, which then were played on, beside a
/// third that came later. If the backup is of the `whole` server, its files,
/// its plugins and its version were changed since too. Returns the backup and
/// how the folder was at it.
fn played_on(root: &Path, whole: bool) -> (String, Snapshot) {
    let place = Place::open(root, |_| {});
    let dir = place.add(&config());
    write(&dir, "server.jar", b"the jar");
    write(&dir, "server.properties", b"motd=then\n");
    write(&dir, "plugins/a.jar", b"plugin");
    write(&dir, "world/level.dat", &noise(1, 3000));
    write(&dir, "world/region/r.0.0.mca", &noise(2, 600_000));
    write(&dir, "world/playerdata/steve.dat", b"steve");
    write(&dir, "world_nether/level.dat", b"nether");
    write(&dir, "world_nether/DIM-1/region/r.0.0.mca", &noise(3, 9000));
    let runtime = Runtime::new().unwrap();
    let backup = if whole {
        let made = runtime.block_on(place.backups.manual("a", ""));
        made.unwrap().info.id
    } else {
        let made = place.backups.auto("a", Cause::Manual);
        let Auto::Made(backup) = runtime.block_on(made).unwrap() else {
            panic!("nobody was there");
        };
        backup.id
    };
    let then = all_in(&dir);
    if whole {
        // The server is of another version since, which the backup takes back:
        // its `server.json` is written anew, however its keys are ordered.
        let later = |config: &mut ServerConfig| config.game = "26.5".to_string();
        place.ctx.store.change("a", later).unwrap();
        // Files that were there and come again, each under the name it has.
        write(&dir, "server.jar", b"another jar");
        write(&dir, "server.properties", b"motd=now\n");
        write(&dir, "plugins/b.jar", b"another");
    }

    write(&dir, "world/level.dat", &noise(4, 3000));
    write(&dir, "world/region/r.0.0.mca", &noise(5, 500_000));
    write(&dir, "world/region/r.0.1.mca", &noise(6, 2000));
    std::fs::remove_file(dir.join("world/playerdata/steve.dat")).unwrap();
    write(&dir, "world_nether/level.dat", b"played on");
    write(&dir, "world_the_end/level.dat", b"the end");
    write(&dir, "world_the_end/DIM1/region/r.0.0.mca", &noise(7, 9000));
    (backup, then)
}

/// Fails unless the folders hold the same. The `server.json` is written anew when
/// all of a server is put back, and when that is taken back: of it only what it
/// says is compared.
#[track_caller]
fn assert_same(now: &Snapshot, expected: &Snapshot, name: &str) {
    let timeless = |all: &Snapshot| {
        let mut all = all.clone();
        if let Some(Some((bytes, time))) = all.get_mut("server.json") {
            let says: std::collections::BTreeMap<String, serde_json::Value> =
                serde_json::from_slice(bytes).unwrap();
            *bytes = serde_json::to_vec(&says).unwrap();
            *time = std::time::UNIX_EPOCH;
        }
        all
    };
    let differing = differences(&timeless(now), &timeless(expected));
    assert_eq!(differing, Vec::<String>::new(), "{name}");
}

#[test]
fn whenever_it_ends_the_server_is_as_before_or_as_the_backup() {
    use Left::{AsBefore, AsTheBackup};
    use Task::{Recover, Restore};
    let mut whole: Vec<(Vec<End>, Left)> = vec![
        (vec![(Restore, Moment::Unmarked, 1)], AsBefore),
        (vec![(Restore, Moment::Marked, 1)], AsTheBackup),
    ];
    // After the first file, in the middle, after the last one, and while each
    // of them is taken back.
    for number in 1..=WHOLE_MOVES {
        whole.push((vec![(Restore, Moment::Moved, number)], AsBefore));
        let taken_back = (Recover, Moment::MovedBack, number.div_ceil(2));
        whole.push((vec![(Restore, Moment::Moved, number), taken_back], AsBefore));
    }
    let mut ends: Vec<(Vec<End>, Left)> = vec![
        (vec![(Restore, Moment::Begun, 1)], AsBefore),
        // Its mark is made and empty, and so is later the file that settles.
        (vec![(Restore, Moment::Noting, 1)], AsBefore),
        (vec![(Restore, Moment::Noting, 2)], AsBefore),
        (vec![(Restore, Moment::Owned, 1)], AsBefore),
        (vec![(Restore, Moment::Unpacked, 2)], AsBefore),
        (vec![(Restore, Moment::Unrecorded, 1)], AsBefore),
        (vec![(Restore, Moment::Recorded, 1)], AsBefore),
        (vec![(Restore, Moment::Unmarked, 1)], AsBefore),
        (vec![(Restore, Moment::Marked, 1)], AsTheBackup),
        (vec![(Restore, Moment::Cleared, 1)], AsTheBackup),
    ];
    // What is left goes by its name: the three worlds that were put aside and
    // their folder, the folder of what was unpacked, and the app's two files.
    for number in 1..=CLEARED {
        ends.push((vec![(Restore, Moment::PartCleared, number)], AsTheBackup));
    }
    for number in 1..=MOVES {
        ends.push((vec![(Restore, Moment::Moving, number)], AsBefore));
        ends.push((vec![(Restore, Moment::Moved, number)], AsBefore));
        // And once more while that is taken back.
        let taken_back = (Recover, Moment::MovedBack, number.div_ceil(2));
        ends.push((vec![(Restore, Moment::Moved, number), taken_back], AsBefore));
    }
    // While all that was moved is taken back, at each of them.
    for number in 1..=MOVES {
        let all_moved = (Restore, Moment::Unmarked, 1);
        let taken_back = (Recover, Moment::MovedBack, number);
        ends.push((vec![all_moved, taken_back], AsBefore));
    }
    // What is left once it is taken back, or done, goes in parts too.
    let half_cleared = (Recover, Moment::PartCleared, 1);
    ends.push((vec![(Restore, Moment::Moved, 3), half_cleared], AsBefore));
    ends.push((
        vec![(Restore, Moment::Marked, 1), half_cleared],
        AsTheBackup,
    ));

    // Not all at once: each is a program that packs and unpacks.
    let next = AtomicU32::new(0);
    std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                loop {
                    let at = next.fetch_add(1, Ordering::SeqCst) as usize;
                    let (of_worlds, of_all) = (ends.get(at), at.checked_sub(ends.len()));
                    let of_all = of_all.and_then(|at| whole.get(at));
                    let Some((ends, left)) = of_worlds.or(of_all) else {
                        break;
                    };
                    ends_at(ends, *left, of_worlds.is_none());
                }
            });
        }
    });
}

/// Has a child do its task in the app at `root`, which ends at its moment.
fn ended(root: &Path, (task, moment, count): End, backup: &str, whole: bool) {
    let mut child = Command::new(std::env::current_exe().unwrap());
    if whole {
        child.env(WHOLE, "1");
    }
    let ended = child
        .args(["--exact", "child", "--ignored"])
        .env(WHERE, root)
        .env(WHEN, format!("{task:?} {moment:?} {count}"))
        .env(BACKUP, backup)
        .output()
        .unwrap();
    let name = format!("{task:?} {moment:?} {count}, whole: {whole}");
    assert_eq!(ended.status.code(), Some(ENDED as i32), "{name}: {ended:?}");
}

#[test]
fn a_server_json_that_is_kept_beside_is_never_missing() {
    let root = tempfile::tempdir().unwrap();
    let (backup, _) = played_on(root.path(), true);
    let dir = root.path().join("home/MinecraftServers/a");
    let file = dir.join("server.json");
    let before = all_in(&dir);
    // The restore wrote it anew and ended, and then someone wrote it by hand.
    ended(
        root.path(),
        (Task::Restore, Moment::Unmarked, 1),
        &backup,
        true,
    );
    let mut by_hand: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    by_hand["name"] = "by hand".into();
    let by_hand = by_hand.to_string();
    std::fs::write(&file, &by_hand).unwrap();

    // Taking it back ends when that is beside: without one the server could not
    // even be read, and nothing would ever be taken back.
    ended(
        root.path(),
        (Task::Recover, Moment::KeptBeside, 1),
        &backup,
        true,
    );
    let beside = dir.join("server.json.edited");
    assert_eq!(std::fs::read_to_string(&beside).unwrap(), by_hand);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), by_hand);

    let place = Place::open(root.path(), |_| {});
    let recovered = place.backups.recover();
    assert!(
        matches!(recovered.as_slice(), [(id, Ok(()))] if id == "a"),
        "{recovered:?}"
    );
    let mut now = all_in(&dir);
    // Kept once, however often it was begun.
    let kept = now.remove("server.json.edited").unwrap().unwrap().0;
    assert_eq!(kept, by_hand.as_bytes());
    assert_same(&now, &before, "taken back");
    assert!(!place.record("a").exists());
}

/// Has a child take back in the app at `root`, which ends at the first of the
/// moments `among`. Tells at which, or `None` if it took back to the end.
fn taken_back_until(root: &Path, among: &[&str]) -> Option<String> {
    let mut child = Command::new(std::env::current_exe().unwrap());
    let ended = child
        .args(["--exact", "child", "--ignored"])
        .env(WHERE, root)
        .env(AMONG, among.join(" "))
        .output()
        .unwrap();
    let told = root.join(ENDED_AT);
    match ended.status.code() {
        Some(0) => None,
        Some(code) if code == ENDED as i32 => {
            let at = std::fs::read_to_string(&told).unwrap();
            std::fs::remove_file(told).unwrap();
            Some(at)
        }
        _ => panic!("{ended:?}"),
    }
}

/// What is in `folder` now, as it is once it is kept beside as `kept`.
fn kept_as(now: &Snapshot, folder: &str, kept: &str) -> Snapshot {
    let below = format!("{folder}/");
    let inside = now
        .iter()
        .filter(|(name, _)| *name == folder || name.starts_with(&below));
    inside
        .map(|(name, what)| (name.replacen(folder, kept, 1), what.clone()))
        .collect()
}

#[test]
fn taking_back_what_was_changed_since_goes_on_after_every_end() {
    std::thread::scope(|scope| {
        scope.spawn(|| changed_since_and_ended_again_and_again(false));
        scope.spawn(|| changed_since_and_ended_again_and_again(true));
    });
}

/// A restore ends when all is exchanged. Then the server is played on and
/// changed by hand, without the app. Taking that back ends after each thing
/// that it does, again and again, until a try gets to the end.
fn changed_since_and_ended_again_and_again(whole: bool) {
    let root = tempfile::tempdir().unwrap();
    let (backup, then) = played_on(root.path(), whole);
    let dir = root.path().join("home/MinecraftServers/a");
    let before = all_in(&dir);
    ended(
        root.path(),
        (Task::Restore, Moment::Unmarked, 1),
        &backup,
        whole,
    );

    // A region is built in the world that came. The nether that came gives way
    // to another folder, and something is put where the end was taken away.
    write(&dir, "world/region/r.5.5.mca", &noise(8, 4000));
    std::fs::remove_dir_all(dir.join("world_nether")).unwrap();
    write(&dir, "world_nether/level.dat", b"another nether");
    write(&dir, "world_the_end/level.dat", b"another end");
    let mut changed = vec!["world", "world_nether", "world_the_end"];
    let mut by_hand = None;
    if whole {
        // And of the whole server: a plugin is added, the settings that came
        // are written, and so is the `server.json` that was written anew.
        write(&dir, "plugins/c.jar", b"a third");
        write(&dir, "server.properties", b"motd=since\n");
        changed.extend(["plugins", "server.properties"]);
        let file = dir.join("server.json");
        let mut json: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        json["name"] = "by hand".into();
        std::fs::write(&file, json.to_string()).unwrap();
        by_hand = Some(json.to_string());
    }
    let since = all_in(&dir);
    let mut expected = before.clone();
    for place in changed {
        expected.extend(kept_as(&since, place, &format!("{place}.edited")));
    }

    // After each thing that is on the disk for good, and once at each moment
    // that leaves nothing new: those come again at every try.
    let lasting = ["KeptBeside", "MovedBack", "Marked", "PartCleared"];
    let mut once = vec!["Noting", "Unmarked", "Cleared"];
    let mut ends = Vec::new();
    loop {
        let among = [&lasting[..], &once[..]].concat();
        let Some(at) = taken_back_until(root.path(), &among) else {
            break;
        };
        once.retain(|moment| *moment != at);
        ends.push(at);
        assert!(ends.len() < 100, "it does not get on: {ends:?}");
    }
    let times = |moment: &str| ends.iter().filter(|at| *at == moment).count();
    // Each thing that was changed is kept beside. What came goes to where it
    // was put for it, but for the end, for which nothing came, and what was
    // there goes back.
    // With all of a server comes what its backup carries of what is noted of
    // its contents, which is one thing more to go back.
    let (kept, back) = if whole { (6, 12) } else { (3, 5) };
    assert_eq!(times("KeptBeside"), kept, "{ends:?}");
    assert_eq!(times("MovedBack"), back, "{ends:?}");
    assert_eq!((times("Noting"), times("Unmarked")), (1, 1), "{ends:?}");
    assert_eq!((times("Marked"), times("Cleared")), (1, 1), "{ends:?}");

    let name = format!("whole: {whole}, {ends:?}");
    let place = Place::open(root.path(), |_| {});
    let mut now = all_in(&dir);
    if let Some(by_hand) = by_hand {
        // A copy, made when it was kept.
        let kept = now.remove("server.json.edited").unwrap().unwrap().0;
        assert_eq!(kept, by_hand.as_bytes(), "{name}");
    }
    assert_same(&now, &expected, &name);
    assert!(!place.record("a").exists(), "{name}");
    assert!(place.backups.recover().is_empty(), "{name}");

    // And from there the backup goes back whole.
    let (tab, what) = kind(whole);
    let restoring = place.backups.restore("a", tab, &backup, what, true);
    Runtime::new().unwrap().block_on(restoring).unwrap();
    let now = all_in(&dir);
    let differing = then
        .iter()
        .filter(|(name, held)| *name != "server.json" && now.get(*name) != Some(*held));
    let differing: Vec<&String> = differing.map(|(name, _)| name).collect();
    assert_eq!(differing, Vec::<&String>::new(), "{name}");
}

fn ends_at(ends: &[End], left: Left, whole: bool) {
    let name = format!("{ends:?}, whole: {whole}");
    let root = tempfile::tempdir().unwrap();
    let (backup, then) = played_on(root.path(), whole);
    let dir = root.path().join("home/MinecraftServers/a");
    let before = all_in(&dir);

    for end in ends {
        ended(root.path(), *end, &backup, whole);
    }

    let place = Place::open(root.path(), |_| {});
    let runtime = Runtime::new().unwrap();
    let (first, last) = (ends[0].1, ends[ends.len() - 1].1);
    let unrecorded = [
        Moment::Begun,
        Moment::Owned,
        Moment::Unpacked,
        Moment::Unrecorded,
    ];
    let is_marking = (first, ends[0].2) == (Moment::Noting, 1);
    let is_recorded = !unrecorded.contains(&first) && !is_marking;
    assert_eq!(place.record("a").exists(), is_recorded, "{name}");
    // From the first move on to the mark the folder is neither, and the server is
    // not started as it is. Whatever else keeps it from starting is another matter.
    let refused = runtime.block_on(place.supervisor.start("a", false));
    let is_refused = matches!(refused, Err(StartError::Other(Error::RestoreUnfinished(_))));
    // Once all was taken back, only what is left of it was still to go.
    let is_whole = left == Left::AsTheBackup || last == Moment::PartCleared;
    assert_eq!(is_refused, is_recorded && !is_whole, "{name}");

    let recovered = place.backups.recover();
    let told: Vec<&str> = recovered.iter().map(|(id, _)| id.as_str()).collect();
    let failed = recovered.iter().any(|(_, result)| result.is_err());
    assert!(!failed, "{name}: {recovered:?}");
    // What was done to its end is nothing to tell of.
    let is_told = left == Left::AsBefore && last != Moment::PartCleared;
    assert_eq!(told, if is_told { vec!["a"] } else { vec![] }, "{name}");
    let expected = match left {
        Left::AsBefore => &before,
        Left::AsTheBackup => &then,
    };
    assert_same(&all_in(&dir), expected, &name);
    assert!(!dir.join(SCRATCH).exists(), "{name}");
    assert!(!place.record("a").exists(), "{name}");
    assert!(place.backups.recover().is_empty(), "{name}");

    // And from there the backup goes back whole.
    let (tab, what) = kind(whole);
    let restoring = place.backups.restore("a", tab, &backup, what, true);
    runtime.block_on(restoring).unwrap();
    assert_same(&all_in(&dir), &then, &name);
}
