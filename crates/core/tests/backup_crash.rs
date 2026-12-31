//! The program ends at a bad moment of a backup or of deleting one. This very
//! program, started again as a child, is the one that ends.

// Not all of it is for this test.
#[allow(dead_code)]
mod backup;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};

use mcsm_core::backup::moment::{self, Moment};
use mcsm_core::backup::place::Home;
use windows_sys::Win32::System::Threading::{GetCurrentProcess, TerminateProcess};

use backup::{HOUR, PIECE, Snapshot, World, assert_holds, day, noise, piece_files, used_pieces};

const WHERE: &str = "MCSM_TEST_CRASH_DIR";
const WHEN: &str = "MCSM_TEST_CRASH_AT";
/// How the child ends, unlike a test that passes or fails.
const ENDED: u32 = 77;

const MOMENTS: [(&str, Moment, u32); 6] = [
    ("the first piece half written", Moment::PieceHalfWritten, 1),
    ("a piece half written", Moment::PieceHalfWritten, 4),
    ("a piece without its name", Moment::PieceUnnamed, 4),
    ("the list not yet written", Moment::ListUnwritten, 1),
    ("the list without its name", Moment::ListUnnamed, 1),
    ("pieces half deleted", Moment::PieceDeleted, 2),
];

/// Ends this process where it stands. Unlike `abort` it leaves no report of a
/// crash with Windows, which would be in the profile of whoever runs the tests.
fn end() -> ! {
    // SAFETY: the handle is that of this process and needs no closing.
    unsafe { TerminateProcess(GetCurrentProcess(), ENDED) };
    unreachable!("the process has ended")
}

fn change(world: &World, number: u64) -> Snapshot {
    let mut region = noise(1, 6 * PIECE);
    let at = number as usize % 6 * PIECE;
    region[at..at + 4096].copy_from_slice(&noise(100 + number, 4096));
    world.write("world/region/r.0.0.mca", &region);
    world.write(
        &format!("world/region/r.{number}.1.mca"),
        &noise(number, 5 * PIECE),
    );
    // Nothing of it stays the same, so every backup has pieces of its own.
    world.write("world/data/players", &noise(200 + number, 4 * PIECE));
    world.now(&["world"])
}

#[test]
#[ignore = "is started by the other test, to be ended"]
fn child() {
    let Some(dir) = std::env::var_os(WHERE) else {
        return;
    };
    let when = std::env::var(WHEN).unwrap();
    static AWAITED: std::sync::OnceLock<Moment> = std::sync::OnceLock::new();
    static LEFT: AtomicU32 = AtomicU32::new(0);
    let (_, moment, count) = MOMENTS
        .into_iter()
        .find(|(name, ..)| *name == when)
        .unwrap();
    LEFT.store(count, Ordering::SeqCst);
    AWAITED.set(moment).unwrap();
    moment::watch(|reached| {
        if AWAITED.get() == Some(&reached) && LEFT.fetch_sub(1, Ordering::SeqCst) == 1 {
            end();
        }
    });

    let world = World::at(Path::new(&dir));
    let home = world.home();
    if moment == Moment::PieceDeleted {
        let oldest = home.auto_listing().unwrap().backups.pop().unwrap();
        home.delete_auto(&oldest.id).unwrap();
        home.sweep().unwrap();
    } else {
        world.back_up(&home, day(0) + 10 * HOUR);
    }
    panic!("the moment never came");
}

/// Files with no whole name, among the pieces and the lists.
fn unfinished(home: &Home) -> Vec<PathBuf> {
    let lists = fs::read_dir(home.dir().join("auto").join("lists")).unwrap();
    lists
        .map(|entry| entry.unwrap().path())
        .chain(piece_files(home).into_values())
        .filter(|path| {
            let name = path.file_name().unwrap().to_str().unwrap();
            name.starts_with('.')
        })
        .collect()
}

#[test]
fn whenever_it_ends_no_backup_is_lost() {
    std::thread::scope(|scope| {
        for (name, moment, _) in MOMENTS {
            // Its name is told if it panics.
            let thread = std::thread::Builder::new().name(name.to_string());
            thread
                .spawn_scoped(scope, move || ends_at(name, moment))
                .unwrap();
        }
    });
}

fn ends_at(name: &str, moment: Moment) {
    let dir = tempfile::tempdir().unwrap();
    let world = World::at(dir.path());
    let mut made: Vec<(String, Snapshot)> = Vec::new();
    let home = world.home();
    for number in 0..3 {
        let expected = change(&world, number);
        let backup = world.back_up(&home, day(0) + HOUR * number as u32);
        made.push((backup.info.id, expected));
    }
    let expected = change(&world, 3);
    drop(home);

    let ended = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "child", "--ignored"])
        .env(WHERE, dir.path())
        .env(WHEN, name)
        .output()
        .unwrap();
    assert_eq!(ended.status.code(), Some(ENDED as i32), "{name}: {ended:?}");

    let home = world.home();
    if moment == Moment::PieceDeleted {
        made.remove(0);
    }
    let listing = home.auto_listing().unwrap();
    assert_eq!(listing.unreadable, 0);
    assert_eq!(listing.backups.len(), made.len());
    for (id, expected) in &made {
        assert_holds(&home, id, expected);
    }
    // Each moment left something that no list uses.
    assert!(piece_files(&home).len() > used_pieces(&home).len());

    let next = world.back_up(&home, day(0) + 11 * HOUR);
    made.push((next.info.id, expected));
    home.sweep().unwrap();
    assert!(unfinished(&home).is_empty());
    assert_eq!(
        piece_files(&home).into_keys().collect::<Vec<_>>(),
        used_pieces(&home)
    );
    for (id, expected) in &made {
        assert_holds(&home, id, expected);
    }
}
