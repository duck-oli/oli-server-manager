//! Backups of other versions of the app. The folders in `fixtures/backups` were made
//! by those versions themselves.

// Not all of it is for this test.
#[allow(dead_code)]
mod backup;

use std::fs;
use std::path::Path;
use std::time::{Duration, UNIX_EPOCH};

use mcsm_core::backup::place::Home;
use mcsm_core::backup::{Cause, PieceId};
use mcsm_core::model::ServerKind;
use serde::Deserialize;
use sha2::{Digest, Sha256};

use backup::{HOUR, World, all_of, assert_holds, day, set_times, unnoticed};

fn copied(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let to = to.join(entry.file_name());
        match entry.file_type().unwrap().is_dir() {
            true => copied(&entry.path(), &to),
            false => _ = fs::copy(entry.path(), to).unwrap(),
        }
    }
}

fn region() -> Vec<u8> {
    (0..600_000u32).map(|at| (at / 4096) as u8).collect()
}

fn put(world: &World, path: &str, bytes: &[u8], seconds: u64) {
    world.write(path, bytes);
    let time = UNIX_EPOCH + Duration::from_secs(1_700_000_000 + seconds);
    set_times(&world.path(path), time, time);
}

#[test]
fn backups_of_earlier_versions_are_read_and_no_file_is_taken_over_from_them() {
    for version in ["v1.1.0", "v1.2.1"] {
        let dir = tempfile::tempdir().unwrap();
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/backups");
        copied(&fixtures.join(version), &dir.path().join("backups"));
        let world = World::at(dir.path());
        put(&world, "world/level.dat", b"second", 4);
        put(&world, "world/region/r.0.0.mca", &region(), 2);
        put(&world, "world/empty", b"", 3);
        let home = Home::open(&dir.path().join("backups"), "a").unwrap();
        let listing = home.auto_listing().unwrap();
        assert_eq!(listing.unreadable, 0, "{version}");
        let [last, first] = &listing.backups[..] else {
            panic!("{version}: {listing:?}");
        };
        assert_holds(&home, &last.id, &world.now(&["world"]));
        let held = all_of(&mut *home.auto_contents(&first.id).unwrap()).unwrap();
        assert_eq!(held["world/level.dat"].as_ref().unwrap().0, b"first");

        // They say nothing of what they do not know, so all is read once.
        let level = world.path("world/level.dat");
        unnoticed(&level, || fs::write(&level, b"change").unwrap());
        let made = world.back_up(&home, day(0) + 2 * HOUR);
        assert_holds(&home, &made.info.id, &world.now(&["world"]));
        // None of them was read back until now, and only the last one is.
        let looked = |home: &Home| {
            let all = home.weigh_readable().unwrap();
            all.iter().filter(|one| one.looked).count()
        };
        assert_eq!(looked(&home), 0, "{version}");
        assert_eq!(home.look_at_all().unwrap(), 0, "{version}");
        assert_eq!(looked(&home), 1, "{version}");
    }
}

/// The list of a backup as 1.2.1 has it: word for word what it reads one with.
mod of_1_2_1 {
    use super::*;

    #[derive(Deserialize)]
    #[allow(dead_code)]
    pub struct List {
        pub schema: u32,
        pub at: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub number: Option<u64>,
        pub cause: Cause,
        pub kind: ServerKind,
        pub game: String,
        pub level_name: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        pub unclean: bool,
        pub worlds: Vec<String>,
        pub all_read: u64,
        pub new_bytes: u64,
        pub dirs: Vec<String>,
        pub files: Vec<Listed>,
        #[serde(skip)]
        pub hash: String,
    }

    #[derive(Clone, Deserialize)]
    #[allow(dead_code)]
    pub struct Listed {
        pub path: String,
        pub size: u64,
        pub modified: u64,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        pub recent: bool,
        pub pieces: Vec<PieceId>,
    }

    const START: &[u8] = br#"{"sha256":""#;
    const MIDDLE: &[u8] = br#"","list":"#;
    const END: &[u8] = b"}";

    pub fn from_bytes(bytes: &[u8]) -> Option<List> {
        let (hash, rest) = bytes.strip_prefix(START)?.split_at_checked(64)?;
        let body = rest.strip_prefix(MIDDLE)?.strip_suffix(END)?;
        let is: String = Sha256::digest(body)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        if is.as_bytes() != hash {
            return None;
        }
        serde_json::from_slice(body).ok()
    }
}

#[test]
fn a_list_of_this_version_is_one_for_1_2_1_too() {
    let dir = tempfile::tempdir().unwrap();
    let world = World::at(dir.path());
    put(&world, "world/level.dat", b"level", 1);
    put(&world, "world/region/r.0.0.mca", &region(), 2);
    let home = world.home();
    let id = world.back_up(&home, day(0)).info.id;
    assert_eq!(home.look_at_all().unwrap(), 0);

    let auto = home.dir().join("auto");
    let bytes = fs::read(auto.join("lists").join(format!("{id}.json"))).unwrap();
    let text = String::from_utf8_lossy(&bytes);
    for mark in ["drive", "number", "changed"] {
        assert!(text.contains(&format!("\"{mark}\":")), "{mark}");
    }
    let list = of_1_2_1::from_bytes(&bytes).unwrap();
    assert_eq!((list.schema, list.files.len()), (1, 2));
    for file in &list.files {
        let content = fs::read(world.path(&file.path)).unwrap();
        let pieces: Vec<PieceId> = content.chunks(backup::PIECE).map(PieceId::of).collect();
        assert!(pieces == file.pieces && file.size == content.len() as u64);
    }
    // It takes whatever is in this folder for a list.
    let lists = fs::read_dir(auto.join("lists")).unwrap();
    assert_eq!(lists.count(), 1);
}
