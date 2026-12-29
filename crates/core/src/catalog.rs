//! The version and build lists, there at once: a list that comes with the app,
//! over it the copy saved on this PC, and fresh ones read behind the screen.
//!
//! Reading never waits and never touches the network. Each kind, and each mod
//! loader of Arclight, is a list of its own that is renewed and saved on its
//! own, so one publisher that cannot be reached holds up no other.
//!
//! A source mostly says what it said the last time. Then nobody is told and the
//! list is not written again: only when it was asked is noted, for all lists in
//! one small file, as the next start decides by that between a saved list and
//! the one that comes with the app.

use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use futures_util::future::join_all;
use futures_util::stream::{self, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio::sync::{OnceCell, watch};

use crate::http::{Fetch, hex};
use crate::model::{ArclightLoader, ServerKind};
use crate::paths::Paths;
use crate::places::Kind;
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
    /// Shared: every Fabric version has the same builds. Empty when the source
    /// answered that nothing can be installed.
    items: Arc<Vec<Build>>,
    fetched_at: SystemTime,
    /// The number of the request it came by; a later request has a higher one.
    /// 0 when read from a file.
    order: u64,
}

/// One kind's versions and the builds read for them.
#[derive(Clone)]
struct List {
    versions: Vec<GameVersion>,
    /// When the versions were read.
    fetched_at: SystemTime,
    /// As `Builds::order`, for the versions.
    order: u64,
    /// By game version.
    builds: HashMap<String, Builds>,
}

impl List {
    /// Takes over one version's builds, unless a later request brought those it
    /// has, or a version list without that version: the only way an answer gets
    /// into a list. `None` if they are not taken, and else whether they are
    /// other builds than it had.
    fn take(
        &mut self,
        game: String,
        items: Arc<Vec<Build>>,
        order: u64,
        at: SystemTime,
    ) -> Option<bool> {
        let overtaken = self.builds.get(&game).is_some_and(|old| old.order > order);
        let dropped = self.order > order && !self.versions.iter().any(|v| v.id == game);
        if overtaken || dropped {
            return None;
        }
        let old = self.builds.get(&game);
        let is_new = old.is_none_or(|old| old.items != items);
        let builds = Builds {
            items,
            fetched_at: at,
            order,
        };
        self.builds.insert(game, builds);
        Some(is_new)
    }

    /// Whether both have the same versions and builds, whenever they were read.
    fn says_the_same(&self, other: &List) -> bool {
        let same = |(game, builds): (&String, &Builds)| {
            let other = other.builds.get(game);
            other.is_some_and(|other| other.items == builds.items)
        };
        self.versions == other.versions
            && self.builds.len() == other.builds.len()
            && self.builds.iter().all(same)
    }

    /// It was asked for at these times, if they are later than its own and it
    /// holds what it said then. A date never counts for other contents: a list
    /// that was written since, at whatever time the clock had then, has its own.
    fn was_asked(&mut self, asked: &AskedList) {
        if asked.of != contents_of(self) {
            return;
        }
        let later = |own: &mut SystemTime, seconds: u64| {
            if let Some(asked) = time(seconds) {
                *own = (*own).max(asked);
            }
        };
        later(&mut self.fetched_at, asked.at);
        for (game, at) in &asked.builds {
            if let Some(builds) = self.builds.get_mut(game) {
                later(&mut builds.fetched_at, *at);
            }
        }
    }
}

/// Writes one list to disk.
type Writer = Arc<dyn Fn(&str, &List) -> Result<()> + Send + Sync>;
/// Writes when the lists were asked for to disk.
type AskedWriter = Arc<dyn Fn(&Asked) -> Result<()> + Send + Sync>;

pub struct Catalog {
    fetch: Arc<dyn Fetch>,
    /// Held only to copy from or into, never while waiting.
    lists: Mutex<HashMap<Key, List>>,
    /// Numbers the requests in the order they start.
    requests: AtomicU64,
    /// Whether what is read is still written to the disk.
    keeps: Arc<AtomicBool>,
    /// Tests replace it.
    write: Writer,
    write_asked: AskedWriter,
    /// The lists whose file is not known to hold what they hold: changed since,
    /// or not written when it was tried. Only these are written.
    unsaved: Arc<Mutex<HashSet<Key>>>,
    /// Held by the one write in progress.
    saving: Arc<tokio::sync::Mutex<()>>,
    /// Held while `refresh_all` runs.
    refreshing: tokio::sync::Mutex<()>,
    changed: watch::Sender<u64>,
}

/// The number of the request about to start.
fn next(requests: &AtomicU64) -> u64 {
    requests.fetch_add(1, Ordering::SeqCst) + 1
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Catalog {
    /// The lists saved on this PC and those that come with the app. Of a saved
    /// and a bundled list the newer one counts, because after an app update the
    /// bundled list knows versions the old copy does not; a build list only the
    /// other one has, or has newer, is kept. Asks no one.
    pub fn open(paths: &Paths, fetch: Arc<dyn Fetch>) -> Arc<Catalog> {
        let dir = paths.cache.join("catalog");
        let mut bundled: HashMap<String, Value> =
            serde_json::from_slice(BUNDLED).unwrap_or_default();
        let asked = read_asked(&dir);
        let mut unsaved = HashSet::new();
        let lists = KEYS
            .into_iter()
            .filter_map(|key| {
                let name = name(key)?;
                let shipped = bundled.remove(name).and_then(decode);
                let mut saved = read(&dir, name);
                if let (Some(saved), Some(asked)) = (&mut saved, asked.lists.get(name)) {
                    saved.was_asked(asked);
                }
                let on_disk = saved.clone();
                let list = match (saved, shipped) {
                    (Some(saved), Some(shipped)) => merge(saved, shipped),
                    (saved, shipped) => saved.or(shipped)?,
                };
                // What comes with the app is in no file yet.
                if on_disk.is_none_or(|on_disk| !on_disk.says_the_same(&list)) {
                    unsaved.insert(key);
                }
                Some((key, list))
            })
            .collect();
        let keeps = Arc::new(AtomicBool::new(true));
        let (kept, present, to) = (keeps.clone(), paths.clone(), dir.clone());
        let write: Writer = Arc::new(move |name: &str, list: &List| {
            // Not made anew where the user's drive was, nor behind one who moves it.
            if kept.load(Ordering::SeqCst) {
                present.kind_present(Kind::Cache)?;
                write_list(&to, name, list)?;
            }
            Ok(())
        });
        let (kept, paths) = (keeps.clone(), paths.clone());
        let write_asked: AskedWriter = Arc::new(move |asked: &Asked| {
            if kept.load(Ordering::SeqCst) {
                paths.kind_present(Kind::Cache)?;
                write_asked(&dir, asked)?;
            }
            Ok(())
        });
        Arc::new(Catalog {
            fetch,
            lists: Mutex::new(lists),
            requests: AtomicU64::new(0),
            keeps,
            write,
            write_asked,
            unsaved: Arc::new(Mutex::new(unsaved)),
            saving: Arc::default(),
            refreshing: tokio::sync::Mutex::new(()),
            changed: watch::Sender::new(0),
        })
    }

    /// Whether what is read from now on goes to the disk: not while its folder is
    /// being moved.
    pub fn keep_on_disk(&self, keep: bool) {
        self.keeps.store(keep, Ordering::SeqCst);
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

    /// Newest first. Empty when the source answered that nothing can be
    /// installed, which `default_build` does not take. `None`: the builds of
    /// this version were never read.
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

    /// Reads one version's builds from its source and returns once they are
    /// saved. `Error::NoBuild` empties the list; any other error leaves it.
    /// An answer to a request that a later one has overtaken changes nothing.
    pub async fn refresh_builds(
        &self,
        kind: ServerKind,
        loader: Option<ArclightLoader>,
        game: &str,
    ) -> Result<()> {
        let order = next(&self.requests);
        let at = SystemTime::now();
        let source = provider(kind, loader);
        let (builds, answer) = match source.builds(self.fetch.as_ref(), game).await {
            Ok(builds) => (builds, Ok(())),
            Err(error @ Error::NoBuild(_)) => (Vec::new(), Err(error)),
            Err(error) => return Err(error),
        };
        let key = key(kind, loader);
        let taken = lock(&self.lists)
            .get_mut(&key)
            .and_then(|list| list.take(game.to_string(), Arc::new(builds), order, at));
        match taken {
            Some(true) => self.publish(key).await,
            // The same as before: only when it was asked is new.
            Some(false) if !self.save_if_unsaved(key).await => self.save_asked().await,
            _ => {}
        }
        answer
    }

    /// Renews every list, side by side, and returns once they are saved. A list
    /// whose source fails or says nothing stays as it is. Each address is asked
    /// once, whether it answers or not. While one call runs, another asks
    /// nothing and returns when that one is done.
    pub async fn refresh_all(&self) {
        let Ok(_running) = self.refreshing.try_lock() else {
            let _ = self.refreshing.lock().await;
            return;
        };
        let once = Once::new(self.fetch.as_ref());
        let order = next(&self.requests);
        let asked = join_all(KEYS.map(|key| self.refresh_list(&once, key, order))).await;
        if asked.contains(&true) {
            self.save_asked().await;
        }
    }

    /// Bumps whenever a list holds other versions or builds than before. That it
    /// was asked again and said the same is nothing new.
    pub fn changed(&self) -> watch::Receiver<u64> {
        self.changed.subscribe()
    }

    /// Whether the source said what the list holds already, so that only the
    /// time it was asked at is new and still to be saved.
    async fn refresh_list(&self, f: &dyn Fetch, key: Key, order: u64) -> bool {
        let started = SystemTime::now();
        let known: HashSet<String> = lock(&self.lists)
            .get(&key)
            .map(|list| list.builds.keys().cloned().collect())
            .unwrap_or_default();
        let kind = name(key).unwrap_or_default();
        match read_source(f, key, &known, &self.requests, order).await {
            Ok(mut fresh) => {
                if let Some(error) = fresh.failed.take() {
                    tracing::warn!(kind, error = error.kind(), "cannot read all build lists");
                }
                if self.apply(key, fresh, order, started) {
                    self.publish(key).await;
                    return false;
                }
                !self.save_if_unsaved(key).await
            }
            Err(error) => {
                tracing::warn!(kind, error = error.kind(), "cannot read the version list");
                false
            }
        }
    }

    /// Takes over what a refresh read that began at `at` as request `order`.
    /// Returns whether the list holds other versions or builds by that.
    fn apply(&self, key: Key, fresh: Fresh, order: u64, at: SystemTime) -> bool {
        let mut lists = lock(&self.lists);
        let list = lists.entry(key).or_insert_with(|| List {
            versions: Vec::new(),
            fetched_at: at,
            order,
            builds: HashMap::new(),
        });
        let mut is_new = false;
        let mut last: Option<Arc<Vec<Build>>> = None;
        for (game, (order, items)) in fresh.builds {
            let items = if fresh.newest_only && !items.is_empty() {
                let known = list.builds.get(&game).map(|old| old.items.as_slice());
                joined(items, known.unwrap_or_default())
            } else {
                items
            };
            let items = match &last {
                Some(same) if **same == items => same.clone(),
                _ => Arc::new(items),
            };
            last = Some(items.clone());
            is_new |= list.take(game, items, order, at) == Some(true);
        }
        if list.order > order {
            return is_new;
        }
        is_new |= list.versions != fresh.versions;
        list.versions = fresh.versions;
        list.fetched_at = at;
        list.order = order;
        let listed: HashSet<&str> = list.versions.iter().map(|v| v.id.as_str()).collect();
        let before = list.builds.len();
        // What a later request brought is not for this older list to drop.
        list.builds
            .retain(|game, builds| listed.contains(game.as_str()) || builds.order > order);
        is_new | (list.builds.len() != before)
    }

    /// Tells whoever watches that a list holds something else, then writes it
    /// to disk on a blocking thread. A list that cannot be written is still
    /// shown until the app closes, and written the next time it is asked for.
    async fn publish(&self, key: Key) {
        lock(&self.unsaved).insert(key);
        self.changed.send_modify(|count| *count += 1);
        self.save(key).await;
    }

    /// Writes a list whose file does not hold it, as after a write that failed.
    /// `false` if there is nothing to write.
    async fn save_if_unsaved(&self, key: Key) -> bool {
        let unsaved = lock(&self.unsaved).contains(&key);
        if unsaved {
            self.save(key).await;
        }
        unsaved
    }

    async fn save(&self, key: Key) {
        let Some(name) = name(key) else { return };
        // The write holds the turn, and goes on even if this call is dropped.
        // The copy is taken in turn, so what is written last was copied last.
        let turn = self.saving.clone().lock_owned().await;
        let Some(list) = lock(&self.lists).get(&key).cloned() else {
            return;
        };
        // Whoever changes it from here on says so again. One that is not to
        // be written now stays to be.
        let unsaved = self.unsaved.clone();
        if self.keeps.load(Ordering::SeqCst) {
            lock(&unsaved).remove(&key);
        }
        let write = self.write.clone();
        let written = tokio::task::spawn_blocking(move || {
            let _turn = turn;
            let written = write(name, &list);
            if written.is_err() {
                lock(&unsaved).insert(key);
            }
            written
        })
        .await;
        let reason = match written {
            Ok(Ok(())) => return,
            // The kind of failure only: the path holds the user's name.
            Ok(Err(Error::Io { source, .. })) => Some(source.kind()),
            _ => None,
        };
        tracing::warn!(kind = name, ?reason, "cannot save a version list");
    }

    /// Writes when the lists were asked for, in turn with the lists themselves.
    /// Of a list whose file does not hold it nothing is said: the times are
    /// of what the list holds now.
    async fn save_asked(&self) {
        let turn = self.saving.clone().lock_owned().await;
        let asked = {
            let lists = lock(&self.lists);
            let unsaved = lock(&self.unsaved);
            let saved = lists.iter().filter(|(key, _)| !unsaved.contains(key));
            Asked {
                schema: SCHEMA,
                lists: saved
                    .filter_map(|(key, list)| Some((name(*key)?.to_string(), AskedList::of(list))))
                    .collect(),
            }
        };
        let write = self.write_asked.clone();
        let written = tokio::task::spawn_blocking(move || {
            let _turn = turn;
            write(&asked)
        })
        .await;
        if !matches!(written, Ok(Ok(()))) {
            // It is known until the app closes, and written the next time.
            tracing::warn!("cannot save when the version lists were asked for");
        }
    }
}

/// The number of a build that is numbered, as Paper's are.
fn number(build: &Build) -> Option<u64> {
    let digits = build.id.bytes().all(|b| b.is_ascii_digit());
    build.id.parse().ok().filter(|_| digits)
}

/// `fresh`, which holds only the newest builds, and the known ones numbered
/// below all of them: newest first, each id once, the fresh entry winning.
fn joined(mut fresh: Vec<Build>, known: &[Build]) -> Vec<Build> {
    let oldest = fresh.iter().filter_map(number).min();
    // A known build without a number cannot be placed, and is left out.
    let older = known
        .iter()
        .filter(|b| number(b).is_some_and(|n| oldest.is_some_and(|oldest| n < oldest)));
    fresh.extend(older.cloned());
    // The fresh ones are in front, so theirs is the entry that stays.
    let mut listed = HashSet::new();
    fresh.retain(|b| listed.insert(b.id.clone()));
    fresh.sort_by_key(|b| Reverse(number(b)));
    fresh
}

/// What one kind's source says now.
struct Fresh {
    /// Never empty.
    versions: Vec<GameVersion>,
    /// Those that could be read, each with the number of its request.
    builds: HashMap<String, (u64, Vec<Build>)>,
    /// Whether the build lists leave out older builds.
    newest_only: bool,
    /// The first build list that could not be read.
    failed: Option<Error>,
}

/// Reads a kind's source as request `order`; requests it has to make version
/// by version are numbered from `requests`. `known` are the versions there is a
/// build list of, which matters only for such a source.
async fn read_source(
    f: &dyn Fetch,
    key: Key,
    known: &HashSet<String>,
    requests: &AtomicU64,
    order: u64,
) -> Result<Fresh> {
    let provider = provider(key.0, key.1);
    let versions = provider.versions(f).await?;
    if versions.is_empty() {
        return Err(Error::BadAnswer {
            url: name(key).unwrap_or_default().to_string(),
            reason: "no versions".to_string(),
        });
    }
    let (builds, failed) = match provider.all_builds(f).await {
        Ok(Some(all)) => {
            let all = all.into_iter().map(|(game, items)| (game, (order, items)));
            (all.collect(), None)
        }
        Ok(None) => each_version(f, provider.as_ref(), &versions, known, requests).await,
        Err(error) => (HashMap::new(), Some(error)),
    };
    Ok(Fresh {
        versions,
        builds,
        newest_only: provider.all_builds_newest_only(),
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
    requests: &AtomicU64,
) -> (HashMap<String, (u64, Vec<Build>)>, Option<Error>) {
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
            let order = next(requests);
            let builds = provider.builds(f, &game).await;
            (game, order, builds)
        })
        .collect();
    let answers: Vec<_> = stream::iter(asked)
        .buffer_unordered(AT_ONCE)
        .collect()
        .await;
    let mut all = HashMap::new();
    let mut failed = None;
    for (game, order, builds) in answers {
        match builds {
            Ok(builds) => {
                all.insert(game, (order, builds));
            }
            // Nothing to install is an answer, not a failure.
            Err(Error::NoBuild(_)) => {
                all.insert(game, (order, Vec::new()));
            }
            Err(error) => {
                failed.get_or_insert(error);
            }
        }
    }
    (all, failed)
}

/// What one address answered, or how asking it failed, once that is known.
type Answer = Arc<OnceCell<Result<Vec<u8>>>>;

/// Asks each address once, however many lists are made from it, and gives
/// everyone who asks the same answer or failure.
struct Once<'a> {
    fetch: &'a dyn Fetch,
    answers: Mutex<HashMap<String, Answer>>,
}

impl<'a> Once<'a> {
    fn new(fetch: &'a dyn Fetch) -> Once<'a> {
        Once {
            fetch,
            answers: Mutex::default(),
        }
    }
}

/// The same failure once more, for the next who asked.
fn again(error: &Error) -> Error {
    match error {
        Error::HttpStatus(status) => Error::HttpStatus(*status),
        Error::Request(reason) => Error::Request(reason.clone()),
        // A request has no other way to fail.
        _ => Error::Offline,
    }
}

#[async_trait]
impl Fetch for Once<'_> {
    async fn get(&self, url: &str) -> Result<Vec<u8>> {
        let cell = lock(&self.answers)
            .entry(url.to_string())
            .or_default()
            .clone();
        match cell.get_or_init(|| self.fetch.get(url)).await {
            Ok(body) => Ok(body.clone()),
            Err(error) => Err(again(error)),
        }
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
                order: 0,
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
        order: 0,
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

/// When lists were asked for and said what their files hold, where that is later
/// than the files say. Times are seconds since 1970.
#[derive(Serialize, Deserialize, Default)]
struct Asked {
    schema: u32,
    /// By the name of the list.
    lists: BTreeMap<String, AskedList>,
}

#[derive(Serialize, Deserialize)]
struct AskedList {
    /// What the list held when it was asked: `contents_of` it.
    #[serde(default)]
    of: String,
    at: u64,
    /// By game version.
    builds: BTreeMap<String, u64>,
}

/// What tells the versions and builds of one list from those of another,
/// whenever they were read.
fn contents_of(list: &List) -> String {
    let mut saved = encode(list);
    saved.fetched_at = 0;
    saved.builds.values_mut().for_each(|(_, at)| *at = 0);
    hex(&Sha256::digest(
        serde_json::to_vec(&saved).unwrap_or_default(),
    ))
}

impl AskedList {
    fn of(list: &List) -> AskedList {
        let builds = list.builds.iter();
        AskedList {
            of: contents_of(list),
            at: seconds(list.fetched_at),
            builds: builds
                .map(|(game, builds)| (game.clone(), seconds(builds.fetched_at)))
                .collect(),
        }
    }
}

/// Beside the lists, and named like none of them.
const ASKED_FILE: &str = "asked.json";

/// Nothing if there is none that can be used: then the files of the lists say it.
fn read_asked(dir: &Path) -> Asked {
    let asked = std::fs::read(dir.join(ASKED_FILE)).ok();
    let asked: Option<Asked> = asked.and_then(|bytes| serde_json::from_slice(&bytes).ok());
    asked
        .filter(|asked| asked.schema == SCHEMA)
        .unwrap_or_default()
}

fn write_asked(dir: &Path, asked: &Asked) -> Result<()> {
    let path = dir.join(ASKED_FILE);
    let bytes = serde_json::to_vec(asked).map_err(|source| Error::Json {
        path: path.clone(),
        source,
    })?;
    std::fs::create_dir_all(dir).map_err(|source| Error::Io {
        path: dir.to_path_buf(),
        source,
    })?;
    write_atomic(&path, &bytes)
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

fn write_list(dir: &Path, name: &str, list: &List) -> Result<()> {
    let path = file(dir, name);
    let bytes = serde_json::to_vec(&encode(list)).map_err(|source| Error::Json {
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

/// The versions a first launch puts before the user: the newest one and the
/// newest stable one.
fn offered_first(versions: &[GameVersion]) -> impl Iterator<Item = &GameVersion> {
    let stable = versions.iter().find(|v| v.stable);
    versions.first().into_iter().chain(stable)
}

/// Whether `bytes` can be the bundled file: every list is there, and the
/// versions a first launch offers have a build.
pub fn check(bytes: &[u8]) -> Result<()> {
    let mut lists: HashMap<String, Value> = serde_json::from_slice(bytes).unwrap_or_default();
    for key in KEYS {
        let Some(kind) = name(key) else { continue };
        let refuse = |reason: String| Error::BadBundle { kind, reason };
        let list = lists
            .remove(kind)
            .and_then(decode)
            .ok_or_else(|| refuse("no list".to_string()))?;
        let without = offered_first(&list.versions)
            .find(|v| list.builds.get(&v.id).is_none_or(|b| b.items.is_empty()));
        if let Some(version) = without {
            return Err(refuse(format!("no build for {}", version.id)));
        }
    }
    Ok(())
}

/// The bundled file, and what was left out of it.
#[derive(Debug)]
pub struct Bundle {
    pub bytes: Vec<u8>,
    /// Kind and version of those that had only just come out, without a build.
    pub left_out: Vec<(&'static str, String)>,
}

/// Makes the bundled file from every source. All of it or nothing: a list
/// missing here would be missing from a first launch offline. What comes out
/// passes `check`.
pub async fn bundle(fetch: &dyn Fetch) -> Result<Bundle> {
    let once = Once::new(fetch);
    let requests = AtomicU64::new(0);
    let mut lists = BTreeMap::new();
    let mut left_out = Vec::new();
    for key in KEYS {
        let Some(name) = name(key) else { continue };
        let at = SystemTime::now();
        let fresh = read_source(&once, key, &HashSet::new(), &requests, 0).await?;
        if let Some(error) = fresh.failed {
            return Err(error);
        }
        let builds = fresh.builds.into_iter().map(|(game, (order, builds))| {
            let builds = Builds {
                items: Arc::new(trimmed(builds)),
                fetched_at: at,
                order,
            };
            (game, builds)
        });
        let mut list = List {
            builds: builds.collect(),
            versions: fresh.versions,
            fetched_at: at,
            order: 0,
        };
        // A version its source says has no build is not offered as the first
        // choice. One no answer came for stays, and `check` refuses it.
        loop {
            let without = offered_first(&list.versions)
                .find(|v| list.builds.get(&v.id).is_some_and(|b| b.items.is_empty()))
                .map(|v| v.id.clone());
            let Some(id) = without else { break };
            list.versions.retain(|v| v.id != id);
            list.builds.remove(&id);
            left_out.push((name, id));
        }
        lists.insert(name, encode(&list));
    }
    let bytes = serde_json::to_vec(&lists).map_err(|source| Error::Json {
        path: PathBuf::from("catalog.json"),
        source,
    })?;
    check(&bytes)?;
    Ok(Bundle { bytes, left_out })
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

    use super::*;

    /// Answers Paper's builds with one build, numbered by the request.
    #[derive(Default)]
    struct Numbered(AtomicU64);

    #[async_trait]
    impl Fetch for Numbered {
        async fn get(&self, _: &str) -> Result<Vec<u8>> {
            let id = self.0.fetch_add(1, Ordering::SeqCst) + 1;
            let sha256 = "0".repeat(64);
            let build = serde_json::json!({"id": id, "channel": "STABLE", "downloads": {
                "server:default": {"name": "a.jar", "size": 1, "url": "https://x/a.jar",
                    "checksums": {"sha256": sha256}},
            }});
            Ok(serde_json::json!([build]).to_string().into_bytes())
        }

        async fn post_json(&self, _: &str, _: &Value) -> Result<Vec<u8>> {
            Err(Error::Offline)
        }
    }

    const GAME: &str = "26.4.1";

    /// A catalog whose saves report the Paper build they were given and then
    /// wait to be let go.
    struct Stuck {
        /// Holds the folder the catalog was opened in.
        _dir: tempfile::TempDir,
        catalog: Arc<Catalog>,
        starts: UnboundedReceiver<String>,
        release: mpsc::Sender<()>,
    }

    fn stuck() -> Stuck {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::with_roots(&dir.path().join("home"), &dir.path().join("local"));
        let mut catalog = Catalog::open(&paths, Arc::new(Numbered::default()));
        let (started, starts) = unbounded_channel();
        let (release, released) = mpsc::channel::<()>();
        let released = Mutex::new(released);
        Arc::get_mut(&mut catalog).unwrap().write = Arc::new(move |_: &str, list: &List| {
            started.send(list.builds[GAME].items[0].id.clone()).unwrap();
            let wait = lock(&released).recv_timeout(Duration::from_secs(5));
            wait.expect("the save is let go");
            Ok(())
        });
        Stuck {
            _dir: dir,
            catalog,
            starts,
            release,
        }
    }

    fn refresh(catalog: &Arc<Catalog>) -> tokio::task::JoinHandle<Result<()>> {
        let catalog = catalog.clone();
        tokio::spawn(async move { catalog.refresh_builds(ServerKind::Paper, None, GAME).await })
    }

    fn newest(catalog: &Catalog) -> String {
        let builds = catalog.builds(ServerKind::Paper, None, GAME).unwrap();
        builds.items[0].id.clone()
    }

    async fn settle() {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // One thread runs the test and the refresh: a save on it would stop both.
    #[tokio::test]
    async fn lists_can_be_read_while_a_save_is_stuck() {
        let Stuck {
            _dir,
            catalog,
            mut starts,
            release,
        } = stuck();
        let changed = catalog.changed();
        let first = refresh(&catalog);
        assert_eq!(starts.recv().await.unwrap(), "1");
        assert!(changed.has_changed().unwrap());
        assert!(!catalog.versions(ServerKind::Paper, None).items.is_empty());
        assert_eq!(newest(&catalog), "1");
        // It returns only once the list is saved.
        settle().await;
        assert!(!first.is_finished());
        release.send(()).unwrap();
        first.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn an_older_copy_is_never_written_last() {
        let Stuck {
            _dir,
            catalog,
            mut starts,
            release,
        } = stuck();
        let first = refresh(&catalog);
        assert_eq!(starts.recv().await.unwrap(), "1");
        // Giving up on the call does not give up its write.
        first.abort();
        let second = refresh(&catalog);
        settle().await;
        assert_eq!(newest(&catalog), "2");
        assert!(starts.try_recv().is_err(), "a second write began");
        release.send(()).unwrap();
        assert_eq!(starts.recv().await.unwrap(), "2");
        release.send(()).unwrap();
        second.await.unwrap().unwrap();
    }

    /// Answers Paper's builds with the same build every time.
    struct Same;

    #[async_trait]
    impl Fetch for Same {
        async fn get(&self, _: &str) -> Result<Vec<u8>> {
            Numbered::default().get("").await
        }

        async fn post_json(&self, _: &str, _: &Value) -> Result<Vec<u8>> {
            Err(Error::Offline)
        }
    }

    /// A catalog that counts what it writes, and whose lists cannot be written
    /// while `fails` is set.
    fn counted() -> (
        tempfile::TempDir,
        Arc<Catalog>,
        [Arc<AtomicU64>; 2],
        Arc<AtomicBool>,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::with_roots(&dir.path().join("home"), &dir.path().join("local"));
        let mut catalog = Catalog::open(&paths, Arc::new(Same));
        let counts = [Arc::new(AtomicU64::new(0)), Arc::new(AtomicU64::new(0))];
        let fails = Arc::new(AtomicBool::new(false));
        let (lists, failing) = (counts[0].clone(), fails.clone());
        let open = Arc::get_mut(&mut catalog).unwrap();
        open.write = Arc::new(move |_: &str, _: &List| {
            lists.fetch_add(1, Ordering::SeqCst);
            match failing.load(Ordering::SeqCst) {
                true => Err(Error::Offline),
                false => Ok(()),
            }
        });
        let times = counts[1].clone();
        open.write_asked = Arc::new(move |_: &Asked| {
            times.fetch_add(1, Ordering::SeqCst);
            Ok(())
        });
        (dir, catalog, counts, fails)
    }

    #[tokio::test]
    async fn builds_that_are_the_same_are_not_told_or_written_again() {
        let (_dir, catalog, [lists, times], _) = counted();
        let ask = || catalog.refresh_builds(ServerKind::Paper, None, GAME);
        let written = || (lists.load(Ordering::SeqCst), times.load(Ordering::SeqCst));
        let mut changed = catalog.changed();
        ask().await.unwrap();
        assert!(changed.has_changed().unwrap());
        assert_eq!(written(), (1, 0));
        changed.mark_unchanged();
        let before = catalog.builds(ServerKind::Paper, None, GAME).unwrap();
        for round in 1..=3 {
            ask().await.unwrap();
            assert!(!changed.has_changed().unwrap());
            // Only when it was asked, which is known from then on.
            assert_eq!(written(), (1, round));
        }
        let after = catalog.builds(ServerKind::Paper, None, GAME).unwrap();
        assert_eq!(after.items, before.items);
        assert!(after.fetched_at > before.fetched_at);
    }

    /// As it was when every answer was written: the next one makes up for it.
    #[tokio::test]
    async fn a_list_that_could_not_be_written_is_written_at_the_next_answer() {
        let (_dir, catalog, [lists, times], fails) = counted();
        let ask = || catalog.refresh_builds(ServerKind::Paper, None, GAME);
        let written = || (lists.load(Ordering::SeqCst), times.load(Ordering::SeqCst));
        fails.store(true, Ordering::SeqCst);
        ask().await.unwrap();
        assert_eq!(written(), (1, 0));
        // The same answer, and nothing of it is on the disk yet: no time is
        // noted for a list that the file does not hold.
        ask().await.unwrap();
        assert_eq!(written(), (2, 0));
        fails.store(false, Ordering::SeqCst);
        ask().await.unwrap();
        assert_eq!(written(), (3, 0));
        ask().await.unwrap();
        assert_eq!(written(), (3, 1));

        // Nor while its folder is being moved: it is written once that is over.
        let mut catalog = catalog;
        let changing = Arc::get_mut(&mut catalog).unwrap();
        changing.fetch = Arc::new(Numbered::default());
        catalog.keep_on_disk(false);
        let ask = || catalog.refresh_builds(ServerKind::Paper, None, GAME);
        ask().await.unwrap();
        catalog.keep_on_disk(true);
        let before = lists.load(Ordering::SeqCst);
        ask().await.unwrap();
        assert_eq!(lists.load(Ordering::SeqCst), before + 1);
    }

    fn builds(ids: &[&str], channel: Channel) -> Vec<Build> {
        ids.iter()
            .map(|id| Build {
                id: id.to_string(),
                channel,
                recommended: false,
            })
            .collect()
    }

    /// Ids and channels of fresh stable builds joined with known test ones.
    fn join(fresh: &[&str], known: &[&str]) -> Vec<(String, Channel)> {
        let known = builds(known, Channel::Test);
        joined(builds(fresh, Channel::Stable), &known)
            .into_iter()
            .map(|b| (b.id, b.channel))
            .collect()
    }

    fn expected(ids: &[(&str, Channel)]) -> Vec<(String, Channel)> {
        ids.iter()
            .map(|(id, channel)| (id.to_string(), *channel))
            .collect()
    }

    use Channel::{Stable, Test};

    #[test]
    fn joining_keeps_the_known_builds_numbered_below_the_fresh_ones() {
        assert_eq!(
            join(&["91", "87"], &["90", "88", "86"]),
            expected(&[("91", Stable), ("87", Stable), ("86", Test)])
        );
        // Numbers, not text: 9 is below 10.
        assert_eq!(
            join(&["11", "10"], &["9"]),
            expected(&[("11", Stable), ("10", Stable), ("9", Test)])
        );
        // Wherever the known list has them.
        assert_eq!(
            join(&["91", "87"], &["85", "90", "86"]),
            expected(&[("91", Stable), ("87", Stable), ("86", Test), ("85", Test)])
        );
    }

    #[test]
    fn joining_lists_each_build_once_and_the_fresh_entry_wins() {
        assert_eq!(
            join(&["91", "91", "87"], &["87", "86", "86"]),
            expected(&[("91", Stable), ("87", Stable), ("86", Test)])
        );
        assert_eq!(
            join(&["91", "87", "91"], &[]),
            expected(&[("91", Stable), ("87", Stable)])
        );
    }

    #[test]
    fn joining_leaves_out_a_known_build_that_has_no_number() {
        assert_eq!(
            join(&["91", "87"], &["x", "+5", "", "86"]),
            expected(&[("91", Stable), ("87", Stable), ("86", Test)])
        );
    }

    // Two refreshes of all never run at once, so only this shows that their
    // version by version answers are held to the same rule.
    #[test]
    fn an_older_answer_of_a_refresh_of_all_does_not_bring_a_version_back() {
        let Stuck { _dir, catalog, .. } = stuck();
        let paper = (ServerKind::Paper, None);
        let fresh = |versions: &[&str], answered: &[&str], order: u64| Fresh {
            versions: versions
                .iter()
                .map(|id| GameVersion {
                    id: id.to_string(),
                    stable: true,
                })
                .collect(),
            builds: answered
                .iter()
                .map(|game| (game.to_string(), (order, builds(&["1"], Stable))))
                .collect(),
            newest_only: false,
            failed: None,
        };
        let now = SystemTime::now();
        catalog.apply(paper, fresh(&["26.5"], &[], 5), 5, now);
        let older = fresh(&["26.5", GAME], &["26.5", GAME], 4);
        catalog.apply(paper, older, 3, now);
        let of = |game| catalog.builds(ServerKind::Paper, None, game);
        assert!(of(GAME).is_none());
        // The version the newer list has is answered all the same.
        assert!(of("26.5").is_some());
    }
}
