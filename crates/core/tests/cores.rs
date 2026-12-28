//! The cores that are kept: what goes in, what comes out, and what goes away.

use std::collections::BTreeMap;
use std::fs::File;
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime};

use mcsm_core::cores::{CoreKey, CoreList, Cores};
use mcsm_core::model::{JavaChoice, LaunchSpec, ServerConfig, ServerKind};
use mcsm_core::paths::Paths;
use mcsm_core::places::{self, Kind};
use mcsm_core::store::Store;
use mcsm_core::{Error, Result};
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

const DAY: Duration = Duration::from_secs(24 * 60 * 60);

fn sandbox() -> (TempDir, Paths) {
    let tmp = tempfile::tempdir().unwrap();
    let paths = Paths::with_roots(&tmp.path().join("home"), &tmp.path().join("local"));
    (tmp, paths)
}

fn key(game: &str) -> CoreKey {
    CoreKey {
        kind: ServerKind::Paper,
        loader: None,
        game: game.to_string(),
        build: "7".to_string(),
    }
}

fn jar(file: &str) -> LaunchSpec {
    LaunchSpec::Jar {
        file: file.to_string(),
    }
}

fn write(dir: &Path, file: &str, text: &str) {
    let path = dir.join(file);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

/// Every file below `dir` by its path, and what is in it.
fn files_of(dir: &Path) -> BTreeMap<String, String> {
    let mut found = BTreeMap::new();
    let mut left = vec![dir.to_path_buf()];
    while let Some(folder) = left.pop() {
        for entry in std::fs::read_dir(&folder).unwrap() {
            let entry = entry.unwrap();
            if entry.file_type().unwrap().is_dir() {
                left.push(entry.path());
            } else {
                let path = entry.path();
                let name = path.strip_prefix(dir).unwrap().to_str().unwrap();
                let text = std::fs::read_to_string(&path).unwrap();
                found.insert(name.replace('\\', "/"), text);
            }
        }
    }
    found
}

fn made(files: &[(&str, &str)]) -> BTreeMap<String, String> {
    let owned = |(path, text): &(&str, &str)| (path.to_string(), text.to_string());
    files.iter().map(owned).collect()
}

/// What an install leaves of a server that is new.
const CORE: [(&str, &str); 3] = [
    ("server.jar", "the server"),
    ("libraries/org/a/a.jar", "a library"),
    ("versions/26.4.1/server.jar", "the game"),
];

/// A folder `name` under `tmp` with the files of `CORE`.
fn installed(tmp: &TempDir, name: &str) -> PathBuf {
    let dir = tmp.path().join(name);
    for (file, text) in CORE {
        write(&dir, file, text);
    }
    dir
}

/// An empty folder to copy into.
fn empty_dir(tmp: &TempDir, name: &str) -> PathBuf {
    let dir = tmp.path().join(name);
    std::fs::create_dir(&dir).unwrap();
    dir
}

/// Keeps the core of `from` under `key`, with nothing published.
fn keep(cores: &Cores, from: &Path, key: &CoreKey) -> Result<CoreList> {
    cores.keep(from, key, &jar("server.jar"), 25, None)
}

fn copy(cores: &Cores, key: &CoreKey, to: &Path) -> Result<CoreList> {
    cores.copy_into(key, to, &|_, _| {}, &CancellationToken::new())
}

#[test]
fn a_core_of_another_publication_is_not_copied_for_the_one_that_was_asked_for() {
    let (tmp, paths) = sandbox();
    let cores = Cores::open(&paths);
    let key = key("26.4.1");
    let from = installed(&tmp, "from");
    cores
        .keep(&from, &key, &jar("server.jar"), 25, Some("aa11"))
        .unwrap();
    let cancel = CancellationToken::new();
    let copy = |published, to: &str| {
        cores.copy_as(&key, published, &empty_dir(&tmp, to), &|_, _| {}, &cancel)
    };
    // Another install has kept its own since this one looked: it is not what
    // this one was told the publisher has.
    let other = copy(Some("bb22"), "other");
    assert!(matches!(other, Err(Error::CoreDamaged)), "{other:?}");
    assert_eq!(
        std::fs::read_dir(tmp.path().join("other")).unwrap().count(),
        0
    );
    // Nothing is wrong with the one that is kept, which stays.
    assert!(cores.has(&key, Some("aa11")));
    assert_eq!(
        copy(Some("AA11"), "same").unwrap().published.as_deref(),
        Some("aa11")
    );
    // Whoever knows of no publication takes what is there.
    copy(None, "any").unwrap();
}

/// The one folder a core is kept in.
fn core_folder(paths: &Paths) -> PathBuf {
    let mut folders: Vec<PathBuf> = std::fs::read_dir(paths.cores())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    assert_eq!(folders.len(), 1, "{folders:?}");
    folders.remove(0)
}

fn left_in_store(paths: &Paths) -> usize {
    std::fs::read_dir(paths.cores()).map_or(0, |entries| entries.count())
}

fn junction(link: &Path, to: &Path) {
    let made = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .args([link, to])
        .output()
        .unwrap();
    assert!(made.status.success(), "{made:?}");
}

/// Rewrites what the store says of the only core it has.
fn edit_list(paths: &Paths, edit: impl FnOnce(&mut serde_json::Value)) {
    let file = core_folder(paths).join("core.json");
    let mut list = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    edit(&mut list);
    std::fs::write(file, serde_json::to_vec(&list).unwrap()).unwrap();
}

fn assert_damaged(result: Result<CoreList>) {
    assert!(matches!(result, Err(Error::CoreDamaged)), "{result:?}");
}

#[test]
fn a_kept_core_comes_back_file_for_file() {
    let (tmp, paths) = sandbox();
    let cores = Cores::open(&paths);
    let key = key("26.4.1");
    let from = installed(&tmp, "from");
    assert!(!cores.has(&key, None));

    let kept = cores
        .keep(&from, &key, &jar("server.jar"), 25, Some("abc123"))
        .unwrap();

    assert!(cores.has(&key, None));
    let to = empty_dir(&tmp, "to");
    let reached = std::sync::Mutex::new((0, 0));
    let copied = cores
        .copy_into(
            &key,
            &to,
            &|done, total| *reached.lock().unwrap() = (done, total),
            &CancellationToken::new(),
        )
        .unwrap();
    assert_eq!(files_of(&to), made(&CORE));
    let size: u64 = CORE.iter().map(|(_, text)| text.len() as u64).sum();
    assert_eq!(*reached.lock().unwrap(), (size, size));
    assert_eq!(cores.totals(), (1, size));
    for list in [&kept, &copied] {
        assert_eq!(list.key, key);
        assert_eq!(list.launch, jar("server.jar"));
        assert_eq!(list.java_major, 25);
        assert_eq!(list.published.as_deref(), Some("abc123"));
        assert_eq!(list.files.len(), CORE.len());
    }
}

#[test]
fn settings_worlds_logs_and_the_eula_are_never_kept() {
    let (tmp, paths) = sandbox();
    let cores = Cores::open(&paths);
    let from = installed(&tmp, "from");
    for file in [
        "server.properties",
        "eula.txt",
        "server.json",
        "bukkit.yml",
        "ops.json",
        "server.jar.log",
        "logs/latest.log",
        "world/level.dat",
        "world/datapacks/a.jar",
        "config/paper.yml",
        "plugins/a.jar",
        "mods/a.jar",
        "libraries/server.json",
        "cache/EULA.TXT",
        "versions/Server.Properties",
    ] {
        write(&from, file, "of the user");
    }

    keep(&cores, &from, &key("26.4.1")).unwrap();

    assert_eq!(files_of(&core_folder(&paths).join("files")), made(&CORE));
}

#[test]
fn every_place_a_core_can_be_in_is_kept() {
    let (tmp, paths) = sandbox();
    let cores = Cores::open(&paths);
    let from = installed(&tmp, "from");
    let more = [
        ("cache/mojang.jar", "1"),
        ("bundler/a.jar", "2"),
        (".fabric/server/a.jar", "3"),
        (".quilt/a.bin", "4"),
        (".arclight/a.bin", "5"),
        ("minecraft_server.26.4.1.jar", "6"),
        ("run.bat", "7"),
        ("run.sh", "8"),
        ("user_jvm_args.txt", "9"),
    ];
    for (file, text) in more {
        write(&from, file, text);
    }

    keep(&cores, &from, &key("26.4.1")).unwrap();

    let to = empty_dir(&tmp, "to");
    copy(&cores, &key("26.4.1"), &to).unwrap();
    assert_eq!(files_of(&to), made(&[&CORE[..], &more[..]].concat()));
}

#[test]
fn what_the_server_is_started_from_is_always_kept() {
    let (tmp, paths) = sandbox();
    let cores = Cores::open(&paths);
    let from = installed(&tmp, "from");
    write(&from, "bin/start.txt", "what is started");
    let launch = LaunchSpec::ArgFiles {
        files: vec!["bin/start.txt".to_string()],
    };

    cores
        .keep(&from, &key("26.4.1"), &launch, 25, None)
        .unwrap();

    let stored = files_of(&core_folder(&paths).join("files"));
    assert_eq!(stored["bin/start.txt"], "what is started");
}

#[test]
fn a_core_without_what_it_is_started_from_is_not_kept() {
    let (tmp, paths) = sandbox();
    let cores = Cores::open(&paths);
    let from = installed(&tmp, "from");

    let kept = cores.keep(&from, &key("26.4.1"), &jar("missing.jar"), 25, None);

    assert!(matches!(kept, Err(Error::NothingToStart)), "{kept:?}");
    assert!(!cores.has(&key("26.4.1"), None));
    assert_eq!(left_in_store(&paths), 0);
}

#[test]
fn a_link_is_not_followed_while_keeping() {
    let (tmp, paths) = sandbox();
    let cores = Cores::open(&paths);
    let from = installed(&tmp, "from");
    let precious = tmp.path().join("precious");
    write(&precious, "secret.jar", "mine");
    junction(&from.join("libraries").join("link"), &precious);

    keep(&cores, &from, &key("26.4.1")).unwrap();

    assert_eq!(files_of(&core_folder(&paths).join("files")), made(&CORE));
}

#[test]
fn a_changed_file_is_not_used_and_the_core_goes() {
    let (tmp, paths) = sandbox();
    let cores = Cores::open(&paths);
    let key = key("26.4.1");
    keep(&cores, &installed(&tmp, "from"), &key).unwrap();
    // As long as before, so that only the content tells.
    let stored = core_folder(&paths).join("files").join("server.jar");
    std::fs::write(stored, "THE SERVER").unwrap();

    let to = empty_dir(&tmp, "to");
    assert_damaged(copy(&cores, &key, &to));

    assert!(!cores.has(&key, None));
    assert_eq!(left_in_store(&paths), 0);
    assert!(!to.join("server.jar").exists(), "the bad file is not left");
}

#[test]
fn a_missing_file_is_as_a_changed_one() {
    let (tmp, paths) = sandbox();
    let cores = Cores::open(&paths);
    let key = key("26.4.1");
    keep(&cores, &installed(&tmp, "from"), &key).unwrap();
    std::fs::remove_file(core_folder(&paths).join("files/libraries/org/a/a.jar")).unwrap();

    assert_damaged(copy(&cores, &key, &empty_dir(&tmp, "to")));

    assert!(!cores.has(&key, None));
    assert_eq!(left_in_store(&paths), 0);
}

#[test]
fn a_core_that_is_not_there_is_as_a_damaged_one() {
    let (tmp, paths) = sandbox();
    let cores = Cores::open(&paths);
    assert_damaged(copy(&cores, &key("26.4.1"), &empty_dir(&tmp, "to")));
}

#[test]
fn a_list_that_cannot_be_read_makes_no_core() {
    let (tmp, paths) = sandbox();
    let cores = Cores::open(&paths);
    let key = key("26.4.1");
    keep(&cores, &installed(&tmp, "from"), &key).unwrap();
    std::fs::write(core_folder(&paths).join("core.json"), "{").unwrap();

    assert!(!cores.has(&key, None));
    assert_eq!(cores.totals(), (0, 0));
    assert_damaged(copy(&cores, &key, &empty_dir(&tmp, "to")));
    assert_eq!(left_in_store(&paths), 0);

    // And can be kept anew.
    keep(&cores, &installed(&tmp, "again"), &key).unwrap();
    assert!(cores.has(&key, None));
}

#[test]
fn two_that_keep_the_same_core_leave_one() {
    let (tmp, paths) = sandbox();
    let cores = Cores::open(&paths);
    let key = key("26.4.1");
    let from = ["a", "b"].map(|name| installed(&tmp, name));

    for _ in 0..5 {
        std::thread::scope(|scope| {
            let kept = from
                .each_ref()
                .map(|from| scope.spawn(|| keep(&cores, from, &key)));
            for one in kept {
                one.join().unwrap().unwrap();
            }
        });
    }

    core_folder(&paths);
    assert_eq!(cores.totals().0, 1);
    let to = empty_dir(&tmp, "to");
    copy(&cores, &key, &to).unwrap();
    assert_eq!(files_of(&to), made(&CORE));
}

#[test]
fn what_was_broken_off_while_keeping_is_gone_at_the_next_start() {
    let (tmp, paths) = sandbox();
    let cores = Cores::open(&paths);
    keep(&cores, &installed(&tmp, "from"), &key("26.4.1")).unwrap();
    let broken = paths.cores().join("tmp-0123");
    write(&broken, "files/server.jar", "half");
    let strange = paths.cores().join("not ours");
    write(&strange, "file", "stays");
    drop(cores);

    let cores = Cores::open(&paths);

    assert!(!broken.exists());
    assert!(strange.join("file").is_file());
    assert!(cores.has(&key("26.4.1"), None));
}

#[test]
fn a_list_that_names_a_place_outside_is_refused() {
    let (tmp, paths) = sandbox();
    let cores = Cores::open(&paths);
    let key = key("26.4.1");
    let absolute = tmp.path().join("outside.jar");
    let absolute = absolute.to_str().unwrap().replace('\\', "/");
    let bad = [
        "../server.jar",
        "libraries/../../server.jar",
        "libraries\\..\\..\\server.jar",
        absolute.as_str(),
        "C:server.jar",
        "/server.jar",
        "eula.txt",
        "world/level.dat",
    ];
    for (number, path) in bad.into_iter().enumerate() {
        keep(&cores, &installed(&tmp, &format!("from{number}")), &key).unwrap();
        let folder = core_folder(&paths);
        // What a store that believed its list would find there.
        std::fs::write(folder.join("server.jar"), "the server").unwrap();
        std::fs::write(&absolute, "the server").unwrap();
        write(&folder.join("files"), "eula.txt", "the server");
        write(&folder.join("files"), "world/level.dat", "the server");
        edit_list(&paths, |list| {
            let files = list["list"]["files"].as_array_mut().unwrap();
            let server = files.iter_mut().find(|file| file["path"] == "server.jar");
            server.unwrap()["path"] = path.into();
        });
        let to = empty_dir(&tmp, &format!("to{number}"));

        assert!(!cores.has(&key, None), "{path}");
        assert_damaged(copy(&cores, &key, &to));

        assert_eq!(files_of(&to), made(&[]), "{path}");
        assert!(!tmp.path().join("server.jar").exists(), "{path}");
        assert_eq!(left_in_store(&paths), 0, "{path}");
    }
}

#[test]
fn a_link_in_the_store_is_refused() {
    let (tmp, paths) = sandbox();
    let cores = Cores::open(&paths);
    let key = key("26.4.1");
    keep(&cores, &installed(&tmp, "from"), &key).unwrap();
    // The same files, but elsewhere.
    let elsewhere = tmp.path().join("elsewhere");
    let libraries = core_folder(&paths).join("files").join("libraries");
    std::fs::rename(&libraries, &elsewhere).unwrap();
    junction(&libraries, &elsewhere);

    assert_damaged(copy(&cores, &key, &empty_dir(&tmp, "to")));

    assert_eq!(left_in_store(&paths), 0);
    assert!(elsewhere.join("org/a/a.jar").is_file(), "it is not ours");
}

#[test]
fn a_file_that_is_there_already_is_not_replaced() {
    let (tmp, paths) = sandbox();
    let cores = Cores::open(&paths);
    let key = key("26.4.1");
    keep(&cores, &installed(&tmp, "from"), &key).unwrap();
    let to = empty_dir(&tmp, "to");
    write(&to, "server.jar", "of the user");

    let copied = copy(&cores, &key, &to);

    assert!(matches!(copied, Err(Error::Exists { .. })), "{copied:?}");
    assert_eq!(files_of(&to)["server.jar"], "of the user");
    assert!(cores.has(&key, None), "nothing is wrong with the core");
}

#[test]
fn nothing_is_written_through_a_link_in_the_target() {
    let (tmp, paths) = sandbox();
    let cores = Cores::open(&paths);
    let key = key("26.4.1");
    keep(&cores, &installed(&tmp, "from"), &key).unwrap();
    let to = empty_dir(&tmp, "to");
    let elsewhere = empty_dir(&tmp, "elsewhere");
    junction(&to.join("libraries"), &elsewhere);

    let copied = copy(&cores, &key, &to);

    assert!(matches!(copied, Err(Error::Link { .. })), "{copied:?}");
    assert_eq!(files_of(&elsewhere), made(&[]));
    assert!(cores.has(&key, None));
}

#[test]
fn a_cancelled_copy_leaves_the_core() {
    let (tmp, paths) = sandbox();
    let cores = Cores::open(&paths);
    let key = key("26.4.1");
    keep(&cores, &installed(&tmp, "from"), &key).unwrap();
    let cancel = CancellationToken::new();
    cancel.cancel();

    let copied = cores.copy_into(&key, &empty_dir(&tmp, "to"), &|_, _| {}, &cancel);

    assert!(matches!(copied, Err(Error::Cancelled)), "{copied:?}");
    assert!(cores.has(&key, None));
}

#[test]
fn another_checksum_of_the_publisher_is_another_core() {
    let (tmp, paths) = sandbox();
    let cores = Cores::open(&paths);
    let key = key("26.4.1");
    let from = installed(&tmp, "from");
    let kept = |published| cores.keep(&from, &key, &jar("server.jar"), 25, published);
    kept(Some("aa11")).unwrap();

    assert!(cores.has(&key, Some("aa11")));
    assert!(cores.has(&key, Some("AA11")), "it is the same number");
    assert!(cores.has(&key, None), "offline, what is kept is used");
    assert!(!cores.has(&key, Some("bb22")));

    // What is then downloaded takes its place.
    write(&from, "server.jar", "a newer server");
    let list = kept(Some("bb22")).unwrap();
    assert_eq!(list.published.as_deref(), Some("bb22"));
    assert!(cores.has(&key, Some("bb22")));
    assert!(!cores.has(&key, Some("aa11")));
    core_folder(&paths);
    let to = empty_dir(&tmp, "to");
    copy(&cores, &key, &to).unwrap();
    assert_eq!(files_of(&to)["server.jar"], "a newer server");
}

#[test]
fn another_build_or_loader_is_another_core() {
    let (tmp, paths) = sandbox();
    let cores = Cores::open(&paths);
    keep(&cores, &installed(&tmp, "from"), &key("26.4.1")).unwrap();
    let others = [
        CoreKey {
            build: "8".to_string(),
            ..key("26.4.1")
        },
        CoreKey {
            kind: ServerKind::Purpur,
            ..key("26.4.1")
        },
        key("26.4"),
        // Text from outside is never a path.
        key("..\\..\\x"),
    ];
    for other in &others {
        assert!(!cores.has(other, None), "{other:?}");
    }
    keep(&cores, &installed(&tmp, "again"), &others[3]).unwrap();
    assert_eq!(cores.totals().0, 2);
    assert_eq!(left_in_store(&paths), 2);
}

#[test]
fn unused_for_thirty_days_goes_and_one_in_use_stays() {
    let (tmp, paths) = sandbox();
    let cores = Cores::open(&paths);
    let key = key("26.4.1");
    keep(&cores, &installed(&tmp, "from"), &key).unwrap();
    let now = SystemTime::now();

    cores.expire(now + 29 * DAY);
    assert!(cores.has(&key, None));

    let asked = AtomicBool::new(false);
    cores
        .copy_into(
            &key,
            &empty_dir(&tmp, "to"),
            &|_, _| {
                cores.expire(now + 31 * DAY);
                assert!(cores.has(&key, None), "it is in use");
                asked.store(true, Ordering::Relaxed);
            },
            &CancellationToken::new(),
        )
        .unwrap();
    assert!(asked.load(Ordering::Relaxed));

    cores.expire(now + 31 * DAY);
    assert!(!cores.has(&key, None));
    assert_eq!(left_in_store(&paths), 0);
}

#[test]
fn using_a_core_starts_its_thirty_days_anew() {
    let (tmp, paths) = sandbox();
    let cores = Cores::open(&paths);
    let key = key("26.4.1");
    keep(&cores, &installed(&tmp, "from"), &key).unwrap();
    edit_list(&paths, |list| {
        list["used"]["secs_since_epoch"] = 0.into();
    });

    copy(&cores, &key, &empty_dir(&tmp, "to")).unwrap();
    cores.expire(SystemTime::now() + 29 * DAY);

    assert!(cores.has(&key, None));
}

#[test]
fn emptying_leaves_what_is_in_use() {
    let (tmp, paths) = sandbox();
    let cores = Arc::clone(&Cores::open(&paths));
    let (used, idle) = (key("26.4.1"), key("1.20.1"));
    keep(&cores, &installed(&tmp, "a"), &used).unwrap();
    keep(&cores, &installed(&tmp, "b"), &idle).unwrap();

    cores
        .copy_into(
            &used,
            &empty_dir(&tmp, "to"),
            &|_, _| {
                cores.empty().unwrap();
                assert!(cores.has(&used, None));
                assert!(!cores.has(&idle, None));
            },
            &CancellationToken::new(),
        )
        .unwrap();

    assert!(!cores.has(&idle, None));
    cores.empty().unwrap();
    assert_eq!(cores.totals(), (0, 0));
    assert_eq!(left_in_store(&paths), 0);
}

#[test]
fn a_store_that_holds_nothing_yet_is_empty() {
    let (_tmp, paths) = sandbox();
    let cores = Cores::open(&paths);
    assert_eq!(cores.totals(), (0, 0));
    cores.expire(SystemTime::now());
    cores.empty().unwrap();
    assert!(!paths.cores().exists());
}

#[test]
fn the_folder_of_the_cores_cannot_hold_a_server() {
    let (_tmp, paths) = sandbox();
    assert_eq!(paths.cores(), paths.cache.join("cores"));
    let store = Store::open(&paths).unwrap();
    let config = ServerConfig {
        schema: 1,
        id: "a".to_string(),
        name: "a".to_string(),
        kind: ServerKind::Paper,
        loader: None,
        game: "26.4.1".to_string(),
        build: "7".to_string(),
        java: JavaChoice::Auto,
        java_major: 25,
        memory_mb: 1024,
        jvm_args: String::new(),
        launch: jar("server.jar"),
        color: 0,
        settings_ready: false,
    };
    let added = store.add(&paths.cores().join("a"), &config);
    assert!(matches!(added, Err(Error::OwnFolder(_))), "{added:?}");
}

/// Keeps `file` open so that no one else can open it, or with `share` 3, so that
/// no one can rename or delete it.
fn hold_open(file: &Path, share: u32) -> File {
    let mut options = File::options();
    options.read(true).share_mode(share).open(file).unwrap()
}

/// Lets go of `held` a moment later.
fn release_soon(held: File) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(400));
        drop(held);
    })
}

fn icacls(file: &Path, change: &[&str]) {
    let done = std::process::Command::new("icacls")
        .arg(file)
        .args(change)
        .output()
        .unwrap();
    assert!(done.status.success(), "{done:?}");
}

/// Everyone, whatever the language of Windows calls them.
const DENY_READ: [&str; 2] = ["/deny", "*S-1-1-0:(RD)"];
const ALLOW_READ: [&str; 2] = ["/remove:d", "*S-1-1-0"];

/// A limit on waiting for a test whose file stays held to the end.
const SHORT: Duration = Duration::from_millis(200);

/// A store with the core of `CORE`, and its key.
fn stored(tmp: &TempDir, paths: &Paths) -> (Arc<Cores>, CoreKey) {
    let cores = Cores::open(paths);
    let key = key("26.4.1");
    keep(&cores, &installed(tmp, "from"), &key).unwrap();
    (cores, key)
}

#[test]
fn a_file_that_is_held_for_a_moment_is_waited_for() {
    let (tmp, paths) = sandbox();
    let (cores, key) = stored(&tmp, &paths);
    let release = release_soon(hold_open(&core_folder(&paths).join("files/server.jar"), 0));

    let to = empty_dir(&tmp, "to");
    copy(&cores, &key, &to).unwrap();

    release.join().unwrap();
    assert_eq!(files_of(&to), made(&CORE));
}

#[test]
fn a_locked_file_is_no_damage() {
    let (tmp, paths) = sandbox();
    let (_, key) = stored(&tmp, &paths);
    let cores = Cores::open_with_limit(&paths, SHORT);
    let file = core_folder(&paths).join("files/server.jar");
    let lock = File::options().read(true).write(true).open(file).unwrap();
    lock.lock().unwrap();

    let copied = copy(&cores, &key, &empty_dir(&tmp, "to"));

    assert!(matches!(copied, Err(Error::InUse { .. })), "{copied:?}");
    drop(lock);
    copy(&cores, &key, &empty_dir(&tmp, "after")).unwrap();
}

#[test]
fn a_file_that_may_not_be_read_is_no_damage() {
    let (tmp, paths) = sandbox();
    let (_, key) = stored(&tmp, &paths);
    let cores = Cores::open_with_limit(&paths, SHORT);
    // icacls takes no `/`.
    let file = core_folder(&paths).join("files").join("server.jar");
    icacls(&file, &DENY_READ);

    let copied = copy(&cores, &key, &empty_dir(&tmp, "to"));

    assert!(file.exists(), "the core is gone: {copied:?}");
    icacls(&file, &ALLOW_READ);
    assert!(matches!(copied, Err(Error::Io { .. })), "{copied:?}");
    copy(&cores, &key, &empty_dir(&tmp, "after")).unwrap();
}

#[test]
fn a_list_that_may_not_be_read_is_no_damage() {
    let (tmp, paths) = sandbox();
    let (_, key) = stored(&tmp, &paths);
    let cores = Cores::open_with_limit(&paths, SHORT);
    let file = core_folder(&paths).join("core.json");
    icacls(&file, &DENY_READ);

    cores.expire(SystemTime::now());
    assert!(file.exists(), "it did not expire");
    let copied = copy(&cores, &key, &empty_dir(&tmp, "to"));

    icacls(&file, &ALLOW_READ);
    assert!(matches!(copied, Err(Error::Io { .. })), "{copied:?}");
    assert!(cores.has(&key, None));
}

#[test]
fn nothing_is_kept_without_a_file_to_start() {
    let (tmp, paths) = sandbox();
    let cores = Cores::open(&paths);
    let from = installed(&tmp, "from");
    let none = LaunchSpec::ArgFiles { files: Vec::new() };

    let kept = cores.keep(&from, &key("26.4.1"), &none, 25, None);

    assert!(matches!(kept, Err(Error::NothingToStart)), "{kept:?}");
    assert_eq!(left_in_store(&paths), 0);
}

#[test]
fn a_list_that_could_not_be_copied_and_started_is_damaged() {
    let (tmp, paths) = sandbox();
    let cores = Cores::open(&paths);
    let key = key("26.4.1");
    let launch = |launch: LaunchSpec| serde_json::to_value(launch).unwrap();
    let named = |path: &str, list: &serde_json::Value| {
        let mut file = list["list"]["files"][0].clone();
        file["path"] = path.into();
        file
    };
    type Edit<'a> = &'a dyn Fn(&mut serde_json::Value);
    let cases: [(&str, Edit); 5] = [
        ("nothing to start", &|list| {
            list["list"]["launch"] = launch(LaunchSpec::ArgFiles { files: Vec::new() });
        }),
        ("what starts it is not in it", &|list| {
            list["list"]["launch"] = launch(jar("other.jar"));
        }),
        ("twice but for case", &|list| {
            let again = named("SERVER.JAR", list);
            let server = named("server.jar", list);
            let files = list["list"]["files"].as_array_mut().unwrap();
            files.extend([server, again]);
        }),
        ("the same path twice", &|list| {
            let again = list["list"]["files"][0].clone();
            list["list"]["files"].as_array_mut().unwrap().push(again);
        }),
        ("one lies in the other", &|list| {
            let inside = named("Libraries/ORG", list);
            list["list"]["files"].as_array_mut().unwrap().push(inside);
        }),
    ];
    for (number, (what, edit)) in cases.into_iter().enumerate() {
        keep(&cores, &installed(&tmp, &format!("from{number}")), &key).unwrap();
        edit_list(&paths, edit);

        assert!(!cores.has(&key, None), "{what}");
        assert_damaged(copy(&cores, &key, &empty_dir(&tmp, &format!("to{number}"))));
        assert_eq!(left_in_store(&paths), 0, "{what}");
    }
}

/// The paths of an app whose user keeps the cache below `tmp/usb`.
fn chosen_cache(tmp: &TempDir, base: &Paths) -> Paths {
    places::change(base, Kind::Cache, &tmp.path().join("usb")).unwrap();
    places::open(base).unwrap()
}

#[test]
fn a_cache_that_is_not_ours_any_more_is_left_alone() {
    let (tmp, base) = sandbox();
    let paths = chosen_cache(&tmp, &base);
    let (cores, key) = stored(&tmp, &paths);
    write(&paths.cores().join("tmp-left"), "file", "half");
    // Another folder where ours was, with the same in it.
    std::fs::rename(tmp.path().join("usb"), tmp.path().join("away")).unwrap();
    std::fs::create_dir_all(&paths.cache).unwrap();
    let ours = tmp
        .path()
        .join("away")
        .join(paths.cores().strip_prefix(tmp.path().join("usb")).unwrap());
    std::fs::rename(ours, paths.cores()).unwrap();

    assert!(!cores.has(&key, None));
    assert_eq!(cores.totals(), (0, 0));
    cores.expire(SystemTime::now() + 31 * DAY);
    Cores::open(&paths);
    let emptied = cores.empty();

    assert!(emptied.is_err(), "{emptied:?}");
    assert_eq!(left_in_store(&paths), 2);
}

#[test]
fn emptying_says_that_the_drive_is_away() {
    let (tmp, base) = sandbox();
    let paths = chosen_cache(&tmp, &base);
    let (cores, _) = stored(&tmp, &paths);
    std::fs::rename(tmp.path().join("usb"), tmp.path().join("away")).unwrap();

    let emptied = cores.empty();

    let away = matches!(emptied, Err(Error::PlaceAway(Kind::Cache)));
    assert!(away, "{emptied:?}");
}

#[test]
fn nothing_is_written_through_a_target_that_is_a_link() {
    let (tmp, paths) = sandbox();
    let (cores, key) = stored(&tmp, &paths);
    let elsewhere = empty_dir(&tmp, "elsewhere");
    let to = tmp.path().join("to");
    junction(&to, &elsewhere);

    let copied = copy(&cores, &key, &to);

    assert!(matches!(copied, Err(Error::Link { .. })), "{copied:?}");
    assert_eq!(files_of(&elsewhere), made(&[]));
    assert!(cores.has(&key, None));
}

#[test]
fn the_folder_of_a_core_that_is_a_link_is_none() {
    let (tmp, paths) = sandbox();
    let (cores, key) = stored(&tmp, &paths);
    let folder = core_folder(&paths);
    let elsewhere = tmp.path().join("elsewhere");
    std::fs::rename(&folder, &elsewhere).unwrap();
    junction(&folder, &elsewhere);

    assert!(!cores.has(&key, None));
    assert_eq!(cores.totals(), (0, 0));
    assert_damaged(copy(&cores, &key, &empty_dir(&tmp, "to")));

    assert_eq!(left_in_store(&paths), 0);
    assert!(
        elsewhere.join("files/server.jar").is_file(),
        "it is not ours"
    );
}

#[test]
fn what_is_left_over_goes_when_cores_expire() {
    let (tmp, paths) = sandbox();
    let (cores, key) = stored(&tmp, &paths);
    let left = paths.cores().join("tmp-0123");
    write(&left, "files/server.jar", "half");

    cores.expire(SystemTime::now());

    assert!(!left.exists());
    assert!(cores.has(&key, None));
}

#[test]
fn a_core_that_is_held_for_a_moment_still_makes_way() {
    let (tmp, paths) = sandbox();
    let cores = Cores::open(&paths);
    let key = key("26.4.1");
    let from = installed(&tmp, "from");
    let kept = |published| cores.keep(&from, &key, &jar("server.jar"), 25, published);
    kept(Some("aa")).unwrap();
    let release = release_soon(hold_open(&core_folder(&paths).join("files/server.jar"), 3));

    kept(Some("bb")).unwrap();

    release.join().unwrap();
    assert!(cores.has(&key, Some("bb")));
    core_folder(&paths);
}

/// Opens `file` with a lock on all of it, so that no one else can read it.
fn locked(file: &Path) -> File {
    let locked = File::options().read(true).write(true).open(file).unwrap();
    locked.lock().unwrap();
    locked
}

/// Lets go of `held` once `after` has passed.
fn release_after(after: Duration, held: File) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        std::thread::sleep(after);
        drop(held);
    })
}

#[test]
fn one_use_waits_one_limit_for_all_that_holds_it_up() {
    let (tmp, paths) = sandbox();
    let (_, key) = stored(&tmp, &paths);
    let limit = Duration::from_secs(1);
    let cores = Cores::open_with_limit(&paths, limit);
    let files = core_folder(&paths).join("files");
    // Each is let go within a limit of the time it is met, but not both
    // within one: first a file that cannot be opened, then one that cannot be
    // read.
    let first = hold_open(&files.join("libraries/org/a/a.jar"), 0);
    let second = locked(&files.join("server.jar"));
    let release = [
        release_after(limit * 7 / 10, first),
        release_after(limit * 14 / 10, second),
    ];

    let copied = copy(&cores, &key, &empty_dir(&tmp, "to"));

    for release in release {
        release.join().unwrap();
    }
    assert!(matches!(copied, Err(Error::InUse { .. })), "{copied:?}");
}

#[test]
fn a_wait_ends_when_it_is_cancelled() {
    let (tmp, paths) = sandbox();
    let (cores, key) = stored(&tmp, &paths);
    let held = hold_open(&core_folder(&paths).join("files/server.jar"), 0);
    let cancel = CancellationToken::new();
    let cancelling = cancel.clone();
    let cancelled = std::thread::spawn(move || {
        std::thread::sleep(SHORT);
        cancelling.cancel();
    });
    let start = std::time::Instant::now();

    let copied = cores.copy_into(&key, &empty_dir(&tmp, "to"), &|_, _| {}, &cancel);

    cancelled.join().unwrap();
    drop(held);
    assert!(matches!(copied, Err(Error::Cancelled)), "{copied:?}");
    // Well before the five seconds it would else wait.
    assert!(
        start.elapsed() < Duration::from_secs(3),
        "{:?}",
        start.elapsed()
    );
}

#[test]
fn looking_at_the_store_waits_for_nothing() {
    let (tmp, paths) = sandbox();
    let (cores, key) = stored(&tmp, &paths);
    let held = hold_open(&core_folder(&paths).join("core.json"), 0);
    let start = std::time::Instant::now();

    assert!(!cores.has(&key, None));
    assert_eq!(cores.totals(), (0, 0));

    // Well before the five seconds either would else wait.
    assert!(
        start.elapsed() < Duration::from_secs(3),
        "{:?}",
        start.elapsed()
    );
    drop(held);
    assert!(cores.has(&key, None));
    assert_eq!(cores.totals().0, 1);
}

#[test]
fn keeping_does_not_wait_for_a_file_of_the_install() {
    let (tmp, paths) = sandbox();
    let cores = Cores::open(&paths);
    let from = installed(&tmp, "from");
    let _lock = locked(&from.join("server.jar"));
    let start = std::time::Instant::now();

    let kept = keep(&cores, &from, &key("26.4.1"));

    assert!(
        start.elapsed() < Duration::from_secs(3),
        "{:?}",
        start.elapsed()
    );
    assert!(kept.is_err(), "{kept:?}");
    assert_eq!(left_in_store(&paths), 0);
}
