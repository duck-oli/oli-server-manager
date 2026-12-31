//! The automatic backups: what is taken, what comes back, and what is deleted.

mod backup;

use std::cell::RefCell;
use std::collections::HashSet;
use std::fs::{self, OpenOptions};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime};

use mcsm_core::Error;
use mcsm_core::backup::auto::{Known, Made};
use mcsm_core::backup::keep::{Weighed, over_limit, too_old};
use mcsm_core::backup::moment::{self, Moment};
use mcsm_core::backup::place::{BadPlace, Home};
use mcsm_core::backup::{Cause, PieceId, Progress, world};
use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;
use windows_sys::Win32::Foundation::CloseHandle;
use windows_sys::Win32::System::Memory::{
    CreateFileMappingW, FILE_MAP_WRITE, FlushViewOfFile, MapViewOfFile, PAGE_READWRITE,
    UnmapViewOfFile,
};

use backup::{
    HOUR, PIECE, World, all_of, assert_holds, day, noise, piece_files, set_modified, set_times,
    unnoticed, used_pieces,
};

fn junction(link: &Path, to: &Path) {
    // `mklink` takes a `/` for the start of an option.
    let plain = |path: &Path| path.components().collect::<std::path::PathBuf>();
    let made = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .args([plain(link), plain(to)])
        .output()
        .unwrap();
    assert!(made.status.success(), "{made:?}");
}

#[test]
fn what_is_backed_up_comes_back_byte_for_byte() {
    let dir = tempfile::tempdir().unwrap();
    let world = World::at(dir.path());
    world.write("world/level.dat", b"level");
    world.write("world/empty", b"");
    for length in [PIECE - 1, PIECE, PIECE + 1, 3 * PIECE + 7] {
        world.write(
            &format!("world/region/{length}"),
            &noise(length as u64, length),
        );
    }
    // Zeroes become smaller, and all its pieces are one.
    world.write("world/region/zeroes", &vec![0; 5 * PIECE]);
    world.write("world/데이터/참나무 마을.dat", "안녕".as_bytes());
    fs::create_dir_all(world.path("world/비어 있음/안쪽")).unwrap();

    let home = world.home();
    let made = world.back_up(&home, day(0));
    assert_holds(&home, &made.info.id, &world.now(&["world"]));
    assert!(made.changed_while_read.is_empty());

    let listing = home.auto_listing().unwrap();
    assert_eq!(listing.backups, std::slice::from_ref(&made.info));
    assert_eq!(listing.unreadable, 0);
    assert_eq!(made.info.at, day(0));
    assert_eq!(made.info.cause, Cause::Manual);
    assert_eq!(made.info.game, "26.4.1");
    let whole = 5 + 4 * PIECE + (3 * PIECE + 7) - PIECE + 5 * PIECE + "안녕".len();
    assert_eq!(made.info.whole_bytes, whole as u64);
    let on_disk: u64 = piece_files(&home)
        .values()
        .map(|path| path.metadata().unwrap().len())
        .sum();
    assert_eq!(made.info.new_bytes, on_disk);
    assert!(listing.bytes > on_disk, "the lists count too");

    let contents = home.auto_contents(&made.info.id).unwrap();
    assert_eq!(contents.level_name(), "world");
    assert_eq!(contents.worlds(), ["world"]);
}

#[test]
fn only_worlds_are_taken() {
    let dir = tempfile::tempdir().unwrap();
    let world = World::at(dir.path());
    let worlds = ["world", "world_nether", "world_the_end", "섬"];
    for name in worlds {
        world.write(&format!("{name}/level.dat"), name.as_bytes());
    }
    world.write("plugins/money.db", b"money");
    world.write("server.properties", b"level-name=world");
    // What the app is putting together is no world of the server.
    world.write(".mcsm-restore/level.dat", b"half");
    let expected = world.now(&worlds);
    world.write("world/session.lock", "☃".as_bytes());

    let home = world.home();
    let made = world.back_up(&home, day(0));
    assert_holds(&home, &made.info.id, &expected);
}

#[test]
fn a_nested_level_name_and_one_that_is_a_link() {
    let dir = tempfile::tempdir().unwrap();
    let world = World::at(dir.path());
    let server = &world.server.dir;
    world.write("maps/a/level.dat", b"a");
    world.write("maps/a_nether/level.dat", b"n");
    world.write("maps/b/level.dat", b"b");
    let found = world::find(server, "Maps\\A").unwrap();
    assert_eq!(found.level_name, "Maps/A");
    // By the names they have on the disk.
    assert_eq!(found.folders, ["maps/a", "maps/a_nether"]);

    // A world in a world is in it already.
    world.write("maps/level.dat", b"m");
    assert_eq!(world::find(server, "maps/a").unwrap().folders, ["maps"]);

    let elsewhere = dir.path().join("elsewhere");
    fs::create_dir(&elsewhere).unwrap();
    fs::write(elsewhere.join("level.dat"), "x").unwrap();
    junction(&world.path("world"), &elsewhere);
    junction(&world.path("linked"), dir.path());
    fs::create_dir(dir.path().join("inner")).unwrap();
    for (level, linked) in [("world", "world"), ("linked/inner", "linked")] {
        let refused = world::find(server, level);
        assert!(
            matches!(&refused, Err(Error::WorldIsLink(name)) if name == linked),
            "{refused:?}"
        );
    }
    // Another world that is a link is not left out without a word either.
    let refused = world::find(server, "maps/a");
    assert!(matches!(refused, Err(Error::WorldIsLink(name)) if name == "world"));

    for outside in ["../world", "C:/world", ".", ""] {
        let refused = world::find(server, outside);
        assert!(matches!(refused, Err(Error::BadName(_))), "{outside}");
    }
}

#[test]
fn links_in_a_world_are_not_followed() {
    let dir = tempfile::tempdir().unwrap();
    let world = World::at(dir.path());
    world.write("world/level.dat", b"level");
    let expected = world.now(&["world"]);
    let elsewhere = dir.path().join("elsewhere");
    fs::create_dir(&elsewhere).unwrap();
    fs::write(elsewhere.join("secret"), "x").unwrap();
    junction(&world.path("world/link"), &elsewhere);
    // One that leads back to itself has no end.
    junction(&world.path("world/loop"), &world.path("world"));

    let home = world.home();
    let made = world.back_up(&home, day(0));
    assert_holds(&home, &made.info.id, &expected);
}

#[test]
fn a_server_without_a_world_gets_no_backup() {
    let dir = tempfile::tempdir().unwrap();
    let world = World::at(dir.path());
    let home = world.home();
    assert!(matches!(
        world.try_back_up(&home, day(0)),
        Err(Error::NoWorld)
    ));
    // One of nothing would in time take the place of those of the lost world.
    fs::create_dir_all(world.path("world/region")).unwrap();
    assert!(matches!(
        world.try_back_up(&home, day(0)),
        Err(Error::NoWorld)
    ));
    assert!(home.auto_listing().unwrap().backups.is_empty());
}

#[test]
fn a_name_that_could_not_be_put_back_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let world = World::at(dir.path());
    world.write("world/level.dat", b"level");
    // Only the long form of a path makes such a name.
    let folder = fs::canonicalize(world.path("world")).unwrap();
    fs::write(folder.join("ends in a dot."), "x").unwrap();
    let refused = world.try_back_up(&world.home(), day(0));
    fs::remove_file(folder.join("ends in a dot.")).unwrap();
    assert!(
        matches!(&refused, Err(Error::NameUnkept(name)) if name == "world/ends in a dot."),
        "{:?}",
        refused.err()
    );
}

#[test]
fn a_small_change_in_a_region_file_stores_one_piece() {
    let dir = tempfile::tempdir().unwrap();
    let world = World::at(dir.path());
    let mut region = noise(1, 8 << 20);
    world.write("world/region/r.0.0.mca", &region);
    let home = world.home();
    let first = world.back_up(&home, day(0));
    assert!(first.info.new_bytes >= 8 << 20);
    let before = world.now(&["world"]);

    region[5 << 20..(5 << 20) + 4096].copy_from_slice(&noise(2, 4096));
    world.write("world/region/r.0.0.mca", &region);
    let second = world.back_up(&home, day(0) + HOUR);
    assert!(second.info.new_bytes > 0);
    assert!(second.info.new_bytes < 300 << 10, "{:?}", second.info);
    assert_holds(&home, &second.info.id, &world.now(&["world"]));
    assert_holds(&home, &first.info.id, &before);

    let third = world.back_up(&home, day(0) + 2 * HOUR);
    assert_eq!(third.info.new_bytes, 0);
}

#[test]
fn any_backup_can_be_deleted_and_the_rest_stay_whole() {
    let dir = tempfile::tempdir().unwrap();
    let world = World::at(dir.path());
    let mut region = noise(1, 6 * PIECE);
    let home = world.home();
    let mut made = Vec::new();
    for number in 0..10u64 {
        let at = number as usize % 6 * PIECE;
        region[at..at + 4096].copy_from_slice(&noise(100 + number, 4096));
        world.write("world/region/r.0.0.mca", &region);
        world.write(&format!("world/data/{number}"), &noise(number, 5000));
        let backup = world.back_up(&home, day(0) + HOUR * number as u32);
        made.push((backup.info.id, world.now(&["world"])));
    }
    for deleted in [9, 5, 0] {
        let (id, _) = made.remove(deleted);
        home.delete_auto(&id).unwrap();
        // What only it used is gone, which for one in the middle can be nothing.
        let before = home.auto_listing().unwrap().bytes;
        let freed = home.sweep().unwrap();
        assert_eq!(home.auto_listing().unwrap().bytes, before - freed);
        assert_eq!(
            piece_files(&home).into_keys().collect::<Vec<_>>(),
            used_pieces(&home)
        );
        assert!(matches!(
            home.auto_contents(&id),
            Err(Error::UnknownBackup(_))
        ));
        assert!(matches!(
            home.delete_auto(&id),
            Err(Error::UnknownBackup(_))
        ));
    }
    let listed = home.auto_listing().unwrap().backups;
    let newest_first: Vec<_> = made.iter().rev().map(|(id, _)| id).collect();
    assert_eq!(
        listed.iter().map(|info| &info.id).collect::<Vec<_>>(),
        newest_first
    );
    for (id, expected) in &made {
        assert_holds(&home, id, expected);
    }
    assert_eq!(home.sweep().unwrap(), 0);
}

#[test]
fn a_kept_backup_is_not_deleted() {
    let dir = tempfile::tempdir().unwrap();
    let world = World::at(dir.path());
    world.write("world/level.dat", b"level");
    let home = world.home();
    let id = world.back_up(&home, day(0)).info.id;
    home.keep_auto(&id, true).unwrap();
    home.keep_auto(&id, true).unwrap();
    assert!(home.auto_listing().unwrap().backups[0].kept);
    assert!(home.weigh().unwrap().unwrap()[0].kept);
    assert!(matches!(home.delete_auto(&id), Err(Error::BackupKept)));
    assert_holds(&home, &id, &world.now(&["world"]));

    home.keep_auto(&id, false).unwrap();
    home.keep_auto(&id, false).unwrap();
    home.delete_auto(&id).unwrap();
    assert!(home.auto_listing().unwrap().backups.is_empty());
    for unknown in [id.as_str(), "../../backup", ""] {
        assert!(matches!(
            home.keep_auto(unknown, true),
            Err(Error::UnknownBackup(_))
        ));
        assert!(matches!(
            home.delete_auto(unknown),
            Err(Error::UnknownBackup(_))
        ));
    }
}

#[test]
fn two_backups_of_one_moment_are_two() {
    let dir = tempfile::tempdir().unwrap();
    let world = World::at(dir.path());
    let home = world.home();
    world.write("world/level.dat", b"one");
    let first = world.now(&["world"]);
    let one = world.back_up(&home, day(0)).info.id;
    world.write("world/level.dat", b"two");
    let two = world.back_up(&home, day(0)).info.id;
    assert_holds(&home, &one, &first);
    assert_holds(&home, &two, &world.now(&["world"]));
    let listed = home.auto_listing().unwrap().backups;
    assert_eq!([&listed[0].id, &listed[1].id], [&two, &one]);

    // The number of one that is gone is not given to a later one, which would pass
    // for the older then.
    home.delete_auto(&one).unwrap();
    let three = world.back_up(&home, day(0)).info.id;
    let listed = home.auto_listing().unwrap().backups;
    assert_eq!([&listed[0].id, &listed[1].id], [&three, &two]);

    // Nor does it look for one for ever.
    let (moment, _) = three.split_once('-').unwrap();
    let last = home.dir().join("auto").join("lists");
    fs::write(last.join(format!("{moment}-{}.keep", u64::MAX)), "").unwrap();
    assert!(matches!(
        world.try_back_up(&home, day(0)),
        Err(Error::Exists { .. })
    ));
}

fn list_file(home: &Home, id: &str) -> std::path::PathBuf {
    home.dir()
        .join("auto")
        .join("lists")
        .join(format!("{id}.json"))
}

#[test]
fn pieces_stay_while_a_list_cannot_be_read() {
    let dir = tempfile::tempdir().unwrap();
    let world = World::at(dir.path());
    let home = world.home();
    world.write("world/level.dat", &noise(1, 3 * PIECE));
    let first = world.back_up(&home, day(0)).info.id;
    world.write("world/level.dat", &noise(2, 3 * PIECE));
    let second = world.back_up(&home, day(1)).info.id;
    let third = world.back_up(&home, day(2)).info.id;
    let expected = world.now(&["world"]);

    let list = list_file(&home, &first);
    let whole = fs::read(&list).unwrap();
    // In the list, before all of it, and in its hash.
    for at in [whole.len() / 2, 0, 12] {
        let mut bytes = whole.clone();
        bytes[at] ^= 1;
        fs::write(&list, bytes).unwrap();
        assert!(matches!(
            home.auto_contents(&first),
            Err(Error::BackupDamaged(_))
        ));
        assert_eq!(home.auto_listing().unwrap().unreadable, 1);
    }
    fs::write(&list, b"").unwrap();
    home.delete_auto(&third).unwrap();
    let pieces = piece_files(&home);
    assert_eq!(home.sweep().unwrap(), 0);
    assert_eq!(piece_files(&home), pieces);
    let listing = home.auto_listing().unwrap();
    assert_eq!(listing.unreadable, 1);
    assert_eq!(listing.backups.len(), 1);
    // Nothing would be gained by deleting, so nobody is told what to delete.
    assert!(home.weigh().unwrap().is_none());
    assert_holds(&home, &second, &expected);

    // The list is mended, and nothing it needs is gone.
    fs::write(&list, whole).unwrap();
    all_of(&mut *home.auto_contents(&first).unwrap()).unwrap();
}

#[test]
fn the_one_made_while_a_list_cannot_be_read_still_has_the_highest_number() {
    let dir = tempfile::tempdir().unwrap();
    let world = World::at(dir.path());
    let home = world.home();
    world.write("world/level.dat", &noise(1, PIECE));
    world.back_up(&home, day(0));
    let second = world.back_up(&home, day(1)).info.id;
    // The last one cannot be read just when the next is made.
    let list = list_file(&home, &second);
    let whole = fs::read(&list).unwrap();
    fs::write(&list, b"").unwrap();
    let third = world.back_up(&home, day(2)).info.id;
    fs::write(&list, whole).unwrap();

    let all = home.weigh_readable().unwrap();
    let number = |id: &str| all.iter().find(|one| one.id == id).unwrap().number;
    assert!(number(&third) > number(&second));
    // And the next one is above both.
    let fourth = world.back_up(&home, day(3)).info.id;
    let all = home.weigh_readable().unwrap();
    let number = |id: &str| all.iter().find(|one| one.id == id).unwrap().number;
    assert!(number(&fourth) > number(&third));
}

#[test]
fn each_one_made_while_lists_cannot_be_read_is_above_the_one_before() {
    let dir = tempfile::tempdir().unwrap();
    let world = World::at(dir.path());
    let home = world.home();
    world.write("world/level.dat", &noise(1, PIECE));
    world.back_up(&home, day(0));
    let second = world.back_up(&home, day(1)).info.id;
    // The last one cannot be read when the next is made, and then neither of
    // the two when the one after it is.
    let hide = |id: &str| {
        let list = list_file(&home, id);
        let whole = fs::read(&list).unwrap();
        fs::write(&list, b"").unwrap();
        (list, whole)
    };
    let hidden = hide(&second);
    let third = world.back_up(&home, day(2)).info.id;
    let also_hidden = hide(&third);
    let fourth = world.back_up(&home, day(3)).info.id;
    for (list, whole) in [hidden, also_hidden] {
        fs::write(list, whole).unwrap();
    }

    let all = home.weigh_readable().unwrap();
    let number = |id: &str| all.iter().find(|one| one.id == id).unwrap().number;
    assert!(number(&third) > number(&second));
    assert!(number(&fourth) > number(&third));
}

#[test]
fn pieces_stay_while_the_lists_are_gone() {
    let dir = tempfile::tempdir().unwrap();
    let world = World::at(dir.path());
    let home = world.home();
    assert_eq!(home.sweep().unwrap(), 0);
    world.write("world/level.dat", b"level");
    let id = world.back_up(&home, day(0)).info.id;
    let lists = home.dir().join("auto").join("lists");
    let aside = dir.path().join("aside");
    fs::rename(&lists, &aside).unwrap();
    assert_eq!(home.sweep().unwrap(), 0);
    fs::rename(&aside, &lists).unwrap();
    assert_holds(&home, &id, &world.now(&["world"]));
}

#[test]
fn a_damaged_piece_is_named_and_mended_by_the_weekly_look() {
    let dir = tempfile::tempdir().unwrap();
    let world = World::at(dir.path());
    world.write("world/level.dat", b"level");
    world.write("world/region/r.0.0.mca", &noise(1, PIECE));
    let expected = world.now(&["world"]);
    let home = world.home();
    let id = world.back_up(&home, day(0)).info.id;
    let largest = piece_files(&home)
        .into_values()
        .max_by_key(|path| path.metadata().unwrap().len())
        .unwrap();
    let mut bytes = fs::read(&largest).unwrap();
    bytes[1000] ^= 1;
    fs::write(&largest, &bytes).unwrap();

    let damaged = |home: &Home, id: &str| {
        let result = all_of(&mut *home.auto_contents(id).unwrap());
        matches!(result, Err(Error::BackupDamaged(name)) if name == "world/region/r.0.0.mca")
    };
    assert!(damaged(&home, &id));
    let soon = world.back_up(&home, day(6)).info.id;
    assert!(damaged(&home, &soon));

    let later = world.back_up(&home, day(7)).info.id;
    for id in [&id, &soon, &later] {
        assert_holds(&home, id, &expected);
    }

    // One that is gone, or empty, is seen by its size at the next backup.
    for (hours, lost) in [(1, None), (2, Some(&b""[..]))] {
        match lost {
            None => fs::remove_file(&largest).unwrap(),
            Some(bytes) => fs::write(&largest, bytes).unwrap(),
        }
        assert!(damaged(&home, &id));
        world.back_up(&home, day(7) + HOUR * hours);
        assert_holds(&home, &id, &expected);
    }
}

#[test]
fn a_change_that_no_time_tells_is_found_by_the_weekly_look() {
    let dir = tempfile::tempdir().unwrap();
    let world = World::at(dir.path());
    world.write("world/level.dat", b"old");
    let level = world.path("world/level.dat");
    let home = world.home();
    world.back_up(&home, day(0));
    unnoticed(&level, || fs::write(&level, b"new").unwrap());

    // Nobody can tell it before that without reading all.
    world.back_up(&home, day(6));
    let later = world.back_up(&home, day(7)).info.id;
    assert_holds(&home, &later, &world.now(&["world"]));
}

#[test]
fn a_change_is_found_whatever_was_done_to_the_time_of_the_file() {
    let time = |path: &Path| fs::metadata(path).unwrap().modified().unwrap();
    let written = |level: &Path| {
        let old = time(level);
        fs::write(level, b"new").unwrap();
        set_modified(level, old);
    };
    // The other file says itself that nothing was done to it for as long.
    let replaced = |level: &Path| {
        let (old, other) = (time(level), level.with_file_name("level.dat_new"));
        fs::write(&other, b"new").unwrap();
        fs::rename(&other, level).unwrap();
        set_times(level, old, old);
    };
    // Each alone tells it: that it is longer, and that it was written at another time.
    let longer = |level: &Path| unnoticed(level, || fs::write(level, b"longer").unwrap());
    let later = |level: &Path| {
        let old = time(level);
        fs::write(level, b"new").unwrap();
        set_times(level, old - HOUR, old);
    };
    // A map in a world is of no kind that the game writes.
    for name in ["level.dat", "mods/map.bin"] {
        for change in [&written as &dyn Fn(&Path), &replaced, &longer, &later] {
            let dir = tempfile::tempdir().unwrap();
            let world = World::at(dir.path());
            world.write("world/level.dat", b"level");
            let at = format!("world/{name}");
            world.write(&at, b"old");
            let home = world.home();
            world.back_up(&home, day(0));
            change(&world.path(&at));
            let next = world.back_up(&home, day(0) + HOUR).info.id;
            assert_holds(&home, &next, &world.now(&["world"]));
        }
    }
}

/// Lists of earlier versions say nothing of the number of a file and of when anything
/// of it changed, and drives that have none give none.
#[test]
fn a_file_is_read_again_where_the_last_list_does_not_tell_enough() {
    let without = [r#","number":"#, r#","changed":"#];
    for mark in without {
        let dir = tempfile::tempdir().unwrap();
        let world = World::at(dir.path());
        world.write("world/level.dat", b"old");
        let level = world.path("world/level.dat");
        let home = world.home();
        let first = world.back_up(&home, day(0)).info.id;
        let list = list_file(&home, &first);
        let text = fs::read_to_string(&list).unwrap();
        // The last of them is that of the file.
        if let Some(from) = text.rfind(mark) {
            let end = text[from + 1..].find([',', '}']).unwrap();
            forge(&list, &text[from..from + 1 + end], "");
        }
        unnoticed(&level, || fs::write(&level, b"new").unwrap());
        let next = world.back_up(&home, day(0) + HOUR).info.id;
        assert_holds(&home, &next, &world.now(&["world"]));
        // That one says all of it.
        let text = fs::read_to_string(list_file(&home, &next)).unwrap();
        assert!(without.iter().all(|mark| text.contains(mark)));
    }
}

/// The number of a file is one of its drive: on another, another file may have it.
#[test]
fn a_world_that_is_on_another_drive_now_is_read_whole() {
    let dir = tempfile::tempdir().unwrap();
    let world = World::at(dir.path());
    world.write("world/level.dat", b"old");
    let level = world.path("world/level.dat");
    let home = world.home();
    let first = world.back_up(&home, day(0)).info.id;
    let list = list_file(&home, &first);
    let text = fs::read_to_string(&list).unwrap();
    let mark = r#""drive":"#;
    if let Some(from) = text.find(mark) {
        let from = from + mark.len();
        let end = from + text[from..].find([',', '}']).unwrap();
        let other = text[from..end].parse::<u32>().unwrap() ^ 1;
        let old = format!("{mark}{}", &text[from..end]);
        forge(&list, &old, &format!("{mark}{other}"));
    }
    unnoticed(&level, || fs::write(&level, b"new").unwrap());
    let next = world.back_up(&home, day(0) + HOUR).info.id;
    assert_holds(&home, &next, &world.now(&["world"]));
    // That one is of this drive.
    let of = |text: &str| {
        let from = text.find(mark).unwrap();
        text[from..].split(',').next().unwrap().to_string()
    };
    let now = fs::read_to_string(list_file(&home, &next)).unwrap();
    assert_eq!(of(&now), of(&text));
}

/// Writes `bytes` at the start of the file through a map of it, as databases do.
fn write_mapped(path: &Path, bytes: &[u8]) {
    let mut options = OpenOptions::new();
    let file = options.read(true).write(true).open(path).unwrap();
    assert!(bytes.len() as u64 <= file.metadata().unwrap().len());
    // SAFETY: the file stays open, and nothing else is done with the map than to
    // write what is in it by its length.
    unsafe {
        let map = CreateFileMappingW(
            file.as_raw_handle(),
            std::ptr::null(),
            PAGE_READWRITE,
            0,
            0,
            std::ptr::null(),
        );
        assert!(!map.is_null());
        let view = MapViewOfFile(map, FILE_MAP_WRITE, 0, 0, 0);
        assert!(!view.Value.is_null());
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), view.Value.cast(), bytes.len());
        assert_ne!(FlushViewOfFile(view.Value, 0), 0);
        assert_ne!(UnmapViewOfFile(view), 0);
        CloseHandle(map);
    }
}

/// Changes the byte at `at` of the file through a map of it.
fn change_mapped(path: &Path, at: usize) {
    let mut bytes = fs::read(path).unwrap();
    bytes.truncate(at + 1);
    bytes[at] ^= 1;
    write_mapped(path, &bytes);
}

/// Windows notes no such write. In a region the first 8 KB change with every chunk; of
/// what is not of the game all is read, or its first and last 64 KB if it is large or
/// of a length that no map has.
#[test]
fn what_is_written_through_a_map_is_in_the_next_backup() {
    const LARGE: usize = (64 << 20) + 4096;
    let odd = 50 * 4096 + 7;
    for (path, size, changed) in [
        ("world/a_mod/data.mdb", 50 * 4096, 25 * 4096),
        ("world/data/economy.dat", 50 * 4096, 25 * 4096),
        ("world/playerdata/economy.dat", odd, 60_000),
        ("world/region/r.0.0.mca", 50 * 4096, 5000),
        ("world/region/r.0.0.mca", 50 * 4096, 3),
        ("world/DIM-1/region/c.0.0.mcc", 50 * 4096, 0),
        ("world/a_mod/data.db", odd, 60_000),
        ("world/a_mod/data.db", odd, odd - 60_000),
        ("world/a_mod/data.db", LARGE, 9),
        ("world/a_mod/data.db", LARGE, LARGE - 9),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let world = World::at(dir.path());
        world.write("world/level.dat", b"level");
        world.write(path, &noise(1, size));
        let home = world.home();
        world.back_up(&home, day(0));
        change_mapped(&world.path(path), changed);
        let next = world.back_up(&home, day(0) + HOUR).info.id;
        assert_holds(&home, &next, &world.now(&["world"]));
    }
}

/// One that was read already is written to while another is.
#[test]
fn what_is_written_through_a_map_while_another_file_is_read_is_in_the_backup() {
    for (path, size) in [
        ("world/a_mod/data.db", 50 * 4096 + 7),
        ("world/region/r.0.0.mca", 50 * 4096),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let world = World::at(dir.path());
        world.write("world/level.dat", b"level");
        world.write(path, &noise(1, size));
        world.write("world/region/r.9.9.mca", &noise(2, 80 * PIECE));
        let home = world.home();
        let written = AtomicU64::new(0);
        let on = |done: u64, _: u64| {
            if done > 60 * PIECE as u64 && written.fetch_add(1, Ordering::Relaxed) == 0 {
                change_mapped(&world.path(path), 100);
            }
        };
        let made = world.back_up_with(&home, day(0), &on, &CancellationToken::new());
        assert!(written.into_inner() > 0);
        assert_holds(&home, &made.unwrap().info.id, &world.now(&["world"]));
    }
}

/// What touches none of these is not told by anything but reading all.
#[test]
fn what_is_written_through_a_map_elsewhere_is_in_a_backup_after_a_week() {
    let dir = tempfile::tempdir().unwrap();
    let world = World::at(dir.path());
    world.write("world/level.dat", b"level");
    world.write("world/region/r.0.0.mca", &noise(1, 50 * 4096));
    let home = world.home();
    world.back_up(&home, day(0));
    change_mapped(&world.path("world/region/r.0.0.mca"), 25 * 4096);
    world.back_up(&home, day(6));
    let last = world.back_up(&home, day(7)).info.id;
    assert_holds(&home, &last, &world.now(&["world"]));
}

/// While the last part of a region is read, a chunk is written in the first.
#[test]
fn what_is_written_through_a_map_while_a_file_is_read_is_in_the_backup() {
    let dir = tempfile::tempdir().unwrap();
    let world = World::at(dir.path());
    world.write("world/level.dat", b"level");
    let path = "world/region/r.0.0.mca";
    world.write(path, &noise(1, 40 * PIECE));
    let home = world.home();
    let written = AtomicU64::new(0);
    let on = |done: u64, _: u64| {
        if done > 20 * PIECE as u64 && written.fetch_add(1, Ordering::Relaxed) == 0 {
            change_mapped(&world.path(path), 2 * PIECE);
            change_mapped(&world.path(path), 100);
        }
    };
    let made = world.back_up_with(&home, day(0), &on, &CancellationToken::new());
    assert!(written.into_inner() > 0);
    assert_holds(&home, &made.unwrap().info.id, &world.now(&["world"]));
}

#[test]
fn a_file_written_just_before_is_read_again_next_time() {
    let dir = tempfile::tempdir().unwrap();
    let world = World::at(dir.path());
    let level = world.path("world/level.dat");
    world.write("world/level.dat", b"old");
    let now = SystemTime::now();
    set_times(&level, day(0), now);
    let home = world.home();
    world.back_up(&home, day(0));
    // Written again so soon that the file got no later times by it.
    fs::write(&level, b"new").unwrap();
    set_times(&level, day(0), now);
    let second = world.back_up(&home, day(0) + HOUR).info.id;
    assert_holds(&home, &second, &world.now(&["world"]));

    // So it is also if the next one is made when that is a while ago.
    let soon = SystemTime::now() - Duration::from_secs(3);
    fs::write(&level, b"odd").unwrap();
    set_times(&level, day(0), soon);
    world.back_up(&home, day(0) + 2 * HOUR);
    fs::write(&level, b"end").unwrap();
    set_times(&level, day(0), soon);
    std::thread::sleep(Duration::from_millis(1500));
    let last = world.back_up(&home, day(0) + 3 * HOUR).info.id;
    assert_holds(&home, &last, &world.now(&["world"]));
}

#[test]
fn a_leftover_piece_is_checked_before_it_is_used() {
    let dir = tempfile::tempdir().unwrap();
    let world = World::at(dir.path());
    let contents = [noise(1, PIECE), noise(2, PIECE)];
    world.write("world/one", &contents[0]);
    world.write("world/two", &contents[1]);
    let home = world.home();
    let pieces = home.dir().join("auto").join("pieces");
    // What a power cut can leave: the name is there, what it names is not.
    for (contents, left) in contents.iter().zip([vec![], vec![0; PIECE + 1]]) {
        let name = PieceId::of(contents).to_string();
        let folder = pieces.join(&name[..2]);
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join(&name), left).unwrap();
    }
    let made = world.back_up(&home, day(0));
    assert_eq!(made.info.new_bytes, 2 * (PIECE as u64 + 1));
    assert_holds(&home, &made.info.id, &world.now(&["world"]));
}

#[test]
fn a_file_that_keeps_changing_fails_and_leaves_no_list() {
    let dir = tempfile::tempdir().unwrap();
    let world = World::at(dir.path());
    world.write("world/level.dat", b"level");
    let home = world.home();
    let first = world.back_up(&home, day(0)).info.id;
    let expected = world.now(&["world"]);
    let pieces = piece_files(&home);

    world.write("world/region/r.0.0.mca", &noise(1, 3 * PIECE));
    let region = world.path("world/region/r.0.0.mca");
    let writes = AtomicU64::new(0);
    let write = |_: u64, _: u64| {
        let number = writes.fetch_add(1, Ordering::Relaxed);
        set_modified(&region, day(0) + Duration::from_secs(number));
    };
    let failed = world.back_up_with(&home, day(1), &write, &CancellationToken::new());
    assert!(
        matches!(&failed, Err(Error::WorldChanging(name)) if name == "world/region/r.0.0.mca"),
        "{:?}",
        failed.err()
    );
    // Nothing stays that would fill the disk of the server.
    assert_eq!(piece_files(&home), pieces);
    let listing = home.auto_listing().unwrap();
    assert_eq!(listing.backups.len(), 1);
    assert_holds(&home, &first, &expected);
}

#[test]
fn a_file_that_changes_once_is_read_again() {
    let dir = tempfile::tempdir().unwrap();
    let world = World::at(dir.path());
    world.write("world/region/r.0.0.mca", &noise(1, 3 * PIECE));
    let region = world.path("world/region/r.0.0.mca");
    let home = world.home();
    let writes = AtomicU64::new(0);
    // The start of the file, which was read already, changes too.
    let write = |_: u64, _: u64| {
        if writes.fetch_add(1, Ordering::Relaxed) == 1 {
            fs::write(&region, noise(2, 3 * PIECE + 5)).unwrap();
        }
    };
    let made = world
        .back_up_with(&home, day(0), &write, &CancellationToken::new())
        .unwrap();
    assert_eq!(made.changed_while_read, ["world/region/r.0.0.mca"]);
    assert_holds(&home, &made.info.id, &world.now(&["world"]));
}

#[test]
fn files_that_come_and_go_meanwhile() {
    let dir = tempfile::tempdir().unwrap();
    let world = World::at(dir.path());
    for number in 0..8 {
        world.write(&format!("world/region/{number}"), &noise(number, 3 * PIECE));
    }
    // The folder that is found first is read last.
    world.write("world/a/level.dat_new", b"new");
    let home = world.home();
    let calls = AtomicU64::new(0);
    // As the game saves: written under another name, then renamed.
    let rename = |_: u64, _: u64| {
        if calls.fetch_add(1, Ordering::Relaxed) == 0 {
            fs::rename(
                world.path("world/a/level.dat_new"),
                world.path("world/a/level.dat"),
            )
            .unwrap();
        }
    };
    let made = world
        .back_up_with(&home, day(0), &rename, &CancellationToken::new())
        .unwrap();
    assert_holds(&home, &made.info.id, &world.now(&["world"]));
}

#[test]
fn a_file_in_use_is_read_unless_it_is_kept_from_all() {
    let dir = tempfile::tempdir().unwrap();
    let world = World::at(dir.path());
    world.write("world/level.dat", b"level");
    let home = world.home();
    let open = |share: u32| {
        OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(share)
            .open(world.path("world/level.dat"))
            .unwrap()
    };
    let shared = open(7);
    world.back_up(&home, day(0));
    drop(shared);
    let _alone = open(0);
    let failed = world.try_back_up(&home, day(1));
    assert!(matches!(failed, Err(Error::InUse { name }) if name == "level.dat"));
    assert_eq!(home.auto_listing().unwrap().backups.len(), 1);
}

#[test]
fn a_file_from_later_than_now_is_read_whatever_its_time_says() {
    let dir = tempfile::tempdir().unwrap();
    let world = World::at(dir.path());
    // Of this one nothing but the marks is asked.
    let path = "world/playerdata/5afb4b3e-8e0c-4d0e-9a53-0c5f2a7b9d11.dat";
    let file = world.path(path);
    world.write("world/level.dat", b"level");
    world.write(path, b"old");
    let time = SystemTime::now() + 24 * HOUR;
    set_times(&file, time, time);
    let home = world.home();
    let id = world.back_up(&home, day(0)).info.id;
    // As if the clock had been right then and was put back since.
    forge(&list_file(&home, &id), ",\"recent\":true", "");
    fs::write(&file, b"new").unwrap();
    set_times(&file, time, time);
    let id = world.back_up(&home, day(1)).info.id;
    assert_holds(&home, &id, &world.now(&["world"]));
}

#[test]
fn cancelling_leaves_no_list() {
    let dir = tempfile::tempdir().unwrap();
    let world = World::at(dir.path());
    world.write("world/region/r.0.0.mca", &noise(1, 8 * PIECE));
    let home = world.home();
    let cancel = CancellationToken::new();
    let stop = |done: u64, total: u64| {
        assert!(done <= total);
        if done >= 2 * PIECE as u64 {
            cancel.cancel();
        }
    };
    let stopped = world.back_up_with(&home, day(0), &stop, &cancel);
    assert!(matches!(stopped, Err(Error::Cancelled)));
    assert!(home.auto_listing().unwrap().backups.is_empty());
    assert!(piece_files(&home).is_empty());
    // The next one is as if nothing had been.
    let made = world.back_up(&home, day(0));
    assert_holds(&home, &made.info.id, &world.now(&["world"]));
}

#[test]
fn what_a_stopped_backup_mended_stays_mended() {
    let dir = tempfile::tempdir().unwrap();
    let world = World::at(dir.path());
    world.write("world/a", b"a");
    let home = world.home();
    let id = world.back_up(&home, day(0)).info.id;
    let expected = world.now(&["world"]);
    for path in piece_files(&home).values() {
        fs::remove_file(path).unwrap();
    }
    let cancel = CancellationToken::new();
    let stopped = world.back_up_with(&home, day(1), &|_, _| cancel.cancel(), &cancel);
    assert!(matches!(stopped, Err(Error::Cancelled)));
    assert_holds(&home, &id, &expected);
}

#[test]
fn the_progress_ends_at_the_whole() {
    let dir = tempfile::tempdir().unwrap();
    let world = World::at(dir.path());
    world.write("world/a", &noise(1, 3 * PIECE));
    world.write("world/b", b"b");
    let home = world.home();
    for hours in [0, 1] {
        let last = std::sync::Mutex::new((0, 0));
        let see = |done: u64, total: u64| {
            let mut last = last.lock().unwrap();
            assert!(last.0 <= done);
            *last = (done, total);
        };
        world
            .back_up_with(
                &home,
                day(0) + HOUR * hours,
                &see,
                &CancellationToken::new(),
            )
            .unwrap();
        let whole = 3 * PIECE as u64 + 1;
        assert_eq!(*last.lock().unwrap(), (whole, whole));
    }
}

/// Gives a list new contents with the hash that belongs to them.
fn forge(list: &Path, from: &str, to: &str) {
    let text = fs::read_to_string(list).unwrap();
    const START: usize = r#"{"sha256":""#.len();
    let body = START + 64 + r#"","list":"#.len();
    let changed = text[body..text.len() - 1].replace(from, to);
    assert_ne!(changed, text[body..text.len() - 1], "{text}");
    let hash: String = Sha256::digest(changed.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let forged = format!(r#"{{"sha256":"{hash}","list":{changed}}}"#);
    fs::write(list, forged).unwrap();
}

#[test]
fn a_list_that_points_outside_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let world = World::at(dir.path());
    world.write("world/target", b"x");
    let home = world.home();
    let id = world.back_up(&home, day(0)).info.id;
    let list = list_file(&home, &id);
    let whole = fs::read(&list).unwrap();
    // That it is the path which is refused, and not how the test writes it.
    forge(&list, "world/target", "world/other");
    home.auto_contents(&id).unwrap();

    let refused = |from: &str, to: &str| {
        fs::write(&list, &whole).unwrap();
        forge(&list, from, to);
        assert!(
            matches!(home.auto_contents(&id), Err(Error::BackupDamaged(_))),
            "{to}"
        );
        assert_eq!(home.auto_listing().unwrap().unreadable, 1, "{to}");
        assert_eq!(home.sweep().unwrap(), 0);
    };
    for path in [
        "../x",
        "world/../../x",
        "C:/x",
        "/x",
        "a/con",
        "world/x:y",
        "world//x",
        "world/x\\\\y",
        "world/x.",
        "server.properties",
        "",
    ] {
        refused("world/target", path);
    }
    // The name of a device is an ordinary one in a list.
    fs::write(&list, &whole).unwrap();
    forge(&list, "world/target", "world/con");
    home.auto_contents(&id).unwrap();
    for (from, to) in [
        (r#""level_name":"world""#, r#""level_name":"../world""#),
        (r#""worlds":["world"]"#, r#""worlds":["world",".."]"#),
        (r#""size":1,"#, r#""size":262145,"#),
        (r#""schema":1"#, r#""schema":2"#),
    ] {
        refused(from, to);
    }
    // Windows counts the length of a name in units of UTF-16.
    fs::write(&list, &whole).unwrap();
    let fits = format!("world/{}{}", "가".repeat(253), "🌲");
    forge(&list, "world/target", &fits);
    home.auto_contents(&id).unwrap();
    refused("world/target", &format!("{fits}a"));
    let piece = PieceId::of(b"x").to_string();
    refused(&piece, "../../../../secret");
    refused(&piece, &piece.to_uppercase());
}

#[test]
fn a_list_whose_paths_cannot_be_together_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let world = World::at(dir.path());
    world.write("world/target", b"x");
    let home = world.home();
    let id = world.back_up(&home, day(0)).info.id;
    let list = list_file(&home, &id);
    let whole = fs::read(&list).unwrap();
    for more in ["world/target", "world/TARGET", "world/target/in"] {
        fs::write(&list, &whole).unwrap();
        let dirs = format!(r#""dirs":["world","{more}"]"#);
        forge(&list, r#""dirs":["world"]"#, &dirs);
        assert!(
            matches!(home.auto_contents(&id), Err(Error::BackupDamaged(_))),
            "{more}"
        );
    }
}

#[test]
fn sweeping_stays_among_the_pieces() {
    let dir = tempfile::tempdir().unwrap();
    let world = World::at(dir.path());
    world.write("world/level.dat", b"level");
    let home = world.home();
    let id = world.back_up(&home, day(0)).info.id;
    let pieces = home.dir().join("auto").join("pieces");
    let used = used_pieces(&home).remove(0);
    let [first, second] = {
        let free = (0..=255u8).map(|number| format!("{number:02x}"));
        let mut free = free.filter(|name| !used.starts_with(name.as_str()));
        [free.next().unwrap(), free.next().unwrap()]
    };
    let piece = |shard: &str| format!("{shard}{}", "0".repeat(62));

    // Folders that others made, or that lead elsewhere.
    let elsewhere = dir.path().join("elsewhere");
    let others = pieces.join("others");
    let mut kept = Vec::new();
    for folder in [&elsewhere, &others] {
        fs::create_dir(folder).unwrap();
        for name in [".tmpAbC123", &piece(&first)] {
            kept.push(folder.join(name));
        }
    }
    junction(&pieces.join(&first), &elsewhere);
    let shard = pieces.join(&second);
    fs::create_dir(&shard).unwrap();
    // And files among the pieces that only begin like the app's.
    for name in [".tmp", ".tmp-notes", ".tmpAbC1234", ".tmpAbC123.txt"] {
        kept.push(shard.join(name));
    }
    let gone = [shard.join(".tmpAbC123"), shard.join(piece(&second))];
    for path in kept.iter().chain(&gone) {
        fs::write(path, "12345").unwrap();
    }

    assert_eq!(home.sweep().unwrap(), 10);
    assert!(gone.iter().all(|path| !path.exists()));
    for path in &kept {
        assert_eq!(fs::read(path).unwrap(), b"12345", "{path:?}");
    }
    assert_holds(&home, &id, &world.now(&["world"]));
}

#[test]
fn sweep_preserves_pieces_with_noncanonical_spelling() {
    let dir = tempfile::tempdir().unwrap();
    let world = World::at(dir.path());
    let home = world.home();
    world.write("world/level.dat", b"level");
    let id = world.back_up(&home, day(0)).info.id;
    home.delete_auto(&id).unwrap();
    assert!(home.sweep().unwrap() > 0);

    let pieces = home.dir().join("auto/pieces");
    let canonical = pieces.join("ab").join(format!("ab{}", "0".repeat(62)));
    let uppercase_file = pieces.join("ab").join(format!("ab{}", "A".repeat(62)));
    let uppercase_shard = pieces.join("CD").join(format!("cd{}", "b".repeat(62)));
    for path in [&canonical, &uppercase_file, &uppercase_shard] {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, b"piece").unwrap();
    }

    home.sweep().unwrap();

    assert!(!canonical.exists());
    assert_eq!(fs::read(uppercase_file).unwrap(), b"piece");
    assert_eq!(fs::read(uppercase_shard).unwrap(), b"piece");
}

#[test]
fn a_store_that_is_reached_through_a_link_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let world = World::at(dir.path());
    world.write("world/level.dat", b"level");
    let home = world.home();
    let id = world.back_up(&home, day(0)).info.id;
    let auto = home.dir().join("auto");
    let linked =
        |result: mcsm_core::Result<()>| matches!(result, Err(Error::BackupPlace(BadPlace::Link)));
    for folder in [auto.clone(), auto.join("lists"), auto.join("pieces")] {
        let aside = dir.path().join("aside");
        fs::rename(&folder, &aside).unwrap();
        junction(&folder, &aside);
        assert!(linked(home.sweep().map(drop)), "{folder:?}");
        assert!(linked(home.auto_listing().map(drop)), "{folder:?}");
        assert!(linked(home.auto_contents(&id).map(drop)), "{folder:?}");
        assert!(linked(home.keep_auto(&id, true)), "{folder:?}");
        assert!(linked(home.delete_auto(&id)), "{folder:?}");
        let made = world.try_back_up(&home, day(1)).map(drop);
        assert!(linked(made), "{folder:?}");
        fs::remove_dir(&folder).unwrap();
        fs::rename(&aside, &folder).unwrap();
    }
    assert_holds(&home, &id, &world.now(&["world"]));
    assert_eq!(home.auto_listing().unwrap().backups.len(), 1);
}

#[test]
fn a_list_counts_however_its_name_is_written() {
    let dir = tempfile::tempdir().unwrap();
    let world = World::at(dir.path());
    let home = world.home();
    world.write("world/level.dat", b"one");
    let expected = world.now(&["world"]);
    let id = world.back_up(&home, day(0)).info.id;
    home.keep_auto(&id, true).unwrap();
    world.write("world/level.dat", b"two");
    let other = world.back_up(&home, day(1)).info.id;

    let lists = home.dir().join("auto").join("lists");
    for ending in ["json", "keep"] {
        let from = lists.join(format!("{id}.{ending}"));
        fs::rename(from, lists.join(format!("{id}.{}", ending.to_uppercase()))).unwrap();
    }
    home.delete_auto(&other).unwrap();
    assert!(home.sweep().unwrap() > 0);
    let listed = home.auto_listing().unwrap().backups;
    assert_eq!((listed.len(), listed[0].kept), (1, true));
    assert_holds(&home, &id, &expected);

    // One that begins like a file of ours without a name is a list all the same.
    fs::rename(
        lists.join(format!("{id}.JSON")),
        lists.join(".tmpAbC123.json"),
    )
    .unwrap();
    home.sweep().unwrap();
    assert_holds(&home, ".tmpAbC123", &expected);
}

#[test]
fn case_colliding_lists_are_unreadable_and_cannot_be_deleted_by_id() {
    let dir = tempfile::tempdir().unwrap();
    let world = World::at(dir.path());
    let home = world.home();
    let lists = home.dir().join("auto/lists");
    fs::create_dir_all(&lists).unwrap();
    let enabled = std::process::Command::new("fsutil")
        .args(["file", "setCaseSensitiveInfo"])
        .arg(&lists)
        .arg("enable")
        .output();
    if !enabled.as_ref().is_ok_and(|output| output.status.success()) {
        eprintln!("skipping case-sensitive lists test: {enabled:?}");
        return;
    }

    world.write("world/level.dat", b"one");
    let id = world.back_up(&home, day(0)).info.id;
    world.write("world/level.dat", b"two");
    let other = world.back_up(&home, day(1)).info.id;
    let other_expected = world.now(&["world"]);
    let lower = list_file(&home, &id);
    let upper = lists.join(format!("{id}.JSON"));
    let first = fs::read(&lower).unwrap();
    let second = fs::read(list_file(&home, &other)).unwrap();
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&upper)
        .unwrap();
    std::io::Write::write_all(&mut file, &second).unwrap();
    drop(file);

    let listing = home.auto_listing().unwrap();
    let opened = home.auto_contents(&id);
    let deleted = home.delete_auto(&id);
    assert!(deleted.is_err(), "delete accepted an ambiguous ID");
    assert!(opened.is_err(), "open accepted an ambiguous ID");
    assert_eq!(listing.unreadable, 2);
    assert_eq!(listing.backups.len(), 1);
    assert_eq!(listing.backups[0].id, other);
    assert_eq!(fs::read(&lower).unwrap(), first);
    assert_eq!(fs::read(&upper).unwrap(), second);
    assert!(home.weigh().unwrap().is_none());
    assert_eq!(home.sweep().unwrap(), 0);

    fs::remove_file(&lower).unwrap();
    assert!(!lower.exists());
    assert_holds(&home, &id, &other_expected);
    home.delete_auto(&id).unwrap();
    assert!(!upper.exists());
    assert_holds(&home, &other, &other_expected);
}

#[test]
fn a_nonempty_keep_file_is_unreadable_and_prevents_piece_removal() {
    let dir = tempfile::tempdir().unwrap();
    let world = World::at(dir.path());
    let home = world.home();
    world.write("world/level.dat", b"first");
    let first = world.back_up(&home, day(0)).info.id;
    world.write("world/level.dat", b"second");
    let second = world.back_up(&home, day(1)).info.id;
    let marker = list_file(&home, &second).with_extension("keep");
    fs::rename(list_file(&home, &first), &marker).unwrap();
    let pieces = piece_files(&home);

    let listing = home.auto_listing().unwrap();
    assert_eq!(listing.unreadable, 1);
    assert!(!listing.backups[0].kept);
    assert!(home.weigh().unwrap().is_none());
    assert_eq!(home.sweep().unwrap(), 0);
    assert!(pieces.values().all(|path| path.exists()));
    let renamed = fs::read(&marker).unwrap();
    assert!(home.keep_auto(&second, true).is_err());
    assert!(home.keep_auto(&second, false).is_err());
    assert_eq!(fs::read(&marker).unwrap(), renamed);

    fs::write(marker, b"").unwrap();
    let listing = home.auto_listing().unwrap();
    assert_eq!(listing.unreadable, 0);
    assert!(listing.backups[0].kept);
    assert!(home.sweep().unwrap() > 0);
}

#[test]
fn what_is_unknown_among_the_lists_keeps_the_pieces() {
    let dir = tempfile::tempdir().unwrap();
    let world = World::at(dir.path());
    let home = world.home();
    world.write("world/level.dat", b"level");
    let id = world.back_up(&home, day(0)).info.id;
    let lists = home.dir().join("auto").join("lists");
    // The user, or a program that keeps folders the same, renamed it.
    for name in ["a.json.bak", ".TMPabc123", ".tmpAbC1234", "a"] {
        fs::rename(list_file(&home, &id), lists.join(name)).unwrap();
        assert_eq!(home.auto_listing().unwrap().unreadable, 1, "{name}");
        assert!(home.weigh().unwrap().is_none());
        assert_eq!(home.sweep().unwrap(), 0);
        fs::rename(lists.join(name), list_file(&home, &id)).unwrap();
    }
    fs::write(lists.join(".tmpAbC123"), "left").unwrap();
    assert_eq!(home.sweep().unwrap(), 4);
    assert_holds(&home, &id, &world.now(&["world"]));
}

#[test]
fn a_backup_without_the_world_of_the_settings_is_none() {
    let dir = tempfile::tempdir().unwrap();
    let world = World::at(dir.path());
    let home = world.home();
    for name in ["world", "world_nether", "island"] {
        world.write(&format!("{name}/level.dat"), name.as_bytes());
    }
    let id = world.back_up(&home, day(0)).info.id;
    let expected = world.now(&["world", "world_nether", "island"]);

    // It would be the newest one, and in time the only one.
    let refused = |at: u64| {
        let made = world.try_back_up(&home, day(at));
        assert!(matches!(made, Err(Error::NoWorld)), "{:?}", made.err());
        assert_eq!(home.auto_listing().unwrap().backups.len(), 1);
    };
    fs::remove_file(world.path("world/level.dat")).unwrap();
    fs::create_dir(world.path("world/region")).unwrap();
    fs::write(world.path("world/session.lock"), "x").unwrap();
    refused(1);
    fs::remove_dir_all(world.path("world")).unwrap();
    refused(2);
    assert_holds(&home, &id, &expected);
}

#[test]
fn a_folder_that_cannot_be_looked_into_is_no_folder_without_a_world() {
    let dir = tempfile::tempdir().unwrap();
    let world = World::at(dir.path());
    world.write("world/level.dat", b"level");
    world.write("island/level.dat", b"island");
    let island = world.path("island");
    let access = |change: &[&str]| {
        let done = std::process::Command::new("icacls")
            .arg(&island)
            .args(change)
            .output()
            .unwrap();
        assert!(done.status.success(), "{done:?}");
    };
    // Everyone, by the number that has the same name in every language.
    access(&["/deny", "*S-1-1-0:(OI)(CI)(RX)"]);
    let found = world::find(&world.server.dir, "world");
    access(&["/remove:d", "*S-1-1-0"]);
    assert!(matches!(found, Err(Error::Io { .. })), "{found:?}");
    let found = world::find(&world.server.dir, "world").unwrap();
    assert_eq!(found.folders, ["world", "island"]);
}

/// Has `change` run once, when every file has been read for the first time.
fn back_up_while(world: &World, home: &Home, change: impl Fn() + Sync) -> Made {
    let changed = std::sync::Once::new();
    let on = |done: u64, total: u64| {
        if done == total {
            changed.call_once(&change);
        }
    };
    let made = world.back_up_with(home, day(0), &on, &CancellationToken::new());
    assert!(changed.is_completed());
    made.unwrap()
}

/// What happens to a world, and how.
type Change<'a> = (&'a str, &'a (dyn Fn(&World) + Sync));

#[test]
fn what_was_read_and_then_became_something_else() {
    let moved = |from: &str, to: &str, world: &World| {
        fs::rename(world.path(from), world.path(to)).unwrap();
    };
    let changes: [Change; 6] = [
        ("a file becomes a folder", &|world| {
            fs::remove_file(world.path("world/a")).unwrap();
            world.write("world/a/in", b"in");
        }),
        ("a folder becomes a file", &|world| {
            fs::remove_dir_all(world.path("world/data")).unwrap();
            world.write("world/data", b"data");
        }),
        ("a file is renamed", &|world| {
            moved("world/a", "world/b", world);
        }),
        ("a file takes the place of another", &|world| {
            moved("world/level.dat_new", "world/level.dat", world);
        }),
        ("a file is written again", &|world| {
            world.write("world/a", b"another");
        }),
        ("all of a folder is gone", &|world| {
            fs::remove_dir_all(world.path("world/data")).unwrap();
        }),
    ];
    for (what, change) in changes {
        println!("{what}");
        let dir = tempfile::tempdir().unwrap();
        let world = World::at(dir.path());
        world.write("world/a", b"a");
        world.write("world/data/x", b"x");
        world.write("world/level.dat", b"old");
        world.write("world/level.dat_new", b"new");
        let home = world.home();
        let made = back_up_while(&world, &home, || change(&world));
        assert_holds(&home, &made.info.id, &world.now(&["world"]));
    }
}

#[test]
fn cancelling_at_the_last_moment_leaves_no_list() {
    thread_local! {
        static WHEN_STAGED: RefCell<Option<CancellationToken>> = const { RefCell::new(None) };
    }
    moment::watch(|reached| {
        if reached == Moment::ListUnnamed {
            WHEN_STAGED.with_borrow(|cancel| cancel.iter().for_each(CancellationToken::cancel));
        }
    });
    let dir = tempfile::tempdir().unwrap();
    let world = World::at(dir.path());
    // Of an empty file only the end is told.
    world.write("world/level.dat", b"");
    let home = world.home();
    let cancel = CancellationToken::new();
    let stopped = world.back_up_with(&home, day(0), &|_, _| cancel.cancel(), &cancel);
    assert!(matches!(stopped, Err(Error::Cancelled)));

    let cancel = CancellationToken::new();
    WHEN_STAGED.set(Some(cancel.clone()));
    let stopped = world.back_up_with(&home, day(0), &|_, _| {}, &cancel);
    WHEN_STAGED.set(None);
    assert!(matches!(stopped, Err(Error::Cancelled)));
    let lists = home.dir().join("auto").join("lists");
    assert_eq!(fs::read_dir(lists).unwrap().count(), 0);
    world.back_up(&home, day(0));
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

#[test]
fn old_ones_go_but_never_the_kept_or_the_newest() {
    let all = [
        weighed("c", day(20), false, &[]),
        weighed("a", day(0), false, &[]),
        weighed("kept", day(1), true, &[]),
        weighed("b", day(6), false, &[]),
    ];
    assert_eq!(too_old(&all, day(20), 14), ["a"]);
    // Just as old as may be is not too old.
    assert_eq!(too_old(&all, day(20) + HOUR, 14), ["a", "b"]);
    assert_eq!(too_old(&all, day(400), 14), ["a", "b"]);
    // A clock that went back makes nothing old.
    assert!(too_old(&all, day(0), 14).is_empty());
    assert!(too_old(&all[..1], day(400), 14).is_empty());
    assert!(too_old(&[], day(400), 14).is_empty());
}

#[test]
fn the_newest_of_a_server_that_ended_in_order_stays_too() {
    let unclean = |id: &str, at| Weighed {
        clean: false,
        ..weighed(id, day(at), false, &[(id, 100)])
    };
    let clean = |id: &str, at| weighed(id, day(at), false, &[(id, 100)]);
    let gone = |all: &[Weighed]| {
        let old = too_old(all, day(400), 14);
        assert_eq!(old, over_limit(all, 0, 0));
        old
    };
    let once = [
        clean("a", 0),
        clean("b", 1),
        unclean("c", 2),
        unclean("d", 3),
        unclean("e", 4),
        unclean("f", 5),
    ];
    // Three of those that may be half written, as if there were no older one.
    assert_eq!(gone(&once), ["a", "c"]);
    let since = [clean("a", 0), unclean("b", 1), clean("c", 2)];
    assert_eq!(gone(&since), ["a", "b"]);
    // One that never ends in order.
    let never = [0, 1, 2, 3, 4].map(|at| unclean(["a", "b", "c", "d", "e"][at], at as u64));
    assert_eq!(gone(&never), ["a", "b"]);
    assert!(gone(&never[..3]).is_empty());
}

#[test]
fn the_limit_counts_what_is_shared_once() {
    let all = [
        weighed("d", day(3), false, &[("shared", 100), ("d", 10)]),
        weighed("b", day(1), false, &[("shared", 100), ("b", 10), ("b", 10)]),
        weighed("a", day(0), false, &[("shared", 100), ("old", 50)]),
        weighed("c", day(2), true, &[("old", 50), ("c", 10)]),
    ];
    // 100 shared, 50 old and 10 for each of three.
    assert!(over_limit(&all, 0, 180).is_empty());
    // `a` alone frees nothing: others use both of its pieces.
    assert_eq!(over_limit(&all, 0, 179), ["a", "b"]);
    assert_eq!(over_limit(&all, 10, 180), ["a", "b"]);
    // Neither the kept nor the newest go, however much is over.
    assert_eq!(over_limit(&all, 1000, 180), ["a", "b"]);
    let alone = [
        weighed("a", day(0), false, &[("x", 100)]),
        weighed("b", day(1), false, &[("x", 100)]),
        weighed("c", day(2), false, &[("y", 100)]),
    ];
    // The piece is only gone with the last that uses it.
    assert_eq!(over_limit(&alone, 0, 199), ["a", "b"]);
    assert!(over_limit(&[], 10, 0).is_empty());
}

#[test]
fn what_is_weighed_is_what_the_pieces_take() {
    let dir = tempfile::tempdir().unwrap();
    let world = World::at(dir.path());
    world.write("world/a", &noise(1, 2 * PIECE));
    let home = world.home();
    world.back_up(&home, day(0));
    let all = home.weigh().unwrap().unwrap();
    let bytes: u64 = all[0].pieces.iter().map(|(_, bytes)| bytes).sum();
    assert_eq!(bytes, 2 * (PIECE as u64 + 1));
}

/// Some backups of a server whose files come, change and go, so that their
/// pieces are shared by some of them. One is kept, two were made before a
/// restore. Returns their ids, the oldest first.
fn shared_pieces(world: &World, home: &Home, seed: u64) -> Vec<String> {
    world.write("world/level.dat", b"level");
    let cancel = CancellationToken::new();
    let progress = Progress {
        on: &|_, _| {},
        cancel: &cancel,
    };
    let mut ids = Vec::new();
    for number in 0..8u64 {
        let file = format!("world/r{}", number % 3);
        world.write(
            &file,
            &noise(seed + number, PIECE / 8 + 1000 * number as usize),
        );
        if number == 5 {
            fs::remove_file(world.path("world/r0")).unwrap();
        }
        let cause = match number {
            1 | 4 => Cause::BeforeRestore,
            _ => Cause::Manual,
        };
        let worlds = world::find(&world.server.dir, "world").unwrap();
        let made = home.back_up(&world.server, &worlds, cause, day(number), &progress);
        ids.push(made.unwrap().info.id);
    }
    home.keep_auto(&ids[3], true).unwrap();
    assert_eq!(home.look_at_all().unwrap(), 0);
    ids
}

/// All of them with their pieces, as a limit of the room has them: the last
/// from before a restore is kept.
fn reference(home: &Home, spared: &str) -> Vec<Weighed> {
    let mut all = home.weigh().unwrap().unwrap();
    for backup in &mut all {
        backup.kept |= backup.id == spared;
    }
    all
}

#[test]
fn a_limit_takes_the_same_however_the_pieces_are_counted() {
    let dir = tempfile::tempdir().unwrap();
    let world = World::at(dir.path());
    let home = world.home();
    let ids = shared_pieces(&world, &home, 500);
    let nothing = std::collections::HashSet::new();

    let all = reference(&home, &ids[4]);
    let weight = home.weight(&nothing, None).unwrap().unwrap();
    assert_eq!(weight.latest, Some(day(7)));
    let step = PIECE as u64 / 16;
    let mut most = 0;
    for limit in (0..40).map(|number| number * step) {
        for other in [0, 5000] {
            let gone = weight.over(other, limit);
            assert_eq!(gone, over_limit(&all, other, limit), "{limit}");
            most = most.max(gone.len());
        }
    }
    // The kept one, the last from before a restore and the newest stay.
    assert_eq!(most, 5);
    let of =
        |places: &[usize]| -> Vec<String> { places.iter().map(|at| ids[*at].clone()).collect() };
    assert_eq!(weight.over(0, 0), of(&[0, 1, 2, 5, 6]));

    // With some of them gone, and one more that is made then and has nothing new.
    let without: std::collections::HashSet<String> = [&ids[0], &ids[2]].map(String::clone).into();
    let mut rest = reference(&home, &ids[4]);
    rest.retain(|backup| !without.contains(&backup.id));
    let newest = rest.iter().find(|backup| backup.id == ids[7]).unwrap();
    rest.push(Weighed {
        id: String::new(),
        at: day(30),
        number: Some(newest.number.unwrap() + 1),
        kept: false,
        clean: true,
        looked: true,
        damaged: false,
        pieces: newest.pieces.clone(),
    });
    let weight = home.weight(&without, Some(day(30))).unwrap().unwrap();
    for limit in (0..40).map(|number| number * step) {
        assert_eq!(
            weight.over(0, limit),
            over_limit(&rest, 0, limit),
            "{limit}"
        );
    }
    assert_eq!(weight.over(0, 0), of(&[1, 5, 6, 7]));

    // And of two servers together.
    let other_dir = tempfile::tempdir().unwrap();
    let other_world = World::at(other_dir.path());
    let other_home = other_world.home();
    let other_ids = shared_pieces(&other_world, &other_home, 503);
    let both = [
        ("a".to_string(), reference(&home, &ids[4])),
        ("b".to_string(), reference(&other_home, &other_ids[4])),
    ];
    let weights = [&home, &other_home].map(|home| home.weight(&nothing, None).unwrap().unwrap());
    let weighed = [
        ("a".to_string(), weights[0].clone()),
        ("b".to_string(), weights[1].clone()),
    ];
    for limit in (0..80).map(|number| number * step) {
        let gone = mcsm_core::backup::keep::over_all(&weighed, 700, limit);
        let expected = mcsm_core::backup::keep::over_total(&both, 700, limit);
        assert_eq!(gone, expected, "{limit}");
    }
}

#[test]
fn nothing_is_weighed_while_a_list_cannot_be_read() {
    let dir = tempfile::tempdir().unwrap();
    let world = World::at(dir.path());
    let home = world.home();
    shared_pieces(&world, &home, 600);
    let nothing = std::collections::HashSet::new();
    assert!(home.weight(&nothing, None).unwrap().is_some());
    fs::write(dir.path().join("backups/auto/lists/other.json"), "{}").unwrap();
    assert!(home.weight(&nothing, None).unwrap().is_none());
    assert_eq!(home.weigh_readable().unwrap().len(), 8);
}

/// Prints how long a world of 2 GB takes.
///
///     cargo test -p mcsm-core --release --test backup_auto -- --ignored --nocapture
#[test]
#[ignore = "writes 5 GB"]
fn how_long_two_gigabytes_take() {
    const REGION: usize = 8 << 20;
    let dir = tempfile::tempdir().unwrap();
    let world = World::at(dir.path());
    let region = |number: u64| format!("world/region/r.{number}.0.mca");
    for number in 0..256 {
        world.write(&region(number), &noise(number, REGION));
    }
    let home = world.home();
    let cancel = CancellationToken::new();
    let progress = Progress {
        on: &|_, _| {},
        cancel: &cancel,
    };
    let mut hours = 0;
    let mut measure = |what: &str| {
        let worlds = world::find(&world.server.dir, "world").unwrap();
        let start = Instant::now();
        let at = day(0) + HOUR * hours;
        hours += 1;
        let made = home
            .back_up(&world.server, &worlds, Cause::Manual, at, &progress)
            .unwrap();
        println!(
            "{what}: {:.2?}, {:.1} MB new",
            start.elapsed(),
            made.info.new_bytes as f64 / f64::from(1 << 20)
        );
    };
    measure("first");
    measure("nothing changed");
    // 1 % of all, 4 KB at a time, in the regions somebody was in or everywhere.
    let change = |regions: u64, sectors: u64, seed: u64| {
        for number in 0..regions {
            let mut bytes = fs::read(world.path(&region(number))).unwrap();
            for sector in 0..sectors {
                let picks = noise(seed + number * 10_000 + sector, 8);
                let pick = u64::from_le_bytes(picks.try_into().unwrap());
                let at = pick as usize % (REGION / 4096) * 4096;
                bytes[at..at + 4096].copy_from_slice(&noise(pick, 4096));
            }
            world.write(&region(number), &bytes);
        }
    };
    change(13, 403, 1 << 40);
    measure("1 % changed, in 13 of 256 files");
    change(256, 20, 1 << 41);
    measure("1 % changed, in all files");
    let start = Instant::now();
    let id = home.auto_listing().unwrap().backups[0].id.clone();
    println!("listed: {:.2?}", start.elapsed());
    let start = Instant::now();
    let mut contents = home.auto_contents(&id).unwrap();
    for entry in 0..contents.entries().len() {
        contents.copy(entry, &mut std::io::sink()).unwrap();
    }
    println!("all read back: {:.2?}", start.elapsed());
    let start = Instant::now();
    home.sweep().unwrap();
    println!("swept: {:.2?}", start.elapsed());
}

/// Damages a piece that only the last backup uses, or its list.
#[test]
fn one_that_was_not_read_back_neither_goes_nor_lets_another_go() {
    for what in ["piece", "no piece", "list", "nothing"] {
        let dir = tempfile::tempdir().unwrap();
        let world = World::at(dir.path());
        let home = world.home();
        world.write("world/level.dat", &noise(1, PIECE));
        let first = world.back_up(&home, day(0)).info.id;
        let second = world.back_up(&home, day(1)).info.id;
        assert_eq!(home.look_at_all().unwrap(), 0);
        let before = piece_files(&home);
        world.write("world/level.dat", &noise(2, PIECE));
        let third = world.back_up(&home, day(2)).info.id;
        let now = piece_files(&home);
        let new = now.iter().find(|(name, _)| !before.contains_key(*name));
        let new = new.unwrap().1.clone();

        let of = |all: Vec<Weighed>| {
            let old = too_old(&all, day(400), 14);
            assert_eq!(old, over_limit(&all, 0, 0), "{what}");
            old
        };
        let weigh = || of(home.weigh().unwrap().unwrap());
        assert_eq!(weigh(), std::slice::from_ref(&first), "{what}");
        // What only that one takes counts as little, however it is counted.
        let taken = fs::read(before.values().next().unwrap()).unwrap().len() as u64;
        let weight = home.weight(&HashSet::new(), None).unwrap().unwrap();
        assert_eq!(weight.bytes, taken);
        let known = home.weight_known(&mut Known::default());
        assert_eq!(known.unwrap().unwrap(), weight);
        let list = list_file(&home, &third);
        let whole = fs::read(&list).unwrap();
        match what {
            "piece" => fs::write(&new, b"\0another").unwrap(),
            "no piece" => fs::remove_file(&new).unwrap(),
            "list" => fs::write(&list, &whole[..whole.len() - 1]).unwrap(),
            _ => {}
        }
        if what == "nothing" {
            assert_eq!(home.look_at_all().unwrap(), 0);
            assert_eq!(weigh(), [first, second]);
            // The note is of this very list, and one that is lost is no harm.
            let notes = home.dir().join("auto").join("looked.json");
            fs::write(&notes, "{").unwrap();
            assert!(weigh().is_empty());
            assert_eq!(home.look_at_all().unwrap(), 0);
            assert_eq!(weigh().len(), 2);
            forge(&list, "26.4.1", "26.4.2");
            assert_eq!(weigh().len(), 1);
            continue;
        }
        assert_eq!(home.look_at_all().unwrap(), 1);
        // In doubt nothing goes, however full it is.
        assert!(home.weigh().unwrap().is_none());
        assert!(home.weight(&HashSet::new(), None).unwrap().is_none());
        let known = home.weight_known(&mut Known::default());
        assert!(known.unwrap().is_none());
        fs::write(home.dir().join("auto/pieces/no list has this"), b"").unwrap();
        assert_eq!(home.sweep().unwrap(), 0);

        // Another one ends that. Of a damaged list nothing is left.
        let last = world.back_up(&home, day(3)).info.id;
        assert_eq!(home.look_at_all().unwrap(), 0);
        home.sweep().unwrap();
        assert_eq!(list.exists(), what != "list");
        let mut expected = vec![first, second];
        expected.extend((what != "list").then_some(third));
        assert_eq!(weigh(), expected, "{what}");
        assert_holds(&home, &last, &world.now(&["world"]));
    }
}

/// Writes what no backup has into the world, and backs it up.
fn back_up_new(world: &World, home: &Home, seed: u64, at: SystemTime) -> String {
    world.write("world/level.dat", &noise(seed, PIECE));
    world.back_up(home, at).info.id
}

/// Whatever the clock says, only one that was made after a damaged list was found ends
/// the doubt, and any one that was does.
#[test]
fn no_clock_tells_that_a_backup_came_after_a_damaged_one() {
    for (good, damaged, next) in [(5, 1, 0), (5, 1, 9), (1, 5, 0), (1, 5, 9)] {
        let dir = tempfile::tempdir().unwrap();
        let world = World::at(dir.path());
        let home = world.home();
        let good = back_up_new(&world, &home, 1, day(good));
        assert_eq!(home.look_at_all().unwrap(), 0);
        let before = piece_files(&home);
        let damaged = back_up_new(&world, &home, 2, day(damaged));
        let list = list_file(&home, &damaged);
        fs::write(&list, "{").unwrap();
        assert_eq!(home.look_at_all().unwrap(), 1);
        let there = piece_files(&home);
        assert!(there.len() > before.len());
        assert_eq!(home.sweep().unwrap(), 0);
        assert_eq!((piece_files(&home), list.exists()), (there, true));

        let next = back_up_new(&world, &home, 3, day(next));
        // Not before it was read back.
        assert_eq!(home.sweep().unwrap(), 0);
        assert!(list.exists());
        assert_eq!(home.look_at_all().unwrap(), 0);
        assert!(home.sweep().unwrap() > 0);
        let left = home.auto_listing().unwrap();
        let left: HashSet<String> = left.backups.into_iter().map(|one| one.id).collect();
        assert_eq!(left, [good, next].into());
        assert!(!list.exists());
    }
}

/// The good one is asked for when something is to go, not when it was found good.
#[test]
fn a_good_one_that_is_gone_or_damaged_by_then_ends_no_doubt() {
    for is_deleted in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let world = World::at(dir.path());
        let home = world.home();
        back_up_new(&world, &home, 1, day(0));
        assert_eq!(home.look_at_all().unwrap(), 0);
        let damaged = back_up_new(&world, &home, 2, day(1));
        let list = list_file(&home, &damaged);
        fs::write(&list, "{").unwrap();
        assert_eq!(home.look_at_all().unwrap(), 1);
        let good = back_up_new(&world, &home, 3, day(2));
        assert_eq!(home.look_at_all().unwrap(), 0);
        match is_deleted {
            true => home.delete_auto(&good).unwrap(),
            false => forge(&list_file(&home, &good), "26.4.1", "26.4.2"),
        }
        let there = piece_files(&home);
        assert_eq!(home.sweep().unwrap(), 0);
        assert_eq!((piece_files(&home), list.exists()), (there, true));
    }
}

/// What was chosen to go before that was known stays all the same.
#[test]
fn nothing_that_was_chosen_goes_once_something_is_in_doubt_or_unreadable() {
    for what in ["doubt", "unreadable", "nothing"] {
        let dir = tempfile::tempdir().unwrap();
        let world = World::at(dir.path());
        let home = world.home();
        let old = back_up_new(&world, &home, 1, day(0));
        back_up_new(&world, &home, 2, day(1));
        assert_eq!(home.look_at_all().unwrap(), 0);
        if what == "unreadable" {
            // Of a version that this one does not know: it is no damaged one.
            fs::write(home.dir().join("auto/lists/what is it"), "").unwrap();
        }
        if what == "doubt" {
            let before = piece_files(&home);
            back_up_new(&world, &home, 3, day(2));
            let there = piece_files(&home);
            let new = there.iter().find(|(name, _)| !before.contains_key(*name));
            fs::write(new.unwrap().1, b"\0another").unwrap();
            assert_eq!(home.look_at_all().unwrap(), 1);
            // As if one were whole still.
            let last = back_up_new(&world, &home, 4, day(3));
            assert_eq!(home.look_at_all().unwrap(), 0);
            assert!(list_file(&home, &last).exists());
        }
        let mut known = Known::default();
        let all = home.weigh_readable_known(&mut known).unwrap();
        assert!(too_old(&all, day(400), 14).contains(&old));
        let gone = home.delete_auto_known(&mut known, &old);
        assert_eq!(gone.is_ok(), what == "nothing", "{what}: {gone:?}");
        assert_eq!(list_file(&home, &old).exists(), what != "nothing");
    }
}

/// One piece that all have in common is damaged: the history is not lost for that.
#[test]
fn a_piece_that_many_share_takes_none_of_them_along() {
    let dir = tempfile::tempdir().unwrap();
    let world = World::at(dir.path());
    let home = world.home();
    world.write("world/level.dat", b"level");
    world.write("world/region/r.0.0.mca", &noise(9, PIECE));
    let shared = world.back_up(&home, day(0)).info.id;
    let piece = piece_files(&home).into_values();
    let piece = piece.max_by_key(|path| fs::metadata(path).unwrap().len());
    let mut all = vec![shared];
    all.extend((1..5).map(|number| back_up_new(&world, &home, number, day(number))));
    assert_eq!(home.look_at_all().unwrap(), 0);
    let mut holds = Vec::new();
    for id in &all {
        holds.push(all_of(&mut *home.auto_contents(id).unwrap()).unwrap());
    }
    fs::write(piece.unwrap(), b"\0another").unwrap();
    // Those that were looked at are asked again once one is found.
    let last = back_up_new(&world, &home, 7, day(6));
    fs::remove_file(home.dir().join("auto/looked.json")).unwrap();
    assert_eq!(home.look_at_all().unwrap(), 6);
    let next = back_up_new(&world, &home, 8, day(7));
    assert_eq!(home.look_at_all().unwrap(), 0);
    home.sweep().unwrap();
    assert_eq!(home.auto_listing().unwrap().backups.len(), 7);
    for (id, expected) in all.iter().zip(&holds) {
        assert_holds(&home, id, expected);
    }
    // None of them is a reason that another goes, but each may go for the good one.
    let weighed = home.weigh().unwrap().unwrap();
    all.push(last);
    assert_eq!(over_limit(&weighed, 0, 0), all);
    let without: Vec<Weighed> = weighed.into_iter().filter(|one| one.id != next).collect();
    assert!(over_limit(&without, 0, 0).is_empty() && too_old(&without, day(400), 1).is_empty());
}

#[test]
fn a_damaged_one_that_is_deleted_by_hand_is_in_doubt_no_more() {
    for by_hand in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let world = World::at(dir.path());
        let home = world.home();
        back_up_new(&world, &home, 1, day(0));
        let before = piece_files(&home);
        let damaged = back_up_new(&world, &home, 2, day(1));
        let there = piece_files(&home);
        let new = there.iter().find(|(name, _)| !before.contains_key(*name));
        fs::write(new.unwrap().1, b"\0another").unwrap();
        assert_eq!(home.look_at_all().unwrap(), 1);
        match by_hand {
            true => home.delete_auto(&damaged).unwrap(),
            // Nobody knows why.
            false => fs::remove_file(list_file(&home, &damaged)).unwrap(),
        }
        home.sweep().unwrap();
        let expected = if by_hand { before } else { there };
        assert_eq!(piece_files(&home), expected);
    }
}

/// What one that was not read back yet has in common with an older one stays with that.
#[test]
fn deleting_an_older_one_frees_nothing_that_one_not_read_back_uses() {
    let dir = tempfile::tempdir().unwrap();
    let world = World::at(dir.path());
    let home = world.home();
    let make = |seed, number| {
        world.write("world/level.dat", &noise(seed, PIECE));
        world.back_up(&home, day(number)).info.id
    };
    let first = make(1, 0);
    make(2, 1);
    assert_eq!(home.look_at_all().unwrap(), 0);
    let weigh = || {
        let weight = home.weight(&HashSet::new(), None).unwrap().unwrap();
        let known = home.weight_known(&mut Known::default());
        assert_eq!(known.unwrap().unwrap(), weight);
        let [one] = &weight.may_go[..] else {
            panic!("{weight:?}");
        };
        assert_eq!(one.id, first);
        one.frees
    };
    assert!(weigh() > PIECE as u64);
    make(1, 2);
    assert_eq!(weigh(), 0);
}

/// The world as it was before a backup was put back is only in the last one
/// from before a restore: it stays however old it is, like the newest.
#[test]
fn the_last_one_from_before_a_restore_is_never_too_old() {
    let dir = tempfile::tempdir().unwrap();
    let world = World::at(dir.path());
    let home = world.home();
    world.write("world/level.dat", b"level");
    let worlds = world::find(&world.server.dir, "world").unwrap();
    let cancel = CancellationToken::new();
    let progress = Progress {
        on: &|_, _| {},
        cancel: &cancel,
    };
    let make = |cause: Cause, at: SystemTime| {
        let made = home.back_up(&world.server, &worlds, cause, at, &progress);
        made.unwrap().info.id
    };
    let first = make(Cause::Manual, day(0));
    let before = make(Cause::BeforeRestore, day(1));
    let last_before = make(Cause::BeforeRestore, day(2));
    let newest = make(Cause::Manual, day(40));

    // None of them is a reason that another goes before it was looked at.
    assert!(too_old(&home.weigh_readable().unwrap(), day(41), 7).is_empty());
    assert_eq!(home.look_at_all().unwrap(), 0);
    let old = too_old(&home.weigh_readable().unwrap(), day(41), 7);
    assert_eq!(old, [first, before]);
    let weighed = home.weigh_readable().unwrap();
    let kept = |id: &String| weighed.iter().find(|one| one.id == *id).unwrap().kept;
    assert!(kept(&last_before));
    assert!(!kept(&newest));
}
