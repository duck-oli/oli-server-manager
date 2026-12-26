//! The server list, each server's `server.json`, and the app settings.

use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::model::{JavaVendor, Server, ServerConfig};
use crate::paths::Paths;
use crate::{Error, Result};

const SERVER_FILE: &str = "server.json";
const LIST_FILE: &str = "servers.json";
const SETTINGS_FILE: &str = "settings.json";

/// One entry of the server list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Listed {
    Ok(Server),
    /// The folder is listed but its `server.json` cannot be read.
    Broken {
        dir: PathBuf,
        reason: String,
    },
}

/// What closing the window does to running servers.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CloseBehavior {
    #[default]
    Background,
    StopServers,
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
}

type Recycle = Box<dyn Fn(&Path) -> Result<(), String> + Send + Sync>;

pub struct Store {
    list_file: PathBuf,
    settings_file: PathBuf,
    state: Mutex<State>,
    /// Sends a folder to the Recycle Bin. Tests replace it.
    recycle: Recycle,
}

impl Store {
    pub fn open(paths: &Paths) -> Result<Store> {
        std::fs::create_dir_all(&paths.state).map_err(|source| Error::Io {
            path: paths.state.clone(),
            source,
        })?;
        let list_file = paths.state.join(LIST_FILE);
        let settings_file = paths.state.join(SETTINGS_FILE);
        let entries = read_json(&list_file)?.unwrap_or_default();
        let mut settings: AppSettings = read_json(&settings_file)?.unwrap_or_else(|| AppSettings {
            servers_dir: PathBuf::new(),
            java_vendor: JavaVendor::default(),
            close: CloseBehavior::default(),
            nav_folded: false,
            tray_notice_shown: false,
        });
        if settings.servers_dir.as_os_str().is_empty() {
            settings.servers_dir = paths.servers.clone();
        }
        Ok(Store {
            list_file,
            settings_file,
            state: Mutex::new(State { entries, settings }),
            recycle: Box::new(|dir| trash::delete(dir).map_err(|error| error.to_string())),
        })
    }

    /// Every listed server, including those that cannot be read.
    pub fn servers(&self) -> Vec<Listed> {
        let entries = self.lock().entries.clone();
        entries.into_iter().map(load).collect()
    }

    /// Writes `server.json` into `dir` and lists the folder.
    pub fn add(&self, dir: &Path, config: &ServerConfig) -> Result<()> {
        let mut state = self.lock();
        for entry in &state.entries {
            if entry.id == config.id {
                return Err(Error::AlreadyListed(config.id.clone()));
            }
            if same_folder(&entry.dir, dir) {
                return Err(Error::AlreadyListed(dir.display().to_string()));
            }
        }
        std::fs::create_dir_all(dir).map_err(|source| Error::Io {
            path: dir.to_path_buf(),
            source,
        })?;
        write_json(&dir.join(SERVER_FILE), config)?;
        let mut entries = state.entries.clone();
        entries.push(Entry {
            id: config.id.clone(),
            dir: dir.to_path_buf(),
        });
        self.save_list(&mut state, entries)
    }

    /// Rewrites the `server.json` of the server with the same id.
    pub fn update(&self, config: &ServerConfig) -> Result<()> {
        let state = self.lock();
        let index = position(&state.entries, &config.id)?;
        write_json(&state.entries[index].dir.join(SERVER_FILE), config)
    }

    /// Removes a server from the list and leaves its files alone.
    pub fn forget(&self, id: &str) -> Result<()> {
        let mut state = self.lock();
        let index = position(&state.entries, id)?;
        let mut entries = state.entries.clone();
        entries.remove(index);
        self.save_list(&mut state, entries)
    }

    /// Moves a server's folder to the Recycle Bin and removes it from the list.
    /// The server stays listed if the folder cannot be moved.
    pub fn trash(&self, id: &str) -> Result<()> {
        let dir = {
            let state = self.lock();
            let index = position(&state.entries, id)?;
            state.entries[index].dir.clone()
        };
        // Not under the lock: moving a large world takes a while.
        (self.recycle)(&dir).map_err(|reason| Error::Trash { path: dir, reason })?;
        self.forget(id)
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

    fn lock(&self) -> MutexGuard<'_, State> {
        // The state changes only after a successful write, so it stays
        // consistent even if a holder of the lock panicked.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Replaces a file in one step, so a crash leaves the old or the new contents.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let failed = |source| Error::Io {
        path: path.to_path_buf(),
        source,
    };
    let folder = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
    let mut temp = tempfile::NamedTempFile::new_in(folder).map_err(failed)?;
    temp.write_all(bytes).map_err(failed)?;
    temp.as_file().sync_all().map_err(failed)?;
    temp.persist(path).map_err(|error| failed(error.error))?;
    Ok(())
}

/// `None` when the file does not exist.
fn read_json<T: DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(source) => {
            return Err(Error::Io {
                path: path.to_path_buf(),
                source,
            });
        }
    };
    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(|source| Error::Json {
            path: path.to_path_buf(),
            source,
        })
}

fn write_json<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    let bytes = serde_json::to_vec_pretty(value).map_err(|source| Error::Json {
        path: path.to_path_buf(),
        source,
    })?;
    write_atomic(path, &bytes)
}

fn load(entry: Entry) -> Listed {
    let file = entry.dir.join(SERVER_FILE);
    let reason = match read_json::<ServerConfig>(&file) {
        Ok(Some(mut config)) => {
            // The list decides the id, so update, forget and trash find it.
            config.id = entry.id;
            return Listed::Ok(Server {
                dir: entry.dir,
                config,
            });
        }
        Ok(None) => format!("{} is missing", file.display()),
        Err(error) => error.to_string(),
    };
    Listed::Broken {
        dir: entry.dir,
        reason,
    }
}

fn position(entries: &[Entry], id: &str) -> Result<usize> {
    entries
        .iter()
        .position(|entry| entry.id == id)
        .ok_or_else(|| Error::UnknownServer(id.to_string()))
}

/// Windows ignores case and the direction of slashes in paths.
fn same_folder(a: &Path, b: &Path) -> bool {
    let folded = |path: &Path| {
        path.components()
            .map(|part| part.as_os_str().to_string_lossy().to_lowercase())
            .collect::<Vec<_>>()
    };
    folded(a) == folded(b)
}

#[cfg(test)]
mod tests {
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

    fn config(id: &str) -> ServerConfig {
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
        }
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
                Listed::Broken { dir, reason } => panic!("{} is broken: {reason}", dir.display()),
            })
            .collect()
    }

    #[test]
    fn broken_server_json_is_listed_not_dropped() {
        let (tmp, paths) = sandbox();
        let store = Store::open(&paths).unwrap();
        let dir = tmp.path().join("a");
        store.add(&dir, &config("a")).unwrap();
        std::fs::write(dir.join("server.json"), "{").unwrap();
        assert!(matches!(store.servers()[0], Listed::Broken { .. }));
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
    fn servers_may_live_in_different_folders() {
        let (tmp, paths) = sandbox();
        let first = tmp.path().join("D1").join("a");
        let second = tmp.path().join("D2").join("b");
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
        let dir = tmp.path().join("a");
        store.add(&dir, &config("a")).unwrap();

        let same_id = store.add(&tmp.path().join("b"), &config("a"));
        assert!(matches!(same_id, Err(Error::AlreadyListed(_))));
        // Windows treats both spellings as one folder.
        let same_dir = store.add(&tmp.path().join("A"), &config("b"));
        assert!(matches!(same_dir, Err(Error::AlreadyListed(_))));
        assert_eq!(listed_ok(&store), [(dir, config("a"))]);
    }

    #[test]
    fn update_rewrites_server_json() {
        let (tmp, paths) = sandbox();
        let store = Store::open(&paths).unwrap();
        let dir = tmp.path().join("a");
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
    fn the_list_decides_the_server_id() {
        let (tmp, paths) = sandbox();
        let store = Store::open(&paths).unwrap();
        let dir = tmp.path().join("a");
        store.add(&dir, &config("a")).unwrap();
        let edited = serde_json::to_vec(&config("copied")).unwrap();
        std::fs::write(dir.join("server.json"), edited).unwrap();
        assert_eq!(listed_ok(&store)[0].1.id, "a");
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
    fn trash_recycles_the_folder_and_unlists_it() {
        let (tmp, paths) = sandbox();
        let mut store = Store::open(&paths).unwrap();
        let calls = fake_recycle_bin(&mut store, true);
        let dir = tmp.path().join("a");
        store.add(&dir, &config("a")).unwrap();
        store.trash("a").unwrap();
        assert_eq!(*calls.lock().unwrap(), [dir]);
        assert!(store.servers().is_empty());
        assert!(Store::open(&paths).unwrap().servers().is_empty());
    }

    #[test]
    fn failed_trash_keeps_the_server_listed() {
        let (tmp, paths) = sandbox();
        let mut store = Store::open(&paths).unwrap();
        fake_recycle_bin(&mut store, false);
        let dir = tmp.path().join("a");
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
        store.add(&tmp.path().join("a"), &config("a")).unwrap();

        std::thread::scope(|scope| {
            let trashing = scope.spawn(|| store.trash("a"));
            has_entered.recv().unwrap();
            assert_eq!(store.servers().len(), 1);
            release.send(()).unwrap();
            trashing.join().unwrap().unwrap();
        });
        assert!(store.servers().is_empty());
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
    fn write_atomic_replaces_and_leaves_no_temp_file() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("data.txt");
        write_atomic(&file, b"first").unwrap();
        write_atomic(&file, b"second").unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), b"second");
        assert_eq!(std::fs::read_dir(tmp.path()).unwrap().count(), 1);
    }
}
