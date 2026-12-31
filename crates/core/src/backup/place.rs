//! The folder the backups of one server are in. Its `backup.json` says whose
//! they are.

use std::fs::{File, OpenOptions};
use std::io::{self, ErrorKind, Read};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ};

use super::look::Notes;
use crate::files::handles::{hold, is_link, is_sharing_violation, move_new};
use crate::http::long_path;
use crate::model::Server;
use crate::paths::{BACKUPS_DIR, Paths, dir_name};
use crate::store::{
    MAX_CONFIG, Relation, check_not_ours, config_bytes, find_related, read_up_to, stage,
};
use crate::{Error, Result};

pub(super) const RECORD: &str = "backup.json";
const SCHEMA: u32 = 1;
const MAX_RECORD: u64 = 64 * 1024;
/// More than the record of a server with many schedules takes.
const MAX_PLAN: u64 = 16 * MAX_CONFIG;
/// The folders the backups themselves are in.
const PARTS: [&str; 2] = ["auto", "manual"];

/// Why a folder cannot take the backups of a server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BadPlace {
    /// It is a server's folder, or in one.
    InServer,
    /// A server is in it.
    HoldsServer,
    /// The app's own, or one that holds such a one.
    AppFolder,
    /// A whole drive or share.
    DriveRoot,
    OtherServer,
    /// Not there, or without the record that says whose it is.
    Missing,
    NotWritable,
    Link,
}

/// Where the backups of a server go unless the user chooses: a folder of its own
/// name, which nothing else has yet.
pub fn default_dir(servers_dir: &Path, name: &str) -> PathBuf {
    let parent = servers_dir.join(BACKUPS_DIR);
    // Only what is seen counts: a drive that is away must not take every name.
    let taken = |name: &str| std::fs::symlink_metadata(parent.join(name)).is_ok();
    parent.join(dir_name(name, &taken))
}

/// The backup folders that the records of the servers name, of those that are
/// listed and of those that were. A record that cannot be read names none:
/// nobody is kept from adding a server by it.
fn planned(state: &Path) -> Vec<PathBuf> {
    let named = |file: PathBuf| {
        let bytes = read_up_to(&file, MAX_PLAN).ok()?;
        let record: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
        let dir = PathBuf::from(record.get("backup")?.get("dir")?.as_str()?);
        dir.is_absolute().then_some(dir)
    };
    let Ok(records) = std::fs::read_dir(state.join("plans")) else {
        return Vec::new();
    };
    let files = records.flatten().map(|entry| entry.path());
    files.filter_map(named).collect()
}

/// The folders that backups are kept in.
pub(crate) struct BackupFolders {
    /// Those that a record names, and then where the backups go unless the user
    /// chooses.
    pub(crate) dirs: Vec<PathBuf>,
    /// How many of them a record names.
    named: usize,
}

impl BackupFolders {
    /// `servers_dir` is where servers are made now. They can also be below the
    /// folder servers are made in at first.
    pub(crate) fn of(paths: &Paths, servers_dir: &Path) -> BackupFolders {
        let mut dirs = planned(&paths.state);
        let named = dirs.len();
        dirs.push(servers_dir.join(BACKUPS_DIR));
        if servers_dir != paths.servers {
            dirs.push(paths.servers.join(BACKUPS_DIR));
        }
        BackupFolders { dirs, named }
    }

    /// Whether a folder that stands so to the one at `at` is refused. Where the
    /// backups go by default is a folder beside the servers: only what is in it
    /// counts, not what holds it, as the folder of the servers does.
    pub(crate) fn counts(&self, at: usize, relation: Relation) -> bool {
        at < self.named || relation != Relation::Within
    }
}

/// How `dir`, where a folder of the app is to be, stands to a folder that
/// backups are kept in, if in a way that `counts`.
pub(crate) fn find_backups(
    paths: &Paths,
    servers_dir: &Path,
    dir: &Path,
    counts: impl Fn(Relation) -> bool,
) -> Option<Relation> {
    let folders = BackupFolders::of(paths, servers_dir);
    let dirs: Vec<&Path> = folders.dirs.iter().map(PathBuf::as_path).collect();
    let counts = |at, relation| folders.counts(at, relation) && counts(relation);
    find_related(dir, &dirs, 1, counts).map(|(_, relation)| relation)
}

/// Whether the backups of a server are in the folder at `tree`, or in one in it:
/// the record of their home, or the folders the app makes for the automatic
/// ones. Asked before the app removes or moves a folder of its own with all
/// that is in it: the worlds in them may be in no other place. No link is
/// followed. An error means that it cannot be told, and that nothing is to be
/// removed for now.
pub(crate) fn holds_backups(tree: &Path) -> Result<bool> {
    let unread = |folder: &Path| {
        let folder = folder.to_path_buf();
        move |source| Error::Io {
            path: folder,
            source,
        }
    };
    let root = long_path(tree).map_err(unread(tree))?;
    if !std::fs::symlink_metadata(&root).is_ok_and(|found| found.is_dir()) {
        return Ok(false);
    }
    let mut left = vec![root];
    while let Some(folder) = left.pop() {
        let entries = match std::fs::read_dir(&folder) {
            Ok(entries) => entries,
            Err(error) if error.kind() == ErrorKind::NotFound => continue,
            Err(error) => return Err(unread(&folder)(error)),
        };
        let in_auto = folder
            .file_name()
            .is_some_and(|name| name.eq_ignore_ascii_case("auto"));
        for entry in entries {
            let entry = entry.map_err(unread(&folder))?;
            let name = entry.file_name();
            // The entry's own type: a link is no folder.
            if entry.file_type().map_err(unread(&folder))?.is_dir() {
                let of_auto = ["lists", "pieces"]
                    .iter()
                    .any(|part| name.eq_ignore_ascii_case(part));
                if in_auto && of_auto {
                    return Ok(true);
                }
                left.push(entry.path());
            } else if name.eq_ignore_ascii_case(RECORD) {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// Whether `dir`, which need not be there yet, may be chosen for backups. What
/// it leads to counts as much as how it is written. Nothing is made.
///
/// `servers` are the folders of all listed servers, as `Store::dirs` gives them.
pub fn check(paths: &Paths, servers: &[PathBuf], dir: &Path) -> Result<()> {
    check_for(paths, servers, dir, true)
}

/// `check` for a folder that holds the backups of a server already. That a
/// server or a folder of the app lies in it is for whoever chooses a folder:
/// the backups in it are to be listed, put back and moved away all the same.
/// Nothing that is removed or moved there is of such a server: only files that
/// the app has named, right in the folders it has made.
pub(super) fn check_used(paths: &Paths, servers: &[PathBuf], dir: &Path) -> Result<()> {
    check_for(paths, servers, dir, false)
}

/// `check` for a folder whose home is made and is about to be named in the plan
/// of its server, with the `paths` of that moment.
pub(super) fn check_published(paths: &Paths, servers: &[PathBuf], dir: &Path) -> Result<()> {
    check_for(paths, servers, dir, true)
}

fn check_for(paths: &Paths, servers: &[PathBuf], dir: &Path, chosen: bool) -> Result<()> {
    if !dir.is_absolute() {
        return Err(bad(BadPlace::NotWritable));
    }
    let is_root = |path: &Path| path.parent().is_none();
    let written = std::path::absolute(dir).unwrap_or_else(|_| dir.to_path_buf());
    // First as written, which asks no share that may be away.
    if is_root(&written) || std::fs::canonicalize(dir).is_ok_and(|real| is_root(&real)) {
        return Err(bad(BadPlace::DriveRoot));
    }
    let server_dirs: Vec<&Path> = servers.iter().map(PathBuf::as_path).collect();
    let counts = |_, relation| chosen || relation != Relation::Within;
    if let Some((_, relation)) = find_related(dir, &server_dirs, 1, counts) {
        return Err(bad(match relation {
            Relation::Within => BadPlace::HoldsServer,
            Relation::Same | Relation::Around => BadPlace::InServer,
        }));
    }
    match check_not_ours(paths, dir) {
        Ok(()) => {}
        // It holds a folder of the app.
        Err(Error::UnsuitableFolder(_)) if !chosen => {}
        Err(_) => return Err(bad(BadPlace::AppFolder)),
    }
    match std::fs::symlink_metadata(dir) {
        Ok(found) if is_link(&found) => Err(bad(BadPlace::Link)),
        Ok(found) if !found.is_dir() => Err(bad(BadPlace::NotWritable)),
        _ => Ok(()),
    }
}

#[derive(Serialize, Deserialize)]
struct Record {
    schema: u32,
    server: String,
    name: String,
}

/// The backup folder of one server, while something is done in it. No other
/// `Home` of the folder can be had meanwhile, in this program or another.
pub struct Home {
    dir: PathBuf,
    /// The id of the server whose folder it is.
    pub(super) server: String,
    /// Keeps the folder from being renamed or removed.
    _folder: File,
    /// Keeps others from writing to the record.
    _record: File,
    /// Held while the automatic backups are changed: pieces that a new one has
    /// stored are nobody's until its list is there, and tidying up would remove them.
    pub(super) changing: Mutex<()>,
    /// What is known of the automatic backups, for as long as the app runs if whoever
    /// opens the folder keeps it.
    pub(super) notes: Arc<Mutex<Notes>>,
}

impl Home {
    /// The home in `dir`, which is made if it is not there, for this server. A
    /// folder of another server, or one with backups that no record claims, is
    /// refused and left as it is.
    pub fn create(dir: &Path, server: &Server) -> Result<Home> {
        Home::create_with(dir, server, || {})
    }

    /// `between` runs after the folder was found to be nobody's and before it is
    /// claimed, so that a test can be someone else there.
    fn create_with(dir: &Path, server: &Server, between: impl FnOnce()) -> Result<Home> {
        std::fs::create_dir_all(dir).map_err(|error| unwritten(&error))?;
        let folder = hold_folder(dir)?;
        let record = dir.join(RECORD);
        let unclaimed =
            std::fs::symlink_metadata(&record).is_err_and(|e| e.kind() == ErrorKind::NotFound);
        if unclaimed {
            // They can be anyone's, and tidying up would remove them.
            if PARTS.iter().any(|part| holds_something(&dir.join(part))) {
                return Err(bad(BadPlace::OtherServer));
            }
            between();
            publish(
                &record,
                &Record {
                    schema: SCHEMA,
                    server: server.config.id.clone(),
                    name: server.config.name.clone(),
                },
            )?;
        }
        Home::claim(dir, folder, &server.config.id)
    }

    /// The home that is in `dir`. Nothing is made: a folder that is not there,
    /// as on a drive that was unplugged, is `Missing`.
    pub fn open(dir: &Path, server_id: &str) -> Result<Home> {
        Home::claim(dir, hold_folder(dir)?, server_id)
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Takes the record for itself and sees that it is of this server.
    fn claim(dir: &Path, folder: File, server_id: &str) -> Result<Home> {
        let path = dir.join(RECORD);
        let open = |options: &mut OpenOptions| {
            options
                .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
                .open(&path)
                .map_err(|error| match error.kind() {
                    ErrorKind::NotFound => bad(BadPlace::Missing),
                    ErrorKind::PermissionDenied => bad(BadPlace::NotWritable),
                    _ if is_sharing_violation(&error) => Error::InUse {
                        name: RECORD.to_string(),
                    },
                    _ => Error::Io {
                        path: path.clone(),
                        source: error,
                    },
                })
        };
        // First through a handle that keeps nobody out: one whose folder it is
        // not must not, even for a moment, keep the owner from taking it.
        check_record(&open(OpenOptions::new().read(true))?, &path, server_id)?;
        // Writing is asked for so that a second `Home`, which asks for it too,
        // is refused: this one does not share it.
        let file = open(
            OpenOptions::new()
                .read(true)
                .write(true)
                .share_mode(FILE_SHARE_READ),
        )?;
        check_record(&file, &path, server_id)?;
        Ok(Home {
            dir: dir.to_path_buf(),
            server: server_id.to_string(),
            _folder: folder,
            _record: file,
            changing: Mutex::new(()),
            notes: Arc::default(),
        })
    }
}

/// Fails unless the record behind `file`, which is at `path`, is of this server.
fn check_record(file: &File, path: &Path, server_id: &str) -> Result<()> {
    let io = |source| Error::Io {
        path: path.to_path_buf(),
        source,
    };
    let unreadable = |source| Error::Json {
        path: path.to_path_buf(),
        source,
    };
    let refused = |why: &str| unreadable(serde::de::Error::custom(why));
    if is_link(&file.metadata().map_err(io)?) {
        return Err(bad(BadPlace::Link));
    }
    let mut bytes = Vec::new();
    file.take(MAX_RECORD + 1)
        .read_to_end(&mut bytes)
        .map_err(io)?;
    if bytes.len() as u64 > MAX_RECORD {
        return Err(refused("too long"));
    }
    let record: Record = serde_json::from_slice(&bytes).map_err(unreadable)?;
    if record.schema != SCHEMA {
        return Err(refused("a format of another version"));
    }
    if record.server != server_id {
        return Err(bad(BadPlace::OtherServer));
    }
    Ok(())
}

/// Puts the record where none is. One that someone else put there meanwhile
/// stays.
fn publish(path: &Path, record: &Record) -> Result<()> {
    let unmade = |error| match error {
        Error::Io { source, .. } => unwritten(&source),
        error => error,
    };
    let bytes = config_bytes(path, record).map_err(unmade)?;
    let temp = stage(path, &bytes).map_err(unmade)?.into_temp_path();
    let to = long_path(path).map_err(|error| unwritten(&error))?;
    match move_new(&temp, &to) {
        Err(Error::Exists { .. }) => Ok(()),
        moved => moved.map_err(unmade),
    }
}

fn bad(why: BadPlace) -> Error {
    Error::BackupPlace(why)
}

/// Why something could not be made in a backup folder.
fn unwritten(error: &io::Error) -> Error {
    match error.kind() {
        ErrorKind::StorageFull => Error::DiskFull { need: None },
        ErrorKind::NotFound => bad(BadPlace::Missing),
        _ => bad(BadPlace::NotWritable),
    }
}

fn hold_folder(dir: &Path) -> Result<File> {
    hold(dir).map_err(|error| match error {
        Error::Link { .. } => bad(BadPlace::Link),
        Error::Io { ref source, .. } if source.kind() == ErrorKind::PermissionDenied => {
            bad(BadPlace::NotWritable)
        }
        // Gone, not a folder, or on a drive that is not there.
        Error::Io { .. } => bad(BadPlace::Missing),
        error => error,
    })
}

/// Whether anything is at `folder` but an empty folder.
fn holds_something(folder: &Path) -> bool {
    match std::fs::read_dir(folder) {
        Ok(mut entries) => entries.next().is_some(),
        Err(error) => error.kind() != ErrorKind::NotFound,
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};

    use tempfile::TempDir;

    use super::*;
    use crate::Error;
    use crate::model::{JavaChoice, LaunchSpec, Server, ServerConfig, ServerKind};
    use crate::paths::Paths;
    use crate::store::{Listed, Store};

    struct World {
        _dir: TempDir,
        root: PathBuf,
        paths: Paths,
    }

    impl World {
        fn new() -> World {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().to_path_buf();
            let paths = Paths::with_roots(&root.join("home"), &root.join("local"));
            World {
                _dir: dir,
                root,
                paths,
            }
        }

        fn server(&self, id: &str, name: &str) -> Server {
            let dir = self.paths.servers.join(name);
            fs::create_dir_all(&dir).unwrap();
            Server {
                dir,
                config: ServerConfig {
                    schema: 1,
                    id: id.to_string(),
                    name: name.to_string(),
                    kind: ServerKind::Paper,
                    loader: None,
                    game: "26.4.1".to_string(),
                    build: String::new(),
                    java: JavaChoice::Auto,
                    java_major: 25,
                    memory_mb: 1024,
                    jvm_args: String::new(),
                    launch: LaunchSpec::Jar {
                        file: "server.jar".to_string(),
                    },
                    color: 0,
                    settings_ready: true,
                },
            }
        }
    }

    fn why<T>(result: crate::Result<T>) -> Option<BadPlace> {
        match result {
            Ok(_) => None,
            Err(Error::BackupPlace(why)) => Some(why),
            Err(other) => panic!("{other}"),
        }
    }

    fn junction(link: &Path, to: &Path) {
        // `mklink` takes a `/` for the start of an option.
        let plain = |path: &Path| path.components().collect::<PathBuf>();
        let made = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .args([plain(link), plain(to)])
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");
    }

    /// Every file and folder below `dir`, with what the files hold.
    fn all_in(dir: &Path) -> Vec<(PathBuf, Option<Vec<u8>>)> {
        let mut found = Vec::new();
        let mut left = vec![dir.to_path_buf()];
        while let Some(folder) = left.pop() {
            for entry in fs::read_dir(folder).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    left.push(path.clone());
                    found.push((path, None));
                } else {
                    let bytes = fs::read(&path).unwrap();
                    found.push((path, Some(bytes)));
                }
            }
        }
        found.sort();
        found
    }

    #[test]
    fn the_default_folder_is_one_of_its_own_under_backups() {
        let world = World::new();
        let servers = &world.paths.servers;
        let first = default_dir(servers, "참나무 마을");
        assert_eq!(first, servers.join("_backups").join("참나무 마을"));
        assert_eq!(
            default_dir(servers, "a/b?"),
            servers.join("_backups").join("a_b_")
        );
        fs::create_dir_all(&first).unwrap();
        assert_eq!(
            default_dir(servers, "참나무 마을"),
            servers.join("_backups").join("참나무 마을 (2)")
        );
        // Asking makes nothing.
        assert!(!servers.join("_backups").join("a_b_").exists());
    }

    #[test]
    fn a_folder_in_use_may_hold_a_server_or_a_folder_of_the_app() {
        let world = World::new();
        let server = world.server("a", "oak");
        let servers = [server.dir.clone()];
        let used = |dir: &Path| why(check_used(&world.paths, &servers, dir));
        let app = &world.paths.own[0];
        fs::create_dir_all(app).unwrap();
        // That belongs to choosing the folder.
        assert_eq!(used(&world.paths.servers), None);
        assert_eq!(used(&world.root.join("local")), None);
        assert_eq!(used(&world.root), None);
        // In a server it would go with it, and what is the app's is emptied.
        assert_eq!(used(&server.dir.join("x")), Some(BadPlace::InServer));
        assert_eq!(used(&server.dir), Some(BadPlace::InServer));
        assert_eq!(used(app), Some(BadPlace::AppFolder));
        assert_eq!(used(&app.join("cache")), Some(BadPlace::AppFolder));
        let root = world.root.ancestors().last().unwrap();
        assert_eq!(used(root), Some(BadPlace::DriveRoot));
    }

    #[test]
    fn a_backup_folder_cannot_touch_a_server_or_the_app() {
        let world = World::new();
        let server = world.server("a", "oak");
        let other = world.server("b", "lab");
        let servers = [server.dir.clone(), other.dir.clone()];
        let why = |dir: &Path| why(check(&world.paths, &servers, dir));

        for inside in [
            server.dir.clone(),
            server.dir.join("world"),
            other.dir.join("backups"),
            server.dir.join("world").join("..").join("backups"),
            PathBuf::from(server.dir.display().to_string().to_uppercase()),
        ] {
            assert_eq!(why(&inside), Some(BadPlace::InServer), "{inside:?}");
        }
        for around in [&world.paths.servers, &world.paths.servers.join(".")] {
            assert_eq!(why(around), Some(BadPlace::HoldsServer), "{around:?}");
        }
        let app = &world.paths.own[0];
        for ours in [
            app.clone(),
            app.join("cache").join("b"),
            world.root.join("local"),
        ] {
            assert_eq!(why(&ours), Some(BadPlace::AppFolder), "{ours:?}");
        }
        // Where an install is put together, which is emptied without asking.
        let staged = world.paths.servers.join(".installing").join("b");
        assert_eq!(why(&staged), Some(BadPlace::AppFolder));
        let root = world.root.ancestors().last().unwrap();
        assert_eq!(why(root), Some(BadPlace::DriveRoot));
        assert_eq!(why(Path::new(r"\\nas\mc")), Some(BadPlace::DriveRoot));
        assert_eq!(why(Path::new("backups")), Some(BadPlace::NotWritable));

        let linked = world.root.join("linked");
        junction(&linked, &server.dir);
        assert_eq!(why(&linked), Some(BadPlace::InServer));
        assert_eq!(why(&linked.join("backups")), Some(BadPlace::InServer));

        let elsewhere = world.root.join("elsewhere");
        fs::create_dir(&elsewhere).unwrap();
        let link = world.root.join("link");
        junction(&link, &elsewhere);
        assert_eq!(why(&link), Some(BadPlace::Link));

        let file = world.root.join("file");
        fs::write(&file, "x").unwrap();
        assert_eq!(why(&file), Some(BadPlace::NotWritable));

        // A folder that is there and one that is not yet will both do.
        assert_eq!(why(&elsewhere), None);
        assert_eq!(why(&world.root.join("new").join("folder")), None);
        assert_eq!(why(&default_dir(&world.paths.servers, "oak")), None);
        assert!(!world.root.join("new").exists());
    }

    #[test]
    fn a_server_that_cannot_be_read_still_keeps_backups_out() {
        let world = World::new();
        let server = world.server("a", "oak");
        let store = Store::open(&world.paths).unwrap();
        store.add(&server.dir, &server.config).unwrap();
        fs::write(server.dir.join("server.json"), "{").unwrap();
        assert!(matches!(store.servers()[..], [Listed::Broken { .. }]));
        for inside in [server.dir.clone(), server.dir.join("world")] {
            let checked = check(&world.paths, &store.dirs(), &inside);
            assert_eq!(why(checked), Some(BadPlace::InServer), "{inside:?}");
        }
    }

    #[test]
    fn a_new_home_says_whose_it_is() {
        let world = World::new();
        let server = world.server("a", "oak");
        let dir = world.root.join("backups").join("oak");
        let home = Home::create(&dir, &server).unwrap();
        assert_eq!(home.dir(), dir);
        let record: serde_json::Value =
            serde_json::from_slice(&fs::read(dir.join("backup.json")).unwrap()).unwrap();
        assert_eq!(
            record,
            serde_json::json!({"schema": 1, "server": "a", "name": "oak"})
        );
        drop(home);
        // Its own server comes back to it.
        drop(Home::create(&dir, &server).unwrap());
        drop(Home::open(&dir, "a").unwrap());
    }

    #[test]
    fn a_folder_of_another_server_is_refused_and_untouched() {
        let world = World::new();
        let first = world.server("a", "oak");
        let second = world.server("b", "lab");
        let dir = world.root.join("backups");
        drop(Home::create(&dir, &first).unwrap());
        fs::create_dir_all(dir.join("auto").join("lists")).unwrap();
        fs::write(dir.join("auto").join("lists").join("one.json"), "list").unwrap();
        let before = all_in(&dir);

        assert_eq!(
            why(Home::create(&dir, &second)),
            Some(BadPlace::OtherServer)
        );
        assert_eq!(why(Home::open(&dir, "b")), Some(BadPlace::OtherServer));
        assert_eq!(all_in(&dir), before);
    }

    #[test]
    fn backups_without_a_record_are_nobodys_to_take() {
        let world = World::new();
        let server = world.server("a", "oak");
        for part in ["auto", "manual"] {
            let dir = world.root.join(part);
            fs::create_dir_all(dir.join(part)).unwrap();
            fs::write(dir.join(part).join("kept"), "another's").unwrap();
            let before = all_in(&dir);
            assert_eq!(
                why(Home::create(&dir, &server)),
                Some(BadPlace::OtherServer)
            );
            assert_eq!(all_in(&dir), before);
        }
        // Folders of those names with nothing in them hold no backup.
        let empty = world.root.join("empty");
        fs::create_dir_all(empty.join("auto")).unwrap();
        fs::create_dir_all(empty.join("manual")).unwrap();
        fs::write(empty.join("notes.txt"), "mine").unwrap();
        Home::create(&empty, &server).unwrap();
    }

    #[test]
    fn a_record_that_cannot_be_read_is_left_as_it_is() {
        let world = World::new();
        let server = world.server("a", "oak");
        for (number, text) in ["{", r#"{"schema":2,"server":"a","name":"oak"}"#]
            .into_iter()
            .enumerate()
        {
            let dir = world.root.join(number.to_string());
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("backup.json"), text).unwrap();
            assert!(matches!(
                Home::create(&dir, &server),
                Err(Error::Json { .. })
            ));
            assert!(matches!(Home::open(&dir, "a"), Err(Error::Json { .. })));
            assert_eq!(fs::read_to_string(dir.join("backup.json")).unwrap(), text);
        }
    }

    #[test]
    fn a_record_that_came_first_is_never_written_over() {
        let world = World::new();
        let first = world.server("a", "oak");
        let second = world.server("b", "lab");
        let dir = world.root.join("backups");
        let late = Home::create_with(&dir, &second, || {
            drop(Home::create(&dir, &first).unwrap());
        });
        assert_eq!(why(late), Some(BadPlace::OtherServer));
        Home::open(&dir, "a").unwrap();
    }

    #[test]
    fn of_two_who_claim_a_folder_at_once_one_gets_it() {
        let world = World::new();
        let servers = [world.server("a", "oak"), world.server("b", "lab")];
        for round in 0..50 {
            let dir = world.root.join(round.to_string());
            let start = std::sync::Barrier::new(2);
            // What one gets is kept until both have tried.
            let made: Vec<_> = std::thread::scope(|scope| {
                let claims = servers.each_ref().map(|server| {
                    scope.spawn(|| {
                        start.wait();
                        Home::create(&dir, server)
                    })
                });
                claims.map(|claim| claim.join().unwrap()).into()
            });
            let winner = made.iter().position(Result::is_ok).expect("nobody got it");
            assert!(matches!(
                made[1 - winner],
                Err(Error::BackupPlace(BadPlace::OtherServer) | Error::InUse { .. })
            ));
            drop(made);
            Home::open(&dir, &servers[winner].config.id).unwrap();
        }
    }

    #[test]
    fn a_record_longer_than_one_is_read_is_refused() {
        let world = World::new();
        let dir = world.root.join("backups");
        fs::create_dir_all(&dir).unwrap();
        // What is read of it alone would pass.
        let mut text = r#"{"schema":1,"server":"a","name":"oak"}"#.to_string();
        text.push_str(&" ".repeat(MAX_RECORD as usize));
        text.push_str("more");
        fs::write(dir.join("backup.json"), &text).unwrap();
        assert!(matches!(Home::open(&dir, "a"), Err(Error::Json { .. })));
    }

    #[test]
    fn a_missing_folder_is_not_made_again() {
        let world = World::new();
        let dir = world.root.join("unplugged").join("oak");
        assert_eq!(why(Home::open(&dir, "a")), Some(BadPlace::Missing));
        assert!(!world.root.join("unplugged").exists());
        // Nor is one that lost its record taken for the folder that was chosen.
        fs::create_dir_all(&dir).unwrap();
        assert_eq!(why(Home::open(&dir, "a")), Some(BadPlace::Missing));
        assert!(all_in(&dir).is_empty());
    }

    #[test]
    fn a_link_or_a_file_is_no_backup_folder() {
        let world = World::new();
        let server = world.server("a", "oak");
        let real = world.root.join("real");
        drop(Home::create(&real, &server).unwrap());
        let link = world.root.join("link");
        junction(&link, &real);
        assert_eq!(why(Home::open(&link, "a")), Some(BadPlace::Link));
        assert_eq!(why(Home::create(&link, &server)), Some(BadPlace::Link));

        let file = world.root.join("file");
        fs::write(&file, "x").unwrap();
        assert_eq!(
            why(Home::create(&file, &server)),
            Some(BadPlace::NotWritable)
        );
        assert_eq!(why(Home::open(&file, "a")), Some(BadPlace::Missing));
    }

    #[test]
    fn an_open_home_keeps_others_out() {
        let world = World::new();
        let server = world.server("a", "oak");
        let dir = world.root.join("backups");
        let home = Home::create(&dir, &server).unwrap();

        assert!(matches!(Home::open(&dir, "a"), Err(Error::InUse { .. })));
        assert!(matches!(
            Home::create(&dir, &server),
            Err(Error::InUse { .. })
        ));
        // Neither can the folder or its record be taken away.
        assert!(fs::rename(&dir, world.root.join("moved")).is_err());
        assert!(fs::remove_file(dir.join("backup.json")).is_err());

        drop(home);
        Home::open(&dir, "a").unwrap();
    }
}
