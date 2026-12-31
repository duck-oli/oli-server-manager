//! A server with worlds and a folder for its backups, for the tests of both.

use std::collections::BTreeMap;
use std::fs;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use mcsm_core::Result;
use mcsm_core::backup::auto::Made;
use mcsm_core::backup::place::Home;
use mcsm_core::backup::{Cause, Contents, EntryKind, Progress, world};
use mcsm_core::model::{JavaChoice, LaunchSpec, Server, ServerConfig, ServerKind};
use tokio_util::sync::CancellationToken;
use windows_sys::Win32::Storage::FileSystem::{
    FILE_BASIC_INFO, FILE_READ_ATTRIBUTES, FILE_WRITE_ATTRIBUTES, FileBasicInfo,
    GetFileInformationByHandleEx, SetFileInformationByHandle,
};

pub const PIECE: usize = 262_144;
pub const HOUR: Duration = Duration::from_secs(3600);

/// What is at each path: the bytes and the time of a file, nothing of a folder.
pub type Snapshot = BTreeMap<String, Option<(Vec<u8>, SystemTime)>>;

/// A server in `root/server` whose backups are in `root/backups`.
pub struct World {
    pub root: PathBuf,
    pub server: Server,
}

impl World {
    pub fn at(root: &Path) -> World {
        let dir = root.join("server");
        fs::create_dir_all(&dir).unwrap();
        World {
            root: root.to_path_buf(),
            server: Server {
                dir,
                config: ServerConfig {
                    schema: 1,
                    id: "a".to_string(),
                    name: "oak".to_string(),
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
            },
        }
    }

    pub fn path(&self, at: &str) -> PathBuf {
        self.server.dir.join(at)
    }

    /// Writes a file with a time that is long past and no other file has, and as if
    /// nothing of it had changed since then.
    pub fn write(&self, at: &str, bytes: &[u8]) {
        static WRITTEN: AtomicU64 = AtomicU64::new(0);
        let path = self.path(at);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, bytes).unwrap();
        let number = WRITTEN.fetch_add(1, Ordering::Relaxed);
        let time = UNIX_EPOCH + Duration::new(1_700_000_000 + number, 123_456_700);
        set_times(&path, time, time);
    }

    pub fn home(&self) -> Home {
        Home::create(&self.root.join("backups"), &self.server).unwrap()
    }

    pub fn try_back_up(&self, home: &Home, at: SystemTime) -> Result<Made> {
        self.back_up_with(home, at, &|_, _| {}, &CancellationToken::new())
    }

    pub fn back_up(&self, home: &Home, at: SystemTime) -> Made {
        self.try_back_up(home, at).unwrap()
    }

    pub fn back_up_with(
        &self,
        home: &Home,
        at: SystemTime,
        on: &(dyn Fn(u64, u64) + Sync),
        cancel: &CancellationToken,
    ) -> Result<Made> {
        let worlds = world::find(&self.server.dir, "world")?;
        let progress = Progress { on, cancel };
        home.back_up(&self.server, &worlds, Cause::Manual, at, &progress)
    }

    /// What is in these folders of the server now.
    pub fn now(&self, folders: &[&str]) -> Snapshot {
        let mut found = Snapshot::new();
        let mut left: Vec<String> = folders.iter().map(|name| name.to_string()).collect();
        while let Some(at) = left.pop() {
            for entry in fs::read_dir(self.path(&at)).unwrap() {
                let entry = entry.unwrap();
                let name = format!("{at}/{}", entry.file_name().to_str().unwrap());
                let path = entry.path();
                if path.is_dir() {
                    left.push(name);
                } else {
                    let modified = fs::metadata(&path).unwrap().modified().unwrap();
                    found.insert(name, Some((fs::read(&path).unwrap(), modified)));
                }
            }
            found.insert(at, None);
        }
        found
    }
}

/// Has the file say that it was written at `modified` and that nothing of it changed
/// after `changed`, which no program does that only writes to it.
pub fn set_times(path: &Path, modified: SystemTime, changed: SystemTime) {
    let ticks = |time: SystemTime| {
        let since = time.duration_since(UNIX_EPOCH).unwrap();
        (since.as_nanos() / 100) as i64 + 116_444_736_000_000_000
    };
    let mut info = basic_info(path);
    info.LastWriteTime = ticks(modified);
    info.ChangeTime = ticks(changed);
    set_basic_info(path, &info);
}

/// Does `change` to the file and has it say that nothing was done to it.
pub fn unnoticed(path: &Path, change: impl FnOnce()) {
    let before = basic_info(path);
    change();
    set_basic_info(path, &before);
}

fn opened_for(path: &Path, access: u32) -> fs::File {
    let mut options = fs::OpenOptions::new();
    options.access_mode(access).open(path).unwrap()
}

fn basic_info(path: &Path) -> FILE_BASIC_INFO {
    let file = opened_for(path, FILE_READ_ATTRIBUTES);
    // SAFETY: a structure of numbers, for which zeroes are values.
    let mut info: FILE_BASIC_INFO = unsafe { std::mem::zeroed() };
    let size = size_of::<FILE_BASIC_INFO>() as u32;
    let to = (&raw mut info).cast();
    // SAFETY: the handle is open, and `info` has the size that is given.
    let done =
        unsafe { GetFileInformationByHandleEx(file.as_raw_handle(), FileBasicInfo, to, size) };
    assert_ne!(done, 0, "{}", std::io::Error::last_os_error());
    info
}

fn set_basic_info(path: &Path, info: &FILE_BASIC_INFO) {
    let file = opened_for(path, FILE_WRITE_ATTRIBUTES);
    let size = size_of::<FILE_BASIC_INFO>() as u32;
    let from = (&raw const *info).cast();
    // SAFETY: the handle is open, and `info` has the size that is given.
    let done =
        unsafe { SetFileInformationByHandle(file.as_raw_handle(), FileBasicInfo, from, size) };
    assert_ne!(done, 0, "{}", std::io::Error::last_os_error());
}

pub fn set_modified(path: &Path, time: SystemTime) {
    let file = fs::OpenOptions::new().write(true).open(path).unwrap();
    file.set_modified(time).unwrap();
}

/// All that is in a backup.
pub fn all_of(contents: &mut dyn Contents) -> Result<Snapshot> {
    let mut found = Snapshot::new();
    for number in 0..contents.entries().len() {
        let entry = contents.entries()[number].clone();
        let what = match entry.kind {
            EntryKind::Dir => None,
            EntryKind::File { size, modified } => {
                let mut bytes = Vec::new();
                contents.copy(number, &mut bytes)?;
                assert_eq!(bytes.len() as u64, size, "{}", entry.path);
                Some((bytes, modified))
            }
        };
        assert!(found.insert(entry.path, what).is_none());
    }
    Ok(found)
}

/// Fails unless the backup holds just this.
pub fn assert_holds(home: &Home, id: &str, expected: &Snapshot) {
    let found = all_of(&mut *home.auto_contents(id).unwrap()).unwrap();
    // Not compared as a whole, which would print whole worlds.
    let names = |all: &Snapshot| all.keys().cloned().collect::<Vec<_>>();
    assert_eq!(names(&found), names(expected));
    for (name, what) in expected {
        assert!(&found[name] == what, "{name} differs");
    }
}

pub fn day(number: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(1_790_000_000 + number * 24 * 3600)
}

/// Bytes that no compression makes smaller, the same for the same seed.
pub fn noise(seed: u64, length: usize) -> Vec<u8> {
    let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    let mut bytes = Vec::with_capacity(length + 8);
    while bytes.len() < length {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        bytes.extend_from_slice(&state.wrapping_mul(0x2545_F491_4F6C_DD1D).to_le_bytes());
    }
    bytes.truncate(length);
    bytes
}

/// Every file among the pieces, by its name.
pub fn piece_files(home: &Home) -> BTreeMap<String, PathBuf> {
    let mut found = BTreeMap::new();
    let Ok(folders) = fs::read_dir(home.dir().join("auto").join("pieces")) else {
        return found;
    };
    for folder in folders {
        for entry in fs::read_dir(folder.unwrap().path()).unwrap() {
            let entry = entry.unwrap();
            found.insert(entry.file_name().into_string().unwrap(), entry.path());
        }
    }
    found
}

/// The pieces that a backup uses.
pub fn used_pieces(home: &Home) -> Vec<String> {
    let mut used: Vec<String> = home
        .weigh()
        .unwrap()
        .expect("a list cannot be read")
        .iter()
        .flat_map(|backup| backup.pieces.iter().map(|(piece, _)| piece.to_string()))
        .collect();
    used.sort();
    used.dedup();
    used
}
