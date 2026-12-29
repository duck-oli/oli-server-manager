//! The whole backups, one zip of the server folder each, and the export of an
//! automatic backup as such a zip.

// Not all of it is for these tests.
#[allow(dead_code)]
mod backup;

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

use mcsm_core::backup::full::{FullMade, export};
use mcsm_core::backup::place::{BadPlace, Home};
use mcsm_core::backup::world::{self, Worlds};
use mcsm_core::backup::{Cause, Contents, Entry, EntryKind, Progress};
use mcsm_core::schedule::{Clock, WindowsClock};
use mcsm_core::{Error, Result};
use tokio_util::sync::CancellationToken;
use windows_sys::Win32::System::Threading::{
    GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_TIME_CRITICAL,
};
use zip::write::SimpleFileOptions;
use zip::{ZipArchive, ZipWriter};

use backup::{PIECE, Snapshot, World, all_of, day, noise, piece_files, set_modified};

fn junction(link: &Path, to: &Path) {
    // `mklink` takes a `/` for the start of an option.
    let plain = |path: &Path| path.components().collect::<PathBuf>();
    let made = Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .args([plain(link), plain(to)])
        .output()
        .unwrap();
    assert!(made.status.success(), "{made:?}");
}

fn worlds_of(world: &World) -> Worlds {
    world::find(&world.server.dir, "world").unwrap()
}

fn whole_with(
    world: &World,
    home: &Home,
    note: &str,
    at: SystemTime,
    on: &(dyn Fn(u64, u64) + Sync),
    cancel: &CancellationToken,
) -> Result<FullMade> {
    let progress = Progress { on, cancel };
    home.back_up_whole(
        &world.server,
        &worlds_of(world),
        false,
        Cause::Manual,
        note,
        at,
        None,
        &progress,
    )
}

fn whole(world: &World, home: &Home, note: &str, at: SystemTime) -> FullMade {
    whole_with(world, home, note, at, &|_, _| {}, &CancellationToken::new()).unwrap()
}

/// All that is below `dir`, as `all_of` tells of a backup.
fn all_in(dir: &Path) -> Snapshot {
    let mut found = Snapshot::new();
    let mut left = vec![String::new()];
    while let Some(at) = left.pop() {
        for entry in fs::read_dir(dir.join(&at)).unwrap() {
            let entry = entry.unwrap();
            let name = entry.file_name().into_string().unwrap();
            let name = if at.is_empty() {
                name
            } else {
                format!("{at}/{name}")
            };
            if entry.file_type().unwrap().is_dir() {
                found.insert(name.clone(), None);
                left.push(name);
            } else {
                let path = entry.path();
                let modified = fs::metadata(&path).unwrap().modified().unwrap();
                found.insert(name, Some((fs::read(&path).unwrap(), modified)));
            }
        }
    }
    found
}

fn assert_same(found: &Snapshot, expected: &Snapshot) {
    // Not compared as a whole, which would print whole worlds.
    let names = |all: &Snapshot| all.keys().cloned().collect::<Vec<_>>();
    assert_eq!(names(found), names(expected));
    for (name, what) in expected {
        assert!(&found[name] == what, "{name} differs");
    }
}

fn holds(home: &Home, id: &str) -> Snapshot {
    all_of(&mut *home.full_contents(id).unwrap()).unwrap()
}

fn manual(home: &Home) -> PathBuf {
    home.dir().join("manual")
}

fn files_in(dir: &Path) -> Vec<String> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

/// Unpacks with the program that Windows comes with.
fn unpack_with_windows(zip: &Path, into: &Path) {
    fs::create_dir_all(into).unwrap();
    let tar = PathBuf::from(std::env::var_os("SystemRoot").unwrap())
        .join("System32")
        .join("tar.exe");
    let unpacked = Command::new(tar)
        .arg("-xf")
        .arg(zip)
        .arg("-C")
        .arg(into)
        .output()
        .unwrap();
    assert!(unpacked.status.success(), "{unpacked:?}");
}

/// Bytes and, to the two seconds that every zip program keeps, times.
fn assert_unpacked(found: &Snapshot, expected: &Snapshot) {
    let names = |all: &Snapshot| all.keys().cloned().collect::<Vec<_>>();
    assert_eq!(names(found), names(expected));
    for (name, what) in expected {
        match (&found[name], what) {
            (Some((bytes, time)), Some((wanted, at))) => {
                assert!(bytes == wanted, "{name} differs");
                let apart = time.duration_since(*at).unwrap_or_else(|e| e.duration());
                assert!(apart <= Duration::from_secs(2), "{name}: {apart:?}");
            }
            (found, what) => assert_eq!(found.is_none(), what.is_none(), "{name}"),
        }
    }
}

/// A server with a bit of all that one has.
fn lived_in(world: &World) {
    world.write("server.jar", &noise(1, 2 * PIECE + 5));
    world.write("server.json", br#"{"schema":1}"#);
    world.write("eula.txt", b"eula=false\n");
    world.write("server.properties", b"level-name=world\n");
    world.write("libraries/net/minecraft/a.jar", &noise(2, 100));
    world.write("world/level.dat", b"level");
    world.write("world/region/r.0.0.mca", &vec![0; 3 * PIECE]);
    world.write("world_nether/level.dat", b"nether");
    world.write("logs/latest.log", b"[12:00:00] started\n");
    world.write("plugins/참나무 마을/설정.yml", "이름: 참나무".as_bytes());
    world.write("empty-file", b"");
    fs::create_dir_all(world.path("plugins/비어 있음/안쪽")).unwrap();
}

#[test]
fn the_whole_folder_comes_back() {
    let dir = tempfile::tempdir().unwrap();
    let world = World::at(dir.path());
    lived_in(&world);
    let home = world.home();
    let made = whole(&world, &home, "네더 원정 전", day(0));
    assert!(made.links_left_out.is_empty());

    let expected = all_in(&world.server.dir);
    assert_same(&holds(&home, &made.info.id), &expected);
    let contents = home.full_contents(&made.info.id).unwrap();
    assert_eq!(contents.level_name(), "world");
    assert_eq!(contents.worlds(), ["world", "world_nether"]);
    // A folder before what is in it.
    let paths: Vec<&str> = contents.entries().iter().map(|e| &*e.path).collect();
    for (number, path) in paths.iter().enumerate() {
        if let Some((folder, _)) = path.rsplit_once('/') {
            assert!(paths[..number].contains(&folder), "{path}");
        }
    }

    let info = &made.info;
    assert_eq!(info.at, day(0));
    assert_eq!(info.cause, Cause::Manual);
    assert_eq!(info.note, "네더 원정 전");
    assert_eq!(info.game, "26.4.1");
    assert_eq!(info.kind, world.server.config.kind);
    assert!(!info.kept);
    let whole: u64 = expected
        .values()
        .flatten()
        .map(|(bytes, _)| bytes.len() as u64)
        .sum();
    assert_eq!(info.whole_bytes, whole);
    let zip = manual(&home).join(&info.id);
    assert_eq!(info.new_bytes, fs::metadata(&zip).unwrap().len());

    let listing = home.full_listing().unwrap();
    assert_eq!(listing.backups, std::slice::from_ref(info));
    assert_eq!(listing.bytes, info.new_bytes);
    assert_eq!(listing.unreadable, 0);
    assert_eq!(files_in(&manual(&home)), std::slice::from_ref(&info.id));
}

#[test]
fn it_is_named_after_the_time_on_the_clock_of_the_pc() {
    let dir = tempfile::tempdir().unwrap();
    let world = World::at(dir.path());
    world.write("world/level.dat", b"level");
    let home = world.home();
    let now = WindowsClock.local(day(0));
    let stamp = format!(
        "{:04}-{:02}-{:02} {:02}.{:02}.{:02}",
        now.year, now.month, now.day, now.hour, now.minute, now.second
    );
    let first = whole(&world, &home, "", day(0)).info.id;
    let second = whole(&world, &home, "", day(0)).info.id;
    let third = whole(&world, &home, "", day(0)).info.id;
    assert_eq!(first, format!("{stamp}.zip"));
    assert_eq!(second, format!("{stamp} (2).zip"));
    assert_eq!(third, format!("{stamp} (3).zip"));

    let later = whole(&world, &home, "", day(1)).info.id;
    let listed = home.full_listing().unwrap().backups;
    let ids: Vec<&str> = listed.iter().map(|info| &*info.id).collect();
    assert_eq!(ids, [&*later, &third, &second, &first]);
}

#[test]
fn session_locks_and_our_own_leftovers_stay_out() {
    let dir = tempfile::tempdir().unwrap();
    let world = World::at(dir.path());
    world.write("world/level.dat", b"level");
    world.write("plugins/a.yml", b"a");
    // Deeper than right in the server folder such a name is the user's own.
    world.write("plugins/.mcsm-import-1a/b.jar", b"theirs");
    world.write("world/.mcsm-half", b"theirs");
    // And so is a lock anywhere but right beside what makes a folder a world.
    world.write("plugins/a/session.lock", b"theirs");
    world.write("world/data/SESSION.LOCK", b"theirs");
    world.write("session.lock", b"theirs");
    world.write("old/level.dat_old", b"level");
    let expected = all_in(&world.server.dir);
    world.write("world/session.lock", b"x");
    world.write("old/SESSION.LOCK", b"x");
    world.write(".mcsm-restore/new/level.dat", b"half");
    world.write(".mcsm-import-1a/b.jar", b"half");

    let home = world.home();
    let made = whole(&world, &home, "", day(0));
    assert_same(&holds(&home, &made.info.id), &expected);
    assert!(made.links_left_out.is_empty());
}

#[test]
fn a_folder_named_like_the_level_of_a_world_makes_no_lock_the_games() {
    let dir = tempfile::tempdir().unwrap();
    let world = World::at(dir.path());
    world.write("world/level.dat", b"level");
    world.write("plugins/a/level.dat/b.yml", b"b");
    world.write("plugins/a/session.lock", b"theirs");
    world.write("plugins/b/LEVEL.DAT_OLD/b.yml", b"b");
    world.write("plugins/b/session.lock", b"theirs");
    let expected = all_in(&world.server.dir);

    let home = world.home();
    let made = whole(&world, &home, "", day(0));
    assert_same(&holds(&home, &made.info.id), &expected);
}

#[test]
fn links_are_named_and_left_out() {
    let dir = tempfile::tempdir().unwrap();
    let world = World::at(dir.path());
    world.write("world/level.dat", b"level");
    world.write("plugins/a.yml", b"a");
    let expected = all_in(&world.server.dir);
    let elsewhere = dir.path().join("elsewhere");
    fs::create_dir(&elsewhere).unwrap();
    fs::write(elsewhere.join("secret"), "x").unwrap();
    junction(&world.path("maps"), &elsewhere);
    junction(&world.path("plugins/shared"), &elsewhere);
    // One that leads back to the server has no end.
    junction(&world.path("world/loop"), &world.server.dir);

    let home = world.home();
    let made = whole(&world, &home, "", day(0));
    assert_eq!(
        made.links_left_out,
        ["maps", "plugins/shared", "world/loop"]
    );
    assert_same(&holds(&home, &made.info.id), &expected);

    // A world that is a link would be left out of what looks like a whole backup.
    junction(&world.path("linked"), &elsewhere);
    let worlds = Worlds {
        level_name: "linked".to_string(),
        folders: vec!["linked".to_string()],
    };
    let cancel = CancellationToken::new();
    let progress = Progress {
        on: &|_, _| {},
        cancel: &cancel,
    };
    let refused = home.back_up_whole(
        &world.server,
        &worlds,
        false,
        Cause::Manual,
        "",
        day(1),
        None,
        &progress,
    );
    assert!(
        matches!(&refused, Err(Error::WorldIsLink(name)) if name == "linked"),
        "{:?}",
        refused.err()
    );
    assert_eq!(files_in(&manual(&home)), [made.info.id]);
}

#[test]
fn an_ordinary_program_can_open_it() {
    let dir = tempfile::tempdir().unwrap();
    let world = World::at(dir.path());
    lived_in(&world);
    let home = world.home();
    let made = whole(&world, &home, "메모", day(0));
    let into = dir.path().join("unpacked");
    unpack_with_windows(&manual(&home).join(&made.info.id), &into);
    assert_unpacked(&all_in(&into), &all_in(&world.server.dir));
}

#[test]
fn a_file_that_changes_once_is_read_again() {
    let dir = tempfile::tempdir().unwrap();
    let world = World::at(dir.path());
    world.write("world/region/r.0.0.mca", &noise(1, 3 * PIECE));
    let region = world.path("world/region/r.0.0.mca");
    let home = world.home();
    let calls = AtomicU64::new(0);
    // The start of the file, which was read already, changes too, and it becomes
    // shorter: nothing of the first try may stay in the zip.
    let write = |_: u64, _: u64| {
        if calls.fetch_add(1, Ordering::Relaxed) == 1 {
            fs::write(&region, noise(2, PIECE + 5)).unwrap();
        }
    };
    let made = whole_with(&world, &home, "", day(0), &write, &CancellationToken::new()).unwrap();
    assert_same(&holds(&home, &made.info.id), &all_in(&world.server.dir));
    let zip = manual(&home).join(&made.info.id);
    assert!(fs::metadata(&zip).unwrap().len() < 2 * PIECE as u64);
    let into = dir.path().join("unpacked");
    unpack_with_windows(&zip, &into);
    assert_unpacked(&all_in(&into), &all_in(&world.server.dir));
}

#[test]
fn a_file_that_keeps_changing_fails() {
    let dir = tempfile::tempdir().unwrap();
    let world = World::at(dir.path());
    world.write("world/region/r.0.0.mca", &noise(1, 3 * PIECE));
    let region = world.path("world/region/r.0.0.mca");
    let home = world.home();
    let writes = AtomicU64::new(0);
    let write = |_: u64, _: u64| {
        let number = writes.fetch_add(1, Ordering::Relaxed);
        set_modified(&region, day(0) + Duration::from_secs(number));
    };
    let failed = whole_with(&world, &home, "", day(1), &write, &CancellationToken::new());
    assert!(
        matches!(&failed, Err(Error::WorldChanging(name)) if name == "world/region/r.0.0.mca"),
        "{:?}",
        failed.err()
    );
    assert!(files_in(&manual(&home)).is_empty());
}

/// What happens to a world, and how.
type Change<'a> = (&'a str, &'a (dyn Fn(&World) + Sync));

#[test]
fn what_was_read_and_then_became_something_else() {
    let changes: [Change; 5] = [
        ("a file becomes a folder", &|world| {
            fs::remove_file(world.path("plugins/a")).unwrap();
            world.write("plugins/a/in", b"in");
        }),
        ("a folder becomes a file", &|world| {
            fs::remove_dir_all(world.path("world/data")).unwrap();
            world.write("world/data", b"data");
        }),
        ("a file is renamed", &|world| {
            fs::rename(world.path("plugins/a"), world.path("plugins/b")).unwrap();
        }),
        ("a file takes the place of another", &|world| {
            let new = world.path("world/level.dat_new");
            fs::rename(new, world.path("world/level.dat")).unwrap();
        }),
        ("a file is written again", &|world| {
            world.write("world/level.dat", b"another");
        }),
    ];
    for (what, change) in changes {
        println!("{what}");
        let dir = tempfile::tempdir().unwrap();
        let world = World::at(dir.path());
        world.write("plugins/a", b"a");
        world.write("world/data/x", b"x");
        world.write("world/level.dat", b"old");
        world.write("world/level.dat_new", b"new");
        let home = world.home();
        let changed = std::sync::Once::new();
        // Every file has been packed, and none is read back yet.
        let on = |done: u64, total: u64| {
            if done * 2 == total {
                changed.call_once(|| change(&world));
            }
        };
        let made = whole_with(&world, &home, "", day(0), &on, &CancellationToken::new());
        assert!(changed.is_completed());
        let id = made.unwrap().info.id;
        assert_same(&holds(&home, &id), &all_in(&world.server.dir));
        // Other programs do not see what was forgotten either.
        let into = dir.path().join("unpacked");
        unpack_with_windows(&manual(&home).join(id), &into);
        assert_unpacked(&all_in(&into), &all_in(&world.server.dir));
    }
}

#[test]
fn a_discovered_world_that_goes_away_between_passes_fails_the_backup() {
    let dir = tempfile::tempdir().unwrap();
    let world = World::at(dir.path());
    world.write("server.jar", b"jar");
    world.write("world/level.dat", b"main");
    world.write("island/level.dat", b"island");
    let home = world.home();
    let added = std::sync::Once::new();
    let moved = std::sync::Once::new();
    let on = |done, total| {
        if done * 2 == total {
            if added.is_completed() {
                moved.call_once(|| {
                    fs::rename(world.path("island"), dir.path().join("aside")).unwrap();
                });
            } else {
                // Give the next pass a file to read after the world files close.
                added.call_once(|| world.write("new.txt", b"new"));
            }
        }
    };

    let result = whole_with(&world, &home, "", day(0), &on, &CancellationToken::new());

    assert!(moved.is_completed());
    assert!(
        matches!(&result, Err(Error::WorldChanging(name)) if name == "island")
            || matches!(&result, Err(Error::NoWorld)),
        "{result:?}"
    );
    assert!(files_in(&manual(&home)).is_empty());
}

#[test]
fn a_server_that_has_no_world_yet_is_taken_whole() {
    let dir = tempfile::tempdir().unwrap();
    let world = World::at(dir.path());
    world.write("server.jar", b"jar");
    let home = world.home();
    let made = whole(&world, &home, "", day(0));
    assert_same(&holds(&home, &made.info.id), &all_in(&world.server.dir));
}

#[test]
fn a_log_that_grows_meanwhile_is_taken_as_far_as_it_was() {
    let dir = tempfile::tempdir().unwrap();
    let world = World::at(dir.path());
    let start = noise(1, 3 * PIECE);
    world.write("logs/latest.log", &start);
    let log = world.path("logs/latest.log");
    let home = world.home();
    let append = |_: u64, _: u64| {
        let mut file = OpenOptions::new().append(true).open(&log).unwrap();
        file.write_all(b"one more line\n").unwrap();
    };
    let made = whole_with(
        &world,
        &home,
        "",
        day(0),
        &append,
        &CancellationToken::new(),
    )
    .unwrap();
    let found = holds(&home, &made.info.id);
    let (bytes, _) = found["logs/latest.log"].as_ref().unwrap();
    assert!(bytes == &start, "{}", bytes.len());
}

#[test]
fn only_a_log_in_the_logs_folder_may_grow_while_it_is_read() {
    for at in ["plugins/data.log", "server.log"] {
        let dir = tempfile::tempdir().unwrap();
        let world = World::at(dir.path());
        world.write(at, &noise(1, 3 * PIECE));
        let home = world.home();
        // It grows each time a part of it was read, between the two looks at it:
        // no other thread has to get its turn for that.
        let file = OpenOptions::new().append(true).open(world.path(at));
        let file = std::sync::Mutex::new(file.unwrap());
        let grow = |_: u64, _: u64| file.lock().unwrap().write_all(&[7; 64]).unwrap();
        let cancel = CancellationToken::new();
        let failed = whole_with(&world, &home, "", day(0), &grow, &cancel);
        assert!(
            matches!(&failed, Err(Error::WorldChanging(name)) if name == at),
            "{at}: {:?}",
            failed.err()
        );
    }
}

#[test]
fn a_log_that_became_shorter_or_was_replaced_is_read_again() {
    let shorter = |log: &Path| fs::write(log, noise(2, PIECE + 5)).unwrap();
    let rewritten = |log: &Path| fs::write(log, noise(3, 3 * PIECE)).unwrap();
    // As a server starts a new log. The new one is longer than the old was.
    let replaced = |log: &Path| {
        fs::rename(log, log.with_file_name("2026-12-27-1.log")).unwrap();
        fs::write(log, noise(4, 4 * PIECE)).unwrap();
    };
    let changes: [&(dyn Fn(&Path) + Sync); 3] = [&shorter, &rewritten, &replaced];
    for (number, change) in changes.into_iter().enumerate() {
        let dir = tempfile::tempdir().unwrap();
        let world = World::at(dir.path());
        world.write("logs/latest.log", &noise(1, 3 * PIECE));
        let log = world.path("logs/latest.log");
        let home = world.home();
        let calls = AtomicU64::new(0);
        let once = |_: u64, _: u64| {
            if calls.fetch_add(1, Ordering::Relaxed) == 1 {
                change(&log);
            }
        };
        let cancel = CancellationToken::new();
        let made = whole_with(&world, &home, "", day(0), &once, &cancel).unwrap();
        let found = holds(&home, &made.info.id);
        let (bytes, _) = found["logs/latest.log"].as_ref().unwrap();
        assert!(*bytes == fs::read(&log).unwrap(), "{number}");
    }
}

#[test]
fn stopped_at_the_last_moment_nothing_gets_a_name() {
    let dir = tempfile::tempdir().unwrap();
    let world = World::at(dir.path());
    let home = world.home();
    // With nothing to pack the only notice comes when all is done.
    let cancel = CancellationToken::new();
    let stop = |_: u64, _: u64| cancel.cancel();
    let stopped = whole_with(&world, &home, "", day(0), &stop, &cancel);
    assert!(
        matches!(stopped, Err(Error::Cancelled)),
        "{:?}",
        stopped.err()
    );
    assert!(files_in(&manual(&home)).is_empty());

    let to = dir.path().join("chosen.zip");
    fs::write(&to, "old").unwrap();
    let cancel = CancellationToken::new();
    let stop = |_: u64, _: u64| cancel.cancel();
    let progress = Progress {
        on: &stop,
        cancel: &cancel,
    };
    let stopped = export(&mut Made::files([]), &to, &progress);
    assert!(matches!(stopped, Err(Error::Cancelled)), "{stopped:?}");
    assert_eq!(fs::read(&to).unwrap(), b"old");
}

#[test]
fn stopping_ends_the_tries_to_replace_a_file_another_holds() {
    let dir = tempfile::tempdir().unwrap();
    let to = dir.path().join("chosen.zip");
    fs::write(&to, "old").unwrap();
    // It may be read but not replaced.
    let held = OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(&to)
        .unwrap();
    let cancel = CancellationToken::new();
    let later = cancel.clone();
    // The tries end after two seconds. So that the stop comes before that
    // however busy the PC is, the thread that gives it is there from the first
    // and goes before all others once it is told.
    let (tell, told) = std::sync::mpsc::channel::<()>();
    let (ready, is_ready) = std::sync::mpsc::channel::<()>();
    let stopper = std::thread::spawn(move || {
        // SAFETY: the handle always stands for the thread that uses it.
        unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL) };
        ready.send(()).unwrap();
        told.recv().unwrap();
        std::thread::sleep(Duration::from_millis(300));
        later.cancel();
    });
    is_ready.recv().unwrap();
    let tell = std::sync::Mutex::new(tell);
    // With nothing to pack the only notice comes when all is done.
    let stop = move |_: u64, _: u64| tell.lock().unwrap().send(()).unwrap();
    let progress = Progress {
        on: &stop,
        cancel: &cancel,
    };
    let stopped = export(&mut Made::files([]), &to, &progress);
    assert!(matches!(stopped, Err(Error::Cancelled)), "{stopped:?}");
    stopper.join().unwrap();
    drop(held);
    assert_eq!(fs::read(&to).unwrap(), b"old");
    assert_eq!(files_in(dir.path()), ["chosen.zip"]);
}

#[test]
fn the_progress_ends_at_the_whole() {
    let dir = tempfile::tempdir().unwrap();
    let world = World::at(dir.path());
    world.write("world/a", &noise(1, 3 * PIECE));
    world.write("world/b", b"b");
    let home = world.home();
    let last = std::sync::Mutex::new((0, 0));
    let see = |done: u64, total: u64| {
        let mut last = last.lock().unwrap();
        assert!(last.0 <= done && done <= total);
        *last = (done, total);
    };
    whole_with(&world, &home, "", day(0), &see, &CancellationToken::new()).unwrap();
    // It is read once to be packed and once to be checked.
    let whole = 2 * (3 * PIECE as u64 + 1);
    assert_eq!(*last.lock().unwrap(), (whole, whole));
}

#[test]
fn a_note_can_be_changed_and_the_files_stay() {
    let dir = tempfile::tempdir().unwrap();
    let world = World::at(dir.path());
    lived_in(&world);
    let home = world.home();
    let id = whole(&world, &home, "처음", day(0)).info.id;
    let zip = manual(&home).join(&id);
    let length = fs::metadata(&zip).unwrap().len();
    let before = holds(&home, &id);

    let longest = "\u{1}".repeat(200);
    let too_long = "가".repeat(201);
    for (note, kept) in [
        ("x", "x"),
        (&*"네더 원정 전에 ".repeat(9), &*"네더 원정 전에 ".repeat(9)),
        (r#"","note":"}\ 따옴표"#, r#"","note":"}\ 따옴표"#),
        (&*longest, &*longest),
        (&*too_long, &too_long[..too_long.len() - '가'.len_utf8()]),
        ("", ""),
        ("끝", "끝"),
    ] {
        home.set_note(&id, note).unwrap();
        let listed = home.full_listing().unwrap().backups;
        assert_eq!(listed[0].note, kept);
        // The zip is not written again.
        assert_eq!(fs::metadata(&zip).unwrap().len(), length);
        assert_same(&holds(&home, &id), &before);
    }
    let into = dir.path().join("unpacked");
    unpack_with_windows(&zip, &into);
    assert_unpacked(&all_in(&into), &all_in(&world.server.dir));

    for unknown in ["", "../backup.json", "none.zip", "manual"] {
        let refused = home.set_note(unknown, "x");
        assert!(matches!(refused, Err(Error::UnknownBackup(_))), "{unknown}");
    }
}

#[test]
fn a_change_of_the_note_that_was_cut_short_harms_only_the_note() {
    let dir = tempfile::tempdir().unwrap();
    let world = World::at(dir.path());
    world.write("world/level.dat", b"level");
    let home = world.home();
    let id = whole(&world, &home, "중요한 것", day(0)).info.id;
    let zip = manual(&home).join(&id);
    let before = holds(&home, &id);

    // What is left when the power goes while the end of the comment is written.
    let mut bytes = fs::read(&zip).unwrap();
    let marker = br#","note":""#;
    let at = bytes
        .windows(marker.len())
        .rposition(|window| window == marker)
        .unwrap();
    for byte in &mut bytes[at + marker.len() + 2..] {
        *byte = 0;
    }
    fs::write(&zip, &bytes).unwrap();

    let listing = home.full_listing().unwrap();
    assert_eq!(listing.unreadable, 0);
    assert_eq!(listing.backups[0].note, "");
    assert_eq!(listing.backups[0].at, day(0));
    assert_same(&holds(&home, &id), &before);

    home.set_note(&id, "다시").unwrap();
    assert_eq!(home.full_listing().unwrap().backups[0].note, "다시");
    ZipArchive::new(File::open(&zip).unwrap()).unwrap();
}

#[test]
fn a_zip_the_user_put_there_is_not_listed_as_ours() {
    let dir = tempfile::tempdir().unwrap();
    let world = World::at(dir.path());
    world.write("world/level.dat", b"level");
    let home = world.home();
    let ours = whole(&world, &home, "", day(0)).info;

    // Of another server.
    let other = World::at(&dir.path().join("other"));
    other.write("world/level.dat", b"level");
    let mut server = other.server.clone();
    server.config.id = "b".to_string();
    let other = World {
        root: other.root.clone(),
        server,
    };
    let other_home = other.home();
    let theirs = whole(&other, &other_home, "", day(1)).info.id;
    fs::copy(
        manual(&other_home).join(&theirs),
        manual(&home).join("theirs.zip"),
    )
    .unwrap();
    // Without a comment, and no zip at all.
    let mut plain = ZipWriter::new(File::create(manual(&home).join("plain.zip")).unwrap());
    plain.start_file("a", SimpleFileOptions::default()).unwrap();
    plain.finish().unwrap();
    fs::write(manual(&home).join("broken.ZIP"), "not a zip").unwrap();
    fs::write(manual(&home).join("notes.txt"), "mine").unwrap();

    let listing = home.full_listing().unwrap();
    assert_eq!(listing.backups, std::slice::from_ref(&ours));
    assert_eq!(listing.unreadable, 3);

    let files = files_in(&manual(&home));
    for name in ["theirs.zip", "plain.zip", "broken.ZIP", "notes.txt"] {
        let unknown = |result: Result<()>| {
            assert!(
                matches!(&result, Err(Error::UnknownBackup(_))),
                "{name}: {result:?}"
            );
        };
        unknown(home.delete_full(name));
        unknown(home.set_note(name, "x"));
        unknown(home.full_contents(name).map(|_| ()));
    }
    assert_eq!(files_in(&manual(&home)), files);

    home.delete_full(&ours.id).unwrap();
    assert!(!manual(&home).join(&ours.id).exists());
    assert!(matches!(
        home.delete_full(&ours.id),
        Err(Error::UnknownBackup(_))
    ));
    assert!(home.full_listing().unwrap().backups.is_empty());
}

#[test]
fn a_cancelled_or_failed_one_leaves_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let world = World::at(dir.path());
    world.write("world/level.dat", b"level");
    world.write("world/region/r.0.0.mca", &noise(1, 8 * PIECE));
    let home = world.home();

    // While it is packed, and while it is checked.
    for part in [1, 3] {
        let cancel = CancellationToken::new();
        let stop = |done: u64, total: u64| {
            if done >= total / 4 * part {
                cancel.cancel();
            }
        };
        let stopped = whole_with(&world, &home, "", day(0), &stop, &cancel);
        assert!(matches!(stopped, Err(Error::Cancelled)), "{part}");
        assert!(files_in(&manual(&home)).is_empty(), "{part}");
    }

    let held = OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(world.path("world/level.dat"))
        .unwrap();
    let cancel = CancellationToken::new();
    let failed = whole_with(&world, &home, "", day(0), &|_, _| {}, &cancel);
    assert!(
        matches!(&failed, Err(Error::InUse { name }) if name == "level.dat"),
        "{:?}",
        failed.err()
    );
    assert!(files_in(&manual(&home)).is_empty());
    drop(held);
    whole(&world, &home, "", day(0));
}

#[test]
fn what_a_stopped_program_left_is_counted_and_then_removed() {
    let dir = tempfile::tempdir().unwrap();
    let world = World::at(dir.path());
    world.write("world/level.dat", b"level");
    let home = world.home();
    fs::create_dir(manual(&home)).unwrap();
    let left = manual(&home).join(".tmpabc123.part");
    let users = manual(&home).join("mine.part");
    fs::write(&left, "half").unwrap();
    fs::write(&users, "mine").unwrap();
    // Names that only look like the ones the app works under.
    let alike = [".tmp-notes.part", ".tmpabc.part", ".tmpabc1234.part"];
    for name in alike {
        fs::write(manual(&home).join(name), "mine").unwrap();
    }
    let listing = home.full_listing().unwrap();
    assert_eq!((listing.bytes, listing.unreadable), (4, 0));

    assert_eq!(home.sweep().unwrap(), 4);
    assert!(!left.exists() && users.exists());

    fs::write(&left, "half").unwrap();
    whole(&world, &home, "", day(0));
    assert!(!left.exists() && users.exists());
    for name in alike {
        assert!(manual(&home).join(name).exists(), "{name}");
    }
}

#[test]
fn a_manual_folder_that_is_a_link_is_refused_and_nothing_behind_it_is_touched() {
    let dir = tempfile::tempdir().unwrap();
    let world = World::at(dir.path());
    world.write("world/level.dat", b"level");
    let home = world.home();
    let elsewhere = dir.path().join("elsewhere");
    fs::create_dir(&elsewhere).unwrap();
    fs::write(elsewhere.join(".tmpabc123.part"), "not ours").unwrap();
    junction(&manual(&home), &elsewhere);

    let refused = |result: Result<()>| {
        assert!(
            matches!(result, Err(Error::BackupPlace(BadPlace::Link))),
            "{result:?}"
        );
    };
    refused(whole_while(&world, &home, false).map(|_| ()));
    refused(home.full_listing().map(|_| ()));
    refused(home.full_contents("a.zip").map(|_| ()));
    refused(home.delete_full("a.zip"));
    refused(home.set_note("a.zip", "x"));
    // The pieces are tidied all the same.
    assert_eq!(home.sweep().unwrap(), 0);
    assert_eq!(files_in(&elsewhere), [".tmpabc123.part"]);
}

#[test]
fn a_home_packs_only_the_server_it_is_of() {
    let dir = tempfile::tempdir().unwrap();
    let world = World::at(dir.path());
    world.write("world/level.dat", b"level");
    let home = world.home();
    let mut server = world.server.clone();
    server.config.id = "b".to_string();
    let other = World {
        root: world.root.clone(),
        server,
    };
    let refused = whole_while(&other, &home, false);
    assert!(
        matches!(refused, Err(Error::BackupPlace(BadPlace::OtherServer))),
        "{:?}",
        refused.map(|made| made.info)
    );
    assert!(files_in(&manual(&home)).is_empty());
}

#[test]
fn a_world_that_loses_its_files_meanwhile_fails_the_backup() {
    let dir = tempfile::tempdir().unwrap();
    let world = World::at(dir.path());
    // Read before the world is.
    world.write("first", &noise(1, 3 * PIECE));
    world.write("world/level.dat", b"level");
    world.write("world_nether/level.dat", b"nether");
    let home = world.home();
    let calls = AtomicU64::new(0);
    let away = dir.path().join("away");
    let move_away = |_: u64, _: u64| {
        if calls.fetch_add(1, Ordering::Relaxed) == 0 {
            fs::rename(world.path("world_nether"), &away).unwrap();
        }
    };
    let cancel = CancellationToken::new();
    let failed = whole_with(&world, &home, "", day(0), &move_away, &cancel);
    assert!(matches!(failed, Err(Error::NoWorld)), "{:?}", failed.err());
    assert!(files_in(&manual(&home)).is_empty());

    // Nor will an empty folder in its place do.
    world.write("world_nether/level.dat", b"nether");
    let calls = AtomicU64::new(0);
    let empty = |_: u64, _: u64| {
        if calls.fetch_add(1, Ordering::Relaxed) == 0 {
            fs::remove_file(world.path("world_nether/level.dat")).unwrap();
        }
    };
    let failed = whole_with(&world, &home, "", day(0), &empty, &cancel);
    assert!(matches!(failed, Err(Error::NoWorld)), "{:?}", failed.err());
    assert!(files_in(&manual(&home)).is_empty());
}

#[test]
fn a_world_folder_that_never_held_a_file_is_taken_as_it_is() {
    let dir = tempfile::tempdir().unwrap();
    let world = World::at(dir.path());
    world.write("world/level.dat", b"level");
    fs::create_dir(world.path("world_nether")).unwrap();
    let home = world.home();
    let made = whole_while(&world, &home, false).unwrap();
    let contents = home.full_contents(&made.info.id).unwrap();
    assert_eq!(contents.worlds(), ["world", "world_nether"]);
}

#[test]
fn a_damaged_zip_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let world = World::at(dir.path());
    world.write("world/level.dat", b"level");
    world.write("world/region/r.0.0.mca", &noise(1, 8 * PIECE));
    let home = world.home();
    let id = whole(&world, &home, "", day(0)).info.id;
    let zip = manual(&home).join(&id);
    let mut bytes = fs::read(&zip).unwrap();
    let middle = bytes.len() / 2;
    bytes[middle] ^= 1;
    fs::write(&zip, &bytes).unwrap();

    let failed = all_of(&mut *home.full_contents(&id).unwrap());
    assert!(
        matches!(&failed, Err(Error::BackupDamaged(name)) if name == "world/region/r.0.0.mca"),
        "{:?}",
        failed.err()
    );

    // One whose list of files is broken cannot be opened at all.
    let list = bytes
        .windows(4)
        .position(|window| window == b"PK\x01\x02")
        .unwrap();
    bytes[list] ^= 1;
    fs::write(&zip, &bytes).unwrap();
    let refused = home.full_contents(&id).map(|_| ());
    assert!(
        matches!(&refused, Err(Error::BackupDamaged(name)) if name == &id),
        "{refused:?}"
    );
}

/// A backup of the server while it runs, or of the stopped one.
fn whole_while(world: &World, home: &Home, running: bool) -> Result<FullMade> {
    let cancel = CancellationToken::new();
    let progress = Progress {
        on: &|_, _| {},
        cancel: &cancel,
    };
    home.back_up_whole(
        &world.server,
        &worlds_of(world),
        running,
        Cause::Manual,
        "",
        day(0),
        None,
        &progress,
    )
}

/// Keeps others from reading the file, as some databases do: the first way from
/// opening it, the second from reading what is in it.
fn held(path: &Path, from_opening: bool) -> File {
    let mut options = OpenOptions::new();
    options.read(true).write(true);
    if from_opening {
        options.share_mode(0);
    }
    let file = options.open(path).unwrap();
    if !from_opening {
        file.lock().unwrap();
    }
    file
}

/// Does `work` while a thread keeps appending to the file.
fn while_appended_to<T>(path: &Path, work: impl FnOnce() -> T) -> T {
    struct Stop<'a>(&'a AtomicBool);
    impl Drop for Stop<'_> {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Relaxed);
        }
    }
    let stop = AtomicBool::new(false);
    let mut file = OpenOptions::new().append(true).open(path).unwrap();
    std::thread::scope(|scope| {
        scope.spawn(|| {
            while !stop.load(Ordering::Relaxed) {
                file.write_all(&[7; 64]).unwrap();
                std::thread::sleep(Duration::from_millis(1));
            }
        });
        let _stop = Stop(&stop);
        work()
    })
}

#[test]
fn a_running_server_is_backed_up_without_what_a_plugin_holds_or_keeps_writing() {
    let dir = tempfile::tempdir().unwrap();
    let world = World::at(dir.path());
    lived_in(&world);
    let expected = all_in(&world.server.dir);
    world.write("plugins/db/shut.db", b"shut");
    // What can be read of it at first is taken back.
    world.write("plugins/db/locked.mv.db", &noise(3, 3 * PIECE));
    world.write("plugins/db/busy.db", &noise(4, 8 * PIECE));
    let left = [
        "plugins/db/busy.db",
        "plugins/db/locked.mv.db",
        "plugins/db/shut.db",
    ];

    let home = world.home();
    let made = {
        let _shut = held(&world.path("plugins/db/shut.db"), true);
        let _locked = held(&world.path("plugins/db/locked.mv.db"), false);
        while_appended_to(&world.path("plugins/db/busy.db"), || {
            whole_while(&world, &home, true).unwrap()
        })
    };
    assert_eq!(made.left_out, left);
    assert!(made.links_left_out.is_empty());
    assert_eq!(made.info.left_out, 3);
    assert_eq!(home.full_listing().unwrap().backups[0], made.info);

    let contents = home.full_contents(&made.info.id).unwrap();
    assert_eq!(contents.left_out(), left);
    let mut expected = expected;
    expected.insert("plugins/db".to_string(), None);
    assert_same(&holds(&home, &made.info.id), &expected);
    let zip = manual(&home).join(&made.info.id);
    let into = dir.path().join("unpacked");
    unpack_with_windows(&zip, &into);
    assert_unpacked(&all_in(&into), &expected);
    // Nothing of what was taken back stays at the end of the zip.
    assert!(fs::metadata(&zip).unwrap().len() < 4 * PIECE as u64);

    // The names stay when the note is changed.
    home.set_note(&made.info.id, "note").unwrap();
    assert_eq!(home.full_listing().unwrap().backups[0].left_out, 3);
}

#[test]
fn what_is_held_or_keeps_changing_fails_a_backup_of_a_world_and_of_a_stopped_server() {
    for (at, running) in [
        ("world/data/held.db", true),
        ("plugins/held.db", false),
        ("world/data/held.db", false),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let world = World::at(dir.path());
        world.write("world/level.dat", b"level");
        world.write(at, &noise(1, 8 * PIECE));
        let home = world.home();

        for from_opening in [true, false] {
            let _held = held(&world.path(at), from_opening);
            let failed = whole_while(&world, &home, running);
            assert!(
                matches!(&failed, Err(Error::InUse { name }) if name == "held.db"),
                "{at} {running}: {:?}",
                failed.err()
            );
        }
        let failed = while_appended_to(&world.path(at), || whole_while(&world, &home, running));
        assert!(
            matches!(&failed, Err(Error::WorldChanging(name)) if name == at),
            "{at} {running}: {:?}",
            failed.err()
        );
        assert!(files_in(&manual(&home)).is_empty(), "{at} {running}");
    }
}

/// The comment of a whole backup of a server that has no world, and where to put
/// a zip that carries it.
fn comment_of_ours(world: &World, home: &Home) -> (Vec<u8>, PathBuf) {
    world.write("a", b"a");
    let id = whole(world, home, "", day(0)).info.id;
    let zip = File::open(manual(home).join(&id)).unwrap();
    let comment = ZipArchive::new(zip).unwrap().comment().to_vec();
    (comment, manual(home).join("forged.zip"))
}

fn forge(path: &Path, comment: &[u8], names: &[&str]) {
    let mut zip = ZipWriter::new(File::create(path).unwrap());
    for name in names {
        if let Some(folder) = name.strip_suffix('/') {
            zip.add_directory(folder, SimpleFileOptions::default())
                .unwrap();
        } else {
            zip.start_file(*name, SimpleFileOptions::default()).unwrap();
            zip.write_all(b"x").unwrap();
        }
    }
    zip.set_raw_comment(comment.into()).unwrap();
    zip.finish().unwrap();
}

#[test]
fn a_zip_with_bad_paths_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let world = World::at(dir.path());
    let home = world.home();
    let (comment, forged) = comment_of_ours(&world, &home);
    for names in [
        &[r"..\x"][..],
        &["../x"],
        &["a/../../x"],
        &["/x"],
        &["C:x"],
        &["x."],
        &["a//b"],
        &["a/b", "A/B"],
        &["a", "a/b"],
        &["a/", "A"],
    ] {
        forge(&forged, &comment, names);
        let refused = home.full_contents("forged.zip").map(|_| ());
        assert!(
            matches!(refused, Err(Error::NameUnkept(_) | Error::NamesAlike(_))),
            "{names:?}: {refused:?}"
        );
    }
    // The same way of writing a good zip is taken, the name of a device too.
    forge(&forged, &comment, &["a/", "a/b", "a/con.txt", "c"]);
    let found = holds(&home, "forged.zip");
    assert_eq!(
        found.keys().collect::<Vec<_>>(),
        ["a", "a/b", "a/con.txt", "c"]
    );
}

#[test]
fn sizes_that_no_disk_holds_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let world = World::at(dir.path());
    let home = world.home();
    let (comment, forged) = comment_of_ours(&world, &home);
    let mut zip = ZipWriter::new(File::create(&forged).unwrap());
    zip.start_file("a", SimpleFileOptions::default().large_file(true))
        .unwrap();
    zip.write_all(b"x").unwrap();
    zip.set_raw_comment(comment.into()).unwrap();
    zip.finish().unwrap();
    // The size that the list of files at the end says is made huge.
    let mut bytes = fs::read(&forged).unwrap();
    let list = bytes
        .windows(4)
        .position(|window| window == b"PK\x01\x02")
        .unwrap();
    let name = list + 46;
    assert_eq!(&bytes[name..name + 1], b"a");
    // In the ZIP64 field after the name: its id, its length, the size.
    let size = name + 1 + 4;
    assert_eq!(bytes[size..size + 8], 1u64.to_le_bytes(), "{bytes:?}");
    bytes[size..size + 8].copy_from_slice(&(u64::MAX - 1).to_le_bytes());
    fs::write(&forged, &bytes).unwrap();
    let refused = home.full_contents("forged.zip").map(|_| ());
    assert!(
        matches!(refused, Err(Error::BackupDamaged(_))),
        "{refused:?}"
    );
}

#[test]
fn a_comment_that_cannot_be_true_is_not_believed() {
    let dir = tempfile::tempdir().unwrap();
    let world = World::at(dir.path());
    let home = world.home();
    let (comment, forged) = comment_of_ours(&world, &home);
    let text = String::from_utf8(comment).unwrap();
    let names: Vec<String> = (0..501).map(|number| format!(r#""{number}""#)).collect();
    let too_many = format!(r#""left_out":[{}]"#, names.join(","));
    for (from, to) in [
        (r#""worlds":[]"#, r#""worlds":["../x"]"#),
        (r#""level_name":"world""#, r#""level_name":"C:/x""#),
        (r#""schema":1"#, r#""schema":2"#),
        (r#""at":"#, r#""at":99999999999999999999"#),
        (r#""left_out":[]"#, r#""left_out":["../x"]"#),
        (r#""left_out":[]"#, r#""left_out":["a/../../x"]"#),
        (r#""left_out":[]"#, r#""left_out":["C:/x"]"#),
        (r#""left_out":[]"#, r#""left_out":["/x"]"#),
        (r#""left_out":[]"#, &too_many),
    ] {
        let changed = text.replacen(from, to, 1);
        assert_ne!(changed, text, "{from}");
        forge(&forged, changed.as_bytes(), &["a"]);
        let listing = home.full_listing().unwrap();
        assert_eq!(listing.unreadable, 1, "{to}");
        fs::remove_file(&forged).unwrap();
    }
    // One that says nothing of it left out nothing.
    let changed = text.replacen(r#""left_out":[],"#, "", 1);
    assert_ne!(changed, text);
    forge(&forged, changed.as_bytes(), &["a"]);
    let contents = home.full_contents("forged.zip").unwrap();
    assert!(contents.left_out().is_empty());
    drop(contents);
    // What was left out cannot be in the zip too, however it is written.
    let changed = text.replacen(r#""left_out":[]"#, r#""left_out":["A"]"#, 1);
    forge(&forged, changed.as_bytes(), &["a"]);
    let refused = home.full_contents("forged.zip").map(|_| ());
    assert!(matches!(refused, Err(Error::NamesAlike(_))), "{refused:?}");
    // A world that is not in the zip would leave nothing in place of the one there
    // is when only the worlds are put back.
    let changed = text.replacen(r#""worlds":[]"#, r#""worlds":["world"]"#, 1);
    forge(&forged, changed.as_bytes(), &["a"]);
    let refused = home.full_contents("forged.zip").map(|_| ());
    assert!(
        matches!(refused, Err(Error::BackupDamaged(_))),
        "{refused:?}"
    );
}

#[test]
fn an_exported_backup_equals_the_world() {
    let dir = tempfile::tempdir().unwrap();
    let world = World::at(dir.path());
    lived_in(&world);
    let home = world.home();
    let id = world.back_up(&home, day(0)).info.id;
    let to = dir.path().join("참나무 마을 2026-12-27 19.51.zip");
    let cancel = CancellationToken::new();
    let last = std::sync::Mutex::new((0, 0));
    let see = |done: u64, total: u64| {
        let mut last = last.lock().unwrap();
        assert!(last.0 <= done && done <= total);
        *last = (done, total);
    };
    let progress = Progress {
        on: &see,
        cancel: &cancel,
    };
    assert_eq!(home.auto_listing().unwrap().backups[0].left_out, 0);
    assert!(home.auto_contents(&id).unwrap().left_out().is_empty());
    export(&mut *home.auto_contents(&id).unwrap(), &to, &progress).unwrap();
    let (done, total) = *last.lock().unwrap();
    assert!(done == total && total > 6 * PIECE as u64);

    let into = dir.path().join("unpacked");
    unpack_with_windows(&to, &into);
    let mut expected = all_in(&world.server.dir);
    expected.retain(|name, _| name == "world" || name.starts_with("world"));
    assert_unpacked(&all_in(&into), &expected);
}

/// Contents that are made up, for what takes too long to put on a disk.
struct Made {
    entries: Vec<Entry>,
}

impl Made {
    fn files(sizes: impl IntoIterator<Item = (String, u64)>) -> Made {
        let entries = sizes
            .into_iter()
            .map(|(path, size)| Entry {
                path,
                kind: EntryKind::File {
                    size,
                    modified: day(0),
                },
            })
            .collect();
        Made { entries }
    }
}

impl Contents for Made {
    fn worlds(&self) -> &[String] {
        &[]
    }

    fn left_out(&self) -> &[String] {
        &[]
    }

    fn level_name(&self) -> &str {
        "world"
    }

    fn entries(&self) -> &[Entry] {
        &self.entries
    }

    fn copy(&mut self, entry: usize, to: &mut dyn Write) -> Result<()> {
        let EntryKind::File { size, .. } = self.entries[entry].kind else {
            return Ok(());
        };
        let zeros = vec![0; 1 << 20];
        let mut left = size;
        while left > 0 {
            let length = left.min(zeros.len() as u64) as usize;
            to.write_all(&zeros[..length])
                .map_err(|error| mcsm_core::http::write_error_to_error(error.kind()))?;
            left -= length as u64;
        }
        Ok(())
    }
}

fn export_of(contents: &mut dyn Contents, to: &Path) -> Result<()> {
    let cancel = CancellationToken::new();
    let progress = Progress {
        on: &|_, _| {},
        cancel: &cancel,
    };
    export(contents, to, &progress)
}

#[test]
fn more_files_than_an_old_zip_can_count_fit() {
    let dir = tempfile::tempdir().unwrap();
    let to = dir.path().join("many.zip");
    let mut many = Made::files((0..66_000).map(|number| (format!("{number}"), 0)));
    export_of(&mut many, &to).unwrap();
    let zip = ZipArchive::new(File::open(&to).unwrap()).unwrap();
    assert_eq!(zip.len(), 66_000);
}

#[test]
#[ignore = "packs more than 4 GB, which takes a while"]
fn a_file_of_more_than_four_gigabytes_fits() {
    let dir = tempfile::tempdir().unwrap();
    let to = dir.path().join("large.zip");
    let size = (4 << 30) + 1;
    let mut large = Made::files([("large".to_string(), size), ("after".to_string(), 3)]);
    export_of(&mut large, &to).unwrap();
    let mut zip = ZipArchive::new(File::open(&to).unwrap()).unwrap();
    assert_eq!(zip.by_name("large").unwrap().size(), size);
    let mut after = Vec::new();
    io::Read::read_to_end(&mut zip.by_name("after").unwrap(), &mut after).unwrap();
    assert_eq!(after, [0; 3]);
}

#[test]
fn exporting_never_writes_over_a_file_until_it_is_whole() {
    let dir = tempfile::tempdir().unwrap();
    let world = World::at(dir.path());
    world.write("world/level.dat", b"level");
    world.write("world/region/r.0.0.mca", &noise(1, 4 * PIECE));
    let home = world.home();
    let id = world.back_up(&home, day(0)).info.id;
    let folder = dir.path().join("chosen");
    fs::create_dir(&folder).unwrap();
    let to = folder.join("mine.zip");
    fs::write(&to, "old").unwrap();
    // A file of the user whose name is the one that would be worked under.
    fs::write(folder.join("mine.zip.part"), "kept").unwrap();
    let untouched = || {
        assert_eq!(files_in(&folder), ["mine.zip", "mine.zip.part"]);
        assert_eq!(fs::read(&to).unwrap(), b"old");
    };

    for part in [1, 3] {
        let cancel = CancellationToken::new();
        let stop = |done: u64, total: u64| {
            assert_eq!(fs::read(&to).unwrap(), b"old");
            if done >= total / 4 * part {
                cancel.cancel();
            }
        };
        let progress = Progress {
            on: &stop,
            cancel: &cancel,
        };
        let stopped = export(&mut *home.auto_contents(&id).unwrap(), &to, &progress);
        assert!(matches!(stopped, Err(Error::Cancelled)), "{stopped:?}");
        untouched();
    }

    let pieces: Vec<_> = piece_files(&home)
        .into_values()
        .map(|path| (fs::read(&path).unwrap(), path))
        .collect();
    fs::write(&pieces[0].1, "broken").unwrap();
    let failed = export_of(&mut *home.auto_contents(&id).unwrap(), &to);
    assert!(matches!(failed, Err(Error::BackupDamaged(_))), "{failed:?}");
    untouched();

    fs::write(&pieces[0].1, &pieces[0].0).unwrap();
    export_of(&mut *home.auto_contents(&id).unwrap(), &to).unwrap();
    assert_eq!(fs::read(folder.join("mine.zip.part")).unwrap(), b"kept");
    assert_eq!(files_in(&folder), ["mine.zip", "mine.zip.part"]);
    ZipArchive::new(File::open(&to).unwrap()).unwrap();
}
