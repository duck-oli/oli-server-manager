//! The store gets smaller: what nothing uses any more goes, a month after it
//! was last used.

use std::fs::{self, OpenOptions};
use std::os::windows::fs::{FileTimesExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, SystemTime};

use mcsm_launcher::fit::{Had, fit, plan, take_away, tidy};
use mcsm_launcher::own::{self, Change, New, Turn};
use mcsm_launcher::paths::Paths;
use mcsm_link::{Pack, Place};
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;

use super::{NAME, World, hex, jar, job, pack, sha};

const NOT_THERE: &str = r"\\?\Volume{00000000-0000-0000-0000-000000000000}\games\two";
const DAY: Duration = Duration::from_secs(24 * 60 * 60);
const MANAGER: [u8; 32] = {
    let mut manager = [7; 32];
    manager[0] = 0xab;
    manager[1] = 0xcd;
    manager[2] = 0x12;
    manager[3] = 0x34;
    manager
};

fn paths(world: &World) -> Paths {
    let dir = world.dir.path();
    Paths {
        state: dir.join("state"),
        games: dir.join("games"),
        cache: dir.join("cache"),
        ..Paths::under(dir)
    }
}

fn store(world: &World) -> PathBuf {
    world.dir.path().join("cache").join("files")
}

fn name(bytes: &[u8]) -> String {
    hex(&sha(bytes))
}

/// A file of the store.
fn stored(world: &World, bytes: &[u8]) -> PathBuf {
    let file = store(world).join(name(bytes));
    fs::create_dir_all(store(world)).unwrap();
    fs::write(&file, bytes).unwrap();
    file
}

/// As if it had been there for so long.
fn age(file: &Path, days: u32) {
    let then = SystemTime::now() - DAY * days;
    let open = OpenOptions::new().write(true).open(file).unwrap();
    let times = fs::FileTimes::new().set_modified(then).set_created(then);
    open.set_times(times).unwrap();
}

/// Without what was written down of when the files were used.
fn forget_uses(world: &World) {
    let _ = fs::remove_dir_all(world.dir.path().join("cache").join("used"));
}

async fn run(world: &World, had: Had, after: u32) {
    let now = SystemTime::now() + DAY * after;
    tidy(&paths(world), had, || false, now).await;
}

fn kept(ids: &[&str]) -> Had {
    Had {
        kept: ids.iter().map(|id| (MANAGER, id.to_string())).collect(),
        folders: Vec::new(),
    }
}

/// The list of a server as it is kept.
fn keep_list(world: &World, id: &str, list: &Pack) {
    let folder = world.dir.path().join("state").join("lists");
    fs::create_dir_all(&folder).unwrap();
    let host: String = MANAGER.iter().map(|byte| format!("{byte:02x}")).collect();
    let mut bytes = format!("{host} {id}\n").into_bytes();
    bytes.extend_from_slice(&list.frame().unwrap()[4..]);
    fs::write(folder.join(format!("abcd1234-{id}.json")), bytes).unwrap();
}

#[tokio::test]
async fn what_nothing_uses_goes_a_month_after_it_came() {
    let world = World::new();
    let (old, young) = (stored(&world, b"old"), stored(&world, b"young"));
    age(&old, 31);
    age(&young, 29);

    run(&world, Had::default(), 0).await;

    assert!(!old.exists());
    assert!(young.exists());
}

#[tokio::test]
async fn what_the_folder_of_a_game_has_stays_however_old() {
    let world = World::new();
    let list = pack(vec![world.modrinth(Place::Mod, "a.jar", b"mod a")]);
    world.fit(&list).await.unwrap();
    let file = store(&world).join(name(b"mod a"));
    forget_uses(&world);
    age(&file, 100);

    run(&world, Had::default(), 0).await;

    assert!(file.exists());
    // The folder is gone, and so is what used it.
    fs::remove_dir_all(world.folder()).unwrap();
    forget_uses(&world);
    age(&file, 100);
    run(&world, Had::default(), 0).await;
    assert!(!file.exists());
}

#[tokio::test]
async fn what_a_list_names_stays_while_its_server_is_kept() {
    let world = World::new();
    let file = stored(&world, b"mod a");
    age(&file, 100);
    let list = pack(vec![world.modrinth(Place::Mod, "a.jar", b"mod a")]);
    keep_list(&world, "two", &list);

    run(&world, kept(&["two"]), 0).await;
    assert!(file.exists());

    // Taken out, it can be put back as long as its game folder is there.
    forget_uses(&world);
    age(&file, 100);
    let folder = world.dir.path().join("games").join("abcd1234-two");
    fs::create_dir_all(&folder).unwrap();
    run(&world, Had::default(), 0).await;
    assert!(file.exists());

    forget_uses(&world);
    age(&file, 100);
    fs::remove_dir(&folder).unwrap();
    run(&world, Had::default(), 0).await;
    assert!(!file.exists());
}

#[tokio::test]
async fn a_folder_the_friend_chose_counts_as_the_folder_of_its_server() {
    let world = World::new();
    let file = stored(&world, b"mod a");
    let list = pack(vec![world.modrinth(Place::Mod, "a.jar", b"mod a")]);
    keep_list(&world, "two", &list);
    age(&file, 100);
    let chosen = Had {
        kept: Vec::new(),
        // On a drive that is not there now.
        folders: vec![(MANAGER, "two".to_string(), NOT_THERE.into())],
    };

    run(&world, chosen.clone(), 0).await;
    assert!(file.exists());

    // Gone from a drive that is there, it uses nothing any more.
    forget_uses(&world);
    age(&file, 100);
    let folder = world.dir.path().join("chosen");
    let gone = Had {
        folders: vec![(MANAGER, "two".to_string(), folder)],
        ..chosen
    };
    run(&world, gone, 0).await;
    assert!(!file.exists());
}

#[tokio::test]
async fn a_month_counts_from_when_it_was_laid_into_a_folder() {
    let world = World::new();
    let file = stored(&world, b"mod a");
    age(&file, 100);
    let list = pack(vec![world.modrinth(Place::Mod, "a.jar", b"mod a")]);
    world.fit(&list).await.unwrap();
    assert!(world.asked().is_empty(), "it was there");
    // Nothing uses it from here on.
    take_away(&world.game(), |folder| {
        fs::remove_dir_all(folder).unwrap();
        Ok(())
    })
    .await
    .unwrap();
    age(&file, 100);

    run(&world, Had::default(), 29).await;
    assert!(file.exists());

    run(&world, Had::default(), 31).await;
    assert!(!file.exists());
}

#[tokio::test]
async fn a_month_counts_from_the_last_look_that_found_it_used() {
    let world = World::new();
    let file = stored(&world, b"mod a");
    let list = pack(vec![world.modrinth(Place::Mod, "a.jar", b"mod a")]);
    keep_list(&world, "two", &list);
    age(&file, 100);

    run(&world, kept(&["two"]), 0).await;
    // The server is gone, and its list with it.
    fs::remove_dir_all(world.dir.path().join("state").join("lists")).unwrap();
    run(&world, Had::default(), 29).await;
    assert!(file.exists());

    run(&world, Had::default(), 31).await;
    assert!(!file.exists());
}

#[tokio::test]
async fn what_broke_off_goes_after_a_week() {
    let world = World::new();
    let endings = [".coming", ".taken", ".part"];
    let mut files = Vec::new();
    for (days, at) in [(6, "young"), (8, "old")] {
        for ending in endings {
            let file = stored(&world, format!("{at}{ending}").as_bytes());
            let broken = file.with_extension(&ending[1..]);
            fs::rename(&file, &broken).unwrap();
            age(&broken, days);
            files.push((broken, days));
        }
    }

    run(&world, Had::default(), 0).await;

    for (file, days) in files {
        assert_eq!(file.exists(), days < 7, "{}", file.display());
    }
}

#[tokio::test]
async fn only_what_the_store_names_goes_and_nothing_that_is_held() {
    let world = World::new();
    let cache = world.dir.path().join("cache");
    fs::create_dir_all(store(&world)).unwrap();
    let outside = cache.join(name(b"outside"));
    fs::write(&outside, b"x").unwrap();
    age(&outside, 100);
    let mut others = vec![outside];
    let strange = [
        "readme.txt".to_string(),
        format!("{}.bak", name(b"a")),
        format!("{}0", name(b"b")),
        name(b"c").to_uppercase(),
    ];
    for other in strange {
        let file = store(&world).join(other);
        fs::write(&file, b"x").unwrap();
        age(&file, 100);
        others.push(file);
    }
    // A link under a name of the store's.
    let target = world.dir.path().join("theirs");
    fs::create_dir(&target).unwrap();
    fs::write(target.join("kept.txt"), b"x").unwrap();
    let link = store(&world).join(name(b"link"));
    super::junction(&link, &target);
    others.push(target.join("kept.txt"));
    let read_only = stored(&world, b"read only");
    age(&read_only, 100);
    let mut rights = fs::metadata(&read_only).unwrap().permissions();
    rights.set_readonly(true);
    fs::set_permissions(&read_only, rights.clone()).unwrap();
    let in_use = stored(&world, b"in use");
    age(&in_use, 100);
    let held = OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&in_use)
        .unwrap();
    let goes = stored(&world, b"goes");
    age(&goes, 100);

    run(&world, Had::default(), 0).await;
    drop(held);

    for file in others.iter().chain([&read_only, &in_use, &link]) {
        assert!(file.exists(), "{}", file.display());
    }
    assert!(!goes.exists());
    // What could not be removed is tried the next time.
    run(&world, Had::default(), 0).await;
    assert!(!in_use.exists());
    #[expect(clippy::permissions_set_readonly_false, reason = "for Windows alone")]
    rights.set_readonly(false);
    fs::set_permissions(&read_only, rights).unwrap();
}

#[tokio::test]
async fn nothing_goes_while_the_launcher_is_busy_with_a_game() {
    let world = World::new();
    let (one, two) = (stored(&world, b"one"), stored(&world, b"two"));
    age(&one, 100);
    age(&two, 100);

    tidy(&paths(&world), Had::default(), || true, SystemTime::now()).await;
    assert!(one.exists() && two.exists());

    // One that is begun while the store is looked through stops it.
    let asked = Arc::new(AtomicUsize::new(0));
    let count = asked.clone();
    let busy = move || count.fetch_add(1, Ordering::SeqCst) > 1;
    tidy(&paths(&world), Had::default(), busy, SystemTime::now()).await;
    let left = [&one, &two].iter().filter(|file| file.exists()).count();
    assert_eq!(left, 1);
}

#[tokio::test]
async fn nothing_goes_while_files_are_fitted() {
    let world = World::new();
    let old = stored(&world, b"old");
    age(&old, 100);
    let list = pack(vec![world.modrinth(Place::Mod, "a.jar", b"mod a")]);
    let hold = Arc::new(Semaphore::new(0));
    *world.fake.hold.lock().unwrap() = Some(hold.clone());
    let game = world.game();
    let planned = plan(&game, &list, &CancellationToken::new()).await.unwrap();
    let under_way = tokio::spawn(async move { fit(&game, &list, planned, &job()).await });
    while world.asked().is_empty() {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    run(&world, Had::default(), 0).await;
    assert!(old.exists());

    hold.add_permits(1);
    under_way.await.unwrap().unwrap();
    run(&world, Had::default(), 0).await;
    assert!(!old.exists());
}

#[tokio::test]
async fn where_what_is_used_cannot_be_told_nothing_goes() {
    let world = World::new();
    let list = pack(vec![world.modrinth(Place::Mod, "a.jar", b"mod a")]);
    world.fit(&list).await.unwrap();
    keep_list(&world, "two", &list);
    let old = stored(&world, b"old");
    age(&old, 100);
    let record = world.dir.path().join(format!("state/fit/{NAME}.json"));
    let listed = world.dir.path().join("state/lists/abcd1234-two.json");
    for file in [record, listed] {
        let held = OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&file)
            .unwrap();

        run(&world, Had::default(), 0).await;

        drop(held);
        assert!(old.exists(), "{}", file.display());
    }
}

#[tokio::test]
async fn what_was_written_down_of_a_file_goes_with_it() {
    let world = World::new();
    let list = pack(vec![world.modrinth(Place::Mod, "a.jar", b"mod a")]);
    world.fit(&list).await.unwrap();
    let note = world
        .dir
        .path()
        .join("cache")
        .join("used")
        .join(name(b"mod a"));
    assert!(note.exists(), "it was laid");
    fs::remove_file(store(&world).join(name(b"mod a"))).unwrap();

    run(&world, Had::default(), 0).await;

    assert!(!note.exists());
}

#[tokio::test]
async fn nothing_is_looked_at_or_removed_through_a_link_in_place_of_the_notes() {
    let world = World::new();
    let theirs = world.dir.path().join("theirs");
    fs::create_dir(&theirs).unwrap();
    let file = theirs.join(name(b"theirs"));
    fs::write(&file, b"x").unwrap();
    fs::create_dir_all(world.dir.path().join("cache")).unwrap();
    super::junction(&world.dir.path().join("cache").join("used"), &theirs);
    let list = pack(vec![world.modrinth(Place::Mod, "a.jar", b"mod a")]);

    world.fit(&list).await.unwrap();
    run(&world, Had::default(), 0).await;

    assert!(file.exists());
    assert_eq!(
        fs::read_dir(&theirs).unwrap().count(),
        1,
        "nothing is noted"
    );
}

#[tokio::test]
async fn a_note_that_is_a_link_is_left_and_not_read_through() {
    let world = World::new();
    let file = stored(&world, b"old");
    age(&file, 100);
    let fresh = world.dir.path().join("fresh");
    fs::create_dir(&fresh).unwrap();
    let notes = world.dir.path().join("cache").join("used");
    fs::create_dir_all(&notes).unwrap();
    let note = notes.join(name(b"old"));
    super::junction(&note, &fresh);

    run(&world, Had::default(), 0).await;

    assert!(!file.exists());
    assert!(note.exists() && fresh.exists());
}

#[tokio::test]
async fn a_record_or_a_list_that_cannot_be_read_as_one_ends_the_look() {
    let world = World::new();
    let old = stored(&world, b"old");
    let folder = world.dir.path().join("state");
    let long_list = vec![b'x'; 5 << 20];
    let long_record = vec![b' '; 17 << 20];
    for (at, bytes) in [
        ("fit/abcd1234-two.json", &b"{ torn"[..]),
        // Of a newer launcher.
        ("fit/abcd1234-two.json", br#"{"schema":99}"#),
        ("fit/abcd1234-two.json", &long_record),
        ("lists/abcd1234-two.json", b"no line of whose it is"),
        ("lists/abcd1234-two.json", b"ab two\nnot a list"),
        ("lists/abcd1234-two.json", &long_list),
    ] {
        let file = folder.join(at);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, bytes).unwrap();
        age(&old, 100);

        run(&world, Had::default(), 0).await;

        let start = String::from_utf8_lossy(&bytes[..bytes.len().min(20)]).into_owned();
        assert!(old.exists(), "{at}: {start}");
        fs::remove_file(file).unwrap();
    }
    run(&world, Had::default(), 0).await;
    assert!(!old.exists());
}

#[tokio::test]
async fn a_file_that_has_another_name_on_the_disk_is_in_use() {
    let world = World::new();
    let file = stored(&world, b"linked");
    age(&file, 100);
    let in_a_game = world.dir.path().join("in-a-game.zip");
    fs::hard_link(&file, &in_a_game).unwrap();

    run(&world, Had::default(), 0).await;
    assert!(file.exists());

    // A month from the last time it was so.
    fs::remove_file(&in_a_game).unwrap();
    run(&world, Had::default(), 29).await;
    assert!(file.exists());
    run(&world, Had::default(), 31).await;
    assert!(!file.exists());
}

/// Neither what the friend put in, nor what a change is taken back by, is of the store.
#[tokio::test]
async fn what_the_friend_has_of_their_own_stays_and_can_be_taken_back() {
    let world = World::new();
    let list = pack(vec![world.modrinth(Place::Mod, "a.jar", b"mod a")]);
    world.fit(&list).await.unwrap();
    let base = ("1.21.1".to_string(), None);
    let bin = world.dir.path().join("own-bin");
    fs::create_dir_all(&bin).unwrap();
    let to_bin = |file: &Path| {
        fs::rename(file, bin.join(file.file_name().unwrap())).unwrap();
        Ok(())
    };
    let does = |change| {
        own::change(
            &world.game(),
            Some(&base),
            None,
            change,
            Turn::Ours,
            &to_bin,
        )
        .unwrap()
    };
    let new = |name: &str, text: &str| {
        let file = world.dir.path().join(name);
        fs::write(&file, jar("mine", text)).unwrap();
        New {
            file,
            name: name.to_string(),
            known: None,
            along: false,
        }
    };
    does(Change::Put(Place::Mod, vec![new("old.jar", "1")]));
    let done = does(Change::Put(Place::Mod, vec![new("new.jar", "2")]));
    let mods = world.folder().join("mods");
    assert!(mods.join("new.jar").exists() && !mods.join("old.jar").exists());

    run(&world, Had::default(), 400).await;

    assert!(mods.join("new.jar").exists());
    let file = store(&world).join(name(b"mod a"));
    assert!(file.exists() && mods.join("a.jar").exists());
    let back = does(Change::Back(done.undo.unwrap()));
    assert!(back.refused.is_empty(), "{:?}", back.refused);
    assert_eq!(fs::read(mods.join("old.jar")).unwrap(), jar("mine", "1"));
}
