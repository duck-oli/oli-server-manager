//! The version and build lists, there at once: a list that comes with the app,
//! over it the copy saved on this PC, and fresh ones read behind the screen.
//!
//! Reading never waits and never touches the network. Each kind, and each mod
//! loader of Arclight, is a list of its own that is renewed and saved on its
//! own, so one publisher that cannot be reached holds up no other.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use futures_util::future::join_all;
use futures_util::stream::{self, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::{OnceCell, watch};

use crate::http::Fetch;
use crate::model::{ArclightLoader, ServerKind};
use crate::paths::Paths;
use crate::provider::{Build, Channel, GameVersion, Provider, default_build, provider};
use crate::store::write_atomic;
use crate::{Error, Result};

/// The lists that come with the app, made by `examples/make_catalog.rs`.
const BUNDLED: &[u8] = include_bytes!("../assets/catalog.json");
/// Of the form a list is saved in. A list saved in another form is not read.
const SCHEMA: u32 = 1;
/// Requests in flight for a source that is asked version by version.
const AT_ONCE: usize = 4;
/// Such a source is asked again for this many of its newest versions, and for
/// those there is no list of. It does not say which of its build lists changed.
const NEWEST: usize = 4;
/// How many builds of a version the bundled list keeps, besides the recommended
/// ones and the one taken when the user chooses none.
const BUNDLED_BUILDS: usize = 20;

type Key = (ServerKind, Option<ArclightLoader>);

const KEYS: [Key; 11] = [
    (ServerKind::Vanilla, None),
    (ServerKind::Paper, None),
    (ServerKind::Purpur, None),
    (ServerKind::Arclight, Some(ArclightLoader::Forge)),
    (ServerKind::Arclight, Some(ArclightLoader::NeoForge)),
    (ServerKind::Arclight, Some(ArclightLoader::Fabric)),
    (ServerKind::Fabric, None),
    (ServerKind::Forge, None),
    (ServerKind::NeoForge, None),
    (ServerKind::Quilt, None),
    (ServerKind::Spigot, None),
];

/// Only Arclight's lists differ by mod loader.
fn key(kind: ServerKind, loader: Option<ArclightLoader>) -> Key {
    (kind, loader.filter(|_| kind == ServerKind::Arclight))
}

/// What a list is called in the bundled file and on disk. `None` for Arclight
/// without a mod loader, which has no list.
fn name(key: Key) -> Option<&'static str> {
    use ArclightLoader as Loader;
    Some(match key {
        (ServerKind::Vanilla, _) => "vanilla",
        (ServerKind::Paper, _) => "paper",
        (ServerKind::Purpur, _) => "purpur",
        (ServerKind::Arclight, Some(Loader::Forge)) => "arclight-forge",
        (ServerKind::Arclight, Some(Loader::NeoForge)) => "arclight-neoforge",
        (ServerKind::Arclight, Some(Loader::Fabric)) => "arclight-fabric",
        (ServerKind::Arclight, None) => return None,
        (ServerKind::Fabric, _) => "fabric",
        (ServerKind::Forge, _) => "forge",
        (ServerKind::NeoForge, _) => "neoforge",
        (ServerKind::Quilt, _) => "quilt",
        (ServerKind::Spigot, _) => "spigot",
    })
}

/// A list as it was last read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cached<T> {
    pub items: Vec<T>,
    pub fetched_at: SystemTime,
}

#[derive(Clone)]
struct Builds {
    /// Shared: every Fabric version has the same builds.
    items: Arc<Vec<Build>>,
    fetched_at: SystemTime,
}

/// One kind's versions and the builds read for them.
#[derive(Clone)]
struct List {
    versions: Vec<GameVersion>,
    /// When the versions were read.
    fetched_at: SystemTime,
    /// By game version.
    builds: HashMap<String, Builds>,
}

pub struct Catalog {
    dir: PathBuf,
    fetch: Arc<dyn Fetch>,
    /// Held only to copy from or into, never while waiting.
    lists: Mutex<HashMap<Key, List>>,
    /// One save at a time, so that an older copy cannot be written last.
    saving: Mutex<()>,
    /// Held while `refresh_all` runs.
    refreshing: tokio::sync::Mutex<()>,
    changed: watch::Sender<u64>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Catalog {
    /// The lists saved on this PC, else those that come with the app; of two
    /// the newer. Asks no one.
    pub fn open(paths: &Paths, fetch: Arc<dyn Fetch>) -> Arc<Catalog> {
        let dir = paths.cache.join("catalog");
        let mut bundled: HashMap<String, Value> =
            serde_json::from_slice(BUNDLED).unwrap_or_default();
        let lists = KEYS
            .into_iter()
            .filter_map(|key| {
                let name = name(key)?;
                let shipped = bundled.remove(name).and_then(decode);
                let list = match (read(&dir, name), shipped) {
                    (Some(saved), Some(shipped)) => merge(saved, shipped),
                    (saved, shipped) => saved.or(shipped)?,
                };
                Some((key, list))
            })
            .collect();
        Arc::new(Catalog {
            dir,
            fetch,
            lists: Mutex::new(lists),
            saving: Mutex::new(()),
            refreshing: tokio::sync::Mutex::new(()),
            changed: watch::Sender::new(0),
        })
    }

    /// Newest first. Empty, and from the start of 1970, when there is no list.
    pub fn versions(
        &self,
        kind: ServerKind,
        loader: Option<ArclightLoader>,
    ) -> Cached<GameVersion> {
        match lock(&self.lists).get(&key(kind, loader)) {
            Some(list) => Cached {
                items: list.versions.clone(),
                fetched_at: list.fetched_at,
            },
            None => Cached {
                items: Vec::new(),
                fetched_at: UNIX_EPOCH,
            },
        }
    }

    /// Newest first. `None`: the builds of this version were never read.
    pub fn builds(
        &self,
        kind: ServerKind,
        loader: Option<ArclightLoader>,
        game: &str,
    ) -> Option<Cached<Build>> {
        let lists = lock(&self.lists);
        let builds = lists.get(&key(kind, loader))?.builds.get(game)?;
        Some(Cached {
            items: builds.items.to_vec(),
            fetched_at: builds.fetched_at,
        })
    }

    /// Reads one version's builds from its source.
    pub async fn refresh_builds(
        &self,
        kind: ServerKind,
        loader: Option<ArclightLoader>,
        game: &str,
    ) -> Result<()> {
        let at = SystemTime::now();
        let builds = provider(kind, loader)
            .builds(self.fetch.as_ref(), game)
            .await?;
        let key = key(kind, loader);
        if let Some(list) = lock(&self.lists).get_mut(&key) {
            let builds = Builds {
                items: Arc::new(builds),
                fetched_at: at,
            };
            list.builds.insert(game.to_string(), builds);
        }
        self.save(key);
        Ok(())
    }

    /// Renews every list, side by side. A list whose source fails or says
    /// nothing stays as it is. While one call runs, another asks nothing and
    /// returns when that one is done.
    pub async fn refresh_all(&self) {
        let Ok(_running) = self.refreshing.try_lock() else {
            let _ = self.refreshing.lock().await;
            return;
        };
        let once = Once::new(self.fetch.as_ref());
        join_all(KEYS.map(|key| self.refresh_list(&once, key))).await;
    }

    /// Bumps after every update.
    pub fn changed(&self) -> watch::Receiver<u64> {
        self.changed.subscribe()
    }

    async fn refresh_list(&self, f: &dyn Fetch, key: Key) {
        let started = SystemTime::now();
        let known: HashSet<String> = lock(&self.lists)
            .get(&key)
            .map(|list| list.builds.keys().cloned().collect())
            .unwrap_or_default();
        let kind = name(key).unwrap_or_default();
        match read_source(f, key, &known).await {
            Ok(fresh) => {
                if let Some(error) = fresh.failed {
                    tracing::warn!(kind, %error, "cannot read all build lists");
                }
                self.apply(key, fresh.versions, fresh.builds, started);
            }
            Err(error) => tracing::warn!(kind, %error, "cannot read the version list"),
        }
    }

    /// Takes over what a refresh that began at `at` read.
    fn apply(
        &self,
        key: Key,
        versions: Vec<GameVersion>,
        builds: HashMap<String, Vec<Build>>,
        at: SystemTime,
    ) {
        {
            let mut lists = lock(&self.lists);
            let list = lists.entry(key).or_insert_with(|| List {
                versions: Vec::new(),
                fetched_at: at,
                builds: HashMap::new(),
            });
            list.versions = versions;
            list.fetched_at = at;
            let now = SystemTime::now();
            let mut last: Option<Arc<Vec<Build>>> = None;
            for (game, items) in builds {
                // A list `refresh_builds` read after this refresh began is the
                // newer one. A time still to come is a clock that was wrong.
                let newer = list
                    .builds
                    .get(&game)
                    .is_some_and(|old| old.fetched_at > at && old.fetched_at <= now);
                if items.is_empty() || newer {
                    continue;
                }
                let items = match &last {
                    Some(same) if **same == items => same.clone(),
                    _ => Arc::new(items),
                };
                last = Some(items.clone());
                let builds = Builds {
                    items,
                    fetched_at: at,
                };
                list.builds.insert(game, builds);
            }
            let listed: HashSet<&str> = list.versions.iter().map(|v| v.id.as_str()).collect();
            list.builds.retain(|game, _| listed.contains(game.as_str()));
        }
        self.save(key);
    }

    /// Writes a list to disk and tells whoever watches. A list that cannot be
    /// written is still shown until the app closes.
    fn save(&self, key: Key) {
        let Some(name) = name(key) else { return };
        {
            let _saving = lock(&self.saving);
            let saved = lock(&self.lists).get(&key).map(encode);
            if let Some(saved) = saved
                && let Err(error) = write(&self.dir, name, &saved)
            {
                // The kind of failure only: the path holds the user's name.
                let reason = match &error {
                    Error::Io { source, .. } => Some(source.kind()),
                    _ => None,
                };
                tracing::warn!(kind = name, ?reason, "cannot save a version list");
            }
        }
        self.changed.send_modify(|count| *count += 1);
    }
}

/// What one kind's source says now.
struct Fresh {
    /// Never empty.
    versions: Vec<GameVersion>,
    /// Those that could be read.
    builds: HashMap<String, Vec<Build>>,
    /// The first build list that could not be read.
    failed: Option<Error>,
}

/// Reads a kind's source. `known` are the versions there is a build list of,
/// which matters only for a source that is asked version by version.
async fn read_source(f: &dyn Fetch, key: Key, known: &HashSet<String>) -> Result<Fresh> {
    let provider = provider(key.0, key.1);
    let versions = provider.versions(f).await?;
    if versions.is_empty() {
        return Err(Error::BadAnswer {
            url: name(key).unwrap_or_default().to_string(),
            reason: "no versions".to_string(),
        });
    }
    let (builds, failed) = match provider.all_builds(f).await {
        Ok(Some(builds)) => (builds, None),
        Ok(None) => each_version(f, provider.as_ref(), &versions, known).await,
        Err(error) => (HashMap::new(), Some(error)),
    };
    Ok(Fresh {
        versions,
        builds,
        failed,
    })
}

/// Asks version by version, `AT_ONCE` at a time, for the newest versions and
/// those that are not `known`.
async fn each_version(
    f: &dyn Fetch,
    provider: &dyn Provider,
    versions: &[GameVersion],
    known: &HashSet<String>,
) -> (HashMap<String, Vec<Build>>, Option<Error>) {
    // Collected first: a lazy iterator of borrowing closures held across an
    // await keeps the future from being `Send`.
    let wanted: Vec<String> = versions
        .iter()
        .enumerate()
        .filter(|(index, version)| *index < NEWEST || !known.contains(&version.id))
        .map(|(_, version)| version.id.clone())
        .collect();
    let asked: Vec<_> = wanted
        .into_iter()
        .map(|game| async move {
            let builds = provider.builds(f, &game).await;
            (game, builds)
        })
        .collect();
    let answers: Vec<_> = stream::iter(asked)
        .buffer_unordered(AT_ONCE)
        .collect()
        .await;
    let mut all = HashMap::new();
    let mut failed = None;
    for (game, builds) in answers {
        match builds {
            Ok(builds) => {
                all.insert(game, builds);
            }
            // Nothing to install is an answer, not a failure.
            Err(Error::NoBuild(_)) => {}
            Err(error) => {
                failed.get_or_insert(error);
            }
        }
    }
    (all, failed)
}

/// Asks each address once, however many lists are made from it.
struct Once<'a> {
    fetch: &'a dyn Fetch,
    answers: Mutex<HashMap<String, Arc<OnceCell<Vec<u8>>>>>,
}

impl<'a> Once<'a> {
    fn new(fetch: &'a dyn Fetch) -> Once<'a> {
        Once {
            fetch,
            answers: Mutex::default(),
        }
    }
}

#[async_trait]
impl Fetch for Once<'_> {
    async fn get(&self, url: &str) -> Result<Vec<u8>> {
        let cell = lock(&self.answers)
            .entry(url.to_string())
            .or_default()
            .clone();
        cell.get_or_try_init(|| self.fetch.get(url)).await.cloned()
    }

    async fn post_json(&self, url: &str, body: &Value) -> Result<Vec<u8>> {
        self.fetch.post_json(url, body).await
    }
}

// How a list is saved, on disk and in the bundled file.

/// A list: `[id, stable]` versions, the build lists each once, and for every
/// game version which of them it has and when that was read. Times are seconds
/// since 1970.
#[derive(Serialize, Deserialize)]
struct Saved {
    schema: u32,
    fetched_at: u64,
    versions: Vec<(String, bool)>,
    /// `[id, flags]` builds.
    lists: Vec<Vec<(String, u8)>>,
    builds: BTreeMap<String, (usize, u64)>,
}

/// The flags of a saved build.
const TEST: u8 = 1;
const RECOMMENDED: u8 = 2;

fn seconds(time: SystemTime) -> u64 {
    time.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

fn time(seconds: u64) -> Option<SystemTime> {
    UNIX_EPOCH.checked_add(Duration::from_secs(seconds))
}

fn encode(list: &List) -> Saved {
    let mut builds: Vec<(&String, &Builds)> = list.builds.iter().collect();
    builds.sort_by_key(|(game, _)| game.as_str());
    let mut lists: Vec<Vec<(String, u8)>> = Vec::new();
    let mut index: HashMap<Vec<(String, u8)>, usize> = HashMap::new();
    let builds = builds
        .into_iter()
        .map(|(game, builds)| {
            let items: Vec<(String, u8)> = builds
                .items
                .iter()
                .map(|b| {
                    let test = if b.channel == Channel::Test { TEST } else { 0 };
                    let recommended = if b.recommended { RECOMMENDED } else { 0 };
                    (b.id.clone(), test | recommended)
                })
                .collect();
            let at = *index.entry(items.clone()).or_insert_with(|| {
                lists.push(items);
                lists.len() - 1
            });
            (game.clone(), (at, seconds(builds.fetched_at)))
        })
        .collect();
    Saved {
        schema: SCHEMA,
        fetched_at: seconds(list.fetched_at),
        versions: list
            .versions
            .iter()
            .map(|v| (v.id.clone(), v.stable))
            .collect(),
        lists,
        builds,
    }
}

/// `None` for another form, or for what no saved list holds.
fn decode(value: Value) -> Option<List> {
    let saved: Saved = serde_json::from_value(value).ok()?;
    if saved.schema != SCHEMA || saved.versions.is_empty() {
        return None;
    }
    let lists = saved
        .lists
        .into_iter()
        .map(|list| {
            if list.is_empty() {
                return None;
            }
            let builds = list.into_iter().map(|(id, flags)| {
                (!id.is_empty() && flags <= TEST | RECOMMENDED).then_some(Build {
                    id,
                    channel: if flags & TEST == 0 {
                        Channel::Stable
                    } else {
                        Channel::Test
                    },
                    recommended: flags & RECOMMENDED != 0,
                })
            });
            builds.collect::<Option<Vec<Build>>>().map(Arc::new)
        })
        .collect::<Option<Vec<_>>>()?;
    let builds = saved
        .builds
        .into_iter()
        .map(|(game, (index, fetched_at))| {
            let builds = Builds {
                items: lists.get(index)?.clone(),
                fetched_at: time(fetched_at)?,
            };
            Some((game, builds))
        })
        .collect::<Option<HashMap<_, _>>>()?;
    let versions = saved
        .versions
        .into_iter()
        .map(|(id, stable)| (!id.is_empty()).then_some(GameVersion { id, stable }))
        .collect::<Option<Vec<_>>>()?;
    Some(List {
        versions,
        fetched_at: time(saved.fetched_at)?,
        builds,
    })
}

/// The newer of the saved and the bundled list, by when its versions were
/// read. A build list of the other one that is newer still, or that the newer
/// lacks, is kept.
fn merge(saved: List, shipped: List) -> List {
    let (mut newer, older) = if saved.fetched_at >= shipped.fetched_at {
        (saved, shipped)
    } else {
        (shipped, saved)
    };
    for version in &newer.versions {
        if let Some(other) = older.builds.get(&version.id) {
            let kept = newer
                .builds
                .get(&version.id)
                .is_some_and(|own| own.fetched_at >= other.fetched_at);
            if !kept {
                newer.builds.insert(version.id.clone(), other.clone());
            }
        }
    }
    newer
}

fn file(dir: &Path, name: &str) -> PathBuf {
    dir.join(format!("{name}.json"))
}

/// The saved copy of a list. `None` when there is none that can be used.
fn read(dir: &Path, name: &str) -> Option<List> {
    let bytes = std::fs::read(file(dir, name)).ok()?;
    let list = serde_json::from_slice(&bytes).ok().and_then(decode);
    if list.is_none() {
        tracing::warn!(kind = name, "a saved version list cannot be used");
    }
    list
}

fn write(dir: &Path, name: &str, saved: &Saved) -> Result<()> {
    let path = file(dir, name);
    let bytes = serde_json::to_vec(saved).map_err(|source| Error::Json {
        path: path.clone(),
        source,
    })?;
    std::fs::create_dir_all(dir).map_err(|source| Error::Io {
        path: dir.to_path_buf(),
        source,
    })?;
    write_atomic(&path, &bytes)
}

/// The newest builds, the recommended ones, and the one taken when the user
/// chooses none.
fn trimmed(builds: Vec<Build>) -> Vec<Build> {
    if builds.is_empty() {
        return builds;
    }
    let taken = default_build(&builds).id.clone();
    builds
        .into_iter()
        .enumerate()
        .filter(|(index, b)| *index < BUNDLED_BUILDS || b.recommended || b.id == taken)
        .map(|(_, b)| b)
        .collect()
}

/// The bytes of the bundled file, read from every source. All of them or
/// nothing: a list missing here would be missing from a first launch offline.
pub async fn bundle(fetch: &dyn Fetch) -> Result<Vec<u8>> {
    let once = Once::new(fetch);
    let mut lists = BTreeMap::new();
    for key in KEYS {
        let Some(name) = name(key) else { continue };
        let at = SystemTime::now();
        let fresh = read_source(&once, key, &HashSet::new()).await?;
        if let Some(error) = fresh.failed {
            return Err(error);
        }
        let builds = fresh.builds.into_iter().map(|(game, builds)| {
            let builds = Builds {
                items: Arc::new(trimmed(builds)),
                fetched_at: at,
            };
            (game, builds)
        });
        let list = List {
            builds: builds.collect(),
            versions: fresh.versions,
            fetched_at: at,
        };
        lists.insert(name, encode(&list));
    }
    serde_json::to_vec(&lists).map_err(|source| Error::Json {
        path: PathBuf::from("catalog.json"),
        source,
    })
}
