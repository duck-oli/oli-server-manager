//! The app as it is in a folder, with its servers and their backups, for the tests
//! of bringing a backup back. Another process can open the same folder again.

#[path = "../on_tokio/mod.rs"]
mod on_tokio;

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use mcsm_core::CoreCtx;
use mcsm_core::backup::Backups;
use mcsm_core::backup::service::Options;
use mcsm_core::catalog::Catalog;
use mcsm_core::http::Http;
use mcsm_core::java::JavaStore;
use mcsm_core::jobs::Jobs;
use mcsm_core::model::ServerConfig;
use mcsm_core::paths::Paths;
use mcsm_core::plans::PlanStore;
use mcsm_core::run::{self, Supervisor};
use mcsm_core::store::Store;
use on_tokio::on_tokio;

/// How long a test waits for what has to happen.
pub const PATIENCE: Duration = Duration::from_secs(30);
/// How long it is waited for what is read behind all else, also on a busy computer.
const LOOKS: Duration = Duration::from_secs(120);

/// What is at each path below a folder: the bytes and the time of a file, nothing
/// of a folder.
pub type Snapshot = BTreeMap<String, Option<(Vec<u8>, SystemTime)>>;

pub struct Place {
    pub paths: Paths,
    pub ctx: CoreCtx,
    pub supervisor: Arc<Supervisor>,
    pub backups: Arc<Backups>,
}

impl Place {
    /// The app in `root`, with what an earlier one may have left there.
    pub fn open(root: &Path, change: impl FnOnce(&mut Options)) -> Place {
        Place::open_with(root, change, Jobs::new())
    }

    /// `open` with the jobs that say where servers come from.
    pub fn open_with(root: &Path, change: impl FnOnce(&mut Options), jobs: Jobs) -> Place {
        let paths = Paths::with_roots(&root.join("home"), &root.join("local"));
        let http = Arc::new(Http::new(&paths).unwrap());
        // No Java is ever asked for.
        let nowhere = "http://127.0.0.1:1";
        let store = Arc::new(Store::open(&paths).unwrap());
        let ctx = CoreCtx {
            paths: paths.clone(),
            contents: mcsm_core::content::Contents::new(
                &paths,
                store.clone(),
                http.clone(),
                mcsm_core::content::modrinth::Modrinth::at(
                    http.clone(),
                    "http://127.0.0.1:1".into(),
                ),
            ),
            store,
            java: Arc::new(JavaStore::new(&paths).with_sources(nowhere, nowhere)),
            catalog: Catalog::open(&paths, http.clone()),
            jobs: Arc::new(jobs),
            layout: Arc::new(mcsm_core::layout::LayoutStore::open(&paths)),
            plans: Arc::new(PlanStore::open(&paths)),
            cores: mcsm_core::cores::Cores::open(&paths),
            reach: mcsm_core::reach::Reach::open(&paths),
            http,
        };
        let options = run::Options {
            stop_limit: PATIENCE,
            free_memory_mb: Arc::new(|| Some(64_000)),
            look_interval: Duration::from_millis(20),
            count_interval: 20 * PATIENCE,
            program_data: None,
            ..run::Options::default()
        };
        let supervisor = on_tokio(|| Supervisor::with_options(ctx.clone(), options));
        let mut options = Options {
            saved_limit: PATIENCE,
            resume_limit: PATIENCE,
            held_limit: Duration::from_millis(200),
            ..Options::default()
        };
        change(&mut options);
        Place {
            backups: Backups::with_options(ctx.clone(), supervisor.clone(), options),
            ctx,
            paths,
            supervisor,
        }
    }

    /// Lists a server, whose folder is returned.
    pub fn add(&self, config: &ServerConfig) -> PathBuf {
        let dir = self.dir(&config.id);
        self.ctx.store.add(&dir, config).unwrap();
        dir
    }

    pub fn dir(&self, id: &str) -> PathBuf {
        self.paths.servers.join(id)
    }

    /// What waits for the contents of a server, as the app writes it down: the
    /// change `name`, which takes out what is at `at`. Where that is written.
    pub fn waits(&self, id: &str, name: &str, kind: &str, at: &str) -> PathBuf {
        let sha512 = "0".repeat(128);
        let steps = format!(
            r#"[{{"kind":"{kind}","title":"x","was":{{"path":"{at}","sha512":"{sha512}"}},"then":null}}]"#
        );
        let next = format!(r#"{{"schema":1,"change":"{name}","steps":{steps}}}"#);
        let file = self.paths.state.join("content");
        fs::create_dir_all(&file).unwrap();
        let file = file.join(format!("{id}.next.json"));
        fs::write(&file, next).unwrap();
        file
    }

    /// Where it is written down what is being put back for a server.
    pub fn record(&self, id: &str) -> PathBuf {
        self.paths
            .state
            .join("restoring")
            .join(format!("{id}.json"))
    }
}

/// Waits until the app has looked at the backup it made. Until then it has the folder of
/// the backups for itself, also once it is gone: to be called before another app opens it.
pub async fn looked_at(backups: &Backups) {
    let looked = tokio::time::timeout(LOOKS, backups.all_looked_at()).await;
    looked.expect("the backups of the setup are still looked at");
}

/// Writes a file with a time that is long past and no other file has.
pub fn write(dir: &Path, at: &str, bytes: &[u8]) {
    static WRITTEN: AtomicU64 = AtomicU64::new(0);
    let path = dir.join(at);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, bytes).unwrap();
    let number = WRITTEN.fetch_add(1, Ordering::Relaxed);
    let time = UNIX_EPOCH + Duration::new(1_700_000_000 + number, 123_456_700);
    let file = fs::OpenOptions::new().write(true).open(&path).unwrap();
    file.set_modified(time).unwrap();
}

/// All that is below `dir`, links not followed.
pub fn all_in(dir: &Path) -> Snapshot {
    let mut found = Snapshot::new();
    let mut left = vec![(dir.to_path_buf(), String::new())];
    while let Some((folder, at)) = left.pop() {
        for entry in fs::read_dir(&folder).unwrap() {
            let entry = entry.unwrap();
            let name = format!("{at}{}", entry.file_name().to_str().unwrap());
            let kind = entry.file_type().unwrap();
            if kind.is_symlink() {
                found.insert(format!("{name} (link)"), None);
            } else if kind.is_dir() {
                left.push((entry.path(), format!("{name}/")));
                found.insert(name, None);
            } else {
                let modified = entry.metadata().unwrap().modified().unwrap();
                found.insert(name, Some((fs::read(entry.path()).unwrap(), modified)));
            }
        }
    }
    found
}

/// What differs between two folders, for a failure that names it and does not
/// print whole worlds.
pub fn differences(now: &Snapshot, expected: &Snapshot) -> Vec<String> {
    let names = now.keys().chain(expected.keys());
    let mut differing: Vec<String> = names
        .filter(|name| now.get(*name) != expected.get(*name))
        .cloned()
        .collect();
    differing.sort();
    differing.dedup();
    differing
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
