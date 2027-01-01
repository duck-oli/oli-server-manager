//! The server list, each server's `server.json`, and the app settings.

use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::fs::{File, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::ops::Deref;
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Map, Value};
use tempfile::NamedTempFile;
use uuid::Uuid;
use windows_sys::Win32::Foundation::GENERIC_WRITE;
use windows_sys::Win32::Storage::FileSystem::DELETE;

use crate::backup::place::BackupFolders;
use crate::core_change::forget_undo;
use crate::exchange::{is_of_another, is_unfinished};
use crate::files::{
    STAGE_PREFIX, ServerFiles,
    handles::{Identity, id_of, identity, open_unwritable},
    pin, runs_elsewhere,
};
use crate::http::{handle, long_path};
use crate::import::Seen;
use crate::install::{HOLDER, forget_core};
use crate::model::{JavaVendor, Server, ServerConfig};
use crate::paths::{Paths, simplified};
use crate::reach::forget_reach;
use crate::rights;
use crate::run::{DEFAULT_PORT, Records, can_start_in, listed_port};
use crate::{Error, Result};

pub(crate) const SERVER_FILE: &str = "server.json";
const LIST_FILE: &str = "servers.json";
pub(crate) const SETTINGS_FILE: &str = "settings.json";
pub(crate) const RUN_FILE: &str = "run.json";
/// The largest `server.json` that is read or written.
pub(crate) const MAX_CONFIG: u64 = 1 << 20;
/// The key of `ServerConfig::settings_ready` in `server.json`.
const SETTINGS_READY: &str = "settings_ready";

/// One entry of the server list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Listed {
    Ok(Server),
    /// The folder is listed but its `server.json` cannot be read, or is that of
    /// another server. The id works with `forget`; `trash` takes only a folder that
    /// is gone by then.
    Broken {
        id: String,
        dir: PathBuf,
        reason: String,
        /// There is another server.
        other: bool,
        /// Nothing is known of it, as it could not be read just now.
        unread: bool,
    },
}

impl Listed {
    pub(crate) fn dir(&self) -> &Path {
        match self {
            Listed::Ok(server) => &server.dir,
            Listed::Broken { dir, .. } => dir,
        }
    }
}

/// What closing the window does to running servers.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CloseBehavior {
    #[default]
    Background,
    StopServers,
}

/// How often the processor, memory and network of the server that is looked at are
/// read. Written as its seconds. Another number that is found is five seconds, which
/// is what an earlier version made of it or, of its ten, the nearest there is;
/// anything else is the default.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Pace {
    HalfSecond,
    #[default]
    Second,
    TwoSeconds,
    FiveSeconds,
}

impl Pace {
    pub const ALL: [Pace; 4] = [
        Pace::HalfSecond,
        Pace::Second,
        Pace::TwoSeconds,
        Pace::FiveSeconds,
    ];
    /// That of the servers no one looks at.
    pub const UNSEEN: Pace = Pace::FiveSeconds;

    pub fn interval(self) -> Duration {
        Duration::from_millis(match self {
            Pace::HalfSecond => 500,
            Pace::Second => 1000,
            Pace::TwoSeconds => 2000,
            Pace::FiveSeconds => 5000,
        })
    }

    /// How far back the curves reach at this pace: about as many readings at each, so
    /// that a line is as calm.
    pub const fn span(self) -> Duration {
        let minutes = match self {
            Pace::HalfSecond => 2,
            Pace::Second => 5,
            Pace::TwoSeconds => 10,
            Pace::FiveSeconds => 30,
        };
        Duration::from_secs(minutes * 60)
    }
}

impl Serialize for Pace {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        let interval = self.interval();
        // Earlier versions know whole numbers only, and take the others for their
        // default.
        if interval.subsec_millis() == 0 {
            serializer.serialize_u64(interval.as_secs())
        } else {
            serializer.serialize_f64(interval.as_secs_f64())
        }
    }
}

impl<'de> Deserialize<'de> for Pace {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Pace, D::Error> {
        let Some(written) = Value::deserialize(deserializer)?.as_f64() else {
            return Ok(Pace::default());
        };
        let chosen = Pace::ALL
            .into_iter()
            .find(|pace| written == pace.interval().as_secs_f64());
        Ok(chosen.unwrap_or(Pace::FiveSeconds))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppSettings {
    /// Parent of new server folders. Existing servers stay where they are.
    #[serde(default)]
    pub servers_dir: PathBuf,
    #[serde(default)]
    pub java_vendor: JavaVendor,
    #[serde(default)]
    pub close: CloseBehavior,
    #[serde(default)]
    pub nav_folded: bool,
    #[serde(default)]
    pub tray_notice_shown: bool,
    /// The pace of [`Supervisor`](crate::run::Supervisor) for all servers.
    #[serde(default, rename = "look_seconds")]
    pub look_pace: Pace,
    /// Whether a server that ran and crashed is started again.
    #[serde(default)]
    pub restart_after_crash: bool,
    /// What the backups of all servers together may take, in GB. Without it only
    /// each server has a limit.
    #[serde(default)]
    pub backups_limit_gb: Option<u32>,
    /// The user said once that the address of this PC may be asked outside.
    #[serde(default)]
    pub asked_outside: bool,
    /// The same, and that the app asks by itself from then on. `None` until the question that
    /// says so was put, which comes once to who had agreed before there was any of that.
    #[serde(default)]
    pub looks_itself: Option<bool>,
    /// Whether the address friends use is looked at when a server is started.
    #[serde(default = "yes")]
    pub look_at_address: bool,
    /// Whether the PC is kept from going to sleep while a server runs.
    #[serde(default = "yes")]
    pub keep_awake: bool,
}

fn yes() -> bool {
    true
}

/// What the list remembers, so a server can be removed even when its folder
/// or `server.json` is gone.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Entry {
    id: String,
    dir: PathBuf,
}

struct State {
    entries: Vec<Entry>,
    settings: AppSettings,
    /// The servers that something is done with now, by id.
    busy: HashMap<String, Use>,
    /// The servers whose files are being changed now, by id, and by how many. They
    /// may run, but are neither started nor removed meanwhile.
    changing: HashMap<String, usize>,
    /// Of those, the servers into whose folder something is written for the
    /// user now, by how many.
    writing: HashMap<String, usize>,
    /// The servers in whose folder something is exchanged for something else.
    /// Nothing is written into them for the user from when it is looked at
    /// what goes until that is over.
    exchanging: HashSet<String>,
    /// The ports that installs hold for the servers they are making.
    ports: HashSet<u16>,
}

/// What a server is reserved for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Use {
    /// It is being moved to the Recycle Bin.
    Recycling,
    /// It runs, or is about to.
    Running,
}

impl State {
    /// Where a server is in the list, if its settings may be changed now. Those of
    /// a running one may: they count from its next start on.
    fn changeable(&self, id: &str) -> Result<usize> {
        let index = self
            .entries
            .iter()
            .position(|entry| entry.id == id)
            .ok_or_else(|| Error::UnknownServer(id.to_string()))?;
        if self.busy.get(id) == Some(&Use::Recycling) {
            return Err(Error::Busy(id.to_string()));
        }
        Ok(index)
    }

    /// Where a server is in the list, if its settings may be written now: not
    /// while something in its folder is exchanged, as after that was broken off.
    fn writable(&self, id: &str) -> Result<usize> {
        let index = self.changeable(id)?;
        if self.exchanging.contains(id) {
            return Err(Error::RestoreUnfinished(id.to_string()));
        }
        Ok(index)
    }

    /// Where a server is in the list, if nothing is done with it now.
    fn idle(&self, id: &str) -> Result<usize> {
        let index = self.changeable(id)?;
        if self.busy.contains_key(id) {
            return Err(Error::AlreadyRunning(id.to_string()));
        }
        if self.changing.contains_key(id) {
            return Err(Error::Changing(id.to_string()));
        }
        Ok(index)
    }
}

/// Keeps a listed server for one use until dropped, also by a panic.
pub(crate) struct Reservation<S: Deref<Target = Store>> {
    store: S,
    id: String,
}

impl<S: Deref<Target = Store>> Drop for Reservation<S> {
    fn drop(&mut self) {
        self.store.lock().busy.remove(&self.id);
    }
}

/// Keeps a listed server from being started or removed until dropped.
pub(crate) struct Changing<'a> {
    store: &'a Store,
    id: String,
    /// It ran, or was about to, when this was made.
    pub(crate) running: bool,
}

impl Drop for Changing<'_> {
    fn drop(&mut self) {
        let mut state = self.store.lock();
        if let Some(count) = state.changing.get_mut(&self.id) {
            *count -= 1;
            if *count == 0 {
                state.changing.remove(&self.id);
            }
        }
    }
}

/// Keeps a listed server for whoever writes into its folder for the user,
/// until dropped: an exchange in that folder waits for it.
pub(crate) struct Writing<'a> {
    kept: Changing<'a>,
}

impl Writing<'_> {
    /// It ran, or was about to, when this was made.
    pub(crate) fn running(&self) -> bool {
        self.kept.running
    }
}

impl Drop for Writing<'_> {
    fn drop(&mut self) {
        let mut state = self.kept.store.lock();
        if let Some(count) = state.writing.get_mut(&self.kept.id) {
            *count -= 1;
            if *count == 0 {
                state.writing.remove(&self.kept.id);
            }
        }
    }
}

/// Keeps everyone from writing into the folder of a listed server for the user,
/// until dropped.
pub(crate) struct Exchanging<'a> {
    store: &'a Store,
    id: String,
}

impl Drop for Exchanging<'_> {
    fn drop(&mut self) {
        self.store.lock().exchanging.remove(&self.id);
    }
}

/// Keeps a port from other installs until dropped.
pub(crate) struct PortGuard<'a> {
    store: &'a Store,
    port: u16,
}

impl PortGuard<'_> {
    pub(crate) fn port(&self) -> u16 {
        self.port
    }
}

impl Drop for PortGuard<'_> {
    fn drop(&mut self) {
        self.store.lock().ports.remove(&self.port);
    }
}

/// Folders made for a server that is not listed yet. Dropping removes those
/// still empty, by name: Windows removes only empty ones, and an empty folder is
/// no loss, whoever is at that name by then.
#[derive(Default)]
pub(crate) struct NewFolders(Vec<PathBuf>);

impl NewFolders {
    /// Makes `dir`, an absolute path without `..`, and what is missing above it.
    /// Only what this call saw itself make is remembered: what someone else made
    /// meanwhile is never removed.
    pub(crate) fn make(&mut self, dir: &Path) -> std::io::Result<()> {
        self.make_by(dir, |folder| std::fs::create_dir(folder))
    }

    /// [`Self::make`] for a folder the user chose, on the way to it too, each with
    /// the rights [`rights::make_folder`] gives one of this use.
    pub(crate) fn make_chosen(
        &mut self,
        paths: &Paths,
        dir: &Path,
        what: rights::Use,
    ) -> std::io::Result<()> {
        self.make_by(dir, |folder| rights::make_folder(paths, folder, what))
    }

    fn make_by(
        &mut self,
        dir: &Path,
        create: impl Fn(&Path) -> std::io::Result<()>,
    ) -> std::io::Result<()> {
        let missing: Vec<&Path> = dir
            .ancestors()
            .take_while(|folder| is_missing(folder))
            .collect();
        for folder in missing.into_iter().rev() {
            match create(folder) {
                Ok(()) => self.0.push(folder.to_path_buf()),
                Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
        }
        if std::fs::metadata(dir)?.is_dir() {
            Ok(())
        } else {
            Err(ErrorKind::NotADirectory.into())
        }
    }
}

impl NewFolders {
    /// They are wanted, and stay.
    pub(crate) fn done(mut self) {
        self.0.clear();
    }
}

impl Drop for NewFolders {
    fn drop(&mut self) {
        // Deepest first.
        self.0
            .sort_by_key(|folder| std::cmp::Reverse(folder.components().count()));
        for folder in &self.0 {
            // The error that caused the rollback matters more than this one.
            let _ = std::fs::remove_dir(folder);
        }
    }
}

type Recycle = Box<dyn Fn(&Path) -> Result<(), String> + Send + Sync>;

pub struct Store {
    list_file: PathBuf,
    settings_file: PathBuf,
    state: Mutex<State>,
    /// Held by whoever writes into a folder to list it, an import and `relist`,
    /// so that neither lists or takes away what the other is at.
    listing: Mutex<()>,
    /// The processes of the servers, also those an earlier run of the app left.
    records: Arc<Records>,
    /// Sends a folder to the Recycle Bin. Tests replace it.
    recycle: Recycle,
    paths: Paths,
}

impl Store {
    pub fn open(paths: &Paths) -> Result<Store> {
        std::fs::create_dir_all(&paths.state).map_err(io_error(&paths.state))?;
        let list_file = paths.state.join(LIST_FILE);
        let settings_file = paths.state.join(SETTINGS_FILE);
        let entries = read_json(&list_file)?.unwrap_or_default();
        let mut settings: AppSettings = read_json(&settings_file)?.unwrap_or_else(|| AppSettings {
            servers_dir: PathBuf::new(),
            java_vendor: JavaVendor::default(),
            close: CloseBehavior::default(),
            nav_folded: false,
            tray_notice_shown: false,
            look_pace: Pace::default(),
            restart_after_crash: false,
            backups_limit_gb: None,
            asked_outside: false,
            looks_itself: None,
            look_at_address: true,
            keep_awake: true,
        });
        if settings.servers_dir.as_os_str().is_empty() {
            settings.servers_dir = paths.servers.clone();
        }
        Ok(Store {
            list_file,
            settings_file,
            records: Arc::new(Records::new(paths.state.join(RUN_FILE))),
            state: Mutex::new(State {
                entries,
                settings,
                busy: HashMap::new(),
                changing: HashMap::new(),
                writing: HashMap::new(),
                exchanging: HashSet::new(),
                ports: HashSet::new(),
            }),
            listing: Mutex::new(()),
            recycle: Box::new(|dir| trash::delete(dir).map_err(|error| error.to_string())),
            paths: paths.clone(),
        })
    }

    /// Every listed server, including those that cannot be read.
    pub fn servers(&self) -> Vec<Listed> {
        let entries = self.lock().entries.clone();
        entries.into_iter().map(load).collect()
    }

    /// One of them, without reading any other: each can be on a drive of its own.
    pub fn server(&self, id: &str) -> Option<Listed> {
        let entry = {
            let state = self.lock();
            state.entries.iter().find(|entry| entry.id == id).cloned()
        };
        entry.map(load)
    }

    /// The folders of all listed servers, also of those that cannot be read.
    pub fn dirs(&self) -> Vec<PathBuf> {
        let state = self.lock();
        state
            .entries
            .iter()
            .map(|entry| entry.dir.clone())
            .collect()
    }

    /// The ids of all listed servers, also of those that cannot be read. Reads
    /// no file.
    pub fn ids(&self) -> Vec<String> {
        let state = self.lock();
        state.entries.iter().map(|entry| entry.id.clone()).collect()
    }

    /// All listed servers with their folders, also those that cannot be read.
    pub(crate) fn folders(&self) -> Vec<(String, PathBuf)> {
        let state = self.lock();
        let entries = state.entries.iter();
        entries
            .map(|entry| (entry.id.clone(), entry.dir.clone()))
            .collect()
    }

    /// The lowest port from the usual one up that no listed server has and no
    /// install holds, for a server that is being made. The usual one if there is
    /// none. Reads the settings of every listed server.
    pub(crate) fn free_port(&self) -> PortGuard<'_> {
        self.free_port_with(|| {})
    }

    /// `between` runs after the settings were read and before a port is taken, so
    /// that a test can do there what an install that ends meanwhile does.
    fn free_port_with(&self, mut between: impl FnMut()) -> PortGuard<'_> {
        loop {
            // Read without the lock: folders on a network take a while.
            let read = self.folders();
            let listed: HashSet<u16> = read.iter().map(|(_, dir)| listed_port(dir)).collect();
            between();
            let mut state = self.lock();
            // A server that was listed meanwhile is not among those read, and the
            // install that made it may hold its port no more.
            let now = state.entries.iter().map(|entry| (&entry.id, &entry.dir));
            if !now.eq(read.iter().map(|(id, dir)| (id, dir))) {
                continue;
            }
            let port = (DEFAULT_PORT..=u16::MAX)
                .find(|port| !listed.contains(port) && !state.ports.contains(port))
                .unwrap_or(DEFAULT_PORT);
            state.ports.insert(port);
            return PortGuard { store: self, port };
        }
    }

    /// The folder of a listed server, also of one that cannot be read. Reads no
    /// file: whoever wants one server does not have the settings of all read.
    pub fn dir(&self, id: &str) -> Option<PathBuf> {
        let state = self.lock();
        let entry = state.entries.iter().find(|entry| entry.id == id)?;
        Some(entry.dir.clone())
    }

    /// Writes `server.json` into `dir` and lists the folder under its resolved
    /// path. A folder that has a `server.json`, or that overlaps a listed one,
    /// is refused. A failed call leaves the disk as it was.
    pub fn add(&self, dir: &Path, config: &ServerConfig) -> Result<()> {
        let mut state = self.lock();
        if state.entries.iter().any(|entry| entry.id == config.id) {
            return Err(Error::AlreadyListed(config.id.clone()));
        }

        // `..` is resolved first, so only folders really needed are made.
        let dir = std::path::absolute(dir).map_err(io_error(dir))?;
        check_not_ours(&self.paths, &dir)?;
        let mut made = NewFolders::default();
        made.make_chosen(&self.paths, &dir, rights::Use::Servers)
            .map_err(io_error(&dir))?;
        let dir = simplified(std::fs::canonicalize(&dir).map_err(io_error(&dir))?);

        check_not_ours(&self.paths, &dir)?;
        let backups = BackupFolders::of(&self.paths, &state.settings.servers_dir);
        check_folder(&state.entries, &backups, &dir)?;
        self.check_left(&config.id, &dir)?;

        let file = dir.join(SERVER_FILE);
        let absent = || match std::fs::symlink_metadata(&file) {
            Ok(_) => Err(Error::ConfigExists(dir.clone())),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
            Err(error) => Err(io_error(&file)(error)),
        };
        write_atomic_if(&file, Expected::Nothing, &to_json(&file, config)?, absent)?;
        let mut entries = state.entries.clone();
        entries.push(Entry {
            id: config.id.clone(),
            dir,
        });
        if let Err(error) = self.save_list(&mut state, entries) {
            let _ = std::fs::remove_file(&file);
            return Err(error);
        }
        made.0.clear();
        Ok(())
    }

    /// Lists a folder whose `server.json` is there already, under its resolved
    /// path. What `add` refuses is refused here too, and no file but the list
    /// is written.
    pub(crate) fn adopt(&self, dir: &Path) -> Result<Server> {
        self.adopt_unless(dir, || Ok(()))
    }

    /// `adopt` that asks `wanted` last of all, so that the folder is not listed
    /// for someone who gave up while this waited.
    pub(crate) fn adopt_unless(
        &self,
        dir: &Path,
        wanted: impl FnOnce() -> Result<()>,
    ) -> Result<Server> {
        let mut state = self.lock();
        let dir = simplified(std::fs::canonicalize(dir).map_err(io_error(dir))?);
        let file = dir.join(SERVER_FILE);
        let bytes = crate::import::read_config(&dir)?
            .ok_or_else(|| io_error(&file)(ErrorKind::NotFound.into()))?;
        let config: ServerConfig = parse_json(&file, &bytes)?;
        if state
            .entries
            .iter()
            .any(|entry| same_id(&entry.id, &config.id))
        {
            return Err(Error::AlreadyListed(config.id));
        }
        check_not_ours(&self.paths, &dir)?;
        let backups = BackupFolders::of(&self.paths, &state.settings.servers_dir);
        check_folder(&state.entries, &backups, &dir)?;
        self.check_left(&config.id, &dir)?;
        wanted()?;
        let mut entries = state.entries.clone();
        entries.push(Entry {
            id: config.id.clone(),
            dir: dir.clone(),
        });
        self.save_list(&mut state, entries)?;
        Ok(Server { dir, config })
    }

    /// Lists a folder that already has a `server.json` of ours, under its
    /// resolved path. One whose id is listed already, or is that of a server
    /// running from another folder, is a copy: it gets an id of its own. So does one
    /// that is not the folder in which an exchange under its id is open, and one
    /// whose id is none the app would give. The file is written in no other case. A folder too long to start in
    /// is refused, and so is a `server.json` that is a link or too large, or would
    /// be too large once the new id is in it.
    ///
    /// `seen` is what `inspect` gave for the folder. Another folder at that path
    /// by now, or another `server.json` in it, is refused: it is not what the
    /// user was shown.
    pub fn relist(&self, dir: &Path, seen: &Seen) -> Result<Server> {
        self.relist_with(dir, seen, stage)
    }

    fn relist_with(
        &self,
        dir: &Path,
        seen: &Seen,
        stage_id: impl FnOnce(&Path, &[u8]) -> Result<NamedTempFile>,
    ) -> Result<Server> {
        let _listing = self.listing();
        // A folder or a `server.json` that is gone, or that cannot be read, is
        // not what was shown either.
        let changed = |dir: &Path| Error::ChangedOnDisk(dir.join(SERVER_FILE));
        let dir = simplified(std::fs::canonicalize(dir).map_err(|_| changed(dir))?);
        let missing = |error| match error {
            Error::Io { ref source, .. } if source.kind() == ErrorKind::NotFound => changed(&dir),
            error => error,
        };
        seen.same_folder(&dir).map_err(missing)?;
        let file = dir.join(SERVER_FILE);
        let before = crate::import::read_config(&dir)
            .ok()
            .flatten()
            .filter(|before| seen.showed(before))
            .ok_or_else(|| changed(&dir))?;
        let still = |bytes: &[u8]| seen.same_with(&dir, bytes).map_err(missing);
        let mut with_new_id = None;
        let result = (|| {
            crate::import::check_suitable(&self.paths, &self.settings().servers_dir, &dir)?;
            // A server in a folder that cannot be written to could not run.
            rights::check(&self.paths, &dir, rights::Use::Import)?;
            let config: ServerConfig = parse_json(&file, &before)?;
            if !can_start_in(&dir, &config.launch) {
                return Err(Error::PathTooLong(dir.clone()));
            }
            let listed = self
                .lock()
                .entries
                .iter()
                .any(|e| same_id(&e.id, &config.id));
            let id = Uuid::new_v4().to_string();
            // A server runs that has this id, and none in this folder.
            let elsewhere =
                self.records.hold(&config.id, &dir)? && !self.records.hold(&id, &dir)?;
            // It comes into the log and into the names of files.
            let plain = is_plain_id(&config.id);
            // What is kept to make another folder whole is not for this one.
            let left = plain && is_of_another(&self.paths.state, &config.id, &dir)?;
            if plain && !(listed || elsewhere || left) {
                return self.adopt_unless(&dir, || still(&before));
            }
            // Nothing is written for a folder that would be refused.
            self.check_folder(&dir)?;
            self.check_left(&id, &dir)?;
            // As it was read, keys of a later version included.
            let mut written: Map<String, Value> = parse_json(&file, &before)?;
            written.insert("id".to_string(), id.into());
            let after = config_bytes(&file, &written)?;
            let staged = stage_id(&file, &after)?;
            persist_unchanged(staged, &file, Expected::File, || still(&before))
                .map_err(io_error(&file))??;
            let after = with_new_id.insert(after);
            self.adopt_unless(&dir, || still(after))
        })();
        result
            .map_err(|error| {
                still(with_new_id.as_deref().unwrap_or(&before))
                    .err()
                    .unwrap_or(error)
            })
            .inspect_err(|_| {
                if let Some(after) = &with_new_id
                    && write_atomic_if(&file, Expected::File, &before, || still(after)).is_err()
                {
                    tracing::warn!(file = SERVER_FILE, "cannot take back the new id");
                }
            })
    }

    /// Whether servers may be made in `parent`, which need not be there yet:
    /// `OwnFolder` if it belongs to the app.
    pub fn check_parent(&self, parent: &Path) -> Result<()> {
        // The name stands for a server's.
        check_not_ours(&self.paths, &parent.join("server"))
    }

    /// Runs `work` on the folder at `dir`, a resolved path, unless a listed server is
    /// that folder or in it. No server is listed until `work` is done.
    pub(crate) fn unless_listed<T>(&self, dir: &Path, work: impl FnOnce() -> T) -> Option<T> {
        let state = self.lock();
        (!has_listed(&state.entries, dir)).then(work)
    }

    /// Runs `work` unless a listed server has the id. None gets it until `work`
    /// is done.
    pub(crate) fn unless_has<T>(&self, id: &str, work: impl FnOnce() -> T) -> Option<T> {
        let state = self.lock();
        (!state.entries.iter().any(|entry| same_id(&entry.id, id))).then(work)
    }

    /// Runs `work` if a listed server has the id. It stays listed until `work`
    /// is done.
    pub(crate) fn if_listed<T>(&self, id: &str, work: impl FnOnce() -> T) -> Option<T> {
        let state = self.lock();
        state.entries.iter().any(|entry| entry.id == id).then(work)
    }

    /// Whether a server could be listed at `dir`, a resolved path that need not
    /// exist: `AlreadyListed`, `Nested` or `BackupFolder` if not.
    pub(crate) fn check_folder(&self, dir: &Path) -> Result<()> {
        // Looked at without the lock: folders on a network take a while.
        let (entries, servers_dir) = {
            let state = self.lock();
            (state.entries.clone(), state.settings.servers_dir.clone())
        };
        check_folder(&entries, &BackupFolders::of(&self.paths, &servers_dir), dir)
    }

    /// Rewrites the `server.json` of the server with the same id. Settings that
    /// are ready stay so, also if `config` was read before they were, and keys
    /// this version does not know of stay too.
    pub fn update(&self, config: &ServerConfig) -> Result<()> {
        let state = self.lock();
        let index = state.writable(&config.id)?;
        self.refuse_unfinished(&config.id, &state.entries[index].dir)?;
        let (_held, dir) = hold_dir(&state.entries[index].dir)?;
        let file = dir.join(SERVER_FILE);
        edit_server_json(&file, &config.id, true, |written| {
            let ready = config.settings_ready || is_ready(written);
            let new: Map<String, Value> = serde_json::to_value(config)
                .and_then(serde_json::from_value)
                .map_err(|source| Error::Json {
                    path: file.clone(),
                    source,
                })?;
            written.extend(new);
            written.insert(SETTINGS_READY.to_string(), ready.into());
            Ok(true)
        })
    }

    /// Changes the `server.json` of a server as the file is now: only the
    /// fields `change` gives another value are written, so what another one
    /// wrote meanwhile stays. `change` may be asked more than once.
    pub fn change(&self, id: &str, change: impl Fn(&mut ServerConfig)) -> Result<()> {
        let state = self.lock();
        let index = state.writable(id)?;
        self.refuse_unfinished(id, &state.entries[index].dir)?;
        let (_held, dir) = hold_dir(&state.entries[index].dir)?;
        let file = dir.join(SERVER_FILE);
        edit_server_json(&file, id, false, |written| {
            let bad = |source| Error::Json {
                path: file.clone(),
                source,
            };
            let fields = |config: &ServerConfig| -> Result<Map<String, Value>> {
                serde_json::to_value(config)
                    .and_then(serde_json::from_value)
                    .map_err(bad)
            };
            let mut config: ServerConfig =
                serde_json::from_value(Value::Object(written.clone())).map_err(bad)?;
            let before = fields(&config)?;
            change(&mut config);
            let mut changed = false;
            for (key, value) in fields(&config)? {
                if before.get(&key) != Some(&value) {
                    written.insert(key, value);
                    changed = true;
                }
            }
            Ok(changed)
        })
    }

    /// Notes in a server's `server.json` that its settings files are its own by
    /// now. Nothing else of it is changed.
    pub(crate) fn mark_settings_ready(&self, id: &str) -> Result<()> {
        let state = self.lock();
        let index = state.writable(id)?;
        self.refuse_unfinished(id, &state.entries[index].dir)?;
        let (_held, dir) = hold_dir(&state.entries[index].dir)?;
        let file = dir.join(SERVER_FILE);
        edit_server_json(&file, id, false, |written| {
            if is_ready(written) {
                return Ok(false);
            }
            written.insert(SETTINGS_READY.to_string(), true.into());
            Ok(true)
        })
    }

    /// Removes a server from the list and leaves its files alone.
    pub fn forget(&self, id: &str) -> Result<()> {
        let mut state = self.lock();
        let index = state.idle(id)?;
        let Entry { id, dir } = &state.entries[index];
        self.check_left(id, dir)?;
        // Whoever takes the restore back finds the folder by the list.
        self.refuse_unfinished(id, dir)?;
        self.unlist(&mut state, index)
    }

    /// Writes the user's own yes to the EULA into the `eula.txt` of a listed
    /// server, which is not running, and keeps what else is in the file. A
    /// folder that does not hold that server any more is not written to.
    pub fn accept_eula(&self, id: &str) -> Result<()> {
        let _listing = self.listing();
        // Kept meanwhile, so that it is neither started nor trashed.
        let (Entry { dir, .. }, _reservation) = Store::reserve(self, id, Use::Running)?;
        self.refuse_unfinished(id, &dir)?;
        // Held from before it is looked at until it is written to, so that it
        // stays the folder that was looked at.
        let _held = hold_server(&dir, id)?;
        crate::import::write_yes(&dir)
    }

    /// Moves a server's folder to the Recycle Bin and removes it from the list.
    /// The server stays listed if the folder cannot be moved. A folder that is
    /// gone already is only unlisted, so a half-finished call can be retried.
    /// A folder whose `server.json` cannot be read, or says it is of another
    /// server, is left alone.
    pub fn trash(&self, id: &str) -> Result<()> {
        let (Entry { dir, .. }, _reservation) = Store::reserve(self, id, Use::Recycling)?;
        self.refuse_unfinished(id, &dir)?;
        // Not under the lock: moving a large world takes a while.
        if folder_exists(&dir)? {
            // Looked at now that nothing else takes the server.
            read_server(Entry {
                id: id.to_string(),
                dir: dir.clone(),
            })?;
            if runs_elsewhere(&dir) {
                return Err(Error::RunsElsewhere(id.to_string()));
            }
            (self.recycle)(&dir).map_err(|reason| Error::Trash { path: dir, reason })?;
        }
        let mut state = self.lock();
        let index = state
            .entries
            .iter()
            .position(|entry| entry.id == id)
            .ok_or_else(|| Error::UnknownServer(id.to_string()))?;
        self.unlist(&mut state, index)
    }

    /// Reads a server that is to run and keeps it for that: until the reservation
    /// is dropped it can be neither reserved again nor removed. One whose folder is
    /// between how it was and a backup is not started: its worlds may not be of one
    /// time. That is told by its record and by what was put aside in the folder.
    pub(crate) fn reserve_run(
        self: &Arc<Self>,
        id: &str,
    ) -> Result<(Server, Reservation<Arc<Store>>)> {
        let (entry, reservation) = Store::reserve(self.clone(), id, Use::Running)?;
        self.refuse_unfinished(id, &entry.dir)?;
        Ok((read_server(entry)?, reservation))
    }

    /// Refuses a server whose folder is between how it was and a backup. Until that
    /// is finished or taken back nothing else is done with it: it is not started,
    /// backed up, changed or removed, and its settings are not written.
    fn refuse_unfinished(&self, id: &str, dir: &Path) -> Result<()> {
        match is_unfinished(&self.paths.state, id, dir) {
            true => Err(Error::RestoreUnfinished(id.to_string())),
            false => Ok(()),
        }
    }

    /// Keeps a server as it is while files in its folder are changed or copied: one
    /// that is off is not started, and none is removed.
    pub(crate) fn reserve_change(&self, id: &str) -> Result<Changing<'_>> {
        let kept = self.reserve_mending(id)?;
        self.refuse_unfinished(id, &self.dir(id).unwrap_or_default())?;
        Ok(kept)
    }

    /// `reserve_change` for whoever writes into the folder for the user. Not
    /// while something is exchanged there, from before it is told what: what is
    /// written then would be in no backup, or would keep the exchange from
    /// being taken back.
    pub(crate) fn reserve_write(&self, id: &str) -> Result<Writing<'_>> {
        let kept = self.reserve_change(id)?;
        self.register_writer(id, kept)
    }

    /// Counts whoever has `kept` among those that write into the folder.
    fn register_writer<'a>(&'a self, id: &str, kept: Changing<'a>) -> Result<Writing<'a>> {
        let mut state = self.lock();
        state.writable(id)?;
        *state.writing.entry(id.to_string()).or_default() += 1;
        drop(state);
        let writing = Writing { kept };
        // Once more, now that an exchange waits for this one: one that began
        // and broke off since the first look has left its record, and waits
        // for nobody any more.
        self.refuse_unfinished(id, &self.dir(id).unwrap_or_default())?;
        Ok(writing)
    }

    /// Keeps everyone from writing into the folder of a server for the user
    /// while something in it is exchanged. Whoever came later than this is
    /// refused at once, as with an exchange that was broken off. Whoever is
    /// writing already is waited for, but not for ever: after a while, or when
    /// `check` fails, this fails and all write again.
    pub(crate) fn reserve_exchange(
        &self,
        id: &str,
        check: impl Fn() -> Result<()>,
    ) -> Result<Exchanging<'_>> {
        let mut state = self.lock();
        state.changeable(id)?;
        if !state.exchanging.insert(id.to_string()) {
            return Err(Error::Changing(id.to_string()));
        }
        drop(state);
        let kept = Exchanging {
            store: self,
            id: id.to_string(),
        };
        let end = Instant::now() + WRITERS_LIMIT;
        while self.lock().writing.contains_key(id) {
            check()?;
            if Instant::now() >= end {
                return Err(Error::Changing(id.to_string()));
            }
            std::thread::sleep(PERSIST_POLL);
        }
        Ok(kept)
    }

    /// As `reserve_change`, for whoever makes whole again a folder that a backup was
    /// being put back into.
    pub(crate) fn reserve_mending(&self, id: &str) -> Result<Changing<'_>> {
        let mut state = self.lock();
        state.changeable(id)?;
        *state.changing.entry(id.to_string()).or_default() += 1;
        Ok(Changing {
            store: self,
            id: id.to_string(),
            running: state.busy.contains_key(id),
        })
    }

    /// The files of a server of this list, see [`ServerFiles::open`].
    pub fn files(&self, server: &Server, running: bool) -> ServerFiles {
        ServerFiles::open(server, running).with_list_in(&self.paths.state)
    }

    /// Holds the folder of a server that is about to be started, after checking once
    /// more that it is the one of this server.
    pub(crate) fn hold(&self, server: &Server) -> Result<File> {
        let (held, dir) = hold_dir(&server.dir)?;
        let id = server.config.id.clone();
        read_server(Entry { id, dir })?;
        Ok(held)
    }

    /// Runs `work` on a listed server as its folder is now. The folder stays where it
    /// is meanwhile, and if it holds another server nothing is run. All that is read
    /// or written in a listed server's folder goes through here.
    pub fn with_server<T>(&self, id: &str, work: impl FnOnce(&Server) -> Result<T>) -> Result<T> {
        let dir = self
            .dir(id)
            .ok_or_else(|| Error::UnknownServer(id.to_string()))?;
        let (_held, dir) = hold_dir(&dir)?;
        let id = id.to_string();
        work(&read_server(Entry { id, dir })?)
    }

    /// `with_server` for whoever writes into the folder for the user. Not into one
    /// that a backup is being put back into, or was when the app ended: what is
    /// written there can go with what is taken back, or keep it from being taken
    /// back.
    pub fn with_server_to_write<T>(
        &self,
        id: &str,
        work: impl FnOnce(&Server) -> Result<T>,
    ) -> Result<T> {
        // An exchange that begins meanwhile waits for this.
        let _kept = self.reserve_write(id)?;
        self.with_server(id, |server| {
            self.refuse_unfinished(id, &server.dir)?;
            work(server)
        })
    }

    fn reserve<S: Deref<Target = Store>>(
        store: S,
        id: &str,
        what: Use,
    ) -> Result<(Entry, Reservation<S>)> {
        let mut state = store.lock();
        let entry = state.idle(id).map(|index| state.entries[index].clone())?;
        store.check_left(&entry.id, &entry.dir)?;
        state.busy.insert(id.to_string(), what);
        drop(state);
        let id = id.to_string();
        Ok((entry, Reservation { store, id }))
    }

    /// Refuses a server that an earlier run of the app started and that still
    /// runs, and one whose folder such a server is in.
    pub(crate) fn check_left(&self, id: &str, dir: &Path) -> Result<()> {
        if self.records.hold(id, dir)? {
            return Err(Error::AlreadyRunning(id.to_string()));
        }
        Ok(())
    }

    pub(crate) fn records(&self) -> Arc<Records> {
        self.records.clone()
    }

    fn unlist(&self, state: &mut State, index: usize) -> Result<()> {
        let mut entries = state.entries.clone();
        let removed = entries.remove(index);
        self.save_list(state, entries)?;
        // A folder that is added again may have another core by then, and is
        // not offered the change of this one to take back.
        // It was told, and a folder that is added again under that id is
        // noted anew.
        let _ = forget_core(&self.paths.state, &removed.id);
        forget_undo(&self.paths.state, &removed.id);
        forget_reach(&self.paths.state, &removed.id);
        Ok(())
    }

    pub fn settings(&self) -> AppSettings {
        self.lock().settings.clone()
    }

    pub fn save_settings(&self, settings: &AppSettings) -> Result<()> {
        let mut state = self.lock();
        write_json(&self.settings_file, settings)?;
        state.settings = settings.clone();
        Ok(())
    }

    /// Writes the new list to disk before adopting it.
    fn save_list(&self, state: &mut State, entries: Vec<Entry>) -> Result<()> {
        write_json(&self.list_file, &entries)?;
        state.entries = entries;
        Ok(())
    }

    /// Keeps imports and `relist` waiting until the guard is dropped.
    pub(crate) fn listing(&self) -> MutexGuard<'_, ()> {
        // Nothing is behind it that a panic could have left half done.
        self.listing.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        // The state changes only after a successful write, so it stays
        // consistent even if a holder of the lock panicked.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The servers of the list in `state`, for whoever has no store.
pub(crate) fn listed_in(state: &Path) -> Result<Vec<Listed>> {
    let entries: Vec<Entry> = read_json(&state.join(LIST_FILE))?.unwrap_or_default();
    Ok(entries.into_iter().map(load).collect())
}

/// Whether the server `id` is listed, or in the folder in which servers are made
/// without being listed. `state` is where the list is.
pub(crate) fn is_known(paths: &Paths, id: &str) -> Result<bool> {
    if listed_now(&paths.state)?.iter().any(|entry| entry.id == id) {
        return Ok(true);
    }
    let settings: Option<AppSettings> = read_json(&paths.state.join(SETTINGS_FILE))?;
    let chosen = settings.map(|settings| settings.servers_dir);
    for servers in chosen.iter().chain([&paths.servers]) {
        let entries = match std::fs::read_dir(servers) {
            Ok(entries) => entries,
            Err(error) if error.kind() == ErrorKind::NotFound => continue,
            Err(error) => return Err(io_error(servers)(error)),
        };
        for entry in entries {
            let (id, dir) = (id.to_string(), entry.map_err(io_error(servers))?.path());
            if read_server(Entry { id, dir }).is_ok() {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// Refuses a folder that is listed, lies in a listed one or holds one, and one
/// that is among `backups`, the folders that backups are kept in, lies in one of
/// them or holds one. `dir` is a resolved path.
fn check_folder(entries: &[Entry], backups: &BackupFolders, dir: &Path) -> Result<()> {
    let listed = entries.iter().map(|entry| entry.dir.as_path());
    // All at once, so that the disk is asked once about each folder.
    let others: Vec<&Path> = listed
        .chain(backups.dirs.iter().map(PathBuf::as_path))
        .collect();
    let counts =
        |at: usize, relation| at < entries.len() || backups.counts(at - entries.len(), relation);
    match find_related(dir, &others, 1, counts) {
        None => Ok(()),
        // A server in a backup folder keeps its backups from being used, and
        // one around it takes them along to the Recycle Bin.
        Some((at, relation)) if at >= entries.len() => Err(Error::BackupFolder {
            dir: dir.to_path_buf(),
            holds: relation == Relation::Within,
        }),
        Some((_, Relation::Same)) => Err(Error::AlreadyListed(dir.display().to_string())),
        // Recycling the outer folder would take the other server with it.
        Some((at, _)) => Err(Error::Nested {
            dir: dir.to_path_buf(),
            listed: entries[at].dir.clone(),
        }),
    }
}

/// Whether a listed server is the folder at `tree` or in it.
fn has_listed(entries: &[Entry], tree: &Path) -> bool {
    let listed: Vec<&Path> = entries.iter().map(|entry| entry.dir.as_path()).collect();
    find_related(tree, &listed, 1, |_, relation| relation != Relation::Around).is_some()
}

/// Refuses `dir`, where a server is or is to be, if it belongs to the app: if it is
/// or lies in a folder the app keeps for itself, or in one that servers are being
/// installed in or files are being copied to first, wherever that is. All of these are emptied without asking. Where
/// `dir` leads counts as much as how it is written, and it need not be there yet.
pub(crate) fn check_not_ours(paths: &Paths, dir: &Path) -> Result<()> {
    let place = Place::look(dir, usize::MAX, &mut Disk::default());
    let ours = |part: &String| part == HOLDER || part.starts_with(STAGE_PREFIX);
    let installing = place.keys.iter().flatten().any(ours);
    let own: Vec<&Path> = paths.own.iter().map(PathBuf::as_path).collect();
    let related = find_related(dir, &own, usize::MAX, |_, _| true);
    if installing || matches!(related, Some((_, Relation::Same | Relation::Around))) {
        return Err(Error::OwnFolder(dir.to_path_buf()));
    }
    if related.is_some() {
        // Recycling the server would take the app's folder with it.
        return Err(Error::UnsuitableFolder(dir.to_path_buf()));
    }
    // What the names above do not show, such as a share of only such a folder.
    let stages = crate::install::noted(&paths.state);
    let stages: Vec<&Path> = stages.iter().map(PathBuf::as_path).collect();
    match find_related(dir, &stages, 1, |_, relation| relation != Relation::Within) {
        Some(_) => Err(Error::OwnFolder(dir.to_path_buf())),
        None => Ok(()),
    }
}

/// Whether a server is in the folder at `tree`, or is that folder: a listed one,
/// anything with a `server.json`, or a world, which somebody may have put there by
/// hand. Asked before the app removes or moves a folder of its own with all that is
/// in it. No link is followed. An error means that it cannot be told, and that
/// nothing is to be removed for now.
///
/// `state` is where the list is.
pub(crate) fn holds_server(state: &Path, tree: &Path) -> Result<bool> {
    find_server(state, tree, false, true)
}

/// `holds_server` for a folder the app has filled itself for what it is doing: for a
/// run, an install or copies. A world in it is one of that work, and goes with it.
/// `unfinished`: the `server.json` of `tree` itself is that of a server the app is
/// still making.
pub(crate) fn holds_made_server(state: &Path, tree: &Path, unfinished: bool) -> Result<bool> {
    find_server(state, tree, unfinished, false)
}

/// `holds_made_server` for a folder the app is copying a server into: only a
/// listed server counts. A `server.json` below it is a file of the server that is
/// copied, as any other, and goes with what is left of the copy.
pub(crate) fn holds_listed_server(state: &Path, tree: &Path) -> Result<bool> {
    Ok(has_listed(&listed_now(state)?, tree))
}

/// The list as it is on the disk.
fn listed_now(state: &Path) -> Result<Vec<Entry>> {
    let list = state.join(LIST_FILE);
    if list.is_dir() {
        return Ok(Vec::new());
    }
    Ok(read_json(&list)?.unwrap_or_default())
}

fn find_server(state: &Path, tree: &Path, unfinished: bool, worlds: bool) -> Result<bool> {
    let is_world = |name: &OsStr| {
        worlds
            && (name.eq_ignore_ascii_case("level.dat")
                || name.eq_ignore_ascii_case("level.dat_old"))
    };
    if has_listed(&listed_now(state)?, tree) {
        return Ok(true);
    }
    let root = long_path(tree).map_err(io_error(tree))?;
    if !std::fs::symlink_metadata(&root).is_ok_and(|found| found.is_dir()) {
        return Ok(false);
    }
    let mut left = vec![root.clone()];
    while let Some(folder) = left.pop() {
        let entries = match std::fs::read_dir(&folder) {
            Ok(entries) => entries,
            Err(error) if error.kind() == ErrorKind::NotFound => continue,
            Err(error) => return Err(io_error(&folder)(error)),
        };
        for entry in entries {
            let entry = entry.map_err(io_error(&folder))?;
            // The entry's own type: a link is no folder.
            if entry.file_type().map_err(io_error(&folder))?.is_dir() {
                left.push(entry.path());
            } else if entry.file_name().eq_ignore_ascii_case(SERVER_FILE)
                && !(unfinished && folder == root)
                || is_world(&entry.file_name())
            {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// `holds_made_server` for one who only wants to know whether to remove the folder,
/// and leaves it for a later time if not. What it leaves for a server is logged.
pub(crate) fn may_remove(state: &Path, tree: &Path) -> bool {
    match holds_made_server(state, tree, false) {
        Ok(false) => true,
        Ok(true) => {
            log_kept();
            false
        }
        Err(_) => {
            tracing::warn!("cannot tell whether a server is in a folder of the app: it stays");
            false
        }
    }
}

/// Without the path, which can name the user.
pub(crate) fn log_kept() {
    tracing::warn!("a folder of the app that was to be removed has a server in it and stays");
}

#[cfg(test)]
thread_local! {
    /// What the disk was asked about folders, on this thread.
    static ASKED: std::cell::RefCell<Vec<(&'static str, PathBuf)>> = Default::default();
}

fn real_path(path: &Path) -> std::io::Result<PathBuf> {
    #[cfg(test)]
    ASKED.with_borrow_mut(|asked| asked.push(("path", path.to_path_buf())));
    std::fs::canonicalize(path)
}

fn identity_of(path: &Path) -> Option<Identity> {
    #[cfg(test)]
    ASKED.with_borrow_mut(|asked| asked.push(("identity", path.to_path_buf())));
    identity(path).ok()
}

/// How another folder stands to the one that is chosen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Relation {
    Same,
    /// It lies in the chosen one.
    Within,
    /// The chosen one lies in it.
    Around,
}

/// The first of `others` that stands to `chosen` in a way that `counts`.
///
/// How all of them are written is compared first, which needs no disk. Only if
/// that finds none are folders asked where they are and which they are, each
/// once. `reach` is how many of each of `others` and of the folders above it are
/// looked for: with 1, one that is gone or away is compared by how it is written.
///
/// Two things are accepted. A listed folder on a network that is away holds this
/// up until Windows gives up, which is rare and loses nothing. And a share of
/// only a part of a drive can hide that a folder above it holds a listed server.
pub(crate) fn find_related(
    chosen: &Path,
    others: &[&Path],
    reach: usize,
    counts: impl Fn(usize, Relation) -> bool,
) -> Option<(usize, Relation)> {
    let written = written_key(chosen);
    let spelled = others.iter().enumerate().find_map(|(at, other)| {
        let other = written_key(other);
        let relation = if other == written {
            Relation::Same
        } else if other.starts_with(&written) {
            Relation::Within
        } else if written.starts_with(&other) {
            Relation::Around
        } else {
            return None;
        };
        counts(at, relation).then_some((at, relation))
    });
    if spelled.is_some() {
        return spelled;
    }
    let mut disk = Disk::default();
    let chosen = Place::look(chosen, usize::MAX, &mut disk);
    others.iter().enumerate().find_map(|(at, other)| {
        let other = Place::look(other, reach, &mut disk);
        // One after the other, the cheaper way of nesting first: what comes
        // after the one that is found is not asked of the disk.
        [Relation::Same, Relation::Around, Relation::Within]
            .into_iter()
            .filter(|&relation| counts(at, relation))
            .find(|relation| match relation {
                Relation::Same => chosen.is(&other),
                Relation::Around => other.holds(&chosen, &mut disk),
                Relation::Within => chosen.holds(&other, &mut disk),
            })
            .map(|relation| (at, relation))
    })
}

/// A path as it is written, to be compared.
fn written_key(dir: &Path) -> Vec<String> {
    folder_key(&std::path::absolute(dir).unwrap_or_else(|_| dir.to_path_buf()))
}

/// Which folder is where, as far as the disk was asked.
#[derive(Default)]
struct Disk(HashMap<PathBuf, Option<Identity>>);

impl Disk {
    fn identity(&mut self, path: &Path) -> Option<Identity> {
        let found = self.0.entry(path.to_path_buf());
        *found.or_insert_with(|| identity_of(path))
    }
}

/// A folder, as the disk knows it.
struct Place {
    /// As it is written and as it is resolved: the written path can depend on a
    /// junction outside the resolved folder.
    keys: [Vec<String>; 2],
    /// Which folder of its disk it is, while it is there. A share of this PC
    /// and a mapped drive name a folder in ways that the keys do not tell.
    id: Option<Identity>,
    /// It, resolved, or the nearest above it that is there.
    there: Option<PathBuf>,
}

impl Place {
    /// `reach` is how many of it and of what is above it are looked for.
    fn look(dir: &Path, reach: usize, disk: &mut Disk) -> Place {
        let written = std::path::absolute(dir).unwrap_or_else(|_| dir.to_path_buf());
        let there = written.ancestors().take(reach).find_map(|folder| {
            let real = real_path(folder).ok()?;
            let rest = written.strip_prefix(folder).unwrap_or(Path::new(""));
            Some((real, rest.to_path_buf()))
        });
        let (resolved, id, there) = match there {
            Some((real, rest)) if rest.as_os_str().is_empty() => {
                (real.clone(), disk.identity(&real), Some(real))
            }
            Some((real, rest)) => (real.join(rest), None, Some(real)),
            None => (written.clone(), None, None),
        };
        Place {
            keys: [folder_key(&written), folder_key(&resolved)],
            id,
            there,
        }
    }

    /// Whether both are one folder.
    fn is(&self, other: &Place) -> bool {
        self.keys.iter().any(|key| other.keys.contains(key))
            || (self.id.is_some() && self.id == other.id)
    }

    /// Whether `inner` is this folder or lies in it.
    fn holds(&self, inner: &Place, disk: &mut Disk) -> bool {
        let spelled = inner
            .keys
            .iter()
            .any(|inner| self.keys.iter().any(|outer| inner.starts_with(outer)));
        spelled
            || self.id.is_some_and(|wanted| {
                let folders = inner.there.iter().flat_map(|there| there.ancestors());
                folders
                    .into_iter()
                    .any(|folder| disk.identity(folder) == Some(wanted))
            })
    }
}

/// Whether two ids are one where it counts: the plans and the records of a
/// server are in files named after its id, and Windows finds a file by its name
/// in any case of letters.
fn same_id(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b)
}

/// Whether this can be an id of the app's own, and not a text that someone wrote.
fn is_plain_id(id: &str) -> bool {
    let plain = |byte: u8| byte.is_ascii_alphanumeric() || byte == b'-';
    (1..=64).contains(&id.len()) && id.bytes().all(plain)
}

fn is_ready(server_file: &Map<String, Value>) -> bool {
    server_file.get(SETTINGS_READY) == Some(&Value::Bool(true))
}

/// Edits the `server.json` of the server `id`, and no other's. Reapplies the edit if
/// another program changes the file while saving. An edit returning `false` needs no
/// write.
fn edit_server_json(
    path: &Path,
    id: &str,
    repair: bool,
    mut edit: impl FnMut(&mut Map<String, Value>) -> Result<bool>,
) -> Result<()> {
    for _ in 0..5 {
        let before = read_server_json(path)?;
        let mut written = match before.as_deref().map(|bytes| parse_json(path, bytes)) {
            Some(Ok(written)) => written,
            None | Some(Err(Error::Json { .. })) if repair => Map::new(),
            Some(Err(error)) => return Err(error),
            None => return Err(io_error(path)(ErrorKind::NotFound.into())),
        };
        // Each time: another server's can have taken its place since the last look.
        match written.get("id") {
            Some(Value::String(found)) if found == id => {}
            None if repair => {}
            _ => return Err(Error::OtherServer(folder_of(path))),
        }
        if !edit(&mut written)? {
            return Ok(());
        }
        let expected = Expected::of(&before);
        let saved = write_atomic_if(path, expected, &config_bytes(path, &written)?, || {
            if read_server_json(path)? == before {
                Ok(())
            } else {
                Err(Error::ChangedOnDisk(path.to_path_buf()))
            }
        });
        if !matches!(saved, Err(Error::ChangedOnDisk(_))) {
            return saved;
        }
    }
    Err(Error::ChangedOnDisk(path.to_path_buf()))
}

/// Writes the `server.json` of a folder that is not listed yet.
pub(crate) fn write_config(dir: &Path, config: &ServerConfig) -> Result<()> {
    write_json(&dir.join(SERVER_FILE), config)
}

/// Replaces a file in one step, so a crash leaves the old or the new contents.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    persist(stage(path, bytes)?, path).map_err(io_error(path))
}

/// `write_atomic` that has the name on the disk too when this returns: what is
/// moved or removed next can be on another drive, which knows nothing of the
/// order. If only that last step fails, the new contents are there all the same.
pub(crate) fn write_through(path: &Path, bytes: &[u8]) -> Result<()> {
    let staged = stage(path, bytes)?;
    let written = staged.as_file().try_clone().map_err(io_error(path))?;
    persist(staged, path).map_err(io_error(path))?;
    flush(&written, path)
}

/// Has the file that is at `path`, with its name, on the disk when this returns.
pub(crate) fn flush(file: &File, path: &Path) -> Result<()> {
    #[cfg(test)]
    at_save::may_flush(path).map_err(io_error(path))?;
    file.sync_all().map_err(io_error(path))
}

/// How long a save waits for another program to let go of the file it is to
/// replace.
const PERSIST_LIMIT: Duration = if cfg!(test) {
    Duration::from_secs(1)
} else {
    Duration::from_secs(2)
};
const PERSIST_POLL: Duration = Duration::from_millis(20);
/// How long an exchange in the folder of a server waits for those who are
/// writing into it for the user.
const WRITERS_LIMIT: Duration = if cfg!(test) {
    Duration::from_millis(300)
} else {
    Duration::from_secs(30)
};

/// What a file that is written is to find in its place.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Expected {
    /// Whatever is there all the same is never replaced.
    Nothing,
    File,
}

impl Expected {
    /// By what was read there.
    pub(crate) fn of(before: &Option<Vec<u8>>) -> Expected {
        match before {
            Some(_) => Expected::File,
            None => Expected::Nothing,
        }
    }
}

/// `write_atomic` that only replaces what `check` still finds as it was, see
/// `persist_unchanged`.
pub(crate) fn write_atomic_if(
    path: &Path,
    expected: Expected,
    bytes: &[u8],
    check: impl FnMut() -> Result<()>,
) -> Result<()> {
    persist_unchanged(stage(path, bytes)?, path, expected, check).map_err(io_error(path))?
}

/// `persist_if` for a file that is only replaced while `check` finds it as it
/// was. Nobody can write to it between that look and the replacing: it is held
/// against that from before the one until after the other, and is still the one
/// that the path names after the look. A program that itself puts another file
/// in its place in the instant after that is still written over. Where nothing
/// is `expected`, nothing is ever replaced.
///
/// A drive that does not know how to replace a file that is held says so, and
/// there it is `persist_if`, with an instant left between the two. That a
/// program has the file open is never taken for that.
pub(crate) fn persist_unchanged(
    mut temp: NamedTempFile,
    path: &Path,
    expected: Expected,
    mut check: impl FnMut() -> Result<()>,
) -> std::io::Result<Result<()>> {
    let target = long_path(path)?;
    let start = Instant::now();
    loop {
        let wait = start.elapsed() < PERSIST_LIMIT;
        let held = match expected {
            Expected::File => Some(open_unwritable(&target)),
            Expected::Nothing => None,
        };
        #[cfg(test)]
        at_save::tell(At::Held, path);
        // Also asked while it cannot be held: what has changed is told at once.
        match check() {
            Ok(()) => {
                #[cfg(test)]
                at_save::tell(At::Compared, path);
                let put = match held {
                    Some(Ok(held)) => match replace_held(&temp, &held, &target) {
                        Err(error) if handle::is_unknown(&error) => {
                            drop(held);
                            return persist_from(start, temp, path, check);
                        }
                        put => put,
                    },
                    Some(Err(error)) if error.kind() == ErrorKind::NotFound => Err(look_anew()),
                    Some(Err(error)) => Err(error),
                    None => match put_new(&temp, &target) {
                        Err(error) if handle::is_unknown(&error) => {
                            match temp.persist_noclobber(&target) {
                                Ok(_) => return Ok(Ok(())),
                                Err(failed) => {
                                    temp = failed.file;
                                    Err(failed.error)
                                }
                            }
                        }
                        put => put,
                    },
                };
                match put {
                    Ok(()) => return Ok(Ok(())),
                    // Something has come there: `check` is to say what of it.
                    Err(error) if wait && error.kind() == ErrorKind::AlreadyExists => {}
                    Err(error) if wait && is_held(&error) => {}
                    // As Windows says it of replacing by the path.
                    Err(error) if is_held(&error) => return Err(look_anew()),
                    Err(error) => return Err(error),
                }
                #[cfg(test)]
                at_save::tell(At::Blocked, path);
            }
            // It cannot even be looked at for now.
            Err(Error::InUse { .. }) if wait => drop(held),
            Err(Error::Io { source, .. }) if wait && is_held(&source) => drop(held),
            Err(error) => return Ok(Err(error)),
        }
        std::thread::sleep(PERSIST_POLL);
    }
}

/// That a file cannot be replaced for now: one of `is_held`.
fn look_anew() -> std::io::Error {
    std::io::Error::from_raw_os_error(ACCESS_DENIED)
}

/// Puts `temp` in the place of the file `held`, unless another one is at
/// `target` by now: what was looked at by the path can be one that came there
/// since. Only what the renaming itself says is told as an error of the drive.
fn replace_held(temp: &NamedTempFile, held: &File, target: &Path) -> std::io::Result<()> {
    if names_another(held, target) {
        return Err(look_anew());
    }
    #[cfg(test)]
    at_save::on_this_drive()?;
    handle::rename_over_open(temp.as_file(), target)
}

/// Whether `target` is known to name nothing or another file than `held`. Where
/// that cannot be asked it is not known.
fn names_another(held: &File, target: &Path) -> bool {
    let id = id_of(held);
    #[cfg(test)]
    let id = at_save::answers(0).and(id);
    let Ok(held) = id else {
        return false;
    };
    let there = identity(target);
    #[cfg(test)]
    let there = at_save::answers(1).map_err(io_error(target)).and(there);
    match there {
        Ok(there) => there != held,
        Err(Error::Io { source, .. }) => source.kind() == ErrorKind::NotFound,
        Err(_) => false,
    }
}

/// Puts `temp` where nothing is.
fn put_new(temp: &NamedTempFile, target: &Path) -> std::io::Result<()> {
    #[cfg(test)]
    at_save::on_this_drive()?;
    handle::rename_new(temp.as_file(), target)
}

/// Puts a file made by `stage` in the place of `path`. While another program has
/// what is there open, which Windows refuses to replace, it is tried again for a
/// while.
pub(crate) fn persist(temp: NamedTempFile, path: &Path) -> std::io::Result<()> {
    persist_if(temp, path, || Ok(()))?.map_err(std::io::Error::other)
}

/// `persist` that asks `check` before every try, such as whether it is still
/// wanted. What is written between that and the replacing is lost: see
/// `persist_unchanged`. The outer error is that of replacing, the inner one that
/// of `check`, after which nothing is replaced.
pub(crate) fn persist_if(
    temp: NamedTempFile,
    path: &Path,
    check: impl FnMut() -> Result<()>,
) -> std::io::Result<Result<()>> {
    persist_from(Instant::now(), temp, path, check)
}

/// `persist_if` that has been waiting since `start`.
fn persist_from(
    start: Instant,
    mut temp: NamedTempFile,
    path: &Path,
    mut check: impl FnMut() -> Result<()>,
) -> std::io::Result<Result<()>> {
    // `tempfile` gives Windows the path as it is, however long.
    let target = long_path(path)?;
    loop {
        let wait = start.elapsed() < PERSIST_LIMIT;
        match check() {
            Ok(()) => {
                #[cfg(test)]
                at_save::tell(At::Compared, path);
                match temp.persist(&target) {
                    Ok(_) => return Ok(Ok(())),
                    Err(failed) if wait && is_held(&failed.error) => temp = failed.file,
                    Err(failed) => return Err(failed.error),
                }
                #[cfg(test)]
                at_save::tell(At::Blocked, path);
            }
            // It cannot even be looked at for now.
            Err(Error::InUse { .. }) if wait => {}
            Err(Error::Io { source, .. }) if wait && is_held(&source) => {}
            Err(error) => return Ok(Err(error)),
        }
        std::thread::sleep(PERSIST_POLL);
    }
}

const ACCESS_DENIED: i32 = 5;

/// Whether an error is what Windows says while another program has a file open:
/// access denied, or a sharing or lock violation.
fn is_held(error: &std::io::Error) -> bool {
    matches!(error.raw_os_error(), Some(ACCESS_DENIED | 32 | 33))
}

/// Writes `bytes` to a temporary file beside `path`, ready to be persisted
/// over it, also through its handle. Dropping the temporary file removes it.
pub(crate) fn stage(path: &Path, bytes: &[u8]) -> Result<NamedTempFile> {
    let failed = io_error(path);
    let folder = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
    let folder = long_path(folder).map_err(failed)?;
    let mut temp = tempfile::Builder::new()
        .make_in(folder, |temp| {
            OpenOptions::new()
                .write(true)
                .create_new(true)
                .access_mode(GENERIC_WRITE | DELETE)
                .open(temp)
        })
        .map_err(failed)?;
    temp.as_file_mut().write_all(bytes).map_err(failed)?;
    temp.as_file().sync_all().map_err(failed)?;
    Ok(temp)
}

/// All of a file that is no longer than `limit`.
pub fn read_up_to(path: &Path, limit: u64) -> std::io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    File::open(path)?
        .take(limit.saturating_add(1))
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(ErrorKind::FileTooLarge.into());
    }
    Ok(bytes)
}

/// The bytes of a `server.json`, `None` when the file does not exist.
fn read_server_json(path: &Path) -> Result<Option<Vec<u8>>> {
    found(path, read_up_to(path, MAX_CONFIG))
}

fn found(path: &Path, read: std::io::Result<Vec<u8>>) -> Result<Option<Vec<u8>>> {
    match read {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(io_error(path)(error)),
    }
}

fn parse_json<T: DeserializeOwned>(path: &Path, bytes: &[u8]) -> Result<T> {
    serde_json::from_slice(bytes).map_err(|source| Error::Json {
        path: path.to_path_buf(),
        source,
    })
}

/// `None` when the file does not exist. One that is longer than `limit` is not read.
pub(crate) fn read_json_up_to<T: DeserializeOwned>(path: &Path, limit: u64) -> Result<Option<T>> {
    found(path, read_up_to(path, limit))?
        .map(|bytes| parse_json(path, &bytes))
        .transpose()
}

/// Without its spaces if it would be longer than `limit` with them, and not at all if it
/// is so still: it could not be read again.
pub(crate) fn write_json_up_to<T: Serialize>(path: &Path, value: &T, limit: u64) -> Result<()> {
    let mut bytes = to_json(path, value)?;
    if bytes.len() as u64 > limit {
        bytes = serde_json::to_vec(value).map_err(|source| Error::Json {
            path: path.to_path_buf(),
            source,
        })?;
    }
    if bytes.len() as u64 > limit {
        return Err(io_error(path)(ErrorKind::FileTooLarge.into()));
    }
    write_atomic(path, &bytes)
}

/// `None` when the file does not exist.
pub(crate) fn read_json<T: DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    found(path, std::fs::read(path))?
        .map(|bytes| parse_json(path, &bytes))
        .transpose()
}

pub(crate) fn write_json<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    write_atomic(path, &to_json(path, value)?)
}

/// `write_json` as [`write_through`] does it.
pub(crate) fn write_json_through<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    write_through(path, &to_json(path, value)?)
}

/// The bytes of a `server.json`. Larger than it is read, it is not written.
pub(crate) fn config_bytes<T: Serialize>(file: &Path, config: &T) -> Result<Vec<u8>> {
    let bytes = to_json(file, config)?;
    if bytes.len() as u64 > MAX_CONFIG {
        return Err(io_error(file)(ErrorKind::FileTooLarge.into()));
    }
    Ok(bytes)
}

fn to_json<T: Serialize>(path: &Path, value: &T) -> Result<Vec<u8>> {
    serde_json::to_vec_pretty(value).map_err(|source| Error::Json {
        path: path.to_path_buf(),
        source,
    })
}

fn load(entry: Entry) -> Listed {
    let Entry { id, dir } = entry.clone();
    match read_server(entry) {
        Ok(server) => Listed::Ok(server),
        Err(error) => Listed::Broken {
            id,
            dir,
            other: matches!(error, Error::OtherServer(_)),
            unread: is_unread(&error),
            reason: error.to_string(),
        },
    }
}

/// Whether a file could not be read just now, as one that is held or whose drive is out. One
/// that is broken, too long or not there says something.
pub(crate) fn is_unread(error: &Error) -> bool {
    let Error::Io { path, source } = error else {
        return false;
    };
    match source.kind() {
        // Without its drive nothing can be said to be gone.
        ErrorKind::NotFound => !path.ancestors().last().is_some_and(Path::exists),
        ErrorKind::FileTooLarge => false,
        _ => true,
    }
}

/// Holds the folder of a listed server, which cannot be renamed or replaced
/// while the handle is open. Fails unless it is reached through no link and its
/// `server.json` has the listed id.
fn hold_server(dir: &Path, id: &str) -> Result<File> {
    let changed = || Error::Changed {
        name: dir
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned(),
    };
    let held = pin(dir).map_err(|error| match error {
        Error::Link { .. } => changed(),
        Error::Io { ref source, .. } if source.kind() == ErrorKind::NotFound => changed(),
        error => error,
    })?;
    let file = dir.join(SERVER_FILE);
    let config: ServerConfig = crate::import::read_config(dir)
        .ok()
        .flatten()
        .and_then(|bytes| parse_json(&file, &bytes).ok())
        .ok_or_else(changed)?;
    if config.id != id {
        return Err(Error::OtherServer(dir.to_path_buf()));
    }
    Ok(held)
}

/// Holds the folder that a listed one leads to, which then cannot be exchanged, and
/// says where it really is.
fn hold_dir(dir: &Path) -> Result<(File, PathBuf)> {
    let real = simplified(std::fs::canonicalize(dir).map_err(io_error(dir))?);
    Ok((pin(&real)?, real))
}

fn folder_of(file: &Path) -> PathBuf {
    file.parent().unwrap_or(file).to_path_buf()
}

fn read_server(entry: Entry) -> Result<Server> {
    let file = entry.dir.join(SERVER_FILE);
    let bytes =
        read_server_json(&file)?.ok_or_else(|| io_error(&file)(ErrorKind::NotFound.into()))?;
    let config: ServerConfig = parse_json(&file, &bytes)?;
    if config.id != entry.id {
        return Err(Error::OtherServer(entry.dir));
    }
    Ok(Server {
        dir: entry.dir,
        config,
    })
}

fn io_error(path: &Path) -> impl Fn(std::io::Error) -> Error + Copy {
    move |source| Error::Io {
        path: path.to_path_buf(),
        source,
    }
}

fn is_missing(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_err_and(|error| error.kind() == ErrorKind::NotFound)
}

/// Whether a server's folder is still there. An error means it cannot be told,
/// as when its drive is unplugged or its parent folder was moved.
fn folder_exists(dir: &Path) -> Result<bool> {
    match std::fs::symlink_metadata(dir) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == ErrorKind::NotFound => {
            let parent = dir.parent().ok_or_else(|| io_error(dir)(error))?;
            if !std::fs::metadata(parent)
                .map_err(io_error(parent))?
                .is_dir()
            {
                return Err(io_error(parent)(ErrorKind::NotADirectory.into()));
            }
            Ok(false)
        }
        Err(error) => Err(io_error(dir)(error)),
    }
}

/// Normalizes a path for Windows folder comparisons.
pub(crate) fn folder_key(dir: &Path) -> Vec<String> {
    // The long prefix goes whatever the length or name, so both sides match.
    let text = dir.to_string_lossy();
    let plain = match text.strip_prefix(r"\\?\UNC\") {
        Some(share) => format!(r"\\{share}"),
        None => text.strip_prefix(r"\\?\").unwrap_or(&text).to_string(),
    };
    // Windows treats `World` and `world` as one.
    Path::new(&plain)
        .components()
        .map(|part| part.as_os_str().to_string_lossy().to_lowercase())
        .collect()
}

/// Lets a test do something at a certain moment of the saves on its thread, where
/// a wait could only guess it.
#[cfg(test)]
pub(crate) mod at_save {
    use std::cell::{Cell, RefCell};
    use std::path::Path;

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub(crate) enum At {
        /// The file is held, if it is there, and is looked at next.
        Held,
        /// The file was found as it was, and is replaced or removed next.
        Compared,
        /// It could not be replaced, and is looked at again next.
        Blocked,
    }

    type Act = Box<dyn FnMut(At, &Path)>;

    thread_local! {
        static ACT: RefCell<Option<Act>> = const { RefCell::new(None) };
        /// Whether no drive can replace a file that is open.
        pub(crate) static PLAIN_DRIVE: Cell<bool> = const { Cell::new(false) };
        /// Whether it cannot be asked which file is held, and which one the path
        /// names.
        pub(crate) static NO_ANSWER: Cell<[bool; 2]> = const { Cell::new([false; 2]) };
        /// The end of the names of files that no drive has for certain.
        pub(crate) static NO_FLUSH: Cell<Option<&'static str>> = const { Cell::new(None) };
    }

    /// Fails as the calls do that a plain drive does not know.
    pub(super) fn on_this_drive() -> std::io::Result<()> {
        known(!PLAIN_DRIVE.get())
    }

    /// Fails for what is one of `NO_FLUSH`.
    pub(super) fn may_flush(path: &Path) -> std::io::Result<()> {
        let is_it = |end| path.to_string_lossy().ends_with(end);
        match NO_FLUSH.get().is_some_and(is_it) {
            true => Err(std::io::ErrorKind::Other.into()),
            false => Ok(()),
        }
    }

    /// Fails if the question that is the `nth` of `NO_ANSWER` has none.
    pub(super) fn answers(nth: usize) -> std::io::Result<()> {
        known(!NO_ANSWER.get()[nth])
    }

    fn known(is_known: bool) -> std::io::Result<()> {
        const INVALID_PARAMETER: i32 = 87;
        match is_known {
            true => Ok(()),
            false => Err(std::io::Error::from_raw_os_error(INVALID_PARAMETER)),
        }
    }

    /// Until this is dropped it is done.
    pub(crate) struct Doing;

    impl Drop for Doing {
        fn drop(&mut self) {
            ACT.set(None);
        }
    }

    pub(crate) fn act(act: impl FnMut(At, &Path) + 'static) -> Doing {
        ACT.set(Some(Box::new(act)));
        Doing
    }

    /// Does `act` once, the first time a save of `file` is at `at`. What it gives
    /// tells whether that was so.
    pub(crate) fn once(
        at: At,
        file: &Path,
        act: impl FnOnce() + 'static,
    ) -> (Doing, std::rc::Rc<Cell<bool>>) {
        let done = std::rc::Rc::new(Cell::new(false));
        let (file, told, mut first) = (file.to_path_buf(), done.clone(), Some(act));
        let doing = self::act(move |now, path| {
            if now == at
                && path == file
                && let Some(act) = first.take()
            {
                act();
                told.set(true);
            }
        });
        (doing, done)
    }

    pub(crate) fn tell(at: At, path: &Path) {
        // Taken out meanwhile, as it may save something itself.
        if let Some(mut act) = ACT.take() {
            act(at, path);
            ACT.set(Some(act));
        }
    }
}
#[cfg(test)]
use at_save::At;

/// Has another program write `newer` into `file`, once a save on this thread has read
/// it and cannot replace it. That program has it open from now until then. What this
/// gives is as for `at_save::once`.
#[cfg(test)]
pub(crate) fn write_while_save_waits(
    file: &Path,
    newer: Vec<u8>,
) -> (at_save::Doing, std::rc::Rc<std::cell::Cell<bool>>) {
    use std::os::windows::fs::OpenOptionsExt;

    assert!(newer.len() as u64 >= std::fs::metadata(file).unwrap().len());
    let mut held = std::fs::OpenOptions::new()
        .write(true)
        // Share reads and writes, but prevent replacement.
        .share_mode(3)
        .open(file)
        .unwrap();
    at_save::once(At::Blocked, file, move || held.write_all(&newer).unwrap())
}

#[cfg(test)]
pub(crate) mod tests {
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Mutex, mpsc};
    use std::time::Duration;

    use tempfile::TempDir;

    use super::*;
    use crate::error::Error;
    use crate::model::{JavaChoice, JavaVendor, LaunchSpec, ServerConfig, ServerKind};
    use crate::paths::Paths;

    fn sandbox() -> (TempDir, Paths) {
        let tmp = tempfile::tempdir().unwrap();
        let paths = Paths::with_roots(&tmp.path().join("home"), &tmp.path().join("local"));
        (tmp, paths)
    }

    /// The temporary folder spelled the way the store spells folders.
    fn resolved(tmp: &TempDir) -> PathBuf {
        let full = std::fs::canonicalize(tmp.path()).unwrap();
        let text = full.to_str().unwrap();
        // Of a share too: with only `\\?\` gone it would be a place in the checkout.
        PathBuf::from(
            text.replacen(r"\\?\UNC\", r"\\", 1)
                .trim_start_matches(r"\\?\"),
        )
    }

    /// Makes every write of the server list fail until the returned closure runs.
    fn block_list_writes(paths: &Paths) -> impl FnOnce() {
        let list = paths.state.join("servers.json");
        let aside = paths.state.join("servers.aside");
        let existed = list.exists();
        if existed {
            std::fs::rename(&list, &aside).unwrap();
        }
        std::fs::create_dir(&list).unwrap();
        move || {
            std::fs::remove_dir(&list).unwrap();
            if existed {
                std::fs::rename(&aside, &list).unwrap();
            }
        }
    }

    /// A recycle step that really removes the folder, without the Recycle Bin.
    fn removing_recycle_bin(store: &mut Store) -> Arc<Mutex<Vec<PathBuf>>> {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let seen = calls.clone();
        store.recycle = Box::new(move |dir: &Path| {
            seen.lock().unwrap().push(dir.to_path_buf());
            std::fs::remove_dir_all(dir).map_err(|error| error.to_string())
        });
        calls
    }

    pub(crate) fn config(id: &str) -> ServerConfig {
        ServerConfig {
            schema: 1,
            id: id.into(),
            name: format!("server {id}"),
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
        }
    }

    #[test]
    fn what_is_broken_or_gone_is_told_from_what_cannot_be_read_now() {
        let temp = tempfile::tempdir().unwrap();
        let read = |path: &Path| {
            let bytes = read_server_json(path)?;
            bytes.ok_or_else(|| io_error(path)(ErrorKind::NotFound.into()))
        };
        let unread = |path: &Path| is_unread(&read(path).unwrap_err());
        let gone = temp.path().join("gone").join(SERVER_FILE);
        assert!(!unread(&gone));
        let long = temp.path().join("long");
        std::fs::write(&long, vec![b' '; MAX_CONFIG as usize + 1]).unwrap();
        assert!(!unread(&long));
        assert!(!is_unread(&parse_json::<u8>(&long, b"{").unwrap_err()));
        // A folder in its place is as one without the right to read it.
        assert!(unread(temp.path()));
        let mut drives = ('A'..='Z').map(|letter| PathBuf::from(format!("{letter}:\\")));
        if let Some(out) = drives.find(|drive| !drive.exists()) {
            assert!(unread(&out.join("server").join(SERVER_FILE)));
        }
    }

    #[test]
    fn each_install_holds_a_port_of_its_own_until_it_ends() {
        let (_tmp, paths) = sandbox();
        let store = Store::open(&paths).unwrap();

        let first = store.free_port();
        let second = store.free_port();
        assert_eq!((first.port(), second.port()), (25565, 25566));

        drop(first);
        assert_eq!(store.free_port().port(), 25565);
    }

    /// An install ends while another one reads the ports of the list.
    #[test]
    fn a_server_listed_while_the_ports_are_read_keeps_its_number() {
        let (tmp, paths) = sandbox();
        let store = Store::open(&paths).unwrap();
        let mut ending = Some(store.free_port());

        let port = store.free_port_with(|| {
            if ending.is_some() {
                store.add(&tmp.path().join("a"), &config("a")).unwrap();
                ending = None;
            }
        });

        assert_eq!(port.port(), 25566);
    }

    #[test]
    fn with_no_port_left_a_server_gets_the_usual_one() {
        let (_tmp, paths) = sandbox();
        let store = Store::open(&paths).unwrap();
        store.lock().ports.extend(25565..=u16::MAX);

        assert_eq!(store.free_port().port(), 25565);
    }

    #[test]
    fn relist_rechecks_the_folder_when_staging_a_new_id_fails() {
        let (tmp, paths) = sandbox();
        let store = Store::open(&paths).unwrap();
        let root = resolved(&tmp);
        let original = root.join("original");
        let copy = root.join("copy");
        let moved = root.join("moved");
        std::fs::create_dir(&original).unwrap();
        std::fs::create_dir(&copy).unwrap();
        store.add(&original, &config("a")).unwrap();
        let file = copy.join(SERVER_FILE);
        std::fs::copy(original.join(SERVER_FILE), &file).unwrap();
        let before = std::fs::read(&file).unwrap();
        let shown = Seen::of(&copy).unwrap();

        let result = store.relist_with(&copy, &shown, |path, bytes| {
            std::fs::rename(&copy, &moved).unwrap();
            stage(path, bytes)
        });

        assert!(
            matches!(&result, Err(Error::ChangedOnDisk(path)) if path == &file),
            "{result:?}"
        );
        assert_eq!(std::fs::read(moved.join(SERVER_FILE)).unwrap(), before);
    }

    #[test]
    fn start_consent_refuses_a_case_only_junction_above_the_listed_folder() {
        use std::process::Command;

        let (tmp, paths) = sandbox();
        let base = resolved(&tmp).join("base");
        std::fs::create_dir(&base).unwrap();
        let enabled = Command::new("fsutil")
            .args(["file", "setCaseSensitiveInfo"])
            .arg(&base)
            .arg("enable")
            .output();
        if !enabled.as_ref().is_ok_and(|output| output.status.success()) {
            eprintln!(
                "skipping case-only junction test: cannot enable case sensitivity: {enabled:?}"
            );
            return;
        }

        let lower = base.join("a");
        let upper = base.join("A");
        let dir = lower.join("server");
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(&paths).unwrap();
        store.add(&dir, &config("a")).unwrap();
        std::fs::rename(&lower, &upper).unwrap();
        let eula = upper.join("server").join("eula.txt");
        std::fs::write(&eula, "eula=false\n").unwrap();
        let made = Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .args([&lower, &upper])
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");

        let result = store.accept_eula("a");
        std::fs::remove_dir(&lower).unwrap();
        assert!(matches!(result, Err(Error::Changed { .. })), "{result:?}");
        assert_eq!(std::fs::read(&eula).unwrap(), b"eula=false\n");
    }

    /// Replaces the real Recycle Bin and records which folders were handed to it.
    fn fake_recycle_bin(store: &mut Store, works: bool) -> Arc<Mutex<Vec<PathBuf>>> {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let seen = calls.clone();
        store.recycle = Box::new(move |dir: &Path| {
            seen.lock().unwrap().push(dir.to_path_buf());
            if works { Ok(()) } else { Err("locked".into()) }
        });
        calls
    }

    fn listed_ok(store: &Store) -> Vec<(PathBuf, ServerConfig)> {
        store
            .servers()
            .into_iter()
            .map(|listed| match listed {
                Listed::Ok(server) => (server.dir, server.config),
                Listed::Broken { dir, reason, .. } => {
                    panic!("{} is broken: {reason}", dir.display())
                }
            })
            .collect()
    }

    /// Another server is put where a listed one was, without a change of the path.
    #[test]
    fn a_folder_with_another_server_is_not_the_listed_one() {
        let (tmp, paths) = sandbox();
        let mut store = Store::open(&paths).unwrap();
        let calls = fake_recycle_bin(&mut store, true);
        let store = Arc::new(store);
        let (a, b) = (tmp.path().join("a"), tmp.path().join("b"));
        store.add(&a, &config("a")).unwrap();
        store.add(&b, &config("b")).unwrap();
        store.forget("b").unwrap();
        std::fs::rename(&a, tmp.path().join("away")).unwrap();
        std::fs::rename(&b, &a).unwrap();
        let file = a.join(SERVER_FILE);
        let before = std::fs::read(&file).unwrap();

        let listed = store.servers();
        assert!(
            matches!(&listed[..], [Listed::Broken { id, other: true, .. }] if id == "a"),
            "{listed:?}"
        );
        let other = |what: &str, result: Result<()>| {
            assert!(
                matches!(result, Err(Error::OtherServer(_))),
                "{what}: {result:?}"
            );
        };
        other("update", store.update(&config("a")));
        other("change", store.change("a", |config| config.memory_mb = 1));
        other("ready", store.mark_settings_ready("a"));
        other("eula", store.accept_eula("a"));
        other("start", store.reserve_run("a").map(drop));
        other(
            "work",
            store.with_server("a", |_| panic!("it is another one")),
        );
        other("trash", store.trash("a"));
        assert_eq!(std::fs::read(&file).unwrap(), before);
        assert!(!a.join("eula.txt").exists());
        assert!(calls.lock().unwrap().is_empty());

        // The ways on: off the list, and the folder anew under its own id.
        store.forget("a").unwrap();
        let shown = Seen::of(&a).unwrap();
        assert_eq!(store.relist(&a, &shown).unwrap().config.id, "b");
    }

    #[test]
    fn a_server_that_takes_the_place_during_a_save_is_not_written_to() {
        let (tmp, paths) = sandbox();
        let store = Store::open(&paths).unwrap();
        let dir = resolved(&tmp).join("a");
        store.add(&dir, &config("a")).unwrap();
        let file = dir.join(SERVER_FILE);
        let mut other = config("b");
        other.name = "a longer name than the one before".to_string();
        let other = serde_json::to_vec_pretty(&other).unwrap();

        let (_doing, done) = write_while_save_waits(&file, other.clone());
        let saved = store.change("a", |config| config.memory_mb = 4096);

        assert!(done.get());
        assert!(matches!(saved, Err(Error::OtherServer(_))), "{saved:?}");
        assert_eq!(std::fs::read(&file).unwrap(), other);
    }

    #[test]
    fn the_folder_stays_in_place_while_something_is_done_in_it() {
        let (tmp, paths) = sandbox();
        let store = Store::open(&paths).unwrap();
        let dir = tmp.path().join("a");
        store.add(&dir, &config("a")).unwrap();
        store
            .with_server("a", |server| {
                assert!(std::fs::rename(&server.dir, tmp.path().join("b")).is_err());
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn broken_server_json_is_listed_not_dropped() {
        let (tmp, paths) = sandbox();
        let store = Store::open(&paths).unwrap();
        let dir = tmp.path().join("a");
        store.add(&dir, &config("a")).unwrap();
        std::fs::write(dir.join("server.json"), "{").unwrap();
        let listed = store.servers();
        let Listed::Broken { id, .. } = &listed[0] else {
            panic!("{listed:?}");
        };
        store.forget(id).unwrap();
        assert!(store.servers().is_empty());
    }

    #[test]
    fn old_settings_file_gets_defaults() {
        let (_tmp, paths) = sandbox();
        std::fs::create_dir_all(&paths.state).unwrap();
        std::fs::write(
            paths.state.join("settings.json"),
            r#"{"servers_dir":"D:/mc"}"#,
        )
        .unwrap();
        let settings = Store::open(&paths).unwrap().settings();
        assert_eq!(settings.servers_dir, Path::new("D:/mc"));
        assert_eq!(settings.java_vendor, JavaVendor::Mojang);
        assert_eq!(settings.close, CloseBehavior::Background);
        assert!(!settings.nav_folded);
        assert!(!settings.tray_notice_shown);
    }

    #[test]
    fn saved_settings_survive_a_reopen() {
        let (_tmp, paths) = sandbox();
        let store = Store::open(&paths).unwrap();
        let mut settings = store.settings();
        assert_eq!(settings.servers_dir, paths.servers);
        settings.close = CloseBehavior::StopServers;
        settings.java_vendor = JavaVendor::Adoptium;
        store.save_settings(&settings).unwrap();
        assert_eq!(store.settings(), settings);
        assert_eq!(Store::open(&paths).unwrap().settings(), settings);
    }

    #[test]
    fn the_pc_is_kept_awake_unless_that_was_switched_off() {
        let (_tmp, paths) = sandbox();
        std::fs::create_dir_all(&paths.state).unwrap();
        std::fs::write(paths.state.join(SETTINGS_FILE), "{}").unwrap();
        let store = Store::open(&paths).unwrap();
        let mut settings = store.settings();
        assert!(settings.keep_awake, "a file of before has no such entry");

        settings.keep_awake = false;
        store.save_settings(&settings).unwrap();
        assert!(!Store::open(&paths).unwrap().settings().keep_awake);

        std::fs::remove_file(paths.state.join(SETTINGS_FILE)).unwrap();
        assert!(
            Store::open(&paths).unwrap().settings().keep_awake,
            "no file yet"
        );
    }

    #[test]
    fn the_pace_of_an_earlier_version_is_kept_as_far_as_there_is_one() {
        let (_tmp, paths) = sandbox();
        std::fs::create_dir_all(&paths.state).unwrap();
        let file = paths.state.join(SETTINGS_FILE);
        for (written, pace) in [
            ("{}", Pace::Second),
            (r#"{"look_seconds":0.5}"#, Pace::HalfSecond),
            (r#"{"look_seconds":1}"#, Pace::Second),
            (r#"{"look_seconds":2}"#, Pace::TwoSeconds),
            (r#"{"look_seconds":5}"#, Pace::FiveSeconds),
            // A number was chosen, but none of the four.
            (r#"{"look_seconds":10}"#, Pace::FiveSeconds),
            (r#"{"look_seconds":3}"#, Pace::FiveSeconds),
            (r#"{"look_seconds":0}"#, Pace::FiveSeconds),
            (r#"{"look_seconds":-1}"#, Pace::FiveSeconds),
            (r#"{"look_seconds":1.5}"#, Pace::FiveSeconds),
            (
                r#"{"look_seconds":99999999999999999999}"#,
                Pace::FiveSeconds,
            ),
            // Nothing was.
            (r#"{"look_seconds":"1"}"#, Pace::Second),
            (r#"{"look_seconds":null}"#, Pace::Second),
        ] {
            std::fs::write(&file, written).unwrap();
            let store = Store::open(&paths).unwrap();
            assert_eq!(store.settings().look_pace, pace, "{written}");
        }
    }

    #[test]
    fn a_chosen_pace_is_written_as_seconds_and_read_again() {
        let (_tmp, paths) = sandbox();
        let store = Store::open(&paths).unwrap();
        for (pace, seconds) in Pace::ALL.into_iter().zip(["0.5", "1", "2", "5"]) {
            let mut settings = store.settings();
            settings.look_pace = pace;
            store.save_settings(&settings).unwrap();
            let file = std::fs::read_to_string(paths.state.join(SETTINGS_FILE)).unwrap();
            let written: Value = serde_json::from_str(&file).unwrap();
            assert_eq!(written["look_seconds"].to_string(), seconds, "{file}");
            let reopened = Store::open(&paths).unwrap().settings();
            assert_eq!(reopened.look_pace, pace);
        }
    }

    #[test]
    fn servers_may_live_in_different_folders() {
        let (tmp, paths) = sandbox();
        let first = resolved(&tmp).join("D1").join("a");
        let second = resolved(&tmp).join("D2").join("b");
        let store = Store::open(&paths).unwrap();
        store.add(&first, &config("a")).unwrap();
        store.add(&second, &config("b")).unwrap();
        let reopened = Store::open(&paths).unwrap();
        assert_eq!(
            listed_ok(&reopened),
            [(first, config("a")), (second, config("b"))]
        );
    }

    #[test]
    fn add_rejects_what_is_already_listed() {
        let (tmp, paths) = sandbox();
        let store = Store::open(&paths).unwrap();
        let dir = resolved(&tmp).join("a");
        store.add(&dir, &config("a")).unwrap();

        let same_id = store.add(&tmp.path().join("b"), &config("a"));
        assert!(matches!(same_id, Err(Error::AlreadyListed(_))));
        // Windows treats both spellings as one folder.
        let same_dir = store.add(&tmp.path().join("A"), &config("b"));
        assert!(matches!(same_dir, Err(Error::AlreadyListed(_))));
        assert_eq!(listed_ok(&store), [(dir, config("a"))]);
    }

    #[test]
    fn adopt_lists_a_folder_with_its_own_server_json() {
        let (tmp, paths) = sandbox();
        let store = Store::open(&paths).unwrap();
        let dir = resolved(&tmp).join("a");
        std::fs::create_dir(&dir).unwrap();
        assert!(matches!(store.adopt(&dir), Err(Error::Io { .. })));
        write_config(&dir, &config("a")).unwrap();
        let before = std::fs::read(dir.join("server.json")).unwrap();

        let server = store.adopt(&dir).unwrap();

        assert_eq!((server.dir, server.config), (dir.clone(), config("a")));
        assert_eq!(std::fs::read(dir.join("server.json")).unwrap(), before);
        assert_eq!(listed_ok(&Store::open(&paths).unwrap())[0].0, dir);
    }

    #[test]
    fn a_server_json_that_is_too_large_is_not_read() {
        let (tmp, paths) = sandbox();
        let store = Store::open(&paths).unwrap();
        let dir = resolved(&tmp).join("a");
        store.add(&dir, &config("a")).unwrap();
        let file = dir.join(SERVER_FILE);
        let text = std::fs::read_to_string(&file).unwrap();
        let padded = |length: usize| format!("{text}{}", " ".repeat(length - text.len()));

        std::fs::write(&file, padded(MAX_CONFIG as usize)).unwrap();
        assert_eq!(listed_ok(&store).len(), 1);

        let large = padded(MAX_CONFIG as usize + 1);
        std::fs::write(&file, &large).unwrap();
        assert!(matches!(store.servers()[..], [Listed::Broken { .. }]));
        let refused = |result: Result<()>| match result {
            Err(Error::Io { source, .. }) => source.kind() == ErrorKind::FileTooLarge,
            _ => false,
        };
        assert!(refused(store.update(&config("a"))));
        assert!(refused(store.change("a", |config| config.memory_mb = 1)));
        assert!(refused(store.trash("a")));
        assert_eq!(std::fs::read_to_string(&file).unwrap(), large);

        // One that could not be read again is not written.
        std::fs::write(&file, &text).unwrap();
        let options = "x".repeat(MAX_CONFIG as usize);
        assert!(refused(
            store.change("a", |config| config.jvm_args = options.clone())
        ));
        assert_eq!(std::fs::read_to_string(&file).unwrap(), text);
    }

    #[test]
    fn adopt_refuses_what_add_refuses() {
        let (tmp, paths) = sandbox();
        let store = Store::open(&paths).unwrap();
        let listed = resolved(&tmp).join("outer").join("a");
        store.add(&listed, &config("a")).unwrap();
        let with_config = |dir: &Path, id: &str| {
            std::fs::create_dir_all(dir).unwrap();
            write_config(dir, &config(id)).unwrap();
            store.adopt(dir)
        };

        let same_id = with_config(&tmp.path().join("b"), "a");
        assert!(matches!(same_id, Err(Error::AlreadyListed(_))));
        // The files that are named after an id are the same ones for Windows.
        let other_case = with_config(&tmp.path().join("c"), "A");
        assert!(matches!(other_case, Err(Error::AlreadyListed(_))));
        let same_dir = with_config(&listed, "b");
        assert!(matches!(same_dir, Err(Error::AlreadyListed(_))));
        let inside = with_config(&listed.join("sub"), "b");
        assert!(matches!(inside, Err(Error::Nested { .. })));
        let outside = with_config(&tmp.path().join("outer"), "b");
        assert!(matches!(outside, Err(Error::Nested { .. })));
        assert_eq!(store.servers().len(), 1);
    }

    /// Has the record of the server `id` name `dir` as its backup folder.
    fn plan_backups(paths: &Paths, id: &str, dir: &Path) {
        let plans = crate::plans::PlanStore::open(paths);
        let planned = plans.change(id, |plans| {
            plans.backup.dir = Some(dir.to_path_buf());
            Ok(())
        });
        planned.unwrap();
    }

    #[test]
    fn no_server_is_listed_in_or_around_a_backup_folder() {
        let (tmp, paths) = sandbox();
        let store = Store::open(&paths).unwrap();
        let root = resolved(&tmp);
        // Of a server that is listed, and of one that was.
        let backups = root.join("drive").join("backups");
        plan_backups(&paths, "a", &backups.join("oak"));
        plan_backups(&paths, "gone", &root.join("old"));
        std::fs::create_dir_all(backups.join("oak").join("manual")).unwrap();
        let refused = |dir: PathBuf, holds: bool, added: Result<()>| {
            let is_it = matches!(&added, Err(Error::BackupFolder { dir: of, holds: how })
                if *of == dir && *how == holds);
            assert!(is_it, "{dir:?}: {added:?}");
        };
        let with_config = |dir: &Path| {
            std::fs::create_dir_all(dir).unwrap();
            write_config(dir, &config("b")).unwrap();
            store.adopt(dir).map(|_| ())
        };
        // A backup that was unpacked beside its zip.
        let unpacked = backups.join("oak").join("manual").join("2026-12-27");
        for (dir, holds) in [
            (unpacked, false),
            (backups.join("oak"), false),
            (root.join("OLD").join("x"), false),
            (backups.clone(), true),
            (root.join("drive"), true),
            // Where the backups go unless the user chooses.
            (paths.servers.join("_backups").join("x"), false),
        ] {
            refused(dir.clone(), holds, store.add(&dir, &config("b")));
            refused(dir.clone(), holds, store.check_folder(&dir));
            refused(dir.clone(), holds, with_config(&dir));
            assert!(
                !dir.join(SERVER_FILE).exists()
                    || std::fs::remove_file(dir.join(SERVER_FILE)).is_ok()
            );
        }
        assert!(store.servers().is_empty());
        // Beside them a server is fine.
        store.add(&backups.join("birch"), &config("b")).unwrap();
    }

    #[test]
    fn records_that_cannot_be_read_keep_no_server_from_being_listed() {
        let (tmp, paths) = sandbox();
        let store = Store::open(&paths).unwrap();
        let plans = paths.state.join("plans");
        std::fs::create_dir_all(plans.join("folder.json")).unwrap();
        std::fs::write(plans.join("broken.json"), "{").unwrap();
        std::fs::write(plans.join("other.json"), r#"{"backup":{"dir":7}}"#).unwrap();
        std::fs::write(plans.join("relative.json"), r#"{"backup":{"dir":"x"}}"#).unwrap();
        store.add(&resolved(&tmp).join("a"), &config("a")).unwrap();
        // And with a file where their folder would be.
        std::fs::remove_dir_all(&plans).unwrap();
        std::fs::write(&plans, "").unwrap();
        store.add(&resolved(&tmp).join("b"), &config("b")).unwrap();
    }

    #[test]
    fn a_folder_is_not_listed_for_someone_who_gave_up_while_waiting() {
        let (tmp, paths) = sandbox();
        let store = Store::open(&paths).unwrap();
        let dir = resolved(&tmp).join("a");
        std::fs::create_dir(&dir).unwrap();
        write_config(&dir, &config("a")).unwrap();

        let given_up = store.adopt_unless(&dir, || Err(Error::Cancelled));

        assert!(matches!(given_up, Err(Error::Cancelled)), "{given_up:?}");
        assert!(store.servers().is_empty());
        assert!(Store::open(&paths).unwrap().servers().is_empty());
        store.adopt_unless(&dir, || Ok(())).unwrap();
    }

    #[test]
    fn update_rewrites_server_json() {
        let (tmp, paths) = sandbox();
        let store = Store::open(&paths).unwrap();
        let dir = resolved(&tmp).join("a");
        store.add(&dir, &config("a")).unwrap();
        let mut changed = config("a");
        changed.memory_mb = 8192;
        store.update(&changed).unwrap();
        assert_eq!(listed_ok(&Store::open(&paths).unwrap()), [(dir, changed)]);
        assert!(matches!(
            store.update(&config("nobody")),
            Err(Error::UnknownServer(_))
        ));
    }

    #[test]
    fn change_writes_only_what_it_changes() {
        let (tmp, paths) = sandbox();
        let store = Store::open(&paths).unwrap();
        let dir = resolved(&tmp).join("a");
        store.add(&dir, &config("a")).unwrap();
        // The caller still holds `config("a")`; another one writes the memory.
        let file = dir.join(SERVER_FILE);
        let mut newer: Value = read_json(&file).unwrap().unwrap();
        newer["memory_mb"] = 4096.into();
        newer["later"] = serde_json::json!({ "port": 24454 });
        std::fs::write(&file, to_json(&file, &newer).unwrap()).unwrap();

        store
            .change("a", |config| config.name = "new".to_string())
            .unwrap();

        let saved: Value = read_json(&file).unwrap().unwrap();
        newer["name"] = "new".into();
        assert_eq!(saved, newer);
        assert!(matches!(
            store.change("nobody", |_| {}),
            Err(Error::UnknownServer(_))
        ));
    }

    #[test]
    fn waiting_save_change_keeps_newer_server_fields() {
        check_waiting_server_save(
            |store| {
                store.change("a", |config| config.memory_mb = 8192).unwrap();
            },
            "memory_mb",
            8192.into(),
        );
    }

    fn check_waiting_server_save(change: impl FnOnce(&Store), key: &str, value: Value) {
        let (tmp, paths) = sandbox();
        let store = Store::open(&paths).unwrap();
        let dir = resolved(&tmp).join("a");
        store.add(&dir, &config("a")).unwrap();
        let file = dir.join(SERVER_FILE);
        let mut newer: Value = read_json(&file).unwrap().unwrap();
        newer["later"] = serde_json::json!({ "port": 24454 });
        let (_doing, done) = write_while_save_waits(&file, to_json(&file, &newer).unwrap());

        change(&store);
        assert!(done.get());

        let saved: Value = read_json(&file).unwrap().unwrap();
        newer[key] = value;
        assert_eq!(saved, newer);
    }

    #[test]
    fn waiting_save_update_keeps_newer_server_fields() {
        check_waiting_server_save(
            |store| {
                let mut changed = config("a");
                changed.memory_mb = 8192;
                store.update(&changed).unwrap();
            },
            "memory_mb",
            8192.into(),
        );
    }

    #[test]
    fn waiting_save_mark_ready_keeps_newer_server_fields() {
        check_waiting_server_save(
            |store| store.mark_settings_ready("a").unwrap(),
            SETTINGS_READY,
            true.into(),
        );
    }

    #[test]
    fn ready_event_mark_changes_only_the_flag() {
        let (tmp, paths) = sandbox();
        let store = Store::open(&paths).unwrap();
        let dir = resolved(&tmp).join("a");
        store.add(&dir, &config("a")).unwrap();
        let mut written = config("a");
        written.memory_mb = 8192;
        write_config(&dir, &written).unwrap();

        store.mark_settings_ready("a").unwrap();

        written.settings_ready = true;
        let saved: ServerConfig = read_json(&dir.join(SERVER_FILE)).unwrap().unwrap();
        assert_eq!(saved, written);
        assert!(matches!(
            store.mark_settings_ready("nobody"),
            Err(Error::UnknownServer(_))
        ));
    }

    #[test]
    fn ready_event_writes_keep_the_keys_they_do_not_know() {
        let (tmp, paths) = sandbox();
        let store = Store::open(&paths).unwrap();
        let dir = resolved(&tmp).join("a");
        store.add(&dir, &config("a")).unwrap();
        let file = dir.join(SERVER_FILE);
        let read = || -> serde_json::Value { read_json(&file).unwrap().unwrap() };
        let mut written = read();
        written["later"] = serde_json::json!({ "port": 24454 });
        write_json(&file, &written).unwrap();

        store.mark_settings_ready("a").unwrap();

        written["settings_ready"] = true.into();
        assert_eq!(read(), written);

        let mut changed = config("a");
        changed.memory_mb = 8192;
        store.update(&changed).unwrap();

        written["memory_mb"] = 8192.into();
        assert_eq!(read(), written);
    }

    #[test]
    fn ready_event_flag_is_false_in_an_older_server_json() {
        let mut json = serde_json::to_value(config("a")).unwrap();
        json.as_object_mut()
            .unwrap()
            .remove("settings_ready")
            .unwrap();
        let old: ServerConfig = serde_json::from_value(json).unwrap();
        assert!(!old.settings_ready);
    }

    #[test]
    fn forget_keeps_files() {
        let (tmp, paths) = sandbox();
        let store = Store::open(&paths).unwrap();
        let dir = tmp.path().join("a");
        store.add(&dir, &config("a")).unwrap();
        store.forget("a").unwrap();
        assert!(dir.join("server.json").exists());
        assert!(store.servers().is_empty());
        assert!(Store::open(&paths).unwrap().servers().is_empty());
        assert!(matches!(store.forget("a"), Err(Error::UnknownServer(_))));
    }

    #[test]
    fn nothing_is_written_for_the_user_while_something_is_exchanged() {
        let (tmp, paths) = sandbox();
        let store = Store::open(&paths).unwrap();
        store.add(&resolved(&tmp).join("a"), &config("a")).unwrap();
        let refused =
            |result: Result<()>| matches!(result, Err(Error::RestoreUnfinished(id)) if id == "a");

        // Whoever is writing already is waited for, but not for ever.
        let writing = store.reserve_write("a").unwrap();
        let waited = store.reserve_exchange("a", || Ok(())).map(drop);
        assert!(matches!(waited, Err(Error::Changing(id)) if id == "a"));
        let stopped = store.reserve_exchange("a", || Err(Error::Cancelled));
        assert!(matches!(stopped.map(drop), Err(Error::Cancelled)));
        std::thread::scope(|scope| {
            let exchanging = scope.spawn(|| store.reserve_exchange("a", || Ok(())).map(drop));
            // And whoever comes meanwhile is refused at once, as soon as it waits.
            let start = Instant::now();
            while !refused(store.reserve_write("a").map(drop)) {
                assert!(
                    start.elapsed() < Duration::from_secs(10),
                    "it does not begin"
                );
                std::thread::sleep(Duration::from_millis(1));
            }
            drop(writing);
            exchanging.join().unwrap().unwrap();
        });

        let exchanging = store.reserve_exchange("a", || Ok(())).unwrap();
        assert!(refused(store.reserve_write("a").map(drop)));
        assert!(refused(store.with_server_to_write("a", |_| Ok(()))));
        assert!(refused(store.update(&config("a"))));
        assert!(refused(store.change("a", |config| config.memory_mb = 1)));
        assert!(refused(store.mark_settings_ready("a")));
        // Reading it, and a backup of it, are not held up.
        store.with_server("a", |_| Ok(())).unwrap();
        store.reserve_change("a").unwrap();
        drop(exchanging);
        store.with_server_to_write("a", |_| Ok(())).unwrap();
        store.change("a", |config| config.memory_mb = 1).unwrap();
    }

    #[test]
    fn a_writer_that_was_let_in_before_an_exchange_broke_off_is_refused_after_it() {
        let (tmp, paths) = sandbox();
        let store = Store::open(&paths).unwrap();
        store.add(&resolved(&tmp).join("a"), &config("a")).unwrap();
        // Nothing was exchanged when it was let in. Before it is counted as a
        // writer, an exchange begins and breaks off, so that nothing waits for
        // it any more and a record is open.
        let kept = store.reserve_change("a").unwrap();
        drop(store.reserve_exchange("a", || Ok(())).unwrap());
        let record = paths.state.join("restoring").join("a.json");
        std::fs::create_dir_all(record.parent().unwrap()).unwrap();
        let id = Uuid::new_v4();
        let unfinished =
            format!(r#"{{"schema":1,"id":"{id}","done":false,"units":[],"files":[]}}"#);
        std::fs::write(&record, unfinished).unwrap();

        let writing = store.register_writer("a", kept).map(drop);
        assert!(matches!(writing, Err(Error::RestoreUnfinished(id)) if id == "a"));
        // And it is not counted: the next exchange does not wait for it.
        drop(store.reserve_exchange("a", || Ok(())).unwrap());
    }

    #[test]
    fn a_server_whose_restore_is_unfinished_is_neither_changed_nor_removed() {
        let (tmp, paths) = sandbox();
        let mut store = Store::open(&paths).unwrap();
        let calls = fake_recycle_bin(&mut store, true);
        store.add(&resolved(&tmp).join("a"), &config("a")).unwrap();
        // A backup was being put back into its folder when the app ended.
        let record = paths.state.join("restoring").join("a.json");
        std::fs::create_dir_all(record.parent().unwrap()).unwrap();
        let id = Uuid::new_v4();
        let unfinished =
            format!(r#"{{"schema":1,"id":"{id}","done":false,"units":[],"files":[]}}"#);
        std::fs::write(&record, unfinished).unwrap();

        let refused =
            |result: Result<()>| matches!(result, Err(Error::RestoreUnfinished(id)) if id == "a");
        assert!(refused(store.forget("a")));
        assert!(refused(store.trash("a")));
        assert!(calls.lock().unwrap().is_empty());
        assert!(refused(store.reserve_change("a").map(drop)));
        // Nor are its settings written: taking back puts back those from before.
        let settings = std::fs::read(resolved(&tmp).join("a").join(SERVER_FILE)).unwrap();
        assert!(refused(store.update(&config("a"))));
        assert!(refused(store.change("a", |config| config.memory_mb = 1)));
        assert!(refused(store.mark_settings_ready("a")));
        assert!(refused(store.accept_eula("a")));
        // Nor does anyone write into its folder for the user.
        assert!(refused(store.with_server_to_write("a", |_| Ok(()))));
        store.with_server("a", |_| Ok(())).unwrap();
        assert!(!resolved(&tmp).join("a").join("eula.txt").exists());
        let now = std::fs::read(resolved(&tmp).join("a").join(SERVER_FILE)).unwrap();
        assert_eq!(now, settings);
        // Only whoever makes it whole again takes it.
        store.reserve_mending("a").unwrap();
        assert_eq!(store.ids(), ["a"]);

        std::fs::remove_file(&record).unwrap();
        store.with_server_to_write("a", |_| Ok(())).unwrap();
        store.change("a", |config| config.memory_mb = 1).unwrap();
        store.mark_settings_ready("a").unwrap();
        store.update(&config("a")).unwrap();
        store.reserve_change("a").unwrap();
        store.forget("a").unwrap();
    }

    #[test]
    fn trash_recycles_the_folder_and_unlists_it() {
        let (tmp, paths) = sandbox();
        let mut store = Store::open(&paths).unwrap();
        let calls = fake_recycle_bin(&mut store, true);
        let dir = resolved(&tmp).join("a");
        store.add(&dir, &config("a")).unwrap();
        store.trash("a").unwrap();
        assert_eq!(*calls.lock().unwrap(), [dir]);
        assert!(store.servers().is_empty());
        assert!(Store::open(&paths).unwrap().servers().is_empty());
    }

    #[test]
    fn a_trashed_server_leaves_no_note_of_its_core() {
        let (tmp, paths) = sandbox();
        let mut store = Store::open(&paths).unwrap();
        fake_recycle_bin(&mut store, true);
        let dir = resolved(&tmp).join("a");
        store.add(&dir, &config("a")).unwrap();
        let note = paths.state.join("cores").join("a.json");
        std::fs::create_dir_all(note.parent().unwrap()).unwrap();
        std::fs::write(&note, "{}").unwrap();

        store.trash("a").unwrap();

        assert!(!note.exists());
    }

    #[test]
    fn no_server_is_listed_among_the_copies_of_an_import() {
        let (tmp, paths) = sandbox();
        let store = Store::open(&paths).unwrap();
        for name in [".mcsm-import-Ab12cd", ".MCSM-IMPORT-x"] {
            let dir = resolved(&tmp).join("a").join(name).join("b");
            let added = store.add(&dir, &config("b"));
            assert!(matches!(added, Err(Error::OwnFolder(_))), "{added:?}");
        }
        assert!(!tmp.path().join("a").exists());
    }

    #[test]
    fn trash_refuses_a_server_that_another_program_runs() {
        let (tmp, paths) = sandbox();
        let mut store = Store::open(&paths).unwrap();
        let calls = fake_recycle_bin(&mut store, true);
        let dir = resolved(&tmp).join("a");
        store.add(&dir, &config("a")).unwrap();
        std::fs::create_dir(dir.join("world")).unwrap();
        let lock = File::create(dir.join("world/session.lock")).unwrap();
        (&lock).write_all(b"x").unwrap();
        lock.lock().unwrap();
        let refused = store.trash("a");
        assert!(
            matches!(refused, Err(Error::RunsElsewhere(_))),
            "{refused:?}"
        );
        assert!(calls.lock().unwrap().is_empty());
        drop(lock);
        store.trash("a").unwrap();
    }

    #[test]
    fn trash_refuses_a_folder_that_cannot_be_read_as_this_server() {
        let (tmp, paths) = sandbox();
        let mut store = Store::open(&paths).unwrap();
        let calls = fake_recycle_bin(&mut store, true);
        let dir = resolved(&tmp).join("a");
        store.add(&dir, &config("a")).unwrap();
        let file = dir.join(SERVER_FILE);

        std::fs::write(&file, "{").unwrap();
        assert!(matches!(store.trash("a"), Err(Error::Json { .. })));
        write_config(&dir, &config("b")).unwrap();
        assert!(matches!(store.trash("a"), Err(Error::OtherServer(_))));
        std::fs::remove_file(&file).unwrap();
        assert!(matches!(store.trash("a"), Err(Error::Io { .. })));

        assert!(calls.lock().unwrap().is_empty());
        assert_eq!(store.servers().len(), 1);
        // Put right, it goes.
        write_config(&dir, &config("a")).unwrap();
        store.trash("a").unwrap();
        assert_eq!(*calls.lock().unwrap(), [dir]);
    }

    #[test]
    fn failed_trash_keeps_the_server_listed() {
        let (tmp, paths) = sandbox();
        let mut store = Store::open(&paths).unwrap();
        fake_recycle_bin(&mut store, false);
        let dir = resolved(&tmp).join("a");
        store.add(&dir, &config("a")).unwrap();
        assert!(matches!(store.trash("a"), Err(Error::Trash { .. })));
        assert_eq!(listed_ok(&store), [(dir, config("a"))]);
    }

    #[test]
    fn the_list_stays_readable_while_a_folder_is_recycled() {
        let (tmp, paths) = sandbox();
        let mut store = Store::open(&paths).unwrap();
        let (entered, has_entered) = mpsc::channel();
        let (release, released) = mpsc::channel::<()>();
        let released = Mutex::new(released);
        store.recycle = Box::new(move |_: &Path| {
            entered.send(()).unwrap();
            let released = released.lock().unwrap();
            released
                .recv_timeout(Duration::from_secs(5))
                .map_err(|_| "the reader was blocked".into())
        });
        let store = Arc::new(store);
        let dir = tmp.path().join("a");
        store.add(&dir, &config("a")).unwrap();

        std::thread::scope(|scope| {
            let trashing = scope.spawn(|| store.trash("a"));
            has_entered.recv().unwrap();
            assert_eq!(store.servers().len(), 1);
            assert!(matches!(store.forget("a"), Err(Error::Busy(_))));
            assert!(matches!(store.update(&config("a")), Err(Error::Busy(_))));
            assert!(matches!(store.trash("a"), Err(Error::Busy(_))));
            assert!(matches!(store.reserve_run("a"), Err(Error::Busy(_))));
            let same_id = store.add(&tmp.path().join("b"), &config("a"));
            assert!(matches!(same_id, Err(Error::AlreadyListed(_))));
            let same_folder = store.add(&dir, &config("b"));
            assert!(matches!(same_folder, Err(Error::AlreadyListed(_))));
            release.send(()).unwrap();
            trashing.join().unwrap().unwrap();
        });
        assert!(store.servers().is_empty());
    }

    #[test]
    fn a_failed_or_panicking_recycle_releases_the_server() {
        let (tmp, paths) = sandbox();
        let mut store = Store::open(&paths).unwrap();
        store.add(&tmp.path().join("a"), &config("a")).unwrap();

        fake_recycle_bin(&mut store, false);
        assert!(store.trash("a").is_err());
        store.update(&config("a")).unwrap();

        store.recycle = Box::new(|_: &Path| panic!("the shell crashed"));
        let crashed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| store.trash("a")));
        assert!(crashed.is_err());
        store.update(&config("a")).unwrap();
        store.forget("a").unwrap();
    }

    #[test]
    fn a_server_reserved_to_run_can_be_changed_but_not_removed() {
        let (tmp, paths) = sandbox();
        let mut store = Store::open(&paths).unwrap();
        let calls = fake_recycle_bin(&mut store, true);
        let store = Arc::new(store);
        let dir = tmp.path().join("a");
        store.add(&dir, &config("a")).unwrap();

        let (server, reservation) = store.reserve_run("a").unwrap();
        assert_eq!(server.config, config("a"));
        for refused in [
            store.forget("a"),
            store.trash("a"),
            store.reserve_run("a").map(drop),
        ] {
            assert!(
                matches!(refused, Err(Error::AlreadyRunning(_))),
                "{refused:?}"
            );
        }
        store.update(&config("a")).unwrap();
        assert!(calls.lock().unwrap().is_empty());
        drop(reservation);

        // One that cannot be read is not kept.
        std::fs::write(dir.join("server.json"), "{").unwrap();
        let broken = store.reserve_run("a").map(drop);
        assert!(matches!(broken, Err(Error::Json { .. })), "{broken:?}");
        store.forget("a").unwrap();
    }

    // Finding 2: the folder moved but the list could not be written.
    #[test]
    fn trash_can_be_retried_after_the_list_write_failed() {
        for reopen in [false, true] {
            let (tmp, paths) = sandbox();
            let mut store = Store::open(&paths).unwrap();
            let calls = removing_recycle_bin(&mut store);
            let dir = resolved(&tmp).join("a");
            store.add(&dir, &config("a")).unwrap();

            let unblock = block_list_writes(&paths);
            assert!(matches!(store.trash("a"), Err(Error::Io { .. })));
            assert!(!dir.exists());
            assert_eq!(store.servers().len(), 1);
            unblock();

            let mut later_calls = calls.clone();
            if reopen {
                store = Store::open(&paths).unwrap();
                later_calls = removing_recycle_bin(&mut store);
            }
            store.trash("a").unwrap();
            assert_eq!(later_calls.lock().unwrap().len(), usize::from(!reopen));
            assert!(store.servers().is_empty());
            assert!(Store::open(&paths).unwrap().servers().is_empty());
        }
    }

    #[test]
    fn trash_keeps_the_entry_when_the_parent_folder_is_gone_too() {
        let (tmp, paths) = sandbox();
        let mut store = Store::open(&paths).unwrap();
        let calls = fake_recycle_bin(&mut store, true);
        let drive = tmp.path().join("drive");
        store.add(&drive.join("a"), &config("a")).unwrap();
        std::fs::remove_dir_all(&drive).unwrap();

        assert!(matches!(store.trash("a"), Err(Error::Io { .. })));
        // A file where the parent folder was does not count as the folder.
        std::fs::write(&drive, "").unwrap();
        assert!(matches!(store.trash("a"), Err(Error::Io { .. })));
        assert!(calls.lock().unwrap().is_empty());
        assert_eq!(store.servers().len(), 1);
    }

    #[test]
    fn trash_keeps_the_entry_when_the_folder_cannot_be_checked() {
        let (tmp, paths) = sandbox();
        std::fs::create_dir_all(&paths.state).unwrap();
        // Windows rejects this name with an error other than "not found".
        let list = serde_json::json!([{ "id": "a", "dir": resolved(&tmp).join("a|b") }]);
        std::fs::write(paths.state.join("servers.json"), list.to_string()).unwrap();
        let mut store = Store::open(&paths).unwrap();
        let calls = fake_recycle_bin(&mut store, true);

        assert!(matches!(store.trash("a"), Err(Error::Io { .. })));
        assert!(calls.lock().unwrap().is_empty());
        assert_eq!(store.servers().len(), 1);
    }

    // Finding 3: one folder, one entry.
    #[test]
    fn other_spellings_of_a_listed_folder_are_refused() {
        let (tmp, paths) = sandbox();
        let store = Store::open(&paths).unwrap();
        let root = resolved(&tmp);
        let dir = root.join("servers").join("world");
        store.add(&dir, &config("a")).unwrap();
        let text = dir.to_str().unwrap();

        for spelling in [
            dir.join("..").join("world"),
            dir.join("nether").join(".."),
            PathBuf::from(text.to_uppercase()),
            PathBuf::from(text.replace('\\', "/")),
        ] {
            let again = store.add(&spelling, &config("b"));
            assert!(
                matches!(again, Err(Error::AlreadyListed(_))),
                "{}: {again:?}",
                spelling.display()
            );
        }
        assert!(!dir.join("nether").exists());
        assert_eq!(listed_ok(&store), [(dir, config("a"))]);
    }

    #[test]
    fn a_folder_is_stored_under_its_resolved_path() {
        let (tmp, paths) = sandbox();
        let store = Store::open(&paths).unwrap();
        let root = resolved(&tmp);
        std::fs::create_dir(root.join("Servers")).unwrap();
        let typed = root.join("servers").join("x").join("..").join("a");
        store.add(&typed, &config("a")).unwrap();
        let stored = listed_ok(&store)[0].0.clone();
        assert_eq!(stored.to_str(), root.join("Servers").join("a").to_str());
    }

    #[test]
    fn server_folders_cannot_be_nested() {
        let (tmp, paths) = sandbox();
        let store = Store::open(&paths).unwrap();
        let root = resolved(&tmp);
        let dir = root.join("outer").join("a");
        store.add(&dir, &config("a")).unwrap();

        let contains = store.add(&root.join("outer"), &config("b"));
        assert!(
            matches!(contains, Err(Error::Nested { .. })),
            "{contains:?}"
        );
        assert!(!root.join("outer").join("server.json").exists());

        let inside = store.add(&dir.join("x").join("y"), &config("c"));
        assert!(matches!(inside, Err(Error::Nested { .. })), "{inside:?}");
        assert!(!dir.join("x").exists());

        // A shared start of the name is not nesting.
        store
            .add(&root.join("outer").join("ab"), &config("d"))
            .unwrap();
        assert_eq!(store.servers().len(), 2);
    }

    #[test]
    fn a_share_of_this_pc_names_the_same_folder() {
        let (tmp, paths) = sandbox();
        let root = resolved(&tmp);
        let outer = root.join("outer");
        let dir = outer.join("a");
        std::fs::create_dir_all(dir.join("x")).unwrap();
        let text = root.to_str().unwrap();
        let shared = PathBuf::from(format!(r"\\localhost\{}${}", &text[..1], &text[2..]));
        // Where Windows lets a test read it so.
        if !shared.is_dir() {
            return;
        }
        let folders_meet = |a: &Path, b: &Path| find_related(b, &[a], 1, |_, _| true).is_some();
        // Folders that are gone or away are in the list too.
        let gone = root.join("gone");
        let unplugged = PathBuf::from(r"Q:\mcsm-test\a");
        write_list(&paths, &[("g", &gone), ("u", &unplugged), ("a", &dir)]);
        let store = Store::open(&paths).unwrap();
        let shared_outer = shared.join("outer");
        let shared_dir = shared_outer.join("a");

        let same = store.add(&shared_dir, &config("b"));
        assert!(matches!(same, Err(Error::AlreadyListed(_))), "{same:?}");
        for near in [&shared_outer, &shared_dir.join("x")] {
            let nested = store.add(near, &config("b"));
            assert!(matches!(nested, Err(Error::Nested { .. })), "{nested:?}");
        }
        store.add(&shared.join("other"), &config("c")).unwrap();
        // The folders of servers that still run are compared in the same way.
        for (a, b) in [
            (&dir, &shared_dir),
            (&dir, &shared_outer),
            (&outer, &shared_dir.join("x")),
        ] {
            assert!(folders_meet(a, b), "{a:?} {b:?}");
            assert!(folders_meet(b, a), "{b:?} {a:?}");
        }
        assert!(!folders_meet(&dir, &shared.join("other")));
        assert!(!folders_meet(&unplugged, &shared_dir));
        assert!(!folders_meet(&gone, &shared_dir));
    }

    #[test]
    fn a_spelling_that_matches_is_found_without_the_disk() {
        let (tmp, paths) = sandbox();
        let root = resolved(&tmp);
        let outer = root.join("outer");
        std::fs::create_dir_all(outer.join("x")).unwrap();
        std::fs::create_dir_all(outer.join("y")).unwrap();
        let text = root.to_str().unwrap();
        let shared = PathBuf::from(format!(r"\\localhost\{}${}", &text[..1], &text[2..]));
        if !shared.is_dir() {
            return;
        }
        // The first is only found by asking the disk, the second by its spelling.
        let other = shared.join("outer").join("x");
        write_list(&paths, &[("x", &other), ("y", &outer.join("y"))]);
        let store = Store::open(&paths).unwrap();
        ASKED.take();

        let found = store.check_folder(&outer);

        assert!(
            matches!(&found, Err(Error::Nested { listed, .. }) if *listed == outer.join("y")),
            "{found:?}"
        );
        assert_eq!(ASKED.take(), []);
    }

    #[test]
    fn one_way_of_nesting_is_enough() {
        let (tmp, paths) = sandbox();
        let root = resolved(&tmp);
        let listed = root.join("p");
        std::fs::create_dir_all(listed.join("x")).unwrap();
        let text = root.to_str().unwrap();
        let shared = PathBuf::from(format!(r"\\localhost\{}${}", &text[..1], &text[2..]));
        if !shared.is_dir() {
            return;
        }
        write_list(&paths, &[("p", &listed)]);
        let store = Store::open(&paths).unwrap();
        ASKED.take();

        let found = store.check_folder(&shared.join("p").join("x"));

        assert!(matches!(found, Err(Error::Nested { .. })), "{found:?}");
        // That the chosen folder lies in the listed one was enough to know: the
        // way up from the listed one is not gone.
        let above = std::fs::canonicalize(&root).unwrap();
        let asked = ASKED.take();
        assert!(!asked.contains(&("identity", above)), "{asked:#?}");
    }

    #[test]
    fn the_disk_is_asked_once_about_a_folder() {
        let (tmp, paths) = sandbox();
        let root = resolved(&tmp);
        let dirs = ["a", "b", "c", "d"].map(|name| root.join("servers").join(name));
        for dir in &dirs {
            std::fs::create_dir_all(dir).unwrap();
        }
        let [a, b, c, chosen] = &dirs;
        write_list(&paths, &[("a", a), ("b", b), ("c", c)]);
        let store = Store::open(&paths).unwrap();
        ASKED.take();

        store.check_folder(chosen).unwrap();

        let asked = ASKED.take();
        let again: Vec<_> = asked
            .iter()
            .enumerate()
            .filter(|(at, one)| asked[..*at].contains(one))
            .map(|(_, one)| one)
            .collect();
        assert!(
            again.is_empty(),
            "{} asked again, such as {:?}",
            again.len(),
            again.first()
        );
    }

    /// Writes a server list by hand, as an older or edited one might be.
    fn write_list(paths: &Paths, entries: &[(&str, &Path)]) {
        std::fs::create_dir_all(&paths.state).unwrap();
        let list: Vec<_> = entries
            .iter()
            .map(|(id, dir)| serde_json::json!({ "id": id, "dir": dir }))
            .collect();
        let bytes = serde_json::to_vec(&list).unwrap();
        std::fs::write(paths.state.join("servers.json"), bytes).unwrap();
    }

    #[test]
    fn a_saved_spelling_with_dot_dot_still_counts_as_its_folder() {
        let (tmp, paths) = sandbox();
        let dir = resolved(&tmp).join("servers").join("world");
        std::fs::create_dir_all(&dir).unwrap();
        let saved = dir.join("..").join("world");
        write_list(&paths, &[("a", &saved)]);
        let store = Store::open(&paths).unwrap();

        let again = store.add(&dir, &config("b"));
        assert!(matches!(again, Err(Error::AlreadyListed(_))), "{again:?}");
        assert!(!dir.join("server.json").exists());
        assert_eq!(store.servers().len(), 1);
    }

    #[test]
    fn a_saved_path_through_a_junction_still_counts_as_its_folder() {
        let (tmp, paths) = sandbox();
        let root = resolved(&tmp);
        let dir = root.join("real").join("world");
        std::fs::create_dir_all(&dir).unwrap();
        let link = root.join("link");
        let made = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .args([&link, &root.join("real")])
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");
        write_list(&paths, &[("a", &link.join("world"))]);
        let store = Store::open(&paths).unwrap();

        let same = store.add(&dir, &config("b"));
        assert!(matches!(same, Err(Error::AlreadyListed(_))), "{same:?}");
        let outer = store.add(&root.join("real"), &config("c"));
        assert!(matches!(outer, Err(Error::Nested { .. })), "{outer:?}");
        assert!(!dir.join("server.json").exists());
        assert!(!root.join("real").join("server.json").exists());
        // The saved entry is left as it was written.
        assert!(matches!(
            &store.servers()[..],
            [Listed::Broken { dir, .. }] if *dir == link.join("world")
        ));
    }

    #[test]
    fn a_folder_holding_a_listed_servers_junction_is_nested() {
        let (tmp, paths) = sandbox();
        let root = resolved(&tmp);
        let outer = root.join("outer");
        let link = outer.join("link");
        let target = root.join("target");
        let world = target.join("world");
        std::fs::create_dir(&outer).unwrap();
        std::fs::create_dir_all(&world).unwrap();
        let made = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .args([&link, &target])
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");
        let saved = link.join("world");
        let original = config("a");
        write_json(&world.join(SERVER_FILE), &original).unwrap();
        write_list(&paths, &[("a", &saved)]);
        let list_file = paths.state.join(LIST_FILE);
        let original_list = std::fs::read(&list_file).unwrap();
        let store = Store::open(&paths).unwrap();

        let result = store.add(&outer, &config("b"));
        assert!(
            matches!(&result, Err(Error::Nested { dir, listed }) if *dir == outer && *listed == saved),
            "{result:?}"
        );
        assert!(!outer.join(SERVER_FILE).exists());
        assert_eq!(std::fs::read(&list_file).unwrap(), original_list);
        assert_eq!(listed_ok(&store), [(saved.clone(), original.clone())]);

        let other = root.join("other");
        let added = config("c");
        store.add(&other, &added).unwrap();
        assert_eq!(listed_ok(&store), [(saved, original), (other, added)]);
    }

    /// A folder under `parent` whose path Windows only takes with `\\?\`.
    fn long_child(parent: &Path) -> PathBuf {
        let child = parent.join("a".repeat(130)).join("b".repeat(130));
        assert!(child.as_os_str().len() >= 260);
        child
    }

    #[test]
    fn a_long_folder_inside_a_listed_one_is_nested() {
        let (tmp, paths) = sandbox();
        let store = Store::open(&paths).unwrap();
        let parent = resolved(&tmp).join("parent");
        store.add(&parent, &config("a")).unwrap();

        let inside = store.add(&long_child(&parent), &config("b"));
        assert!(matches!(inside, Err(Error::Nested { .. })), "{inside:?}");
        assert!(!parent.join("a".repeat(130)).exists());
        assert_eq!(store.servers().len(), 1);
    }

    #[test]
    fn a_folder_holding_a_long_listed_one_is_nested() {
        let (tmp, paths) = sandbox();
        let store = Store::open(&paths).unwrap();
        let parent = resolved(&tmp).join("parent");
        store.add(&long_child(&parent), &config("a")).unwrap();

        let outer = store.add(&parent, &config("b"));
        assert!(matches!(outer, Err(Error::Nested { .. })), "{outer:?}");
        assert!(!parent.join("server.json").exists());
        assert_eq!(listed_ok(&store).len(), 1);
    }

    #[test]
    fn the_comparison_key_ignores_the_long_prefix_and_case() {
        let key = |path: &str| folder_key(Path::new(path));
        // Kept by `simplified`, but the same folder for comparing.
        let name = "a".repeat(300);
        assert_eq!(
            key(&format!(r"\\?\Q:\Servers\{name}")),
            key(&format!(r"q:\servers\{}", name.to_uppercase()))
        );
        // `<` makes the share fail at once, without looking on the network.
        assert_eq!(key(r"\\?\UNC\nas<\MC\a"), key(r"\\nas<\mc\a"));
        assert_ne!(key(r"Q:\servers\a"), key(r"\\nas<\servers\a"));
    }

    #[test]
    fn a_listed_folder_that_is_gone_compares_by_its_spelling() {
        let (tmp, paths) = sandbox();
        let root = resolved(&tmp);
        let gone = root.join("gone").join("deeper");
        // A drive that is not there, and a name Windows cannot open.
        let unplugged = PathBuf::from(r"Q:\mcsm-test\a");
        let unreadable = root.join("x|y");
        write_list(
            &paths,
            &[("a", &gone), ("b", &unplugged), ("c", &unreadable)],
        );
        let store = Store::open(&paths).unwrap();

        store.add(&root.join("other"), &config("d")).unwrap();
        let outer = store.add(&root.join("GONE"), &config("e"));
        assert!(matches!(outer, Err(Error::Nested { .. })), "{outer:?}");
        assert!(!root.join("gone").exists());
        assert_eq!(store.servers().len(), 4);
    }

    // Finding 4: a refused or failed add leaves the disk as it was.
    #[test]
    fn add_never_touches_an_existing_server_json() {
        let (tmp, paths) = sandbox();
        let store = Store::open(&paths).unwrap();
        let dir = tmp.path().join("a");
        std::fs::create_dir(&dir).unwrap();
        let original = b"{ \"mine\": true }\r\n";
        std::fs::write(dir.join("server.json"), original).unwrap();

        let refused = store.add(&dir, &config("a"));
        assert!(
            matches!(refused, Err(Error::ConfigExists(_))),
            "{refused:?}"
        );
        let _unblock = block_list_writes(&paths);
        assert!(store.add(&dir, &config("a")).is_err());

        assert_eq!(std::fs::read(dir.join("server.json")).unwrap(), original);
        assert!(store.servers().is_empty());
    }

    #[test]
    fn a_failed_list_write_undoes_the_add() {
        let (tmp, paths) = sandbox();
        let store = Store::open(&paths).unwrap();
        let existing = tmp.path().join("existing");
        std::fs::create_dir(&existing).unwrap();
        std::fs::write(existing.join("world.dat"), "keep").unwrap();
        let unblock = block_list_writes(&paths);

        let new = tmp.path().join("new").join("deeper").join("a");
        assert!(matches!(
            store.add(&new, &config("a")),
            Err(Error::Io { .. })
        ));
        assert!(!tmp.path().join("new").exists());

        assert!(store.add(&existing, &config("b")).is_err());
        assert!(!existing.join("server.json").exists());
        assert!(existing.join("world.dat").exists());
        assert!(store.servers().is_empty());

        unblock();
        store.add(&new, &config("a")).unwrap();
    }

    #[test]
    fn damaged_app_files_are_errors_not_empty_data() {
        for name in ["servers.json", "settings.json"] {
            let (_tmp, paths) = sandbox();
            std::fs::create_dir_all(&paths.state).unwrap();
            std::fs::write(paths.state.join(name), "{").unwrap();
            assert!(
                matches!(Store::open(&paths), Err(Error::Json { .. })),
                "{name}"
            );
        }
    }

    #[test]
    fn write_atomic_takes_long_paths() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("a".repeat(120)).join("b".repeat(120));
        std::fs::create_dir_all(&dir).unwrap();
        for text in ["first", "second"] {
            write_atomic(&dir.join("server.json"), text.as_bytes()).unwrap();
            assert_eq!(
                std::fs::read_to_string(dir.join("server.json")).unwrap(),
                text
            );
        }
    }

    #[test]
    fn write_atomic_replaces_and_leaves_no_temp_file() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("data.txt");
        write_atomic(&file, b"first").unwrap();
        write_atomic(&file, b"second").unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), b"second");
        assert_eq!(std::fs::read_dir(tmp.path()).unwrap().count(), 1);
    }

    #[test]
    fn new_folders_are_those_that_were_made_and_are_empty() {
        let root = tempfile::tempdir().unwrap();
        let there = root.path().join("there");
        std::fs::create_dir(&there).unwrap();
        let mut made = NewFolders::default();
        made.make(&there).unwrap();
        made.make(&there.join("a").join("b")).unwrap();
        made.make(&there.join("c")).unwrap();
        std::fs::write(there.join("c").join("kept"), "").unwrap();

        std::fs::write(there.join("file"), "").unwrap();
        assert!(made.make(&there.join("file")).is_err());
        assert!(made.make(&there.join("file").join("below")).is_err());

        drop(made);
        assert!(!there.join("a").exists());
        assert!(there.join("c").join("kept").is_file());
        assert!(there.is_dir());
    }

    /// Keeps `file` open the way a reader does that lets it be neither deleted
    /// nor replaced, for this long.
    fn read_for(file: &Path, time: std::time::Duration) -> std::thread::JoinHandle<()> {
        let reader = std::fs::File::open(file).unwrap();
        std::thread::spawn(move || {
            std::thread::sleep(time);
            drop(reader);
        })
    }

    #[test]
    fn a_save_waits_for_a_program_that_has_the_file_open() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("servers.json");
        std::fs::write(&file, "old").unwrap();
        for share in [None, Some(0)] {
            let reader = match share {
                None => read_for(&file, std::time::Duration::from_millis(100)),
                Some(share) => {
                    use std::os::windows::fs::OpenOptionsExt;
                    let held = std::fs::OpenOptions::new()
                        .read(true)
                        .share_mode(share)
                        .open(&file)
                        .unwrap();
                    std::thread::spawn(move || {
                        std::thread::sleep(std::time::Duration::from_millis(100));
                        drop(held);
                    })
                }
            };

            write_atomic(&file, b"new").unwrap();

            reader.join().unwrap();
            assert_eq!(std::fs::read(&file).unwrap(), b"new");
        }
    }

    #[test]
    fn a_save_gives_up_when_the_file_stays_open() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("servers.json");
        std::fs::write(&file, "old").unwrap();
        let reader = std::fs::File::open(&file).unwrap();
        let start = std::time::Instant::now();

        let result = write_atomic(&file, b"new");

        assert!(start.elapsed() >= PERSIST_LIMIT, "{:?}", start.elapsed());
        assert!(
            matches!(&result, Err(Error::Io { source, .. }) if source.kind() == ErrorKind::PermissionDenied),
            "{result:?}"
        );
        drop(reader);
        assert_eq!(std::fs::read(&file).unwrap(), b"old");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn every_try_of_a_save_asks_whether_it_is_still_wanted() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("servers.json");
        std::fs::write(&file, "old").unwrap();
        let mut reader = Some(std::fs::File::open(&file).unwrap());
        let mut asked = 0;

        let saved = persist_if(stage(&file, b"new").unwrap(), &file, || {
            asked += 1;
            if asked < 3 {
                return Ok(());
            }
            // Written by someone else while the save waited.
            drop(reader.take());
            Err(Error::ChangedOnDisk(file.clone()))
        });

        assert!(
            matches!(saved, Ok(Err(Error::ChangedOnDisk(_)))),
            "{saved:?}"
        );
        assert_eq!(asked, 3);
        assert_eq!(std::fs::read(&file).unwrap(), b"old");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    /// Saves "new" over `file` as long as that holds `before`.
    fn save_over(file: &Path, before: Option<&[u8]>) -> Result<()> {
        let expected = match before {
            Some(_) => Expected::File,
            None => Expected::Nothing,
        };
        write_atomic_if(file, expected, b"new", || {
            match found(file, read_up_to(file, 100))?.as_deref() == before {
                true => Ok(()),
                false => Err(Error::ChangedOnDisk(file.to_path_buf())),
            }
        })
    }

    #[test]
    fn nobody_writes_between_the_last_look_at_a_file_and_its_replacing() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("server.json");
        std::fs::write(&file, "old").unwrap();
        let theirs = file.clone();
        let (_doing, done) = at_save::once(At::Compared, &file, move || {
            let written = std::fs::write(&theirs, "theirs");
            assert!(written.is_err(), "it was written and is lost");
        });

        save_over(&file, Some(b"old")).unwrap();

        assert!(done.get());
        assert_eq!(std::fs::read(&file).unwrap(), b"new");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn a_file_that_comes_after_the_last_look_is_not_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("server.json");
        let theirs = file.clone();
        let (_doing, done) = at_save::once(At::Compared, &file, move || {
            std::fs::write(&theirs, "theirs").unwrap();
        });

        let saved = save_over(&file, None);

        assert!(done.get());
        assert!(matches!(saved, Err(Error::ChangedOnDisk(_))), "{saved:?}");
        assert_eq!(std::fs::read(&file).unwrap(), b"theirs");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn a_file_that_another_one_took_the_place_of_is_looked_at_anew() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("server.json");
        let other = dir.path().join("other");
        std::fs::write(&file, "old").unwrap();
        std::fs::write(&other, "old").unwrap();
        let mut steps = 0;
        let _doing = at_save::act(move |at, path| {
            match at {
                // An editor puts its own file there, with the same bytes.
                At::Held if steps == 0 => std::fs::rename(&other, path).unwrap(),
                // Nobody keeps it from writing to that one.
                At::Compared if steps == 1 => std::fs::write(path, "theirs").unwrap(),
                _ => {}
            }
            steps += 1;
        });

        let saved = save_over(&file, Some(b"old"));

        assert!(matches!(saved, Err(Error::ChangedOnDisk(_))), "{saved:?}");
        assert_eq!(std::fs::read(&file).unwrap(), b"theirs");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn where_nothing_is_expected_nothing_is_replaced_on_any_drive() {
        for plain in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let file = dir.path().join("server.json");
            // There for a moment, and gone when it is looked at.
            std::fs::write(&file, "gone").unwrap();
            let mut steps = 0;
            let doing = at_save::act(move |at, path| {
                match at {
                    At::Held if steps == 0 => std::fs::remove_file(path).unwrap(),
                    At::Compared if steps == 1 => std::fs::write(path, "theirs").unwrap(),
                    _ => {}
                }
                steps += 1;
            });

            at_save::PLAIN_DRIVE.set(plain);
            let saved = save_over(&file, None);
            at_save::PLAIN_DRIVE.set(false);

            assert!(matches!(saved, Err(Error::ChangedOnDisk(_))), "{saved:?}");
            assert_eq!(std::fs::read(&file).unwrap(), b"theirs", "{plain}");
            assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);

            // And where nothing comes it is written.
            drop(doing);
            std::fs::remove_file(&file).unwrap();
            at_save::PLAIN_DRIVE.set(plain);
            let saved = save_over(&file, None);
            at_save::PLAIN_DRIVE.set(false);
            saved.unwrap();
            assert_eq!(std::fs::read(&file).unwrap(), b"new");
        }
    }

    #[test]
    fn a_save_waits_no_longer_on_a_drive_that_cannot_replace_an_open_file() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("server.json");
        std::fs::write(&file, "old").unwrap();
        let mut reader = OpenOptions::new();
        let _reader = reader.read(true).share_mode(3).open(&file).unwrap();
        let tries = std::rc::Rc::new(std::cell::Cell::new(0));
        let count = tries.clone();
        let _doing = at_save::act(move |at, _| {
            if at == At::Compared {
                count.set(count.get() + 1);
                // All of the time goes by before the drive is found to be one.
                if count.get() == 1 {
                    std::thread::sleep(PERSIST_LIMIT);
                }
            }
        });

        at_save::PLAIN_DRIVE.set(true);
        let saved = save_over(&file, Some(b"old"));
        at_save::PLAIN_DRIVE.set(false);

        assert!(saved.is_err());
        // Only one more try is left for the other way, however slow the PC is.
        assert_eq!(tries.get(), 2);
        assert_eq!(std::fs::read(&file).unwrap(), b"old");
    }

    #[test]
    fn a_file_is_held_also_where_it_cannot_be_asked_which_one_it_is() {
        for unknown in [[true, false], [false, true]] {
            let dir = tempfile::tempdir().unwrap();
            let file = dir.path().join("server.json");
            std::fs::write(&file, "old").unwrap();
            let looks = std::rc::Rc::new(std::cell::Cell::new(0));
            let count = looks.clone();
            let _doing = at_save::act(move |at, path| {
                if at == At::Compared {
                    count.set(count.get() + 1);
                    let written = std::fs::write(path, "theirs");
                    assert!(written.is_err(), "it was written and is lost");
                }
            });

            at_save::NO_ANSWER.set(unknown);
            let saved = save_over(&file, Some(b"old"));
            at_save::NO_ANSWER.set([false; 2]);

            saved.unwrap();
            // The other way would have looked once more.
            assert_eq!(looks.get(), 1, "{unknown:?}");
            assert_eq!(std::fs::read(&file).unwrap(), b"new");
        }
    }

    #[test]
    fn a_file_held_for_good_is_never_replaced_and_the_error_stays_the_same() {
        // Held by one who writes, and by one who only reads.
        for writes in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let file = dir.path().join("server.json");
            std::fs::write(&file, "old").unwrap();
            let mut held = std::fs::OpenOptions::new();
            // Read and write, but no delete.
            let held = held.read(true).write(writes).share_mode(3);
            let held = held.open(&file).unwrap();
            let start = Instant::now();

            let saved = save_over(&file, Some(b"old"));

            assert!(start.elapsed() >= PERSIST_LIMIT, "{:?}", start.elapsed());
            assert!(
                matches!(&saved, Err(Error::Io { source, .. }) if source.kind() == ErrorKind::PermissionDenied),
                "{saved:?}"
            );
            drop(held);
            assert_eq!(std::fs::read(&file).unwrap(), b"old");
            assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
        }
    }

    #[test]
    fn a_drive_that_cannot_replace_an_open_file_is_still_saved_to() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("server.json");
        std::fs::write(&file, "old").unwrap();
        at_save::PLAIN_DRIVE.set(true);
        let saved = save_over(&file, Some(b"old"));
        assert!(saved.is_ok(), "{saved:?}");
        assert_eq!(std::fs::read(&file).unwrap(), b"new");

        // There too it is looked at again before each try.
        let held = File::open(&file).unwrap();
        let theirs = file.clone();
        let (_doing, done) = at_save::once(At::Blocked, &file, move || {
            std::fs::write(&theirs, "theirs").unwrap();
            drop(held);
        });
        let saved = save_over(&file, Some(b"new"));
        at_save::PLAIN_DRIVE.set(false);
        assert!(done.get());
        assert!(matches!(saved, Err(Error::ChangedOnDisk(_))), "{saved:?}");
        assert_eq!(std::fs::read(&file).unwrap(), b"theirs");
    }
}
