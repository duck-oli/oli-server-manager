//! The mod loaders of the client, made ready without a window: what is needed to start
//! one is laid into the folder of the game files, as the loader's own installer would
//! lay it into that of the official launcher. That is the loader's version folder and
//! its libraries. Nothing there is written over: a file that is broken is put aside,
//! and one that is as it should be stays. The version file goes last, and a run is
//! noted before its first file, so that a break leaves no half loader that looks
//! whole.
//!
//! Fabric and Quilt hand out that file themselves, and [`crate::game`] fetches what it
//! names. NeoForge and Forge have an installer, which is run in a folder of its own,
//! and what it leaves there is looked at before any of it is moved.

use std::cmp::Reverse;
use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};

use async_trait::async_trait;
use mcsm_core::http::{Artifact, Fetch, Http};
use mcsm_core::install::{Progress, Step};
use mcsm_core::java::{JavaNeed, JavaStore, Prepared, resolve};
use mcsm_core::model::{JavaChoice, JavaVendor, ServerKind};
use mcsm_core::provider::{Build, Channel, provider, version_key};
use mcsm_link::{Loader, LoaderKind, is_file_name, is_url_segment};
use tokio::sync::mpsc::UnboundedSender;
use tokio_util::sync::CancellationToken;

pub(crate) use self::lay::rename_new;
use self::lay::{Made, lay};
pub(crate) use self::version::{MAX_VERSION, inside, maven_path};
use self::whole::is_whole;
pub(crate) use self::whole::sha1_of;
use crate::game::can_be_told;
use crate::hands::lock;
use crate::{Error, Result};

mod installer;
mod lay;
mod meta;
#[cfg(test)]
mod tests;
mod version;
mod whole;

/// One at a time: they write into one folder, and clear the folders that installers
/// left.
static TURN: LazyLock<Arc<tokio::sync::Mutex<()>>> = LazyLock::new(Arc::default);
/// How many of the newest versions of a loader are asked for their file.
const TRIES: usize = 30;

/// What making a loader ready works with.
pub struct Job {
    /// The folder of the launcher's own for the files of the game, in the order of the
    /// official one: `versions`, `libraries`, `assets`.
    pub minecraft: PathBuf,
    /// A folder of the app's own, for what is only needed while a loader is made.
    pub tmp: PathBuf,
    /// A folder of the app's own that is kept, where is noted what a run has checked.
    pub notes: PathBuf,
    pub outside: Arc<dyn Outside>,
    /// The steps, the bytes of each, and what an installer prints. It has to be read
    /// while this works, as it holds what was not received. The lines an installer
    /// prints hold paths with the user's name: for the screen, never for a log.
    pub tx: UnboundedSender<Progress>,
    pub cancel: CancellationToken,
    pub seen: Arc<Seen>,
}

/// What one step towards a game has seen, for the next: it is neither asked for nor read
/// anew. Each is used once.
#[derive(Default)]
pub struct Seen {
    /// The list of the versions of the game.
    versions: Mutex<Option<Vec<u8>>>,
    /// The files of the loader that were read and have this SHA-1, by their way from the
    /// folder of the game files.
    right: Mutex<Right>,
}

/// Files with the SHA-1 they were read to have.
pub(crate) type Right = HashMap<PathBuf, String>;

impl Seen {
    pub(crate) fn keep_versions(&self, list: Vec<u8>) {
        *lock(&self.versions) = Some(list);
    }

    pub(crate) fn take_versions(&self) -> Option<Vec<u8>> {
        lock(&self.versions).take()
    }

    pub(crate) fn take_right(&self) -> Right {
        std::mem::take(&mut lock(&self.right))
    }
}

/// A loader that is in the folder of the game files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoaderVersion {
    /// Its name among the versions there.
    pub id: String,
    /// The version of the loader.
    pub version: String,
}

/// How far a download is: the bytes so far and all of them, if known.
pub type OnBytes<'a> = &'a (dyn Fn(u64, Option<u64>) + Send + Sync);

/// Where the files of the loaders come from, so that tests can fake it.
#[async_trait]
pub trait Outside: Fetch {
    /// Puts a file at `dest`, which is there only if it is the one that was promised.
    async fn download(
        &self,
        file: &Artifact,
        dest: &Path,
        on: OnBytes<'_>,
        cancel: &CancellationToken,
    ) -> mcsm_core::Result<()>;

    /// The `java.exe` of this major version, which is fetched if it is not there.
    async fn java(
        &self,
        major: u32,
        on: OnBytes<'_>,
        cancel: &CancellationToken,
    ) -> mcsm_core::Result<PathBuf>;

    /// How much is to be downloaded for that `java.exe`: 0 if it is there, or if
    /// nobody tells.
    async fn java_size(&self, _major: u32, _cancel: &CancellationToken) -> mcsm_core::Result<u64> {
        Ok(0)
    }

    /// Looks whether that `java.exe` is there and runs, beside other work: what is to be
    /// fetched for it, [`Outside::java`] knows then without asking. That tells what went
    /// wrong, too.
    async fn look_at_java(&self, _major: u32, _cancel: &CancellationToken) {}
}

/// The publishers themselves, with the Java the app keeps.
pub struct Web {
    http: Arc<Http>,
    java: Arc<JavaStore>,
    /// The Java that was asked about last, of this major version.
    asked: Mutex<Option<(u32, Prepared)>>,
}

impl Web {
    pub fn new(http: Arc<Http>, java: Arc<JavaStore>) -> Web {
        Web {
            http,
            java,
            asked: Mutex::default(),
        }
    }
}

/// Whose Java the game of a version that needs this major one runs with.
fn vendor_of(major: u32) -> JavaVendor {
    let default = JavaVendor::default();
    resolve(&JavaChoice::Auto, default, major).unwrap_or(default)
}

/// About how much making a loader ready downloads, for the friend to know before:
/// nobody tells it. 0 if one that fits is there.
pub async fn about(game: &str, loader: &Loader, minecraft: &Path) -> u64 {
    /// What an installer and its libraries take, as they were measured.
    const INSTALLER: u64 = 50 << 20;
    /// The libraries of Fabric and Quilt.
    const LIBRARIES: u64 = 5 << 20;
    let (kind, game) = (loader.kind, game.to_owned());
    let version = loader.version.clone();
    let versions = minecraft.join("versions");
    let is_there = blocking(move || {
        // The version stands before or after that of the game.
        let mark = '\u{0}';
        let id = id_of(kind, &game, version.as_deref().unwrap_or("\u{0}"));
        let (before, after) = id.split_once(mark).unwrap_or((&id, ""));
        let mut entries = std::fs::read_dir(&versions).into_iter().flatten().flatten();
        entries.any(|entry| {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            match version {
                Some(_) => name == id,
                // The name of NeoForge's does not say of what game it is.
                None if kind == LoaderKind::NeoForge => false,
                None => name.starts_with(before) && name.ends_with(after),
            }
        })
    });
    match (is_there.await, kind) {
        (true, _) => 0,
        (_, LoaderKind::Fabric | LoaderKind::Quilt) => LIBRARIES,
        (_, LoaderKind::Forge | LoaderKind::NeoForge) => INSTALLER,
    }
}

/// Makes the loader of a version of the game ready, the newest there is if none is
/// named. One that is whole already is not made again. Only one is made at a time.
pub async fn ready(game: &str, loader: &Loader, job: &Job) -> Result<LoaderVersion> {
    // Both come from the other side, and go into addresses and names of folders.
    if !is_plain(game) {
        return Err(mcsm_core::Error::UnknownVersion(game.to_owned()).into());
    }
    if let Some(version) = &loader.version
        && !is_plain(version)
    {
        return Err(unknown(game, version));
    }
    if loader.kind == LoaderKind::Forge && too_old(game, loader.version.as_deref()) {
        return Err(Error::LoaderTooOld);
    }
    // Neither an installer nor the game could be run.
    can_be_told(&job.minecraft)?;
    job.seen.take_right();
    let turn = job
        .stoppable(async { Ok(TURN.clone().lock_owned().await) })
        .await?;
    match job.stoppable(find(game, loader, job)).await? {
        Found::Whole(version) => Ok(version),
        // Not by `stoppable`: it is left only between two files, and keeps its turn
        // until then.
        Found::Made(made, version) => {
            let (minecraft, notes) = (job.minecraft.clone(), job.notes.clone());
            let cancel = job.cancel.clone();
            job.tell(Progress::Step(Step::Finish));
            blocking(move || {
                let _turn = turn;
                lay(made, version, &minecraft, &notes, &cancel)
            })
            .await
        }
    }
}

/// What came of looking for a loader.
enum Found {
    /// It is in the folder of the launcher.
    Whole(LoaderVersion),
    /// It is made, and has to be laid there; with the version of the loader.
    Made(Made, String),
}

async fn find(game: &str, loader: &Loader, job: &Job) -> Result<Found> {
    let kind = loader.kind;
    // Their libraries are the launcher's to fetch.
    let meta = matches!(kind, LoaderKind::Fabric | LoaderKind::Quilt);
    let versions = match &loader.version {
        Some(version) => vec![version.clone()],
        None => match newest(kind, game, job).await {
            Ok(versions) => versions,
            // One that is there needs no net.
            Err(error) => {
                let (right, version) = there(kind, game, job, !meta).await.ok_or(error)?;
                *lock(&job.seen.right) = right;
                return Ok(Found::Whole(version));
            }
        },
    };
    for version in versions {
        let id = id_of(kind, game, &version);
        let whole = {
            let (minecraft, notes) = (job.minecraft.clone(), job.notes.clone());
            let (id, game) = (id.clone(), game.to_owned());
            blocking(move || is_whole(&minecraft, &notes, &id, &game, !meta)).await?
        };
        if let Some(right) = whole {
            *lock(&job.seen.right) = right;
            return Ok(Found::Whole(LoaderVersion { id, version }));
        }
        if !meta {
            let made = installer::make(kind, game, &version, &id, job).await?;
            return Ok(Found::Made(made, version));
        }
        job.tell(Progress::Step(Step::Download));
        if let Some(file) = meta::version_file(kind, game, &version, &id, &*job.outside).await? {
            let made = Made {
                id,
                game: game.to_owned(),
                version_file: file,
                libraries: Vec::new(),
                all: false,
                _work: None,
            };
            return Ok(Found::Made(made, version));
        }
    }
    Err(match &loader.version {
        Some(version) => unknown(game, version),
        None => mcsm_core::Error::NoBuild(game.to_owned()).into(),
    })
}

/// The newest version of a loader for `game` that is whole in the folder of the launcher,
/// with its files that were read. `all` is that of [`is_whole`].
async fn there(
    kind: LoaderKind,
    game: &str,
    job: &Job,
    all: bool,
) -> Option<(Right, LoaderVersion)> {
    let (minecraft, notes) = (job.minecraft.clone(), job.notes.clone());
    let game = game.to_owned();
    blocking(move || {
        let id = id_of(kind, &game, "\u{0}");
        let (before, after) = id.split_once('\u{0}')?;
        let entries = std::fs::read_dir(minecraft.join("versions")).ok()?;
        let mut versions: Vec<String> = entries
            .flatten()
            .filter_map(|entry| {
                let name = entry.file_name().into_string().ok()?;
                let version = name.strip_prefix(before)?.strip_suffix(after)?;
                is_plain(version).then(|| version.to_owned())
            })
            .collect();
        versions.sort_by_cached_key(|version| Reverse(version_key(version)));
        // What cannot be used is none, such as a NeoForge for another version of the game,
        // which its name does not tell.
        versions.into_iter().find_map(|version| {
            let id = id_of(kind, &game, &version);
            let right = is_whole(&minecraft, &notes, &id, &game, all).ok()??;
            Some((right, LoaderVersion { id, version }))
        })
    })
    .await
}

/// The versions of a loader to try for `game`, the best first: of the newest, the
/// finished ones, newest first, then the others.
async fn newest(kind: LoaderKind, game: &str, job: &Job) -> Result<Vec<String>> {
    let server = match kind {
        LoaderKind::Fabric => ServerKind::Fabric,
        LoaderKind::Quilt => ServerKind::Quilt,
        LoaderKind::Forge => ServerKind::Forge,
        LoaderKind::NeoForge => ServerKind::NeoForge,
    };
    let mut builds = provider(server, None).builds(&*job.outside, game).await?;
    builds.retain(|build| is_plain(&build.id));
    // Each of these is asked for its file. Sorted here, as Fabric's list is in the
    // order its service gives it.
    if matches!(kind, LoaderKind::Fabric | LoaderKind::Quilt) {
        builds.sort_by_cached_key(|build| Reverse(version_key(&build.id)));
        builds.truncate(TRIES);
    }
    let (finished, trials): (Vec<Build>, Vec<Build>) = builds
        .into_iter()
        .partition(|build| build.channel == Channel::Stable);
    Ok(finished
        .into_iter()
        .chain(trials)
        .map(|build| build.id)
        .collect())
}

/// The name the publisher gives the version, which is the folder it is in.
fn id_of(kind: LoaderKind, game: &str, version: &str) -> String {
    match kind {
        LoaderKind::Fabric => format!("fabric-loader-{version}-{game}"),
        LoaderKind::Quilt => format!("quilt-loader-{version}-{game}"),
        LoaderKind::Forge => format!("{game}-forge-{version}"),
        LoaderKind::NeoForge => format!("neoforge-{version}"),
    }
}

/// Whether Forge's installer for these has no way to install without its window:
/// all of them before 1.12.2, and of 1.12.2 those up to this build. Of the builds
/// after it the installer itself tells.
fn too_old(game: &str, version: Option<&str>) -> bool {
    const LAST: [u32; 4] = [14, 23, 5, 2815];
    let numbers = |dotted: &str| {
        let parts = dotted.split('.').map(|part| part.parse().ok());
        parts.collect::<Option<Vec<u32>>>()
    };
    match numbers(game) {
        Some(game) if game < vec![1, 12, 2] => true,
        Some(game) if game == [1, 12, 2] => version
            .and_then(numbers)
            .is_some_and(|build| build[..] <= LAST[..]),
        _ => false,
    }
}

pub(crate) fn is_plain(name: &str) -> bool {
    is_url_segment(name) && is_file_name(name)
}

fn unknown(game: &str, version: &str) -> Error {
    mcsm_core::Error::UnknownBuild {
        game: game.to_owned(),
        build: version.to_owned(),
    }
    .into()
}

pub(crate) async fn blocking<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> T {
    tokio::task::spawn_blocking(work)
        .await
        .unwrap_or_else(|panicked| std::panic::resume_unwind(panicked.into_panic()))
}

/// What a file that could not be read or written is told as.
pub(crate) fn failed(path: &Path) -> impl FnOnce(io::Error) -> mcsm_core::Error {
    let path = path.to_path_buf();
    |source| match source.kind() {
        io::ErrorKind::StorageFull => mcsm_core::Error::DiskFull { need: None },
        _ => mcsm_core::Error::Io { path, source },
    }
}

impl Job {
    pub(crate) fn tell(&self, progress: Progress) {
        // No one may be listening any more.
        let _ = self.tx.send(progress);
    }

    /// `work`, dropped when the user stops, which ends the programs it runs.
    pub(crate) async fn stoppable<T>(&self, work: impl Future<Output = Result<T>>) -> Result<T> {
        self.cancel
            .run_until_cancelled(work)
            .await
            .unwrap_or_else(|| Err(mcsm_core::Error::Cancelled.into()))
    }
}

#[async_trait]
impl Fetch for Web {
    async fn get(&self, url: &str) -> mcsm_core::Result<Vec<u8>> {
        self.http.get(url).await
    }

    async fn post_json(&self, url: &str, body: &serde_json::Value) -> mcsm_core::Result<Vec<u8>> {
        self.http.post_json(url, body).await
    }
}

#[async_trait]
impl Outside for Web {
    async fn download(
        &self,
        file: &Artifact,
        dest: &Path,
        on: OnBytes<'_>,
        cancel: &CancellationToken,
    ) -> mcsm_core::Result<()> {
        self.http.download(file, dest, on, cancel).await
    }

    async fn java(
        &self,
        major: u32,
        on: OnBytes<'_>,
        cancel: &CancellationToken,
    ) -> mcsm_core::Result<PathBuf> {
        let asked = lock(&self.asked).take();
        let java = match asked.filter(|(of, _)| *of == major) {
            Some((_, asked)) => self.java.fetch(&self.http, &asked, on, cancel).await?,
            None => {
                let (vendor, need) = (vendor_of(major), JavaNeed::Run);
                let (java, http) = (&self.java, &self.http);
                let asked = java.prepare_to_run(http, vendor, major, need, cancel);
                java.fetch(http, &asked.await?, on, cancel).await?
            }
        };
        Ok(java.exe)
    }

    async fn java_size(&self, major: u32, cancel: &CancellationToken) -> mcsm_core::Result<u64> {
        let (vendor, need) = (vendor_of(major), JavaNeed::Run);
        let java = self.java.prepare(&self.http, vendor, major, need, cancel);
        let java = java.await?;
        let size = java.size();
        // One that is there is still to be looked at.
        *lock(&self.asked) = java.downloads().then_some((major, java));
        Ok(size)
    }

    async fn look_at_java(&self, major: u32, cancel: &CancellationToken) {
        let is_known = |asked: &(u32, Prepared)| asked.0 == major && asked.1.downloads();
        if lock(&self.asked).as_ref().is_some_and(is_known) {
            return;
        }
        let (vendor, need) = (vendor_of(major), JavaNeed::Run);
        let java = self
            .java
            .prepare_to_run(&self.http, vendor, major, need, cancel);
        *lock(&self.asked) = java.await.ok().map(|java| (major, java));
    }
}
