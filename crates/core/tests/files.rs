//! The server folder, looked at and changed through `ServerFiles`.
//!
//! What needs a Recycle Bin that fails, or one that is not the real one, is
//! tested in `src/files.rs`. Here only `trash_and_undo` uses the real bin.

use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use mcsm_core::files::{
    EntryKind, FileEntry, Guard, Imported, LockReason, MAX_TEXT_BYTES, OnConflict, RelPath,
    ServerFiles, TextEncoding, check_syntax,
};
use mcsm_core::model::{JavaChoice, LaunchSpec, Server, ServerConfig, ServerKind};
use mcsm_core::{Error, Result};
use tempfile::TempDir;

fn server() -> (TempDir, Server) {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("server");
    std::fs::create_dir(&dir).unwrap();
    let config = ServerConfig {
        schema: 1,
        id: "a".into(),
        name: "a".into(),
        kind: ServerKind::Paper,
        loader: None,
        game: "26.4.1".into(),
        build: "1".into(),
        java: JavaChoice::Auto,
        java_major: 25,
        memory_mb: 2048,
        jvm_args: String::new(),
        launch: LaunchSpec::Jar {
            file: "server.jar".into(),
        },
        color: 0,
        settings_ready: false,
    };
    (tmp, Server { dir, config })
}

fn put(root: &Path, name: &str, bytes: impl AsRef<[u8]>) -> PathBuf {
    let path = root.join(name);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, bytes).unwrap();
    path
}

fn rel(path: &str) -> RelPath {
    RelPath::parse(path).unwrap()
}

fn junction(link: &Path, target: &Path) {
    // `cmd` reads a `/` as the start of a switch.
    let plain = |path: &Path| path.components().collect::<PathBuf>();
    let made = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .args([plain(link), plain(target)])
        .output()
        .unwrap();
    assert!(made.status.success(), "{made:?}");
}

/// Every file and folder under `dir`, to show that nothing was touched.
fn snapshot(dir: &Path) -> Vec<(PathBuf, Option<Vec<u8>>)> {
    let mut found = Vec::new();
    let mut folders = vec![dir.to_path_buf()];
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(folder).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            if entry.file_type().unwrap().is_dir() {
                folders.push(path.clone());
                found.push((path, None));
            } else {
                let bytes = std::fs::read(&path).ok();
                found.push((path, bytes));
            }
        }
    }
    found.sort();
    found
}

fn entry(files: &ServerFiles, dir: &str, name: &str) -> FileEntry {
    let listed = files.list(&rel(dir)).unwrap();
    listed
        .into_iter()
        .find(|entry| entry.name == name)
        .unwrap_or_else(|| panic!("{name} is not listed in {dir:?}"))
}

/// The folder it is in tells the time of a folder late, for some of them.
#[test]
fn a_folder_is_listed_as_it_is() {
    let (_tmp, server) = server();
    for number in 0..300 {
        let name = format!("{number}/world");
        put(&server.dir, &format!("{name}/level.dat"), "old");
        let files = ServerFiles::open(&server, false);
        let listed = files.list(&rel(&number.to_string())).unwrap();
        let now = std::fs::symlink_metadata(server.dir.join(name)).unwrap();
        assert_eq!(listed[0].modified, now.modified().unwrap(), "{number}");
    }
}

#[test]
fn paths_stay_inside() -> Result<()> {
    for bad in [
        "..",
        "../x",
        "a/../../x",
        "/etc",
        "C:/x",
        "C:x",
        r"\\srv\share",
        "a\0b",
        "a/CON",
        "a:stream",
        "a//b",
        "a/",
        "./a",
        "a./b",
        r"a\b",
    ] {
        assert!(RelPath::parse(bad).is_err(), "{bad}");
    }
    assert_eq!(
        RelPath::parse("config/paper-global.yml")?.parent(),
        Some(RelPath::parse("config")?)
    );
    assert_eq!(RelPath::parse("")?, RelPath::root());
    assert_eq!(RelPath::root().parent(), None);
    assert_eq!(rel("config").parent(), Some(RelPath::root()));
    assert_eq!(RelPath::root().join("a")?.join("b c")?, rel("a/b c"));
    for bad in ["", "..", "a/b", r"a\b", "nul.txt", "end.", "x:y"] {
        assert!(rel("a").join(bad).is_err(), "{bad}");
    }
    assert!(RelPath::parse("a/../b").is_err());
    assert_eq!(rel("mods").join("a..b.jar")?, rel("mods/a..b.jar"));
    Ok(())
}

#[test]
fn folders_come_first_then_names_without_case() {
    let (_tmp, server) = server();
    for name in ["b.txt", "A.txt", "c.txt"] {
        put(&server.dir, name, "x");
    }
    for name in ["zeta", "Alpha"] {
        std::fs::create_dir(server.dir.join(name)).unwrap();
    }
    let listed = ServerFiles::open(&server, false)
        .list(&RelPath::root())
        .unwrap();
    let names: Vec<&str> = listed.iter().map(|entry| entry.name.as_str()).collect();
    assert_eq!(names, ["Alpha", "zeta", "A.txt", "b.txt", "c.txt"]);
    assert_eq!(listed[0].kind, EntryKind::Dir);
    assert_eq!(listed[0].size, None);
    assert_eq!(listed[2].kind, EntryKind::Text);
    assert_eq!(listed[2].size, Some(1));
    assert_eq!(
        listed[2].modified,
        server
            .dir
            .join("A.txt")
            .metadata()
            .unwrap()
            .modified()
            .unwrap()
    );
}

#[test]
fn world_is_locked_while_running() {
    let (_tmp, server) = server();
    put(&server.dir, "server.properties", "level-name=My World\n");
    for name in [
        "My World/level.dat",
        "My World_nether/DIM-1/a.mca",
        "My World_the_end/b.mca",
        "world/old.txt",
    ] {
        put(&server.dir, name, "x");
    }
    let before = snapshot(&server.dir);

    let running = ServerFiles::open(&server, true);
    let locked = Guard::Locked(LockReason::WorldInUse);
    for name in ["My World", "My World_nether", "My World_the_end"] {
        assert_eq!(entry(&running, "", name).guard, locked, "{name}");
    }
    assert_eq!(entry(&running, "My World", "level.dat").guard, locked);
    assert_eq!(entry(&running, "My World_nether", "DIM-1").guard, locked);
    // Only the world the settings name.
    assert_eq!(entry(&running, "", "world").guard, Guard::Free);
    for path in ["My World", "my world/LEVEL.DAT", "My World_nether/DIM-1"] {
        for confirmed in [false, true] {
            let trashed = running.trash(&[rel(path)], confirmed);
            assert!(
                matches!(
                    trashed,
                    Err(Error::Locked {
                        reason: LockReason::WorldInUse,
                        ..
                    })
                ),
                "{path}: {trashed:?}"
            );
        }
        let renamed = running.rename(&rel(path), "other");
        assert!(matches!(renamed, Err(Error::Locked { .. })), "{path}");
    }
    assert_eq!(snapshot(&server.dir), before);
    // A new folder changes nothing that is there.
    running.create_dir(&rel("My World/datapacks")).unwrap();
    std::fs::remove_dir(server.dir.join("My World/datapacks")).unwrap();

    let stopped = ServerFiles::open(&server, false);
    assert_eq!(entry(&stopped, "", "My World").guard, Guard::Confirm);
    assert_eq!(
        entry(&stopped, "My World", "level.dat").guard,
        Guard::Confirm
    );
    for path in ["My World", "My World/level.dat"] {
        let trashed = stopped.trash(&[rel(path)], false);
        assert!(
            matches!(trashed, Err(Error::Unconfirmed { .. })),
            "{path}: {trashed:?}"
        );
    }
    assert_eq!(snapshot(&server.dir), before);
    // The screen asks before it renames.
    stopped.rename(&rel("My World"), "Old World").unwrap();
    assert!(server.dir.join("Old World/level.dat").exists());
}

#[test]
fn a_folder_counts_what_is_inside_it() {
    let (_tmp, server) = server();
    put(&server.dir, "server.properties", "level-name=maps/main\n");
    put(&server.dir, "maps/main/level.dat", "x");
    put(&server.dir, "maps/readme.txt", "x");

    let running = ServerFiles::open(&server, true);
    let locked = Guard::Locked(LockReason::WorldInUse);
    assert_eq!(entry(&running, "", "maps").guard, locked);
    assert_eq!(entry(&running, "maps", "readme.txt").guard, Guard::Free);
    assert!(matches!(
        running.rename(&rel("maps"), "other"),
        Err(Error::Locked { .. })
    ));
    let stopped = ServerFiles::open(&server, false);
    assert!(matches!(
        stopped.trash(&[rel("maps")], false),
        Err(Error::Unconfirmed { .. })
    ));
}

#[test]
fn an_unusable_level_name_means_world() {
    for properties in ["level-name=\n", "level-name=../outside\n", "motd=x\n"] {
        let (_tmp, server) = server();
        put(&server.dir, "server.properties", properties);
        put(&server.dir, "world/level.dat", "x");
        let files = ServerFiles::open(&server, false);
        assert_eq!(entry(&files, "", "world").guard, Guard::Confirm);
    }
}

#[test]
fn a_name_with_two_dots_is_worked_on_like_any_other() {
    let (_tmp, server) = server();
    put(&server.dir, "mods/a..b.jar", "x");
    let files = ServerFiles::open(&server, false);
    assert_eq!(files.search("a..b", 10).len(), 1);
    files.rename(&rel("mods/a..b.jar"), "c..d.jar").unwrap();
    assert_eq!(entry(&files, "mods", "c..d.jar").guard, Guard::Free);
}

#[test]
fn a_world_stays_locked_when_the_setting_names_another() {
    let (tmp, server) = server();
    let outside = tmp.path().join("outside");
    put(&outside, "level.dat", "x");
    junction(&server.dir.join("linked"), &outside);
    put(&server.dir, "server.properties", "level-name=old\n");
    for name in [
        "old/level.dat",
        "old_nether/DIM-1/a.mca",
        "old_the_end/b.mca",
        "plain/a.txt",
        "maps/deep/level.dat",
    ] {
        put(&server.dir, name, "x");
    }
    // The setting changes while the server still has `old` open.
    put(&server.dir, "server.properties", "level-name=new\n");
    put(&server.dir, "new/a.txt", "x");

    let running = ServerFiles::open(&server, true);
    let locked = Guard::Locked(LockReason::WorldInUse);
    for name in ["old", "old_nether", "old_the_end", "new", "linked"] {
        assert_eq!(entry(&running, "", name).guard, locked, "{name}");
        assert!(
            matches!(running.trash(&[rel(name)], true), Err(Error::Locked { .. })),
            "{name}"
        );
        assert!(running.rename(&rel(name), "other").is_err(), "{name}");
    }
    assert_eq!(entry(&running, "old", "level.dat").guard, locked);
    for name in ["plain", "maps"] {
        assert_eq!(entry(&running, "", name).guard, Guard::Free, "{name}");
    }
    let stopped = ServerFiles::open(&server, false);
    assert_eq!(entry(&stopped, "", "old").guard, Guard::Confirm);
}

#[test]
fn the_world_a_server_was_started_with_stays_locked() {
    let (_tmp, server) = server();
    put(&server.dir, "server.properties", "level-name=maps/main\n");
    for name in [
        "maps/main/level.dat",
        "maps/main_nether/a.mca",
        "maps/a.txt",
    ] {
        put(&server.dir, name, "x");
    }
    let running = ServerFiles::open(&server, true).with_world("maps/main");
    // The setting changes while the server still has the world open.
    put(&server.dir, "server.properties", "level-name=other\n");
    let locked = Guard::Locked(LockReason::WorldInUse);
    assert_eq!(entry(&running, "", "maps").guard, locked);
    assert_eq!(entry(&running, "maps", "main").guard, locked);
    assert_eq!(entry(&running, "maps", "main_nether").guard, locked);
    assert_eq!(entry(&running, "maps", "a.txt").guard, Guard::Free);
    for path in ["maps", "maps/main/level.dat"] {
        assert!(
            matches!(running.trash(&[rel(path)], true), Err(Error::Locked { .. })),
            "{path}"
        );
    }
    // A name that leaves the folder is ignored, as in the settings.
    let other = ServerFiles::open(&server, true).with_world("../maps/main");
    assert_eq!(entry(&other, "maps", "main").guard, Guard::Free);
}

#[test]
fn launch_files_are_locked() {
    let (_tmp, mut server) = server();
    server.config.launch = LaunchSpec::ArgFiles {
        files: vec!["user_jvm_args.txt".into(), "start/sub/win_args.txt".into()],
    };
    for name in [
        "user_jvm_args.txt",
        "start/sub/win_args.txt",
        "start/note.txt",
        "libraries/a/b.jar",
        "versions/26.4.1/server.jar",
        "cache/c.jar",
        "mods/libraries/d.txt",
        "server.json",
        "mods/server.json",
    ] {
        put(&server.dir, name, "x");
    }
    let running = ServerFiles::open(&server, true);
    let needed = Guard::Locked(LockReason::NeededToStart);
    for (dir, name) in [
        ("", "user_jvm_args.txt"),
        ("", "start"),
        ("start", "sub"),
        ("start/sub", "win_args.txt"),
        ("", "libraries"),
        ("libraries/a", "b.jar"),
        ("", "versions"),
        ("", "cache"),
    ] {
        assert_eq!(entry(&running, dir, name).guard, needed, "{dir}/{name}");
    }
    assert_eq!(entry(&running, "start", "note.txt").guard, Guard::Free);
    assert_eq!(entry(&running, "mods", "libraries").guard, Guard::Free);
    assert_eq!(entry(&running, "mods", "server.json").guard, Guard::Free);
    for path in ["start", "start/sub/win_args.txt", "libraries/a"] {
        let trashed = running.trash(&[rel(path)], true);
        assert!(
            matches!(
                trashed,
                Err(Error::Locked {
                    reason: LockReason::NeededToStart,
                    ..
                })
            ),
            "{path}: {trashed:?}"
        );
        assert!(running.rename(&rel(path), "other").is_err(), "{path}");
    }
    let args = running.read_text(&rel("user_jvm_args.txt")).unwrap();
    assert!(matches!(
        running.write_text(&rel("user_jvm_args.txt"), &args, "y"),
        Err(Error::Locked { .. })
    ));

    let manager = Guard::Locked(LockReason::ManagerFile);
    for running in [true, false] {
        let files = ServerFiles::open(&server, running);
        assert_eq!(entry(&files, "", "server.json").guard, manager);
        let read = files.read_text(&rel("server.json")).unwrap();
        assert!(matches!(
            files.write_text(&rel("server.json"), &read, "{}"),
            Err(Error::Locked { .. })
        ));
        assert!(matches!(
            files.rename(&rel("SERVER.json"), "other.json"),
            Err(Error::Locked { .. })
        ));
        assert!(matches!(
            files.trash(&[rel("server.json")], true),
            Err(Error::Locked { .. })
        ));
    }
    assert_eq!(std::fs::read(server.dir.join("server.json")).unwrap(), b"x");

    let stopped = ServerFiles::open(&server, false);
    assert_eq!(entry(&stopped, "", "libraries").guard, Guard::Free);
    assert_eq!(entry(&stopped, "", "start").guard, Guard::Free);
}

#[test]
fn a_missing_server_json_is_not_made_by_the_user() {
    let (tmp, server) = server();
    put(&server.dir, "a.json", "x");
    let outside = put(tmp.path(), "server.json", "{}");
    let files = ServerFiles::open(&server, false);
    assert!(files.rename(&rel("a.json"), "server.json").is_err());
    assert!(files.create_dir(&rel("Server.json")).is_err());
    assert!(
        files
            .import(&[outside], &RelPath::root(), OnConflict::Replace)
            .is_err()
    );
    assert!(!server.dir.join("server.json").exists());
}

#[test]
fn what_a_backup_is_put_back_from_is_neither_shown_nor_changed() {
    let (_tmp, server) = server();
    let kept = put(&server.dir, ".MCSM-Restore/old/world/level.dat", "kept");
    put(&server.dir, "a.txt", "x");
    let files = ServerFiles::open(&server, false);
    let shown = files.list(&RelPath::root()).unwrap();
    let names: Vec<&str> = shown.iter().map(|entry| entry.name.as_str()).collect();
    assert_eq!(names, ["a.txt"]);
    assert!(files.search("level", 10).is_empty());
    assert!(files.search("mcsm", 10).is_empty());

    for path in [
        ".mcsm-restore",
        ".mcsm-restore/old",
        ".MCSM-RESTORE/old/world",
    ] {
        let trashed = files.trash(&[rel(path)], true);
        let reason = LockReason::ManagerFile;
        assert!(
            matches!(trashed, Err(Error::Locked { reason: found, .. }) if found == reason),
            "{path}"
        );
        assert!(files.rename(&rel(path), "other").is_err(), "{path}");
    }
    assert!(files.create_dir(&rel(".mcsm-restore/new")).is_err());
    assert_eq!(std::fs::read(kept).unwrap(), b"kept");
}

#[test]
fn the_folder_a_backup_is_put_back_from_is_not_made_by_the_user() {
    let (_tmp, server) = server();
    put(&server.dir, "a/b.txt", "x");
    let files = ServerFiles::open(&server, false);
    assert!(files.create_dir(&rel(".mcsm-restore")).is_err());
    assert!(files.rename(&rel("a"), ".Mcsm-Restore").is_err());
    assert!(!server.dir.join(".mcsm-restore").exists());
}

#[test]
fn the_server_folder_itself_stays() {
    let (_tmp, server) = server();
    let files = ServerFiles::open(&server, false);
    assert!(matches!(
        files.trash(&[RelPath::root()], true),
        Err(Error::RootFolder)
    ));
    assert!(matches!(
        files.rename(&RelPath::root(), "other"),
        Err(Error::RootFolder)
    ));
    assert!(server.dir.is_dir());
}

#[test]
fn folders_are_made_and_names_changed() {
    let (_tmp, server) = server();
    let files = ServerFiles::open(&server, false);
    files.create_dir(&rel("Mods")).unwrap();
    assert!(matches!(
        files.create_dir(&rel("mods")),
        Err(Error::Exists { .. })
    ));
    assert!(files.create_dir(&rel("no/parent")).is_err());
    assert!(!server.dir.join("no").exists());

    // Only the case changes.
    files.rename(&rel("Mods"), "mods").unwrap();
    assert_eq!(entry(&files, "", "mods").kind, EntryKind::Dir);

    put(&server.dir, "a.txt", "a");
    put(&server.dir, "b.txt", "b");
    assert!(matches!(
        files.rename(&rel("a.txt"), "B.txt"),
        Err(Error::Exists { .. })
    ));
    for bad in ["..", "x/y", "CON", "a:b", ""] {
        assert!(
            matches!(files.rename(&rel("a.txt"), bad), Err(Error::BadName(_))),
            "{bad}"
        );
    }
    assert_eq!(std::fs::read(server.dir.join("b.txt")).unwrap(), b"b");
    files.rename(&rel("a.txt"), "c.txt").unwrap();
    assert_eq!(std::fs::read(server.dir.join("c.txt")).unwrap(), b"a");
    assert!(files.rename(&rel("a.txt"), "d.txt").is_err());
}

#[test]
fn search_looks_at_names_without_case() {
    let (tmp, server) = server();
    for name in [
        "Plugins/Essentials.jar",
        "Plugins/x/essentials.yml",
        "a.txt",
    ] {
        put(&server.dir, name, "essentials");
    }
    let outside = tmp.path().join("outside");
    put(&outside, "essentials.secret", "x");
    junction(&server.dir.join("link"), &outside);

    let files = ServerFiles::open(&server, false);
    let found = files.search("ESSENT", 10);
    let paths: Vec<&RelPath> = found.iter().map(|(path, _)| path).collect();
    assert_eq!(
        paths,
        [
            &rel("Plugins/Essentials.jar"),
            &rel("Plugins/x/essentials.yml")
        ]
    );
    assert_eq!(found[0].1.name, "Essentials.jar");
    assert_eq!(files.search("essent", 1).len(), 1);
    assert!(files.search("essent", 0).is_empty());
    assert!(files.search("", 10).is_empty());
}

#[test]
fn import_conflicts() {
    let (tmp, server) = server();
    let from = tmp.path().join("from");
    let jar = put(&from, "이름.jar", "new");
    let notes = put(&from, ".notes", "new");
    let folder = from.join("pack.v2");
    put(&folder, "sub/a.txt", "new");
    put(&server.dir, "mods/이름.jar", "old");
    put(&server.dir, "mods/이름 (2).jar", "old 2");
    put(&server.dir, "mods/.notes", "old");
    put(&server.dir, "mods/pack.v2/keep.txt", "old");
    let files = ServerFiles::open(&server, false);
    let before = snapshot(&server.dir);
    let sources = [jar, notes, folder];

    let asked = files.import(&sources, &rel("mods"), OnConflict::Ask);
    assert_eq!(
        asked.unwrap(),
        Imported::Conflicts(vec!["이름.jar".into(), ".notes".into(), "pack.v2".into()])
    );
    assert_eq!(snapshot(&server.dir), before);

    let kept = files
        .import(&sources, &rel("mods"), OnConflict::KeepBoth)
        .unwrap();
    assert_eq!(
        kept,
        Imported::Done {
            added: vec![
                rel("mods/이름 (3).jar"),
                rel("mods/.notes (2)"),
                rel("mods/pack.v2 (2)")
            ],
            skipped: Vec::new(),
        }
    );
    let read = |name: &str| std::fs::read_to_string(server.dir.join(name)).unwrap();
    assert_eq!(read("mods/이름.jar"), "old");
    assert_eq!(read("mods/이름 (3).jar"), "new");
    assert_eq!(read("mods/pack.v2 (2)/sub/a.txt"), "new");
    assert_eq!(read("mods/pack.v2/keep.txt"), "old");
    assert_eq!(std::fs::read_to_string(&sources[0]).unwrap(), "new");
    // Nothing of the copying is left.
    let names: Vec<String> = files
        .list(&rel("mods"))
        .unwrap()
        .into_iter()
        .map(|entry| entry.name)
        .collect();
    assert_eq!(names.len(), 7, "{names:?}");

    // Two sources of one name are a conflict too.
    let other = put(&tmp.path().join("other"), "FRESH.txt", "2");
    let fresh = put(&from, "fresh.txt", "1");
    let twins = [fresh, other];
    let asked = files.import(&twins, &RelPath::root(), OnConflict::Ask);
    assert_eq!(
        asked.unwrap(),
        Imported::Conflicts(vec!["FRESH.txt".into()])
    );
    assert!(!server.dir.join("fresh.txt").exists());
    assert!(matches!(
        files.import(&twins, &RelPath::root(), OnConflict::Replace),
        Err(Error::Exists { .. })
    ));
    files
        .import(&twins, &RelPath::root(), OnConflict::KeepBoth)
        .unwrap();
    assert_eq!(read("fresh.txt"), "1");
    assert_eq!(read("FRESH (2).txt"), "2");
}

#[test]
fn import_never_replaces_server_json() {
    let (tmp, server) = server();
    put(&server.dir, "server.json", "mine");
    let other = put(tmp.path(), "from/SERVER.JSON", "theirs");
    let first = put(tmp.path(), "from/first.txt", "x");
    for running in [true, false] {
        let files = ServerFiles::open(&server, running);
        let replaced = files.import(
            &[first.clone(), other.clone()],
            &RelPath::root(),
            OnConflict::Replace,
        );
        assert!(
            matches!(
                replaced,
                Err(Error::Locked {
                    reason: LockReason::ManagerFile,
                    ..
                })
            ),
            "{replaced:?}"
        );
    }
    assert!(!server.dir.join("first.txt").exists());
    assert_eq!(
        std::fs::read(server.dir.join("server.json")).unwrap(),
        b"mine"
    );
}

#[test]
fn import_into_itself() {
    let (tmp, server) = server();
    put(&server.dir, "a/b/c.txt", "x");
    let files = ServerFiles::open(&server, false);
    let before = snapshot(&server.dir);
    for (source, into) in [
        (server.dir.join("a"), "a"),
        (server.dir.join("a"), "a/b"),
        (server.dir.join("A"), "a/b"),
        // The server folder, and the folder that holds it.
        (server.dir.clone(), "a"),
        (tmp.path().to_path_buf(), ""),
    ] {
        let result = files.import(
            std::slice::from_ref(&source),
            &rel(into),
            OnConflict::KeepBoth,
        );
        assert!(
            matches!(result, Err(Error::IntoItself { .. })),
            "{source:?} into {into:?}: {result:?}"
        );
    }
    assert_eq!(snapshot(&server.dir), before);
}

#[test]
fn a_failed_import_leaves_nothing() {
    let (tmp, server) = server();
    let good = put(tmp.path(), "from/good.txt", "x");
    let folder = tmp.path().join("from/folder");
    put(&folder, "a.txt", "x");
    let held = put(&folder, "held.txt", "x");
    let mut read_only = good.metadata().unwrap().permissions();
    read_only.set_readonly(true);
    std::fs::set_permissions(&good, read_only).unwrap();
    let files = ServerFiles::open(&server, false);

    // A source that is not there is found before anything is written.
    let missing = tmp.path().join("from/missing.txt");
    assert!(
        files
            .import(
                &[good.clone(), missing],
                &RelPath::root(),
                OnConflict::Replace
            )
            .is_err()
    );
    assert_eq!(snapshot(&server.dir), []);

    // One that cannot be read fails in the middle of copying.
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&held)
        .unwrap();
    let result = files.import(&[good, folder], &RelPath::root(), OnConflict::Replace);
    drop(lock);
    assert!(
        matches!(&result, Err(Error::InUse { name }) if name == "held.txt"),
        "{result:?}"
    );
    assert_eq!(snapshot(&server.dir), []);
}

#[test]
fn import_does_not_follow_links_in_folders() {
    let (tmp, server) = server();
    let outside = tmp.path().join("outside");
    put(&outside, "secret.txt", "x");
    let folder = tmp.path().join("from/folder");
    put(&folder, "a.txt", "x");
    junction(&folder.join("link"), &outside);
    let files = ServerFiles::open(&server, false);

    let done = files
        .import(
            std::slice::from_ref(&folder),
            &RelPath::root(),
            OnConflict::Ask,
        )
        .unwrap();
    assert_eq!(
        done,
        Imported::Done {
            added: vec![rel("folder")],
            skipped: vec!["folder/link".into()],
        }
    );
    assert!(server.dir.join("folder/a.txt").exists());
    assert!(std::fs::symlink_metadata(server.dir.join("folder/link")).is_err());
    let link = folder.join("link");
    assert!(matches!(
        files.import(&[link], &RelPath::root(), OnConflict::Ask),
        Err(Error::Link { .. })
    ));
}

/// `안녕` in CP949.
const CP949_HELLO: &[u8] = b"\xBE\xC8\xB3\xE7";

#[test]
fn text_round_trip() {
    let (_tmp, server) = server();
    let files = ServerFiles::open(&server, false);
    let cp949 = [b"a=", CP949_HELLO, b"\r\nb=1\r\n"].concat();
    let bom = "\u{FEFF}a=안녕\nb=1\n".as_bytes().to_vec();
    let crlf = "a=안녕\r\nb=1\r\n".as_bytes().to_vec();
    let mixed = b"a=x\r\nb=1\nc\r\n".to_vec();
    let empty = Vec::new();
    for (name, bytes, encoding, is_crlf) in [
        ("cp949.txt", &cp949, TextEncoding::Cp949, true),
        ("bom.txt", &bom, TextEncoding::Utf8Bom, false),
        ("crlf.txt", &crlf, TextEncoding::Utf8, true),
        ("mixed.txt", &mixed, TextEncoding::Utf8, false),
        ("empty.txt", &empty, TextEncoding::Utf8, false),
    ] {
        let path = put(&server.dir, name, bytes);
        let read = files.read_text(&rel(name)).unwrap();
        assert_eq!((read.encoding, read.crlf), (encoding, is_crlf), "{name}");
        assert_eq!(entry(&files, "", name).kind, EntryKind::Text, "{name}");
        assert!(!read.text.starts_with('\u{FEFF}'), "{name}");
        assert_eq!(read.text.contains('\r'), name == "mixed.txt", "{name}");

        // Saving as it was read changes nothing.
        let same = files.write_text(&rel(name), &read, &read.text).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), *bytes, "{name}");
        assert_eq!(same, read, "{name}");

        if bytes.is_empty() {
            continue;
        }
        let edited = read.text.replacen('1', "2", 1);
        let saved = files.write_text(&rel(name), &read, &edited).unwrap();
        let mut expected = bytes.clone();
        let one = expected.iter().rposition(|&byte| byte == b'1').unwrap();
        expected[one] = b'2';
        assert_eq!(std::fs::read(&path).unwrap(), expected, "{name}");
        assert_eq!(saved, files.read_text(&rel(name)).unwrap(), "{name}");
    }
    // No backup and no temporary file.
    assert_eq!(std::fs::read_dir(&server.dir).unwrap().count(), 5);
}

#[test]
fn what_cp949_cannot_hold_asks_for_utf8() {
    let (_tmp, server) = server();
    let files = ServerFiles::open(&server, false);
    let path = put(&server.dir, "a.txt", CP949_HELLO);
    let read = files.read_text(&rel("a.txt")).unwrap();
    assert_eq!(read.text, "안녕");
    let result = files.write_text(&rel("a.txt"), &read, "안녕 😀");
    assert!(matches!(result, Err(Error::NeedsUtf8 { .. })), "{result:?}");
    assert_eq!(std::fs::read(&path).unwrap(), CP949_HELLO);

    let as_utf8 = mcsm_core::files::TextFile {
        encoding: TextEncoding::Utf8,
        ..read
    };
    files
        .write_text(&rel("a.txt"), &as_utf8, "안녕 😀")
        .unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), "안녕 😀".as_bytes());
}

#[test]
fn binary_and_large_are_not_text() {
    let (_tmp, server) = server();
    put(&server.dir, "level.dat", "looks like text");
    put(&server.dir, "zero.txt", b"a\0b");
    put(&server.dir, "junk.txt", b"\xFF\xFF\xFF");
    put(
        &server.dir,
        "big.log",
        vec![b'a'; MAX_TEXT_BYTES as usize + 1],
    );
    put(&server.dir, "full.log", vec![b'a'; MAX_TEXT_BYTES as usize]);
    // Longer than what `list` looks at, with a character across its end.
    put(&server.dir, "long.txt", "가".repeat(10_000));
    put(
        &server.dir,
        "long949.txt",
        [b"x", CP949_HELLO.repeat(3000).as_slice()].concat(),
    );
    let files = ServerFiles::open(&server, false);
    for name in ["level.dat", "zero.txt", "junk.txt", "big.log"] {
        assert_eq!(entry(&files, "", name).kind, EntryKind::Other, "{name}");
    }
    for name in ["zero.txt", "junk.txt", "big.log"] {
        let read = files.read_text(&rel(name));
        assert!(matches!(read, Err(Error::NotText { .. })), "{name}");
    }
    for name in ["full.log", "long.txt", "long949.txt"] {
        assert_eq!(entry(&files, "", name).kind, EntryKind::Text, "{name}");
        files.read_text(&rel(name)).unwrap();
    }
    // What would not open again is not written.
    let read = files.read_text(&rel("long.txt")).unwrap();
    for bad in ["a\0".to_string(), "a".repeat(MAX_TEXT_BYTES as usize + 1)] {
        assert!(matches!(
            files.write_text(&rel("long.txt"), &read, &bad),
            Err(Error::NotText { .. })
        ));
    }
}

#[test]
fn changed_on_disk() {
    let (_tmp, server) = server();
    let files = ServerFiles::open(&server, false);
    let path = put(&server.dir, "a.yml", "a: 1\n");
    let read = files.read_text(&rel("a.yml")).unwrap();
    std::fs::write(&path, "a: 9\n").unwrap();
    let result = files.write_text(&rel("a.yml"), &read, "a: 2\n");
    assert!(matches!(result, Err(Error::ChangedOnDisk(_))), "{result:?}");
    assert_eq!(std::fs::read(&path).unwrap(), b"a: 9\n");

    std::fs::remove_file(&path).unwrap();
    let result = files.write_text(&rel("a.yml"), &read, "a: 2\n");
    assert!(matches!(result, Err(Error::ChangedOnDisk(_))), "{result:?}");
    assert_eq!(snapshot(&server.dir), []);
}

#[test]
fn file_in_use() {
    let (_tmp, server) = server();
    let files = ServerFiles::open(&server, false);
    let path = put(&server.dir, "a.txt", "a");
    let read = files.read_text(&rel("a.txt")).unwrap();
    let hold = |share: u32| {
        std::fs::OpenOptions::new()
            .read(true)
            .share_mode(share)
            .open(&path)
            .unwrap()
    };
    let in_use = |result: Result<()>| {
        assert!(
            matches!(&result, Err(Error::InUse { name }) if name == "a.txt"),
            "{result:?}"
        );
    };

    let lock = hold(0);
    in_use(files.read_text(&rel("a.txt")).map(drop));
    in_use(files.write_text(&rel("a.txt"), &read, "b").map(drop));
    drop(lock);

    // Read but neither written, renamed nor deleted.
    const FILE_SHARE_READ: u32 = 1;
    let lock = hold(FILE_SHARE_READ);
    in_use(files.write_text(&rel("a.txt"), &read, "b").map(drop));
    in_use(files.rename(&rel("a.txt"), "b.txt"));
    in_use(files.trash(&[rel("a.txt")], true).map(drop));
    drop(lock);
    assert_eq!(snapshot(&server.dir), [(path, Some(b"a".to_vec()))]);
}

#[test]
fn syntax_line() {
    assert!(check_syntax("a.yml", "a: [1").is_some());
    assert!(check_syntax("A.YAML", "a: [1").is_some());
    assert_eq!(check_syntax("a.toml", "a = 1\nb = [").unwrap().line, 2);
    assert_eq!(check_syntax("a.json", "{\n  \"a\": 1,\n}").unwrap().line, 3);
    for (name, text) in [
        ("a.yml", "a: [1]\n"),
        ("a.toml", "a = 1\n"),
        ("a.json", "\u{FEFF}{\"a\": [1]}"),
        ("server.properties", "a: [1"),
        ("a.txt", "a: [1"),
        ("yml", "a: [1"),
    ] {
        assert_eq!(check_syntax(name, text), None, "{name}");
    }
}

#[test]
fn a_short_name_does_not_pass_a_guard() {
    let (_tmp, server) = server();
    put(&server.dir, "libraries/a.jar", "x");
    // Where the drive makes no short names there is nothing to try.
    if !server.dir.join("LIBRAR~1").is_dir() {
        return;
    }
    let running = ServerFiles::open(&server, true);
    let renamed = running.rename(&rel("LIBRAR~1"), "other");
    assert!(matches!(renamed, Err(Error::Locked { .. })), "{renamed:?}");
    assert!(server.dir.join("libraries/a.jar").exists());
}

#[test]
fn trash_and_undo() {
    let (tmp, server) = server();
    let outside = tmp.path().join("outside");
    put(&outside, "keep.txt", "outside");
    put(&server.dir, "a.txt", "a");
    put(&server.dir, "folder/sub/b.txt", "b");
    junction(&server.dir.join("folder/inside"), &outside);
    junction(&server.dir.join("link"), &outside);
    let files = ServerFiles::open(&server, false);

    // One path twice within a second: each `Undo` keeps its own item.
    put(&server.dir, "twice.txt", "one");
    let first = files.trash(&[rel("twice.txt")], false).unwrap();
    put(&server.dir, "twice.txt", "two");
    let second = files.trash(&[rel("twice.txt")], false).unwrap();
    let first_back = files.undo(first);
    let one = std::fs::read_to_string(server.dir.join("twice.txt"));
    let _ = std::fs::remove_file(server.dir.join("twice.txt"));
    files.undo(second).unwrap();
    first_back.unwrap();
    assert_eq!(one.unwrap(), "one");
    assert_eq!(
        std::fs::read_to_string(server.dir.join("twice.txt")).unwrap(),
        "two"
    );

    let paths = [
        rel("a.txt"),
        rel("folder"),
        rel("link"),
        // Already inside `folder`.
        rel("folder/sub/b.txt"),
    ];
    let undo = files.trash(&paths, false).unwrap();
    // Nothing is checked until the items are back out of the bin.
    let gone = ["a.txt", "folder", "link"]
        .map(|name| std::fs::symlink_metadata(server.dir.join(name)).is_err());
    put(&server.dir, "a.txt", "new");
    let refused = files.undo(undo.clone());
    let kept = std::fs::read(server.dir.join("a.txt"));
    std::fs::remove_file(server.dir.join("a.txt")).unwrap();
    files.undo(undo).unwrap();

    assert_eq!(gone, [true; 3]);
    assert!(matches!(refused, Err(Error::Exists { .. })), "{refused:?}");
    assert_eq!(kept.unwrap(), b"new");
    let read = |name: &str| std::fs::read_to_string(server.dir.join(name)).unwrap();
    assert_eq!(read("a.txt"), "a");
    assert_eq!(read("folder/sub/b.txt"), "b");
    assert_eq!(entry(&files, "", "link").kind, EntryKind::Link);
    assert_eq!(entry(&files, "folder", "inside").kind, EntryKind::Link);
    assert_eq!(read("link/keep.txt"), "outside");
    assert_eq!(snapshot(&outside).len(), 1);
}
