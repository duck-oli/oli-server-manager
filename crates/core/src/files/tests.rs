use std::fs::{File, FileTimes, OpenOptions};
use std::io::ErrorKind;
use std::os::windows::fs::{FileTimesExt, MetadataExt, OpenOptionsExt};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use tempfile::TempDir;
use trash::TrashItem;
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_TEMPORARY, FILE_FLAG_BACKUP_SEMANTICS, FILE_SHARE_READ, FILE_WRITE_ATTRIBUTES,
};

use super::bin::{now, refusal};
use super::handles::take_back_with;
use super::*;
use crate::Error;
use crate::http::handle;
use crate::model::{JavaChoice, LaunchSpec, ServerConfig, ServerKind};
use crate::store::at_save::{At, PLAIN_DRIVE, once};

/// A Recycle Bin that keeps things in a folder of the test.
#[derive(Clone)]
struct Fake(Arc<Mutex<Held>>);

struct Held {
    folder: PathBuf,
    /// Where each thing was, where it is kept, and when it came.
    items: Vec<(PathBuf, PathBuf, i64)>,
    count: usize,
    /// How often the bin was looked into.
    listings: usize,
    /// Whether it can be looked into.
    lists: bool,
    /// Items it shows besides what it keeps.
    others: Vec<TrashItem>,
    /// Names that are refused, and how.
    refuses: Vec<(String, Refused)>,
    restores: bool,
    asked: usize,
    /// Run when something of this name is recycled, as another program might
    /// meanwhile.
    meanwhile: Option<(String, Box<dyn FnOnce() + Send>)>,
}

impl Fake {
    fn held(&self) -> std::sync::MutexGuard<'_, Held> {
        self.0.lock().unwrap()
    }

    fn refuse(&self, name: &str, how: Refused) {
        self.held().refuses.push((name.into(), how));
    }

    fn meanwhile(&self, name: &str, happens: impl FnOnce() + Send + 'static) {
        self.held().meanwhile = Some((name.into(), Box::new(happens)));
    }

    /// The names of what is in the bin.
    fn names(&self) -> Vec<String> {
        let mut names: Vec<String> = self
            .held()
            .items
            .iter()
            .map(|(was, ..)| was.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }
}

impl RecycleBin for Fake {
    fn recycle(&self, path: &Path) -> std::result::Result<(), Refused> {
        let mut held = self.held();
        held.asked += 1;
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        if held.meanwhile.as_ref().is_some_and(|(at, _)| *at == name)
            && let Some((_, happens)) = held.meanwhile.take()
        {
            happens();
        }
        if let Some((_, how)) = held.refuses.iter().find(|(refused, _)| *refused == name) {
            return Err(how.clone());
        }
        held.count += 1;
        let kept = held.folder.join(held.count.to_string());
        std::fs::rename(path, &kept).map_err(|error| Refused::Other(error.to_string()))?;
        held.items.push((path.to_path_buf(), kept, now()));
        Ok(())
    }

    fn items(&self) -> std::result::Result<Vec<TrashItem>, String> {
        let mut held = self.held();
        held.listings += 1;
        if !held.lists {
            return Err("cannot look".into());
        }
        let kept = held
            .items
            .iter()
            .map(|(was, kept, when)| item(was, kept, *when));
        Ok(kept.chain(held.others.iter().cloned()).collect())
    }

    fn restore(&self, item: &TrashItem) -> std::result::Result<(), String> {
        let mut held = self.held();
        if !held.restores {
            return Err("locked".into());
        }
        let at = held
            .items
            .iter()
            .position(|(_, kept, _)| kept.as_os_str() == item.id)
            .ok_or("not in the bin")?;
        let (_, kept, _) = held.items.remove(at);
        std::fs::rename(kept, item.original_path()).map_err(|error| error.to_string())
    }
}

/// An item as the shell shows one, with the place it was in spelled plainly.
fn item(was: &Path, kept: &Path, when: i64) -> TrashItem {
    let parent = was.parent().unwrap().to_str().unwrap();
    // Of a share too: with only `\\?\` gone it would be a place in the checkout.
    let plain = parent
        .replacen(r"\\?\UNC\", r"\\", 1)
        .trim_start_matches(r"\\?\")
        .to_string();
    TrashItem {
        id: kept.as_os_str().to_os_string(),
        name: was.file_name().unwrap().to_os_string(),
        original_parent: plain.into(),
        time_deleted: when,
    }
}

struct Sandbox {
    tmp: TempDir,
    dir: PathBuf,
    bin: Fake,
}

impl Sandbox {
    fn new() -> Sandbox {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("server");
        let folder = tmp.path().join("bin");
        std::fs::create_dir(&dir).unwrap();
        std::fs::create_dir(&folder).unwrap();
        let bin = Fake(Arc::new(Mutex::new(Held {
            folder,
            items: Vec::new(),
            count: 0,
            refuses: Vec::new(),
            restores: true,
            asked: 0,
            meanwhile: None,
            listings: 0,
            lists: true,
            others: Vec::new(),
        })));
        Sandbox { tmp, dir, bin }
    }

    fn files(&self, running: bool) -> ServerFiles {
        let config = ServerConfig {
            schema: 1,
            id: "a".into(),
            name: "a".into(),
            kind: ServerKind::Vanilla,
            loader: None,
            game: "26.4.1".into(),
            build: "26.4.1".into(),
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
        let server = Server {
            dir: self.dir.clone(),
            config,
        };
        let mut files = ServerFiles::open(&server, running);
        files.bin = Box::new(self.bin.clone());
        files
    }

    fn put(&self, name: &str, text: &str) -> PathBuf {
        let path = self.tmp.path().join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, text).unwrap();
        path
    }

    fn read(&self, name: &str) -> Option<String> {
        std::fs::read_to_string(self.tmp.path().join(name)).ok()
    }

    /// The names in a folder of the test, sorted.
    fn names(&self, folder: &str) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(self.tmp.path().join(folder))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    fn junction(&self, link: &str, target: &str) {
        let plain = |name: &str| self.tmp.path().join(name).components().collect::<PathBuf>();
        let made = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .args([plain(link), plain(target)])
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");
    }
}

fn rel(path: &str) -> RelPath {
    RelPath::parse(path).unwrap()
}

fn is_link<T: std::fmt::Debug>(result: Result<T>) {
    assert!(matches!(result, Err(Error::Link { .. })), "{result:?}");
}

#[test]
fn links_are_not_followed() {
    let sandbox = Sandbox::new();
    sandbox.put("outside/a.txt", "outside");
    sandbox.put("outside/deep/b.txt", "outside");
    sandbox.put("from/a.txt", "imported");
    sandbox.put("from/link", "a file of the link's name");
    sandbox.junction("server/link", "outside");
    let files = sandbox.files(false);

    let listed = files.list(&RelPath::root()).unwrap();
    assert_eq!((listed[0].kind, listed[0].size), (EntryKind::Link, None));
    is_link(files.list(&rel("link")));
    is_link(files.list(&rel("link/deep")));
    is_link(files.read_text(&rel("link/a.txt")));
    is_link(files.read_text(&rel("link")));
    is_link(files.create_dir(&rel("link/new")));
    is_link(files.rename(&rel("link/a.txt"), "c.txt"));
    is_link(files.trash(&[rel("link/a.txt")], true));
    let source = sandbox.tmp.path().join("from/a.txt");
    for on_conflict in [OnConflict::Ask, OnConflict::Replace, OnConflict::KeepBoth] {
        let sources = std::slice::from_ref(&source);
        is_link(files.import(sources, &rel("link"), on_conflict));
    }
    assert!(files.search("b.txt", 10).is_empty());

    // A folder that became a link after it was read is not written through.
    sandbox.put("server/sub/a.txt", "outside");
    let read = files.read_text(&rel("sub/a.txt")).unwrap();
    std::fs::remove_dir_all(sandbox.dir.join("sub")).unwrap();
    sandbox.junction("server/sub", "outside");
    is_link(files.write_text(&rel("sub/a.txt"), &read, "changed"));

    // Replacing a link replaces the link.
    let source = sandbox.tmp.path().join("from/link");
    files
        .import(&[source], &RelPath::root(), OnConflict::Replace)
        .unwrap();
    assert_eq!(
        sandbox.read("server/link").as_deref(),
        Some("a file of the link's name")
    );

    files.trash(&[rel("sub")], false).unwrap();
    assert!(std::fs::symlink_metadata(sandbox.dir.join("sub")).is_err());
    assert_eq!(sandbox.bin.names(), ["link", "sub"]);
    assert_eq!(sandbox.names("outside"), ["a.txt", "deep"]);
    assert_eq!(sandbox.read("outside/a.txt").as_deref(), Some("outside"));
    assert_eq!(sandbox.names("outside/deep"), ["b.txt"]);
}

#[test]
fn the_folders_on_the_way_are_held() {
    let sandbox = Sandbox::new();
    sandbox.put("server/a/b/c.txt", "x");
    let files = sandbox.files(false);
    let place = files.place(&rel("a/b/c.txt")).unwrap();
    // None of them can be swapped for a link.
    for folder in ["server", "server/a", "server/a/b"] {
        let moved = sandbox.tmp.path().join("moved");
        let renamed = std::fs::rename(sandbox.tmp.path().join(folder), moved);
        assert!(renamed.is_err(), "{folder}");
    }
    drop(place);
    std::fs::rename(sandbox.dir.join("a"), sandbox.dir.join("z")).unwrap();
}

#[test]
fn no_recycle_bin() {
    let sandbox = Sandbox::new();
    sandbox.put("server/a.txt", "old");
    sandbox.put("from/a.txt", "new");
    sandbox.bin.refuse("a.txt", Refused::NoBin);
    let files = sandbox.files(false);

    let trashed = files.trash(&[rel("a.txt")], true);
    assert!(
        matches!(&trashed, Err(Error::NoRecycleBin { name }) if name == "a.txt"),
        "{trashed:?}"
    );
    let source = sandbox.tmp.path().join("from/a.txt");
    let replaced = files.import(&[source], &RelPath::root(), OnConflict::Replace);
    assert!(
        matches!(replaced, Err(Error::NoRecycleBin { .. })),
        "{replaced:?}"
    );
    assert_eq!(sandbox.read("server/a.txt").as_deref(), Some("old"));
    assert_eq!(sandbox.names("server"), ["a.txt"]);
}

#[test]
fn the_shell_says_why_it_cannot_recycle() {
    let why = |code: u32| refusal(code as i32, "why".into());
    for code in [0x8027_0036, 0x8027_0037, 0x8027_0038, 0x8027_003A] {
        assert!(matches!(why(code), Refused::NoBin), "{code:#x}");
    }
    for code in [0x8027_0027, 0x8007_0020] {
        assert!(matches!(why(code), Refused::InUse), "{code:#x}");
    }
    // Only a stated reason lets anything be deleted for good.
    for code in [0x8027_0035, 0x8007_0005] {
        assert!(
            matches!(why(code), Refused::Other(text) if text == "why"),
            "{code:#x}"
        );
    }
}

#[test]
fn several_are_all_checked_and_all_or_none_are_trashed() {
    let sandbox = Sandbox::new();
    for name in ["a", "b", "c", "world/level.dat"] {
        sandbox.put(&format!("server/{name}"), name);
    }
    let files = sandbox.files(false);
    for bad in ["missing", "world", "server.json"] {
        assert!(files.trash(&[rel("a"), rel(bad)], false).is_err(), "{bad}");
    }
    assert_eq!(sandbox.bin.held().asked, 0);

    sandbox.bin.refuse("c", Refused::InUse);
    let trashed = files.trash(&[rel("a"), rel("b"), rel("c")], false);
    assert!(
        matches!(&trashed, Err(Error::InUse { name }) if name == "c"),
        "{trashed:?}"
    );
    assert_eq!(sandbox.names("server"), ["a", "b", "c", "world"]);
    assert!(sandbox.bin.names().is_empty());

    // What cannot be brought back is named.
    sandbox.bin.held().restores = false;
    let trashed = files.trash(&[rel("a"), rel("b"), rel("c")], false);
    assert!(
        matches!(&trashed, Err(Error::LeftInRecycleBin { names }) if *names == ["b", "a"]),
        "{trashed:?}"
    );
    assert_eq!(sandbox.bin.names(), ["a", "b"]);
}

#[test]
fn a_confirmed_world_is_trashed_and_comes_back() {
    let sandbox = Sandbox::new();
    sandbox.put("server/world/level.dat", "level");
    sandbox.put("server/maps/deep/a.txt", "a");
    let files = sandbox.files(false);
    let undo = files
        .trash(&[rel("World"), rel("maps/deep/a.txt")], true)
        .unwrap();
    assert_eq!(sandbox.names("server"), ["maps"]);
    // The folder it was in is made again.
    std::fs::remove_dir_all(sandbox.dir.join("maps")).unwrap();
    files.undo(undo).unwrap();
    assert_eq!(
        sandbox.read("server/world/level.dat").as_deref(),
        Some("level")
    );
    assert_eq!(sandbox.read("server/maps/deep/a.txt").as_deref(), Some("a"));
    assert!(sandbox.bin.names().is_empty());
}

#[test]
fn replaced_things_go_to_the_recycle_bin() {
    let sandbox = Sandbox::new();
    sandbox.put("server/mods/a.jar", "old a");
    sandbox.put("server/mods/pack/keep.txt", "old");
    sandbox.put("from/A.jar", "new a");
    sandbox.put("from/pack/new.txt", "new");
    let files = sandbox.files(false);
    let from = |name: &str| sandbox.tmp.path().join("from").join(name);
    let done = files
        .import(
            &[from("A.jar"), from("pack")],
            &rel("mods"),
            OnConflict::Replace,
        )
        .unwrap();
    assert_eq!(
        done,
        Imported::Done {
            added: vec![rel("mods/A.jar"), rel("mods/pack")],
            skipped: Vec::new(),
        }
    );
    assert_eq!(sandbox.names("server/mods"), ["A.jar", "pack"]);
    assert_eq!(sandbox.names("server/mods/pack"), ["new.txt"]);
    assert_eq!(sandbox.read("server/mods/A.jar").as_deref(), Some("new a"));
    assert_eq!(sandbox.bin.names(), ["a.jar", "pack"]);

    // A file put over itself is still there.
    let own = sandbox.dir.join("mods/A.jar");
    files
        .import(&[own], &rel("mods"), OnConflict::Replace)
        .unwrap();
    assert_eq!(sandbox.read("server/mods/A.jar").as_deref(), Some("new a"));
}

#[test]
fn a_failed_replacement_puts_everything_back() {
    let sandbox = Sandbox::new();
    sandbox.put("server/a", "old a");
    sandbox.put("server/c", "old c");
    for name in ["a", "b", "c"] {
        sandbox.put(&format!("from/{name}"), "new");
    }
    sandbox.bin.refuse("c", Refused::InUse);
    let sources = ["a", "b", "c"].map(|name| sandbox.tmp.path().join("from").join(name));
    let result = sandbox
        .files(false)
        .import(&sources, &RelPath::root(), OnConflict::Replace);
    assert!(matches!(result, Err(Error::InUse { .. })), "{result:?}");
    assert_eq!(sandbox.names("server"), ["a", "c"]);
    assert_eq!(sandbox.read("server/a").as_deref(), Some("old a"));
    assert_eq!(sandbox.read("server/c").as_deref(), Some("old c"));
    assert!(sandbox.bin.names().is_empty());
}

#[test]
fn only_what_was_checked_is_replaced() {
    let sandbox = Sandbox::new();
    sandbox.put("server/a", "old");
    sandbox.put("from/a", "new");
    sandbox.put("from/b", "new");
    let appears = sandbox.dir.join("b");
    sandbox
        .bin
        .meanwhile("a", move || std::fs::write(appears, "theirs").unwrap());
    let sources = ["a", "b"].map(|name| sandbox.tmp.path().join("from").join(name));
    let result = sandbox
        .files(false)
        .import(&sources, &RelPath::root(), OnConflict::Replace);
    assert!(
        matches!(&result, Err(Error::Exists { name }) if name == "b"),
        "{result:?}"
    );
    assert_eq!(sandbox.read("server/a").as_deref(), Some("old"));
    assert_eq!(sandbox.read("server/b").as_deref(), Some("theirs"));
    assert_eq!(sandbox.names("server"), ["a", "b"]);
}

#[test]
fn import_respects_the_guards() {
    let sandbox = Sandbox::new();
    sandbox.put("server/world/level.dat", "old");
    sandbox.put("server/server.jar", "old");
    sandbox.put("from/level.dat", "new");
    sandbox.put("from/server.jar", "new");
    sandbox.put("from/world/level.dat", "new");
    let from = |name: &str| sandbox.tmp.path().join("from").join(name);
    let running = sandbox.files(true);
    for (source, into) in [("level.dat", "world"), ("server.jar", ""), ("world", "")] {
        let result = running.import(&[from(source)], &rel(into), OnConflict::Replace);
        assert!(
            matches!(result, Err(Error::Locked { .. })),
            "{source}: {result:?}"
        );
    }
    assert_eq!(sandbox.bin.held().asked, 0);
    // Keeping both replaces nothing.
    running
        .import(&[from("level.dat")], &rel("world"), OnConflict::KeepBoth)
        .unwrap();
    // Nothing to confirm with: the screen asks before it replaces.
    sandbox
        .files(false)
        .import(&[from("world")], &RelPath::root(), OnConflict::Replace)
        .unwrap();
    assert_eq!(
        sandbox.read("server/world/level.dat").as_deref(),
        Some("new")
    );
}

/// Has the bin refuse `path`, as a drive without one would.
fn refused(sandbox: &Sandbox, files: &ServerFiles, path: &str) {
    let name = rel(path).name().to_string();
    sandbox.bin.refuse(&name, Refused::NoBin);
    let trashed = files.trash(&[rel(path)], true);
    assert!(
        matches!(trashed, Err(Error::NoRecycleBin { .. })),
        "{path}: {trashed:?}"
    );
}

fn not_refused(result: Result<()>, expected: &str) {
    assert!(
        matches!(&result, Err(Error::BinWouldTake { name }) if name == expected),
        "{result:?}"
    );
}

/// Lets others read the file, but neither write, rename nor delete it.
fn lock(path: &Path) -> File {
    OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .open(path)
        .unwrap()
}

#[test]
fn only_what_the_bin_refused_is_deleted_for_good() {
    let sandbox = Sandbox::new();
    sandbox.put("server/a", "a");
    sandbox.put("server/b", "b");
    let files = sandbox.files(false);
    not_refused(files.delete_for_good(&[rel("a")], true), "a");

    // Other failures of the bin do not count.
    sandbox.bin.refuse("a", Refused::Other("no".into()));
    assert!(files.trash(&[rel("a")], true).is_err());
    not_refused(files.delete_for_good(&[rel("a")], true), "a");
    sandbox.bin.held().refuses.clear();

    // Nor does a replacing import.
    sandbox.put("from/b", "new");
    sandbox.bin.refuse("b", Refused::NoBin);
    let source = sandbox.tmp.path().join("from/b");
    assert!(
        files
            .import(&[source], &RelPath::root(), OnConflict::Replace)
            .is_err()
    );
    not_refused(files.delete_for_good(&[rel("b")], true), "b");
    sandbox.bin.held().refuses.clear();

    refused(&sandbox, &files, "a");
    // All or nothing: `b` was not refused.
    not_refused(files.delete_for_good(&[rel("a"), rel("b")], true), "b");
    assert_eq!(sandbox.names("server"), ["a", "b"]);
    refused(&sandbox, &files, "b");
    files.delete_for_good(&[rel("A"), rel("b")], true).unwrap();
    assert!(sandbox.names("server").is_empty());
    assert!(sandbox.bin.names().is_empty());

    // What has changed at a refused place is not what was refused.
    sandbox.put("server/c", "c");
    refused(&sandbox, &files, "c");
    std::fs::remove_file(sandbox.dir.join("c")).unwrap();
    sandbox.put("server/c", "a new world");
    not_refused(files.delete_for_good(&[rel("c")], true), "c");
    std::fs::remove_file(sandbox.dir.join("c")).unwrap();

    // Another file under an old name is not the one that was refused.
    sandbox.put("server/a", "another");
    not_refused(files.delete_for_good(&[rel("a")], true), "a");
    assert_eq!(sandbox.read("server/a").as_deref(), Some("another"));
}

#[test]
fn deleting_for_good_removes_links_and_leaves_their_targets() {
    let sandbox = Sandbox::new();
    sandbox.put("outside/keep.txt", "outside");
    sandbox.put("server/folder/sub/a.txt", "a");
    sandbox.junction("server/folder/sub/inside", "outside");
    sandbox.junction("server/link", "outside");
    for path in ["server/folder/sub/a.txt", "server/folder/sub"] {
        let path = sandbox.tmp.path().join(path);
        let mut read_only = path.metadata().unwrap().permissions();
        read_only.set_readonly(true);
        std::fs::set_permissions(path, read_only).unwrap();
    }
    // Read-only with no other mark is the hardest to take off.
    let bare = sandbox.put("server/folder/bare", "x");
    let marked = std::process::Command::new("attrib")
        .args(["-A", "+R"])
        .arg(&bare)
        .output()
        .unwrap();
    assert!(marked.status.success(), "{marked:?}");
    let files = sandbox.files(false);
    refused(&sandbox, &files, "folder");
    refused(&sandbox, &files, "link");
    files
        .delete_for_good(&[rel("folder"), rel("link")], false)
        .unwrap();
    assert!(sandbox.names("server").is_empty());
    assert_eq!(sandbox.read("outside/keep.txt").as_deref(), Some("outside"));
    assert_eq!(sandbox.names("outside"), ["keep.txt"]);
}

#[test]
fn a_locked_file_is_not_deleted_for_good() {
    let sandbox = Sandbox::new();
    sandbox.put("server/first", "x");
    sandbox.put("server/folder/a", "a");
    let held = sandbox.put("server/folder/deep/held", "x");
    sandbox.put("server/folder/z", "z");
    let files = sandbox.files(false);
    refused(&sandbox, &files, "first");
    refused(&sandbox, &files, "folder");
    let locked = lock(&held);
    let result = files.delete_for_good(&[rel("first"), rel("folder")], true);
    assert!(
        matches!(&result, Err(Error::InUse { name }) if name == "held"),
        "{result:?}"
    );
    // Found before anything was touched.
    assert_eq!(sandbox.names("server"), ["first", "folder"]);
    assert_eq!(sandbox.names("server/folder"), ["a", "deep", "z"]);
    drop(locked);
    files
        .delete_for_good(&[rel("first"), rel("folder")], true)
        .unwrap();
    assert!(sandbox.names("server").is_empty());
}

#[test]
fn a_deletion_that_stops_names_what_is_left() {
    let sandbox = Sandbox::new();
    let files = sandbox.files(false);
    for name in ["a", "b", "c"] {
        sandbox.put(&format!("server/{name}"), name);
        refused(&sandbox, &files, name);
    }
    let mut locked = None;
    let result = files.delete_for_good_with(&[rel("a"), rel("b"), rel("c")], true, || {
        locked = Some(lock(&sandbox.dir.join("b")));
    });
    assert!(
        matches!(
            &result,
            Err(Error::NotDeleted { names, source })
                if *names == ["b", "c"] && matches!(**source, Error::InUse { .. })
        ),
        "{result:?}"
    );
    assert_eq!(sandbox.names("server"), ["b", "c"]);
}

#[test]
fn deleting_for_good_keeps_the_guards() {
    let sandbox = Sandbox::new();
    sandbox.put("server/world/level.dat", "x");
    sandbox.put("server/server.json", "x");
    let files = sandbox.files(false);
    refused(&sandbox, &files, "world");

    let unconfirmed = files.delete_for_good(&[rel("world")], false);
    assert!(
        matches!(unconfirmed, Err(Error::Unconfirmed { .. })),
        "{unconfirmed:?}"
    );
    assert!(matches!(
        files.delete_for_good(&[RelPath::root()], true),
        Err(Error::RootFolder)
    ));
    assert!(matches!(
        files.delete_for_good(&[rel("server.json")], true),
        Err(Error::Locked { .. })
    ));
    assert!(matches!(
        sandbox.files(true).delete_for_good(&[rel("world")], true),
        Err(Error::Locked { .. })
    ));
    assert_eq!(sandbox.names("server"), ["server.json", "world"]);
    files.delete_for_good(&[rel("world")], true).unwrap();
    assert_eq!(sandbox.names("server"), ["server.json"]);
}

#[test]
fn search_gives_up_after_looking_at_enough() {
    let sandbox = Sandbox::new();
    for name in ["a1", "a2", "a3", "d/a4"] {
        sandbox.put(&format!("server/{name}"), "x");
    }
    let files = sandbox.files(false);
    assert_eq!(files.search_within("a", 10, 100).len(), 4);
    assert_eq!(files.search_within("a", 10, 2).len(), 2);
    assert_eq!(files.search_within("a", 10, 4).len(), 3);
}

/// Puts another file where `path` is, as a program that saves by replacing does.
fn another_file(path: &Path, text: &str) {
    std::fs::remove_file(path).unwrap();
    std::fs::write(path, text).unwrap();
}

fn root_changed<T: std::fmt::Debug>(result: Result<T>) {
    assert!(matches!(result, Err(Error::RootChanged(_))), "{result:?}");
}

#[test]
fn a_server_folder_behind_a_link_is_the_one_it_led_to() {
    let sandbox = Sandbox::new();
    sandbox.put("real/a.txt", "real");
    sandbox.put("outside/a.txt", "outside");
    std::fs::remove_dir(&sandbox.dir).unwrap();
    sandbox.junction("server", "real");
    let files = sandbox.files(false);
    let read = files.read_text(&rel("a.txt")).unwrap();
    assert_eq!(read.text, "real");

    // The link now leads elsewhere.
    std::fs::remove_dir(&sandbox.dir).unwrap();
    sandbox.junction("server", "outside");
    files.write_text(&rel("a.txt"), &read, "mine").unwrap();
    files.create_dir(&rel("new")).unwrap();
    assert_eq!(sandbox.read("real/a.txt").as_deref(), Some("mine"));
    assert_eq!(sandbox.names("real"), ["a.txt", "new"]);
    assert_eq!(sandbox.names("outside"), ["a.txt"]);
    assert_eq!(sandbox.read("outside/a.txt").as_deref(), Some("outside"));
}

#[test]
fn another_folder_in_the_place_of_the_server_folder_is_refused() {
    let sandbox = Sandbox::new();
    sandbox.put("server/a.txt", "a");
    sandbox.put("server/b.txt", "b");
    sandbox.put("outside/a.txt", "a");
    sandbox.put("outside/b.txt", "b");
    let files = sandbox.files(false);
    let read = files.read_text(&rel("a.txt")).unwrap();
    let undo = files.trash(&[rel("b.txt")], true).unwrap();
    let source = sandbox.put("from/c.txt", "c");
    let moved = sandbox.tmp.path().join("moved");
    std::fs::rename(&sandbox.dir, &moved).unwrap();

    // First a link to another folder, then a folder like it: an exchanged drive.
    for link in [true, false] {
        if link {
            sandbox.junction("server", "outside");
        } else {
            std::fs::remove_dir(&sandbox.dir).unwrap();
            std::fs::rename(sandbox.tmp.path().join("outside"), &sandbox.dir).unwrap();
        }
        root_changed(files.list(&RelPath::root()));
        root_changed(files.read_text(&rel("a.txt")));
        root_changed(files.write_text(&rel("a.txt"), &read, "mine"));
        root_changed(files.create_dir(&rel("new")));
        root_changed(files.rename(&rel("a.txt"), "z.txt"));
        root_changed(files.trash(&[rel("a.txt")], true));
        root_changed(files.delete_for_good(&[rel("a.txt")], true));
        root_changed(files.undo(undo.clone()));
        let sources = std::slice::from_ref(&source);
        root_changed(files.import(sources, &RelPath::root(), OnConflict::Replace));
        assert!(files.search("txt", 10).is_empty());
        assert_eq!(sandbox.names("server"), ["a.txt", "b.txt"]);
        assert_eq!(sandbox.read("server/a.txt").as_deref(), Some("a"));
    }

    // The folder itself, back again.
    std::fs::remove_dir_all(&sandbox.dir).unwrap();
    std::fs::rename(&moved, &sandbox.dir).unwrap();
    files.undo(undo).unwrap();
    assert_eq!(sandbox.names("server"), ["a.txt", "b.txt"]);
}

#[test]
fn what_is_wrong_at_opening_comes_from_the_first_call() {
    let sandbox = Sandbox::new();
    std::fs::remove_dir(&sandbox.dir).unwrap();
    let files = sandbox.files(false);
    let missing = |result: Result<Vec<FileEntry>>| {
        assert!(
            matches!(&result, Err(Error::Io { source, .. }) if source.kind() == ErrorKind::NotFound),
            "{result:?}"
        );
    };
    missing(files.list(&RelPath::root()));
    // It stays the answer: this never stood for the folder made later.
    std::fs::create_dir(&sandbox.dir).unwrap();
    missing(files.list(&RelPath::root()));
}

#[test]
fn what_is_deleted_for_good_is_what_the_bin_was_asked_about() {
    let sandbox = Sandbox::new();
    let path = sandbox.put("server/a", "asked about");
    let files = sandbox.files(false);
    let exchanged = path.clone();
    sandbox
        .bin
        .meanwhile("a", move || another_file(&exchanged, "another"));
    refused(&sandbox, &files, "a");
    not_refused(files.delete_for_good(&[rel("a")], true), "a");
    assert_eq!(sandbox.read("server/a").as_deref(), Some("another"));
}

#[test]
fn what_takes_a_place_before_the_deletion_stays() {
    let sandbox = Sandbox::new();
    let file = sandbox.put("server/b", "asked about");
    sandbox.put("server/a/old.txt", "x");
    sandbox.put("server/c/old.txt", "x");
    let files = sandbox.files(false);
    for name in ["a", "b", "c"] {
        refused(&sandbox, &files, name);
    }
    let result = files.delete_for_good_with(&[rel("a"), rel("b"), rel("c")], true, || {
        another_file(&file, "another");
    });
    assert!(
        matches!(
            &result,
            Err(Error::NotDeleted { names, source })
                if *names == ["b", "c"] && matches!(**source, Error::Changed { .. })
        ),
        "{result:?}"
    );
    assert_eq!(sandbox.read("server/b").as_deref(), Some("another"));

    // A folder too.
    let folder = sandbox.dir.join("c");
    let result = files.delete_for_good_with(&[rel("c")], true, || {
        std::fs::rename(&folder, sandbox.dir.join("aside")).unwrap();
        sandbox.put("server/c/new.txt", "new");
    });
    assert!(
        matches!(result, Err(Error::NotDeleted { .. })),
        "{result:?}"
    );
    assert_eq!(sandbox.names("server/c"), ["new.txt"]);
}

#[test]
fn the_yes_covers_what_the_folder_holds_by_then() {
    let sandbox = Sandbox::new();
    sandbox.put("server/logs/old.log", "x");
    let files = sandbox.files(false);
    refused(&sandbox, &files, "logs");
    sandbox.put("server/logs/new.log", "written meanwhile");
    files.delete_for_good(&[rel("logs")], true).unwrap();
    assert!(sandbox.names("server").is_empty());
}

#[test]
fn a_short_name_is_guarded_and_replaced_as_the_long_one() {
    let sandbox = Sandbox::new();
    sandbox.put("server/libraries/a.jar", "old");
    sandbox.put("server/server.json", "old");
    sandbox.put("server/My Long World/level.dat", "old");
    sandbox.put("server/a long mod name.jar", "old");
    // Where the drive makes no short names there is nothing to try.
    if !sandbox.dir.join("LIBRAR~1").is_dir() {
        return;
    }
    sandbox.put("from/LIBRAR~1/a.jar", "new");
    sandbox.put("from/SERVER~1.JSO", "new");
    sandbox.put("from/MYLONG~1/level.dat", "new");
    sandbox.put("from/ALONGM~1.JAR", "new");
    let from = |name: &str| sandbox.tmp.path().join("from").join(name);
    let locked = |result: Result<Imported>, why: LockReason| {
        assert!(
            matches!(&result, Err(Error::Locked { reason, .. }) if *reason == why),
            "{result:?}"
        );
    };
    let import = |files: &ServerFiles, name: &str| {
        files.import(&[from(name)], &RelPath::root(), OnConflict::Replace)
    };
    let running = sandbox.files(true);
    locked(import(&running, "LIBRAR~1"), LockReason::NeededToStart);
    locked(import(&running, "MYLONG~1"), LockReason::WorldInUse);
    let stopped = sandbox.files(false);
    locked(import(&stopped, "SERVER~1.JSO"), LockReason::ManagerFile);
    assert_eq!(sandbox.bin.held().asked, 0);

    // What is replaced keeps its long name.
    let done = import(&stopped, "ALONGM~1.JAR").unwrap();
    assert_eq!(
        done,
        Imported::Done {
            added: vec![rel("a long mod name.jar")],
            skipped: Vec::new(),
        }
    );
    assert_eq!(sandbox.bin.names(), ["a long mod name.jar"]);
    assert_eq!(
        sandbox.read("server/a long mod name.jar").as_deref(),
        Some("new")
    );
}

#[test]
fn what_takes_the_place_of_a_checked_item_is_not_trashed() {
    let sandbox = Sandbox::new();
    sandbox.put("server/a", "a");
    let second = sandbox.put("server/b", "checked");
    let files = sandbox.files(false);
    sandbox
        .bin
        .meanwhile("a", move || another_file(&second, "another"));
    let result = files.trash(&[rel("a"), rel("b")], false);
    assert!(
        matches!(&result, Err(Error::Changed { name }) if name == "b"),
        "{result:?}"
    );
    assert_eq!(sandbox.read("server/a").as_deref(), Some("a"));
    assert_eq!(sandbox.read("server/b").as_deref(), Some("another"));
    assert!(sandbox.bin.names().is_empty());
}

#[test]
fn what_takes_the_place_of_a_checked_destination_is_not_replaced() {
    let sandbox = Sandbox::new();
    sandbox.put("server/a", "old a");
    let second = sandbox.put("server/b", "checked");
    let sources = ["a", "b"].map(|name| sandbox.put(&format!("from/{name}"), "new"));
    let files = sandbox.files(false);
    sandbox
        .bin
        .meanwhile("a", move || another_file(&second, "another"));
    let result = files.import(&sources, &RelPath::root(), OnConflict::Replace);
    assert!(
        matches!(&result, Err(Error::Changed { name }) if name == "b"),
        "{result:?}"
    );
    assert_eq!(sandbox.read("server/a").as_deref(), Some("old a"));
    assert_eq!(sandbox.read("server/b").as_deref(), Some("another"));
    assert_eq!(sandbox.names("server"), ["a", "b"]);
}

/// Another Windows account or a `start.bat` runs the server: the game holds a lock
/// on this file of its world, through a handle that others may read beside.
#[test]
fn a_world_that_another_program_runs_is_locked() {
    let sandbox = Sandbox::new();
    sandbox.put("server/world/region/r.0.0.mca", "chunks");
    sandbox.put("server/world_nether/level.dat", "nether");
    sandbox.put("server/server.jar", "jar");
    sandbox.put("server/mods/a.jar", "mod");
    let new = sandbox.put("from/r.0.0.mca", "new");
    let lock = sandbox.put("server/world/session.lock", "\u{2603}");
    let files = sandbox.files(false);
    let guard = |name: &str| {
        let listed = files.list(&RelPath::root()).unwrap();
        listed
            .into_iter()
            .find(|entry| entry.name == name)
            .unwrap()
            .guard
    };
    // Worlds of old versions have the file and no lock on it.
    assert_eq!(guard("world"), Guard::Confirm);
    assert_eq!(guard("server.jar"), Guard::Free);

    let held = File::options().write(true).open(&lock).unwrap();
    held.lock().unwrap();
    let elsewhere = Guard::Locked(LockReason::RunsElsewhere);
    for name in ["world", "world_nether", "server.jar"] {
        assert_eq!(guard(name), elsewhere, "{name}");
    }
    assert_eq!(guard("mods"), Guard::Free);
    let refused = |result: Result<()>| {
        assert!(
            matches!(
                result,
                Err(Error::Locked {
                    reason: LockReason::RunsElsewhere,
                    ..
                })
            ),
            "{result:?}"
        );
    };
    let region = rel("world/region/r.0.0.mca");
    refused(files.trash(std::slice::from_ref(&region), true).map(drop));
    refused(files.delete_for_good(std::slice::from_ref(&region), true));
    refused(files.rename(&region, "b.mca"));
    refused(
        files
            .import(&[new], &rel("world/region"), OnConflict::Replace)
            .map(drop),
    );
    assert_eq!(sandbox.bin.held().asked, 0);
    files.trash(&[rel("mods/a.jar")], false).unwrap();

    drop(held);
    assert_eq!(guard("world"), Guard::Confirm);
    files.trash(&[region], true).unwrap();
}

/// What happens to the folder while the files are copied, which can take long.
#[test]
fn what_changed_during_the_copying_is_not_replaced() {
    type During = fn(&Path);
    let cases: [(&str, During); 5] = [
        ("written, of the same length", |path| {
            std::fs::write(path, "NEW").unwrap();
            let file = File::options().write(true).open(path).unwrap();
            file.set_modified(SystemTime::now() + Duration::from_secs(60))
                .unwrap();
        }),
        ("written longer", |path| {
            std::fs::write(path, "written since").unwrap()
        }),
        ("another file", |path| another_file(path, "old")),
        ("gone", |path| std::fs::remove_file(path).unwrap()),
        ("a new name is taken", |path| {
            std::fs::write(path.with_file_name("b"), "theirs").unwrap()
        }),
    ];
    for (case, during) in cases {
        let sandbox = Sandbox::new();
        let path = sandbox.put("server/a", "old");
        let sources = ["a", "b"].map(|name| sandbox.put(&format!("from/{name}"), "new"));
        let files = sandbox.files(false);
        let shown = files.list(&RelPath::root()).unwrap();
        let import = files.copy_in(
            &sources,
            &RelPath::root(),
            OnConflict::Replace,
            Some(&shown),
        );
        let CopiedIn::Ready(import) = import.unwrap() else {
            panic!("{case}");
        };
        during(&path);
        let before = sandbox.read("server/a");
        let done = files.publish(*import);
        assert!(
            matches!(done, Err(Error::Changed { .. })),
            "{case}: {done:?}"
        );
        assert_eq!(sandbox.read("server/a"), before, "{case}");
        assert_eq!(sandbox.bin.held().asked, 0, "{case}");
        let left = sandbox.names("server");
        assert!(left.iter().all(|name| name.len() == 1), "{case}: {left:?}");

        // Nor what was another already when the copying began.
        if before.is_some() {
            let begun = files.copy_in(
                &sources[..1],
                &RelPath::root(),
                OnConflict::Replace,
                Some(&shown),
            );
            let same = case == "a new name is taken";
            assert_eq!(begun.is_ok(), same, "{case}");
        }
    }
}

/// Someone can put a server there while the files are copied.
#[test]
fn a_server_in_the_copies_of_an_import_is_not_removed_with_them() {
    let sandbox = Sandbox::new();
    let sources = [sandbox.put("from/a", "new")];
    let files = sandbox.files(false);
    let import = || {
        let copied = files.copy_in(&sources, &RelPath::root(), OnConflict::Ask, None);
        match copied.unwrap() {
            CopiedIn::Ready(import) => import,
            CopiedIn::Conflicts(names) => panic!("{names:?}"),
        }
    };
    let import_with = import();
    let inner = import_with.staging.path().join("b");
    std::fs::create_dir(&inner).unwrap();
    std::fs::write(inner.join("server.json"), "{}").unwrap();
    drop(import_with);
    assert!(inner.join("server.json").is_file());

    let without = import();
    let path = without.staging.path().to_path_buf();
    drop(without);
    assert!(!path.exists());
}

/// The guards are asked again, too.
#[test]
fn what_is_in_use_by_the_end_of_the_copying_is_not_replaced() {
    let sandbox = Sandbox::new();
    sandbox.put("server/server.jar", "old");
    let source = sandbox.put("from/server.jar", "new");
    let copied =
        sandbox
            .files(false)
            .copy_in(&[source], &RelPath::root(), OnConflict::Replace, None);
    let CopiedIn::Ready(import) = copied.unwrap() else {
        panic!("it was to be replaced");
    };
    let done = sandbox.files(true).publish(*import);
    assert!(matches!(done, Err(Error::Locked { .. })), "{done:?}");
    assert_eq!(sandbox.names("server"), ["server.jar"]);
    assert_eq!(sandbox.read("server/server.jar").as_deref(), Some("old"));
}

#[test]
fn a_failed_import_takes_back_only_what_it_published() {
    let sandbox = Sandbox::new();
    sandbox.put("server/a", "old a");
    sandbox.put("server/c", "old c");
    let sources = ["a", "b", "c"].map(|name| sandbox.put(&format!("from/{name}"), "new"));
    let files = sandbox.files(false);
    // While `c` is trashed, another program saves over the published `a`.
    let published = sandbox.dir.join("a");
    sandbox
        .bin
        .meanwhile("c", move || another_file(&published, "another"));
    sandbox.bin.refuse("c", Refused::InUse);
    let result = files.import(&sources, &RelPath::root(), OnConflict::Replace);
    assert!(
        matches!(
            &result,
            Err(Error::NotTakenBack { names, in_bin, source })
                if *names == ["a"] && *in_bin == ["a"] && matches!(**source, Error::InUse { .. })
        ),
        "{result:?}"
    );
    assert_eq!(sandbox.read("server/a").as_deref(), Some("another"));
    assert_eq!(sandbox.read("server/c").as_deref(), Some("old c"));
    assert_eq!(sandbox.names("server"), ["a", "c"]);
    assert_eq!(sandbox.bin.names(), ["a"]);
}

#[test]
fn what_others_put_into_an_import_is_not_taken_back() {
    let sandbox = Sandbox::new();
    sandbox.put("server/c", "old c");
    sandbox.put("from/clean/a.txt", "new");
    sandbox.put("from/joined/a.txt", "new");
    sandbox.put("from/written", "new");
    sandbox.put("from/c", "new");
    let files = sandbox.files(false);
    // While `c` is trashed, others add to one published folder and write into a
    // published file, which stays the same file.
    let added = sandbox.dir.join("joined/theirs.txt");
    let written = sandbox.dir.join("written");
    sandbox.bin.meanwhile("c", move || {
        std::fs::write(added, "theirs").unwrap();
        std::fs::write(written, "written by another").unwrap();
    });
    sandbox.bin.refuse("c", Refused::InUse);
    let sources =
        ["clean", "joined", "written", "c"].map(|name| sandbox.tmp.path().join("from").join(name));
    let result = files.import(&sources, &RelPath::root(), OnConflict::Replace);
    assert!(
        matches!(
            &result,
            Err(Error::NotTakenBack { names, in_bin, .. })
                if *names == ["written", "joined"] && in_bin.is_empty()
        ),
        "{result:?}"
    );
    assert_eq!(sandbox.names("server"), ["c", "joined", "written"]);
    // Of the folder only what another put there is left.
    assert_eq!(sandbox.names("server/joined"), ["theirs.txt"]);
    assert_eq!(
        sandbox.read("server/written").as_deref(),
        Some("written by another")
    );
}

#[test]
fn what_replaced_something_is_taken_back_too() {
    let sandbox = Sandbox::new();
    sandbox.put("server/a", "old a");
    sandbox.put("server/b/old.txt", "old b");
    sandbox.put("server/c", "old c");
    sandbox.put("from/a", "new");
    sandbox.put("from/b/new.txt", "new");
    sandbox.put("from/c", "new");
    let files = sandbox.files(false);
    sandbox.bin.refuse("c", Refused::InUse);
    let sources = ["a", "b", "c"].map(|name| sandbox.tmp.path().join("from").join(name));
    let result = files.import(&sources, &RelPath::root(), OnConflict::Replace);
    assert!(matches!(&result, Err(Error::InUse { .. })), "{result:?}");
    assert_eq!(sandbox.names("server"), ["a", "b", "c"]);
    assert_eq!(sandbox.names("server/b"), ["old.txt"]);
    assert_eq!(sandbox.read("server/a").as_deref(), Some("old a"));
}

#[test]
fn what_took_the_place_of_a_published_piece_stays() {
    let sandbox = Sandbox::new();
    sandbox.put("server/c", "old c");
    sandbox.put("from/pack/a.txt", "ours");
    sandbox.put("from/pack/gone.txt", "ours");
    sandbox.put("from/c", "new");
    std::fs::create_dir(sandbox.tmp.path().join("from/pack/empty")).unwrap();
    let read_only = sandbox.put("from/clean/deep/r.txt", "ours");
    let mut marks = read_only.metadata().unwrap().permissions();
    marks.set_readonly(true);
    std::fs::set_permissions(&read_only, marks).unwrap();
    let files = sandbox.files(false);
    // Another folder in the place of the empty one, and a file of the same
    // length and time in the place of a published file.
    let pack = sandbox.dir.join("pack");
    sandbox.bin.meanwhile("c", move || {
        std::fs::remove_dir(pack.join("empty")).unwrap();
        std::fs::create_dir(pack.join("empty")).unwrap();
        let written = pack.join("a.txt").metadata().unwrap().modified().unwrap();
        another_file(&pack.join("a.txt"), "them");
        let file = File::options()
            .write(true)
            .open(pack.join("a.txt"))
            .unwrap();
        file.set_modified(written).unwrap();
    });
    sandbox.bin.refuse("c", Refused::InUse);
    let sources = ["pack", "clean", "c"].map(|name| sandbox.tmp.path().join("from").join(name));
    let result = files.import(&sources, &RelPath::root(), OnConflict::Replace);
    assert!(
        matches!(&result, Err(Error::NotTakenBack { names, .. }) if *names == ["pack"]),
        "{result:?}"
    );
    assert_eq!(sandbox.names("server"), ["c", "pack"]);
    assert_eq!(sandbox.names("server/pack"), ["a.txt", "empty"]);
    assert_eq!(sandbox.read("server/pack/a.txt").as_deref(), Some("them"));
}

/// Changes only when a file or folder says it was made.
fn made_earlier(path: &Path) {
    let opened = OpenOptions::new()
        .access_mode(FILE_WRITE_ATTRIBUTES)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)
        .unwrap();
    let earlier = SystemTime::now() - Duration::from_secs(86_400);
    opened
        .set_times(FileTimes::new().set_created(earlier))
        .unwrap();
}

#[test]
fn a_file_that_changed_since_the_refusal_is_not_deleted_for_good() {
    let sandbox = Sandbox::new();
    let files = sandbox.files(false);
    let grow = |path: &Path| std::fs::write(path, "written since").unwrap();
    let rewrite = |path: &Path| {
        let file = File::options().write(true).open(path).unwrap();
        file.set_modified(SystemTime::now() + Duration::from_secs(60))
            .unwrap();
    };
    let changes: [&dyn Fn(&Path); 3] = [&grow, &rewrite, &made_earlier];
    for (at, change) in changes.into_iter().enumerate() {
        let name = format!("f{at}");
        let path = sandbox.put(&format!("server/{name}"), "asked");
        refused(&sandbox, &files, &name);
        change(&path);
        not_refused(files.delete_for_good(&[rel(&name)], true), &name);
        assert!(path.exists(), "{name}");
    }

    // Also when it changes between the checks and the deletion.
    let path = sandbox.put("server/late", "asked");
    refused(&sandbox, &files, "late");
    let result = files.delete_for_good_with(&[rel("late")], true, || grow(&path));
    assert!(
        matches!(&result, Err(Error::NotDeleted { source, .. }) if matches!(**source, Error::Changed { .. })),
        "{result:?}"
    );
    assert_eq!(
        sandbox.read("server/late").as_deref(),
        Some("written since")
    );

    // A folder is the one that was made then.
    let path = sandbox.put("server/folder/a", "x");
    refused(&sandbox, &files, "folder");
    made_earlier(path.parent().unwrap());
    not_refused(files.delete_for_good(&[rel("folder")], true), "folder");
    assert!(path.exists());
}

/// The server folder inside a folder of its own.
fn nested() -> Sandbox {
    let mut sandbox = Sandbox::new();
    std::fs::remove_dir(&sandbox.dir).unwrap();
    sandbox.dir = sandbox.tmp.path().join("outer").join("server");
    std::fs::create_dir_all(&sandbox.dir).unwrap();
    sandbox
}

#[test]
fn a_parent_that_became_a_link_to_the_same_folder_is_refused() {
    let sandbox = nested();
    sandbox.put("outer/server/a.txt", "a");
    let files = sandbox.files(false);
    let read = files.read_text(&rel("a.txt")).unwrap();
    let outer = sandbox.tmp.path().join("outer");
    std::fs::rename(&outer, sandbox.tmp.path().join("aside")).unwrap();
    sandbox.junction("outer", "aside");
    root_changed(files.list(&RelPath::root()));
    root_changed(files.read_text(&rel("a.txt")));
    root_changed(files.write_text(&rel("a.txt"), &read, "mine"));
    root_changed(files.create_dir(&rel("new")));
    root_changed(files.trash(&[rel("a.txt")], true));
    assert!(files.search("a", 10).is_empty());
    assert_eq!(sandbox.names("aside/server"), ["a.txt"]);
    assert_eq!(sandbox.read("aside/server/a.txt").as_deref(), Some("a"));
}

#[test]
fn a_parent_of_a_held_server_folder_cannot_be_renamed() {
    let sandbox = nested();
    let files = sandbox.files(false);
    let entered = files.enter().unwrap();
    let outer = sandbox.tmp.path().join("outer");
    let aside = sandbox.tmp.path().join("aside");
    assert!(std::fs::rename(&outer, &aside).is_err());
    drop(entered);
    std::fs::rename(&outer, &aside).unwrap();
}

#[test]
fn a_short_level_name_counts_as_the_long_one() {
    let sandbox = Sandbox::new();
    sandbox.put("server/Maps Folder/main/a.txt", "x");
    sandbox.put("server/Maps Folder/main_nether/a.txt", "x");
    sandbox.put("server/Maps Folder/Adventure Time/a.txt", "x");
    // Where the drive makes no short names there is nothing to try.
    if !sandbox.dir.join("MAPSFO~1/ADVENT~1").is_dir() {
        return;
    }
    // A server given a short name for its world makes the folders beside it
    // under that name, in the folder the short names before it lead to.
    sandbox.put("server/Maps Folder/ADVENT~1_nether/a.txt", "x");
    sandbox.put("server/Maps Folder/ADVENT~1_the_end/a.txt", "x");
    let properties = |name: &str| {
        sandbox.put("server/server.properties", &format!("level-name={name}\n"));
    };
    let locked = |files: &ServerFiles, paths: [&str; 3]| {
        for path in paths {
            let result = files.trash(&[rel(path)], true);
            assert!(
                matches!(result, Err(Error::Locked { .. })),
                "{path}: {result:?}"
            );
        }
        assert_eq!(sandbox.bin.held().asked, 0);
    };
    let long_leaf = ["Maps Folder", "Maps Folder/main", "Maps Folder/main_nether"];
    let short_leaf = [
        "Maps Folder/Adventure Time",
        "Maps Folder/ADVENT~1_nether",
        "Maps Folder/ADVENT~1_the_end",
    ];
    for (name, paths) in [
        ("MAPSFO~1/main", long_leaf),
        ("MAPSFO~1/ADVENT~1", short_leaf),
    ] {
        // As the settings name it.
        properties(name);
        locked(&sandbox.files(true), paths);
        // As the running server was started with it.
        properties("other");
        locked(&sandbox.files(true).with_world(name), paths);
    }
}

/// Whether this piece goes now.
type Goes = fn(&Path) -> bool;

#[test]
fn what_vanished_from_an_import_counts_as_taken_back() {
    let sandbox = Sandbox::new();
    sandbox.put("from/pack/a.txt", "a");
    sandbox.put("from/pack/deep/b.txt", "b");
    let source = sandbox.tmp.path().join("from/pack");
    // Each goes by itself just before its turn: the files, the folder in the
    // copy, and the whole copy.
    let vanishing: [(&str, Goes); 3] = [
        ("files", |at| at.is_file()),
        ("folder", |at| at.ends_with("deep")),
        ("all", |at| at.ends_with("all")),
    ];
    for (name, goes) in vanishing {
        let to = sandbox.dir.join(name);
        let copied = copy(&source, &to, &mut Vec::new()).unwrap();
        let taken = take_back_with(&to, &copied, |at| {
            if goes(at) && at.is_file() {
                std::fs::remove_file(at).unwrap();
            } else if goes(at) {
                std::fs::remove_dir_all(at).unwrap();
            }
        });
        assert!(taken, "{name}");
        assert!(!to.exists(), "{name}");
    }

    // With something of another left, it is not all taken back.
    let to = sandbox.dir.join("joined");
    let copied = copy(&source, &to, &mut Vec::new()).unwrap();
    sandbox.put("server/joined/theirs.txt", "theirs");
    let taken = take_back_with(&to, &copied, |at| {
        if at.ends_with("a.txt") {
            std::fs::remove_file(at).unwrap();
        }
    });
    assert!(!taken);
    assert_eq!(sandbox.names("server/joined"), ["theirs.txt"]);
}

#[test]
fn an_undo_is_for_the_folder_it_came_from() {
    let sandbox = Sandbox::new();
    let other = Sandbox::new();
    sandbox.put("server/a", "a");
    let undo = sandbox.files(false).trash(&[rel("a")], false).unwrap();
    let result = other.files(false).undo(undo.clone());
    assert!(matches!(result, Err(Error::OtherFolder)), "{result:?}");
    assert!(sandbox.names("server").is_empty());
    // The same folder opened anew is the same.
    sandbox.files(true).undo(undo).unwrap();
    assert_eq!(sandbox.read("server/a").as_deref(), Some("a"));
}

#[test]
fn an_undo_brings_back_the_very_items_it_trashed() {
    let sandbox = Sandbox::new();
    let files = sandbox.files(false);
    sandbox.put("server/a", "one");
    let first = files.trash(&[rel("a")], false).unwrap();
    sandbox.put("server/a", "two");
    let second = files.trash(&[rel("a")], false).unwrap();
    files.undo(first).unwrap();
    assert_eq!(sandbox.read("server/a").as_deref(), Some("one"));
    std::fs::remove_file(sandbox.dir.join("a")).unwrap();
    files.undo(second).unwrap();
    assert_eq!(sandbox.read("server/a").as_deref(), Some("two"));
}

#[test]
fn nothing_is_restored_outside_the_server_folder() {
    let mut sandbox = Sandbox::new();
    sandbox.put("server/a", "a");
    let undo = sandbox.files(false).trash(&[rel("a")], false).unwrap();
    // The server folder is moved, and opened where it is now.
    let moved = sandbox.tmp.path().join("moved");
    std::fs::rename(&sandbox.dir, &moved).unwrap();
    sandbox.dir = moved;
    // Something else now has the old path, where the bin would put it back.
    let old = sandbox.tmp.path().join("server");
    std::fs::create_dir(&old).unwrap();
    let result = sandbox.files(false).undo(undo);
    assert!(
        matches!(&result, Err(Error::LeftInRecycleBin { names }) if *names == ["a"]),
        "{result:?}"
    );
    assert!(sandbox.names("server").is_empty());
}

#[test]
fn what_is_left_in_the_bin_is_named_by_its_path() {
    let sandbox = Sandbox::new();
    sandbox.put("server/one/x", "1");
    sandbox.put("server/two/x", "2");
    let files = sandbox.files(false);
    let undo = files.trash(&[rel("one/x"), rel("two/x")], false).unwrap();
    sandbox.bin.held().restores = false;
    let result = files.undo(undo);
    assert!(
        matches!(&result, Err(Error::LeftInRecycleBin { names }) if *names == ["two/x", "one/x"]),
        "{result:?}"
    );
}

#[test]
fn the_bin_is_looked_into_once_for_a_trashing() {
    let sandbox = Sandbox::new();
    for name in ["a", "b", "c"] {
        sandbox.put(&format!("server/{name}"), name);
    }
    let files = sandbox.files(false);
    let undo = files.trash(&[rel("a"), rel("b"), rel("c")], false).unwrap();
    assert_eq!(sandbox.bin.held().listings, 1);
    files.undo(undo).unwrap();
    assert_eq!(sandbox.bin.held().listings, 1);
    assert_eq!(sandbox.names("server"), ["a", "b", "c"]);
}

#[test]
fn what_cannot_be_told_apart_in_the_bin_stays_there() {
    let sandbox = Sandbox::new();
    sandbox.put("server/a", "a");
    sandbox.put("server/b", "b");
    let files = sandbox.files(false);
    // Something else trashed `a` from the same place in the same second.
    let root = std::fs::canonicalize(&sandbox.dir).unwrap();
    let other = item(
        &root.join("a"),
        &sandbox.tmp.path().join("elsewhere"),
        now(),
    );
    sandbox.bin.held().others.push(other);
    let undo = files.trash(&[rel("a"), rel("b")], false).unwrap();
    let result = files.undo(undo);
    assert!(
        matches!(&result, Err(Error::LeftInRecycleBin { names }) if *names == ["a"]),
        "{result:?}"
    );
    assert_eq!(sandbox.names("server"), ["b"]);
    assert_eq!(sandbox.bin.names(), ["a"]);
}

#[test]
fn a_bin_that_cannot_be_looked_into_still_takes_things() {
    let sandbox = Sandbox::new();
    sandbox.put("server/a", "a");
    sandbox.bin.held().lists = false;
    let files = sandbox.files(false);
    let undo = files.trash(&[rel("a")], false).unwrap();
    assert!(sandbox.names("server").is_empty());
    let result = files.undo(undo);
    assert!(
        matches!(&result, Err(Error::LeftInRecycleBin { names }) if *names == ["a"]),
        "{result:?}"
    );
}

#[test]
fn a_file_system_that_cannot_replace_an_open_file_is_still_saved_to() {
    let sandbox = Sandbox::new();
    let path = sandbox.put("server/a.txt", "read");
    let mut files = sandbox.files(false);
    files.swap = |_, _| Err(ErrorKind::Unsupported.into());
    let read = files.read_text(&rel("a.txt")).unwrap();
    PLAIN_DRIVE.set(true);
    let saved = files.write_text(&rel("a.txt"), &read, "mine");
    PLAIN_DRIVE.set(false);
    saved.unwrap();
    assert_eq!(sandbox.read("server/a.txt").as_deref(), Some("mine"));
    assert_eq!(sandbox.names("server"), ["a.txt"]);
    let attributes = path.metadata().unwrap().file_attributes();
    assert_eq!(attributes & FILE_ATTRIBUTE_TEMPORARY, 0);
}

#[test]
fn others_cannot_write_while_a_file_is_saved() {
    let sandbox = Sandbox::new();
    let path = sandbox.put("server/a.txt", "read");
    let mut files = sandbox.files(false);
    // This drive replaces the open file itself, without falling back.
    files.swap = |file, to| {
        let done = handle::rename(file, to);
        assert!(done.is_ok(), "{done:?}");
        done
    };
    let read = files.read_text(&rel("a.txt")).unwrap();
    files
        .write_text_with(&rel("a.txt"), &read, "mine", || {
            let written = std::fs::write(&path, "theirs");
            assert!(written.is_err(), "written between the check and the swap");
        })
        .unwrap();
    assert_eq!(sandbox.read("server/a.txt").as_deref(), Some("mine"));
    assert_eq!(sandbox.names("server"), ["a.txt"]);
    // No mark of a temporary file stays on it.
    let attributes = path.metadata().unwrap().file_attributes();
    assert_eq!(attributes & FILE_ATTRIBUTE_TEMPORARY, 0);
}

/// A program has the file open, so that it cannot be replaced, and writes to it
/// before it lets go.
#[test]
fn a_save_that_waits_does_not_overwrite_what_is_newer() {
    let sandbox = Sandbox::new();
    let path = sandbox.put("server/a.txt", "read");
    let mut files = sandbox.files(false);
    files.swap = |_, _| Err(ErrorKind::Unsupported.into());
    let read = files.read_text(&rel("a.txt")).unwrap();
    let held = std::fs::OpenOptions::new()
        .read(true)
        // Read and write, but no delete.
        .share_mode(3)
        .open(&path)
        .unwrap();
    let place = files.place(&rel("a.txt")).unwrap().path;
    let (_doing, done) = once(At::Blocked, &place, move || {
        std::fs::write(&path, "theirs").unwrap();
        drop(held);
    });

    PLAIN_DRIVE.set(true);
    let saved = files.write_text(&rel("a.txt"), &read, "mine");
    PLAIN_DRIVE.set(false);

    assert!(done.get());
    assert!(matches!(saved, Err(Error::ChangedOnDisk(_))), "{saved:?}");
    assert_eq!(sandbox.read("server/a.txt").as_deref(), Some("theirs"));
    assert_eq!(sandbox.names("server"), ["a.txt"]);
}

#[test]
fn a_file_deep_in_folders_is_saved() {
    let sandbox = Sandbox::new();
    let name = format!("{}/{}/a.txt", "a".repeat(130), "b".repeat(130));
    let path = sandbox.put(&format!("server/{name}"), "old");
    assert!(path.as_os_str().len() > 260);
    let files = sandbox.files(false);
    let read = files.read_text(&rel(&name)).unwrap();
    files.write_text(&rel(&name), &read, "new").unwrap();
    assert_eq!(std::fs::read_to_string(path).unwrap(), "new");
}

#[test]
fn search_does_not_go_through_a_folder_that_became_a_link() {
    let sandbox = Sandbox::new();
    sandbox.put("server/a/b/inside.txt", "x");
    sandbox.put("outside/b/secret.txt", "x");
    let files = sandbox.files(false);
    let found = files.search_with("t", 10, 100, |at| {
        if at.as_str() == "a/b" {
            std::fs::rename(sandbox.dir.join("a"), sandbox.tmp.path().join("aside")).unwrap();
            sandbox.junction("server/a", "outside");
        }
    });
    let names: Vec<&str> = found.iter().map(|(_, entry)| entry.name.as_str()).collect();
    assert!(names.is_empty(), "{names:?}");
}

#[test]
fn a_junction_on_the_way_is_found_and_a_folder_is_none() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    std::fs::create_dir_all(root.join("real").join("inside")).unwrap();
    let made = std::process::Command::new("cmd")
        .args(["/c", "mklink", "/J"])
        .arg(root.join("through"))
        .arg(root.join("real"))
        .output()
        .unwrap();
    assert!(made.status.success(), "{made:?}");
    assert!(!handles::has_link(&root.join("real").join("inside")).unwrap());
    assert!(handles::has_link(&root.join("through")).unwrap());
    assert!(handles::has_link(&root.join("through").join("inside")).unwrap());
    std::fs::remove_dir(root.join("through")).unwrap();
}

#[test]
fn what_a_whole_backup_carries_of_what_is_noted_is_the_apps_and_not_shown() {
    let key = [crate::content::CARRIED.to_string()];
    assert!(is_hidden(&key));
    assert!(!is_hidden(&["mods".to_string(), key[0].clone()]));
}
