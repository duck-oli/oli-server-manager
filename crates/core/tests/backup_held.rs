//! The folders of the automatic backups stay the plain folders they are while
//! something is written or deleted in them: through a link that took their
//! place, that would happen somewhere else.

// Not all of it is for this test.
#[allow(dead_code)]
mod backup;

use std::fs;
use std::path::PathBuf;
use std::sync::Mutex;

use mcsm_core::backup::moment::{self, Moment};

use backup::{PIECE, World, day, noise};

/// The folder `auto` of the backups that are watched.
static AUTO: Mutex<Option<PathBuf>> = Mutex::new(None);
/// At each moment, the folders that could be taken away.
static LOOSE: Mutex<Vec<(Moment, Vec<String>)>> = Mutex::new(Vec::new());

/// Tries to give each of the folders another name, as whoever puts a link in
/// its place has to, and gives it back the one it had.
fn try_to_move(reached: Moment) {
    let Some(auto) = AUTO.lock().unwrap().clone() else {
        return;
    };
    let pieces = auto.join("pieces");
    let shards = fs::read_dir(&pieces).into_iter().flatten().flatten();
    let mut folders = vec![auto.clone(), auto.join("lists"), pieces.clone()];
    folders.extend(shards.map(|entry| entry.path()));
    let mut loose = Vec::new();
    // Those inside first: one that is away takes them along.
    for folder in folders.iter().rev() {
        let aside = folder.with_extension("aside");
        if fs::rename(folder, &aside).is_ok() {
            fs::rename(&aside, folder).unwrap();
            let name = folder.strip_prefix(&auto).unwrap();
            loose.push(name.to_string_lossy().replace('\\', "/"));
        }
    }
    LOOSE.lock().unwrap().push((reached, loose));
}

#[test]
fn the_folders_of_the_automatic_backups_are_held_while_they_are_changed() {
    moment::watch(try_to_move);
    let dir = tempfile::tempdir().unwrap();
    let world = World::at(dir.path());
    let home = world.home();
    world.write("world/level.dat", &noise(1, 3 * PIECE));
    let first = world.back_up(&home, day(0)).info.id;
    world.write("world/level.dat", &noise(2, 3 * PIECE));
    world.back_up(&home, day(1));

    *AUTO.lock().unwrap() = Some(home.dir().join("auto"));
    world.write("world/level.dat", &noise(3, 3 * PIECE));
    world.back_up(&home, day(2));
    home.delete_auto(&first).unwrap();
    assert!(home.sweep().unwrap() > 0);
    *AUTO.lock().unwrap() = None;

    let seen = std::mem::take(&mut *LOOSE.lock().unwrap());
    let at = |moment: Moment| seen.iter().filter(move |(at, _)| *at == moment);
    let fixed = ["", "lists", "pieces"];
    for (moment, loose) in &seen {
        for folder in fixed {
            assert!(
                !loose.iter().any(|name| name == folder),
                "{moment:?}: {loose:?}"
            );
        }
    }
    // While pieces go, so is the folder they are in.
    assert_eq!(at(Moment::PieceDeleted).count(), 3);
    for (_, loose) in at(Moment::PieceDeleted) {
        let shards = fs::read_dir(home.dir().join("auto/pieces"))
            .unwrap()
            .count();
        assert_eq!(loose.len(), shards - 1, "{loose:?}");
    }
    assert!(at(Moment::ListUnnamed).count() == 1 && at(Moment::PieceUnnamed).count() == 3);
}
