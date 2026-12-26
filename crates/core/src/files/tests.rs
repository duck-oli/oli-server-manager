use std::fs::{File, OpenOptions};
use std::os::windows::fs::OpenOptionsExt;
use std::sync::{Arc, Mutex};

use tempfile::TempDir;
use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ;

use super::bin::refusal;
use super::*;
use crate::Error;
use crate::model::{JavaChoice, LaunchSpec, ServerConfig, ServerKind};

/// A Recycle Bin that keeps things in a folder of the test.
#[derive(Clone)]
struct Fake(Arc<Mutex<Held>>);

struct Held {
    folder: PathBuf,
    /// Where each thing was and where it is kept.
    items: Vec<(PathBuf, PathBuf)>,
    count: usize,
    /// Names that are refused, and how.
    refuses: Vec<(String, Refused)>,
    restores: bool,
    asked: usize,
    /// Written the next time something is recycled, as another program
    /// might meanwhile.
    meanwhile: Option<PathBuf>,
}

impl Fake {
    fn held(&self) -> std::sync::MutexGuard<'_, Held> {
        self.0.lock().unwrap()
    }

    fn refuse(&self, name: &str, how: Refused) {
        self.held().refuses.push((name.into(), how));
    }

    /// The names of what is in the bin.
    fn names(&self) -> Vec<String> {
        let mut names: Vec<String> = self
            .held()
            .items
            .iter()
            .map(|(was, _)| was.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }
}

impl RecycleBin for Fake {
    fn recycle(&self, path: &Path) -> std::result::Result<Recycled, Refused> {
        let mut held = self.held();
        held.asked += 1;
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        if let Some((_, how)) = held.refuses.iter().find(|(refused, _)| *refused == name) {
            return Err(how.clone());
        }
        if let Some(appears) = held.meanwhile.take() {
            std::fs::write(appears, "theirs").unwrap();
        }
        held.count += 1;
        let kept = held.folder.join(held.count.to_string());
        std::fs::rename(path, &kept).map_err(|error| Refused::Other(error.to_string()))?;
        held.items.push((path.to_path_buf(), kept));
        Ok(Recycled {
            was: path.to_path_buf(),
            since: 0,
            until: 0,
        })
    }

    fn restore(&self, item: &Recycled) -> std::result::Result<(), String> {
        let mut held = self.held();
        if !held.restores {
            return Err("locked".into());
        }
        let at = held
            .items
            .iter()
            .rposition(|(was, _)| *was == item.was)
            .ok_or("not in the bin")?;
        let (was, kept) = held.items.remove(at);
        std::fs::rename(kept, was).map_err(|error| error.to_string())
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
    sandbox.bin.held().meanwhile = Some(sandbox.dir.join("b"));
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
fn a_write_checks_the_file_right_before_the_swap() {
    let sandbox = Sandbox::new();
    let path = sandbox.put("server/a.txt", "read");
    let files = sandbox.files(false);
    let read = files.read_text(&rel("a.txt")).unwrap();
    let result = files.write_text_with(&rel("a.txt"), &read, "mine", || {
        std::fs::write(&path, "theirs").unwrap();
    });
    assert!(matches!(result, Err(Error::ChangedOnDisk(_))), "{result:?}");
    assert_eq!(sandbox.read("server/a.txt").as_deref(), Some("theirs"));
    assert_eq!(sandbox.names("server"), ["a.txt"]);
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
