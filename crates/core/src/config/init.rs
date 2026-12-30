//! Listing a server's settings before its first run.
//!
//! A server started with `--initSettings` writes its settings files and ends,
//! without an accepted EULA and without making a world. One that takes no notice
//! of it, as Forge and old versions do, gets the `server.properties` of Mojang's
//! server for the same version, and failing that the basic entries.
//!
//! The run is a tool and not a server: it is in a job, ends with the app and is
//! unknown to the `Supervisor`. Nothing it prints is logged.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime};

use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::basic_entries;
use super::{Properties, SERVER_PROPERTIES, read_file};
use crate::cores::is_core;
use crate::http::{Artifact, Hash, Http};
use crate::install::{log4j_option, remove, remove_patiently, tool, write_log4j_file};
use crate::java::JavaHome;
use crate::job::Stragglers;
use crate::jobs::Providers;
use crate::model::{LaunchSpec, ServerConfig, ServerKind};
use crate::paths::{Paths, is_file_name};
use crate::provider::bad_answer;
use crate::run::{base_options, launch_args};
use crate::store::{Expected, may_remove, write_atomic_if};
use crate::{CoreCtx, Error, Result};

/// A `server.properties` with fewer entries than this was not listed by a
/// server: the basic entries are fewer, and old versions write an empty file.
pub(crate) const ENOUGH: usize = 10;
/// The memory of a run that only writes files.
const HEAP: &str = "-Xmx1G";
/// How long removing the folder of a run is tried for when something holds it.
const HELD_LIMIT: Duration = Duration::from_secs(5);
/// How deep the jar of a server is looked for below Forge's folder of them.
const JAR_DEPTH: usize = 4;
/// What the folder of a Vanilla server's run is called, before its id.
const SCRATCH: &str = "settings-";
/// What a folder for the temporary files of an installer is called, before its id.
pub(crate) const INSTALLER: &str = "installer-";

/// The folders that runs of this process use now, which cleaning up leaves.
static SCRATCHES: Mutex<BTreeSet<PathBuf>> = Mutex::new(BTreeSet::new());

/// Where the settings in a server's `server.properties` are from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsSource {
    /// The server itself wrote them.
    Own,
    /// Mojang's server of the same version did.
    VanillaCopy,
    /// Only the basic entries are there, until the server has run.
    NotYet,
}

/// How long a run that lists the settings may take.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InitLimits {
    pub usual: Duration,
    /// For the kinds that download or unpack the game on their first run.
    pub first_run: Duration,
}

impl Default for InitLimits {
    fn default() -> InitLimits {
        InitLimits {
            usual: Duration::from_secs(60),
            first_run: Duration::from_secs(5 * 60),
        }
    }
}

impl InitLimits {
    fn of(self, kind: ServerKind) -> Duration {
        use ServerKind::{Arclight, Fabric, Paper, Purpur};
        if matches!(kind, Fabric | Paper | Purpur | Arclight) {
            self.first_run
        } else {
            self.usual
        }
    }
}

/// Fills the `server.properties` of the server in `dir` with its settings, and
/// says where they are from. Only cancelling, a full disk and a server that
/// cannot be shown to have ended are errors.
///
/// `dir` must be a new folder that no one else works in, as that of an install:
/// what is in it is looked at once, and then a server runs there. A list that is
/// there is not written over: a long one is the server's own, and a shorter one
/// gives `NotYet` with nothing run. No server is run in a folder whose EULA is
/// accepted, and nothing in `dir` is removed but the temporary files of the run.
pub async fn init_settings(
    ctx: &CoreCtx,
    dir: &Path,
    config: &ServerConfig,
    java: &JavaHome,
    cancel: &CancellationToken,
) -> Result<SettingsSource> {
    let lister = Lister {
        http: &ctx.http,
        providers: &ctx.jobs.providers(),
        limits: ctx.jobs.init_limits(),
        paths: &ctx.paths,
        java: &java.exe,
        installing: false,
        cancel,
        stragglers: &Stragglers::default(),
    };
    lister.list(dir, config).await
}

/// How a run for the settings went.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ran {
    /// It ended well by itself.
    Well,
    /// It ended with a failure.
    Failed,
    /// It had to be ended because it took too long.
    Ended,
}

/// What listing the settings takes.
pub(crate) struct Lister<'a> {
    pub(crate) http: &'a Http,
    /// Where the Vanilla server comes from.
    pub(crate) providers: &'a Providers,
    pub(crate) limits: InitLimits,
    /// Where the Vanilla server gets a folder of its own.
    pub(crate) paths: &'a Paths,
    pub(crate) java: &'a Path,
    /// The folder is being installed to: what a run that had to be ended left
    /// there, which may be half made, is taken back.
    pub(crate) installing: bool,
    pub(crate) cancel: &'a CancellationToken,
    /// Of the programs run in the folder.
    pub(crate) stragglers: &'a Stragglers,
}

impl Lister<'_> {
    /// `init_settings` for the server in `dir`.
    pub(crate) async fn list(&self, dir: &Path, config: &ServerConfig) -> Result<SettingsSource> {
        Ok(self.list_telling(dir, config).await?.0)
    }

    /// `list`, saying also of a run of the server in `dir` that did not end
    /// well which files were there before it: what it added may be half there.
    pub(crate) async fn list_telling(
        &self,
        dir: &Path,
        config: &ServerConfig,
    ) -> Result<(SettingsSource, Option<BTreeSet<String>>)> {
        let mut before = None;
        let found = self
            .cancel
            .run_until_cancelled(self.find(dir, config, &mut before))
            .await
            .unwrap_or(Err(Error::Cancelled))?;
        Ok((found, before))
    }

    async fn find(
        &self,
        dir: &Path,
        config: &ServerConfig,
        half: &mut Option<BTreeSet<String>>,
    ) -> Result<SettingsSource> {
        match count(dir) {
            Ok(0) => {}
            Ok(entries) if entries >= ENOUGH => return Ok(SettingsSource::Own),
            // Someone's few entries: they are neither added to nor written over.
            Ok(_) => return Ok(SettingsSource::NotYet),
            // What is in it cannot be told, so it is left as it is.
            Err(error) => {
                tolerate(error)?;
                return Ok(SettingsSource::NotYet);
            }
        }

        // A server that takes no notice of `--initSettings` would make a world
        // in a folder like this.
        let ran = !eula_accepted(dir) && self.run_own(dir, config, half).await?;
        if ran && count(dir).is_ok_and(|entries| entries >= ENOUGH) {
            return Ok(SettingsSource::Own);
        }
        // The copy of a Vanilla server is that server: after its own run it
        // would only end the same way. And it goes only where there is no list.
        if (config.kind != ServerKind::Vanilla || !ran) && count(dir).is_ok_and(|n| n == 0) {
            match self.copy_vanilla(dir, config).await {
                Ok(Some(source)) => return Ok(source),
                Ok(None) => {}
                Err(error) => tolerate(error)?,
            }
        }

        tracing::warn!("the settings of a server are not listed until it has run");
        if let Err(error) = write_basic_entries(dir, &config.game) {
            tolerate(error)?;
        }
        Ok(SettingsSource::NotYet)
    }

    /// Runs the server in its folder for its list. `false` if it was not run.
    /// Of a run that did not end well, `half` is given the files that were there
    /// before it.
    async fn run_own(
        &self,
        dir: &Path,
        config: &ServerConfig,
        half: &mut Option<BTreeSet<String>>,
    ) -> Result<bool> {
        // What a run that is ended leaves half made is told by what was there
        // before. Without knowing that, it is not run.
        let before = match self.installing.then(|| tree(dir)) {
            None => None,
            Some(Ok(tree)) => Some(tree),
            Some(Err(source)) => {
                tolerate(io_error(dir, source))?;
                return Ok(false);
            }
        };
        // While a process may be left nothing is removed or made of the folder.
        let over = || {
            if self.stragglers.may_be_left() {
                Err(Error::StillRunning)
            } else {
                Ok(())
            }
        };
        match self.run(dir, config, self.stragglers).await {
            Ok(ran) => {
                over()?;
                if ran != Ran::Well {
                    *half = before.as_ref().map(files_in);
                }
                // Not for `tolerate`: a half-made file must not be published.
                match (ran, before) {
                    (Ran::Ended, Some(before)) => undo_run(dir, &before).await?,
                    (Ran::Failed, Some(before)) => undo_core(dir, &before, config.kind).await?,
                    _ => {}
                }
            }
            // It may have been running all the same.
            Err(error) => {
                tolerate(error)?;
                over()?;
                *half = before.as_ref().map(files_in);
            }
        }
        Ok(true)
    }

    /// Runs the server in `dir` for its list.
    async fn run(&self, dir: &Path, config: &ServerConfig, stragglers: &Stragglers) -> Result<Ran> {
        let (before, program) = launch_args(&config.launch)?;
        write_log4j_file(dir, config)?;
        let mut command = tool::command(self.java, dir);
        command
            .arg(HEAP)
            .args(base_options())
            .args(before)
            .args(log4j_option(config))
            .args(program)
            .args(["--initSettings", "nogui"]);
        let temp = tool::Temp::new(dir, self.paths, stragglers, &mut command)?;
        // Only its last lines are kept, and only to know of a full disk.
        let output = tool::Output::new(None);
        let limit = self.limits.of(config.kind);
        // However it ends: the exit code says nothing about the settings.
        let ran = tokio::time::timeout(limit, tool::execute(command, &output, stragglers)).await;
        if !stragglers.may_be_left() {
            temp.remove().await;
        }
        // Also with a list that is long enough: another file may be cut short.
        if output.disk_full() {
            return Err(Error::DiskFull { need: None });
        }
        match ran {
            Ok(status) => Ok(match status?.success() {
                true => Ran::Well,
                false => Ran::Failed,
            }),
            Err(_) => {
                tracing::warn!(kind = "timed out", "a run for the settings was ended");
                Ok(Ran::Ended)
            }
        }
    }

    /// Puts the `server.properties` of Mojang's server into `dir`, unless the
    /// server's own has been listed by then. `None` if neither is.
    async fn copy_vanilla(
        &self,
        dir: &Path,
        config: &ServerConfig,
    ) -> Result<Option<SettingsSource>> {
        let game = &config.game;
        let provider = (self.providers)(ServerKind::Vanilla, None);
        let plan = provider.plan(self.http, game, game).await?;
        let name = &plan.artifact.file_name;
        if !is_file_name(name) {
            let reason = format!("unusable file name {name:?}");
            return Err(bad_answer(&plan.artifact.url, reason));
        }

        // Its own: a process left there is no matter of the server's folder.
        let left = Stragglers::default();
        let scratch = Scratch::new(self.paths, SCRATCH, &left)?;
        let (scratch, reused) = reuse(dir, &plan.artifact, scratch).await?;
        if !reused {
            let jar = scratch.0.join(name);
            self.download(&plan.artifact, &jar).await?;
        }
        let vanilla = ServerConfig {
            kind: ServerKind::Vanilla,
            loader: None,
            launch: LaunchSpec::Jar { file: name.clone() },
            ..config.clone()
        };
        // A full disk is reported even if a process may be left in scratch.
        let ended = self.run(&scratch.0, &vanilla, &left).await? != Ran::Ended;
        // A process that may be left may still be writing the list, so the run
        // gave nothing, and its folder stays for the next start.
        if left.may_be_left() {
            return Ok(None);
        }
        let list = read_file(&scratch.0, SERVER_PROPERTIES)?
            // One that was cut off may be damaged.
            .filter(|list| ended && entries_of(list) >= ENOUGH);
        // Waited for here; dropping it only tries once more.
        if may_remove(&self.paths.state, &scratch.0) {
            let _ = remove_patiently(&scratch.0).await;
        }
        let Some(list) = list else {
            return Ok(None);
        };
        // Looked at again: the download and the run took a while.
        if write_list(dir, &list)? {
            Ok(Some(SettingsSource::VanillaCopy))
        } else if count(dir)? >= ENOUGH {
            Ok(Some(SettingsSource::Own))
        } else {
            // It changed while the save waited, and is someone's to keep: the
            // basic entries are not to take its place either.
            Ok(Some(SettingsSource::NotYet))
        }
    }

    async fn download(&self, file: &Artifact, dest: &Path) -> Result<()> {
        // Not part of the progress of an install: how large it is comes late.
        self.http
            .download(file, dest, &|_, _| {}, self.cancel)
            .await
    }
}

/// A folder of the app's own that the Vanilla server runs in or that has the
/// temporary files of an installer, removed when this is let go, unless a process may
/// still work there: then the next start removes it.
pub(crate) struct Scratch(PathBuf, Stragglers, Paths);

impl Scratch {
    /// Where a new one would be. `kind` begins its name.
    pub(crate) fn place(paths: &Paths, kind: &str) -> PathBuf {
        paths.tmp.join(format!("{kind}{}", Uuid::new_v4()))
    }

    pub(crate) fn path(&self) -> &Path {
        &self.0
    }

    pub(crate) fn new(paths: &Paths, kind: &str, stragglers: &Stragglers) -> Result<Scratch> {
        let dir = Scratch::place(paths, kind);
        // Noted before it is there, so that cleaning up never takes it.
        scratches().insert(dir.clone());
        let scratch = Scratch(dir, stragglers.clone(), paths.clone());
        std::fs::create_dir_all(&scratch.0).map_err(|source| io_error(&scratch.0, source))?;
        Ok(scratch)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        if self.1.may_be_left() || !may_remove(&self.2.state, &self.0) {
            return;
        }
        if remove(&self.0).is_ok() {
            scratches().remove(&self.0);
            return;
        }
        // Something such as a virus scanner holds a file. Waiting here would
        // hold up whatever else this thread does. What stays, also because the
        // app ends meanwhile, goes at its next start.
        let dir = self.0.clone();
        std::thread::spawn(move || {
            let start = std::time::Instant::now();
            while remove(&dir).is_err() {
                if start.elapsed() > HELD_LIMIT {
                    tracing::warn!("a folder among the temporary files stays");
                    break;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            scratches().remove(&dir);
        });
    }
}

fn scratches() -> MutexGuard<'static, BTreeSet<PathBuf>> {
    SCRATCHES.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Removes the folders that such runs and installers left in `tmp` when the app
/// went away. Links are not followed, and nothing else there is touched.
pub(crate) fn remove_scratches(paths: &Paths) {
    let tmp = &paths.tmp;
    if !std::fs::symlink_metadata(tmp).is_ok_and(|found| found.is_dir()) {
        return;
    }
    for entry in std::fs::read_dir(tmp).into_iter().flatten().flatten() {
        let name = entry.file_name();
        let id = name.to_str().and_then(|name| {
            let mut kinds = [SCRATCH, INSTALLER].into_iter();
            kinds.find_map(|kind| name.strip_prefix(kind))
        });
        // Written as `Scratch` writes it.
        let ours = id.is_some_and(|id| {
            Uuid::try_parse(id).is_ok_and(|uuid| uuid.hyphenated().to_string() == id)
        });
        // The entry's own type: a link is no folder.
        if ours
            && entry.file_type().is_ok_and(|kind| kind.is_dir())
            && !scratches().contains(&entry.path())
            && may_remove(&paths.state, &entry.path())
            && remove(&entry.path()).is_err()
        {
            tracing::warn!("cannot remove a folder among the temporary files");
        }
    }
}

/// Copies the jar of this checksum that Forge's installer downloaded, if `dir`
/// has one, into `scratch`. The thread that copies has the folder until it is
/// done: a listing that is cancelled meanwhile does not wait for it.
async fn reuse(dir: &Path, wanted: &Artifact, scratch: Scratch) -> Result<(Scratch, bool)> {
    let Some(hash @ Hash::Sha1(_)) = wanted.hash.clone() else {
        return Ok((scratch, false));
    };
    let (folder, size) = (dir.to_path_buf(), wanted.size);
    let name = wanted.file_name.clone();
    let copying = tokio::task::spawn_blocking(move || {
        let found = copy_jar(folder, &hash, size, &scratch.0.join(name))?;
        Ok((scratch, found))
    });
    copying
        .await
        .map_err(|error| io_error(dir, io::Error::other(error)))?
}

/// Copies the jar of the server in `dir` that has this checksum to `dest`.
/// `false` if there is none.
fn copy_jar(mut dir: PathBuf, hash: &Hash, size: Option<u64>, dest: &Path) -> Result<bool> {
    for part in ["libraries", "net", "minecraft", "server"] {
        dir.push(part);
        // A link could lead anywhere.
        if !std::fs::symlink_metadata(&dir).is_ok_and(|found| found.is_dir()) {
            return Ok(false);
        }
    }
    let mut jars = Vec::new();
    find_jars(&dir, size, JAR_DEPTH, &mut jars);
    for jar in jars {
        if copy_checked(&jar, dest, hash)? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The jars of this size below `folder`. Links are not followed.
fn find_jars(folder: &Path, size: Option<u64>, depth: usize, found: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
        // The entry's own type: a link is neither.
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        let path = entry.path();
        if kind.is_dir() && depth > 0 {
            find_jars(&path, size, depth - 1, found);
        } else if kind.is_file()
            && path.extension().is_some_and(|extension| extension == "jar")
            && size.is_none_or(|size| entry.metadata().is_ok_and(|file| file.len() == size))
        {
            found.push(path);
        }
    }
}

/// Copies `jar` to `dest` and says whether the copy, which is what would run,
/// has the checksum. One that does not is removed. Only a full disk is an error.
fn copy_checked(jar: &Path, dest: &Path, hash: &Hash) -> Result<bool> {
    // Not `fs::copy`, which would take along that a file is read-only.
    let copied = File::open(jar)
        .and_then(|mut from| io::copy(&mut from, &mut File::create(dest)?))
        .and_then(|_| hash.matches(File::open(dest)?));
    match copied {
        Ok(true) => return Ok(true),
        Ok(false) => {}
        Err(error) if error.kind() == ErrorKind::StorageFull => {
            return Err(Error::DiskFull { need: None });
        }
        Err(error) => tracing::warn!(kind = ?error.kind(), "cannot copy the jar of a server"),
    }
    let _ = std::fs::remove_file(dest);
    Ok(false)
}

/// How many entries the `server.properties` in `dir` has, 0 without one.
fn count(dir: &Path) -> Result<usize> {
    let bytes = read_file(dir, SERVER_PROPERTIES)?;
    Ok(bytes.map_or(0, |bytes| entries_of(&bytes)))
}

fn entries_of(properties: &[u8]) -> usize {
    Properties::parse(properties).keys().count()
}

/// So that there is something to change before the first run. A file that has
/// entries is left alone.
fn write_basic_entries(dir: &Path, game: &str) -> Result<()> {
    write_list(dir, &basic_entries(Some(game))).map(drop)
}

/// Writes `server.properties`, returning `false` if it has entries or changes
/// while the save waits.
fn write_list(dir: &Path, list: &[u8]) -> Result<bool> {
    let file = dir.join(SERVER_PROPERTIES);
    let before = read_file(dir, SERVER_PROPERTIES)?;
    if before.as_deref().is_some_and(|bytes| entries_of(bytes) > 0) {
        return Ok(false);
    }
    let unchanged = || {
        if read_file(dir, SERVER_PROPERTIES)? == before {
            Ok(())
        } else {
            Err(Error::ChangedOnDisk(file.clone()))
        }
    };
    match write_atomic_if(&file, Expected::of(&before), list, unchanged) {
        Ok(()) => Ok(true),
        Err(Error::ChangedOnDisk(_)) => Ok(false),
        Err(error) => Err(error),
    }
}

/// Whether the EULA in `dir` is accepted. If that cannot be told it counts as
/// accepted, so that nothing is run there.
fn eula_accepted(dir: &Path) -> bool {
    match read_file(dir, "eula.txt") {
        Ok(None) => false,
        Ok(Some(text)) => Properties::parse(&text)
            .get("eula")
            .is_some_and(|value| value.trim().eq_ignore_ascii_case("true")),
        Err(_) => true,
    }
}

/// What lies below a folder, by the path from it: every folder, file and link,
/// and nothing of what a link leads to.
type Tree = BTreeMap<PathBuf, Found>;

/// What tells whether something is still as it was.
#[derive(PartialEq, Eq)]
enum Found {
    Folder,
    File { size: u64, written: SystemTime },
    Link { written: SystemTime },
}

fn tree(root: &Path) -> io::Result<Tree> {
    let mut tree = Tree::new();
    let mut folders = vec![PathBuf::new()];
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(root.join(&folder))? {
            let path = folder.join(entry?.file_name());
            // Not the entry's own `metadata`, which Windows brings up to date
            // late.
            let metadata = std::fs::symlink_metadata(root.join(&path))?;
            let found = if metadata.is_dir() {
                folders.push(path.clone());
                Found::Folder
            } else if metadata.is_symlink() {
                Found::Link {
                    written: metadata.modified()?,
                }
            } else {
                Found::File {
                    size: metadata.len(),
                    written: metadata.modified()?,
                }
            };
            tree.insert(path, found);
        }
    }
    Ok(tree)
}

/// The files of a tree, by their paths with `/` in them.
fn files_in(tree: &Tree) -> BTreeSet<String> {
    let files = tree.iter().filter(|(_, found)| **found != Found::Folder);
    files.map(|(path, _)| slashed(path)).collect()
}

fn slashed(path: &Path) -> String {
    let parts: Vec<_> = path.iter().map(|part| part.to_string_lossy()).collect();
    parts.join("/")
}

/// Takes back what a run that was ended left in `dir`, where `before` was: what
/// is new goes, and so does a `server.properties` that is no longer as it was.
/// What else was there and is not as it was cannot be brought back, and fails.
async fn undo_run(dir: &Path, before: &Tree) -> Result<()> {
    let after = tree(dir).map_err(|source| io_error(dir, source))?;
    let list = Path::new(SERVER_PROPERTIES);
    let lost = before.iter().find(|&(path, was)| match was {
        // One that is gone took its files along, which tell.
        Found::Folder => after.get(path).is_some_and(|now| now != was),
        _ => path != list && after.get(path) != Some(was),
    });
    if let Some((path, _)) = lost {
        return Err(Error::Changed {
            name: slashed(path),
        });
    }
    // A folder comes before what is in it, which goes with it.
    for (path, now) in &after {
        let remains = match before.get(path) {
            None => false,
            Some(was) => path != list || was == now,
        };
        if !remains {
            remove_patiently(&dir.join(path)).await?;
        }
    }
    Ok(())
}

/// Takes back what of its core a run that ended otherwise than with 0 added to
/// `dir`, where `before` was: it may have ended while it unpacked, and what it
/// unpacked is half there then. The server unpacks it anew at its first start.
/// All else stays, as the list it made: some servers end so though all is well.
async fn undo_core(dir: &Path, before: &Tree, kind: ServerKind) -> Result<()> {
    let after = tree(dir).map_err(|source| io_error(dir, source))?;
    for (path, now) in &after {
        let is_new_file = *now != Found::Folder && !before.contains_key(path);
        if is_new_file && is_core(kind, &slashed(path)) {
            remove_patiently(&dir.join(path)).await?;
        }
    }
    Ok(())
}

/// Passes on the errors that end what the user asked for. Any other one only
/// means that the settings are not listed, and is logged without a path.
fn tolerate(error: Error) -> Result<()> {
    let kind = match error {
        Error::Cancelled | Error::DiskFull { .. } => return Err(error),
        Error::Io { source, .. } if source.kind() == ErrorKind::StorageFull => {
            return Err(Error::DiskFull { need: None });
        }
        Error::Io { source, .. } => format!("{:?}", source.kind()),
        Error::Offline => "offline".to_string(),
        Error::HttpStatus(status) => format!("http status {status}"),
        Error::HashMismatch { .. } => "checksum mismatch".to_string(),
        Error::Parse { .. } => "unreadable file".to_string(),
        Error::BadAnswer { .. } => "bad answer".to_string(),
        Error::UnknownVersion(_) | Error::UnknownBuild { .. } | Error::NoBuild(_) => {
            "no such version".to_string()
        }
        _ => "other".to_string(),
    };
    tracing::warn!(kind, "cannot list the settings of a server");
    Ok(())
}

fn io_error(path: &Path, source: io::Error) -> Error {
    Error::Io {
        path: path.to_path_buf(),
        source,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use async_trait::async_trait;

    use super::*;
    use crate::http::Fetch;
    use crate::model::JavaChoice;
    use crate::provider::{Build, GameVersion, InstallPlan, Provider};

    #[test]
    fn waiting_save_leaves_newer_properties_comments() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(SERVER_PROPERTIES);
        std::fs::write(&file, b"# old\n").unwrap();
        let newer = b"# newer comment\n";
        let (_doing, done) = crate::store::write_while_save_waits(&file, newer.to_vec());

        let saved = write_list(dir.path(), &basic_entries(None)).unwrap();
        assert!(done.get());

        assert!(!saved, "the newer comment was overwritten");
        assert_eq!(std::fs::read(&file).unwrap(), newer);
    }

    #[test]
    fn init_limits_are_longer_for_the_kinds_that_get_the_game_first() {
        let limits = InitLimits::default();
        let (usual, first_run) = (Duration::from_secs(60), Duration::from_secs(300));
        use ServerKind::*;
        for kind in [Vanilla, Forge, NeoForge, Quilt, Spigot] {
            assert_eq!(limits.of(kind), usual, "{kind:?}");
        }
        for kind in [Fabric, Paper, Purpur, Arclight] {
            assert_eq!(limits.of(kind), first_run, "{kind:?}");
        }
    }

    #[test]
    fn init_takes_an_eula_that_cannot_be_read_as_accepted() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!eula_accepted(dir.path()));
        std::fs::write(dir.path().join("eula.txt"), "eula=false\n").unwrap();
        assert!(!eula_accepted(dir.path()));
        std::fs::write(dir.path().join("eula.txt"), "eula = true \n").unwrap();
        assert!(eula_accepted(dir.path()));
        std::fs::remove_file(dir.path().join("eula.txt")).unwrap();
        std::fs::create_dir(dir.path().join("eula.txt")).unwrap();
        assert!(eula_accepted(dir.path()));
    }

    /// A publisher that cannot be reached.
    struct Nowhere;

    #[async_trait]
    impl Provider for Nowhere {
        async fn versions(&self, _: &dyn Fetch) -> Result<Vec<GameVersion>> {
            Err(Error::Offline)
        }

        async fn builds(&self, _: &dyn Fetch, _: &str) -> Result<Vec<Build>> {
            Err(Error::Offline)
        }

        async fn plan(&self, _: &dyn Fetch, _: &str, _: &str) -> Result<InstallPlan> {
            Err(Error::Offline)
        }
    }

    fn a_config(kind: ServerKind) -> ServerConfig {
        ServerConfig {
            schema: 1,
            id: "a".to_string(),
            name: "a".to_string(),
            kind,
            loader: None,
            game: "26.4.1".to_string(),
            build: "7".to_string(),
            java: JavaChoice::Auto,
            java_major: 25,
            memory_mb: 1024,
            jvm_args: String::new(),
            launch: LaunchSpec::Jar {
                file: "server.jar".to_string(),
            },
            color: 0,
            settings_ready: false,
        }
    }

    fn icacls(dir: &Path, args: &[&str]) {
        let done = std::process::Command::new("icacls")
            .arg(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(done.status.success(), "{done:?}");
    }

    #[tokio::test]
    async fn init_runs_nothing_in_an_install_whose_files_cannot_be_named() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("server");
        std::fs::create_dir(&dir).unwrap();
        // Stands in for Java: a script that notes that it ran.
        let java = root.path().join("java.bat");
        std::fs::write(&java, "@echo ran> \"%~dp0ran\"\r\n").unwrap();
        let ran = root.path().join("ran");
        let paths = Paths::with_roots(&root.path().join("home"), &root.path().join("local"));
        let http = Http::new(&paths).unwrap();
        let providers: Providers = Arc::new(|_, _| Box::new(Nowhere));
        let cancel = CancellationToken::new();
        let lister = Lister {
            http: &http,
            providers: &providers,
            limits: InitLimits::default(),
            paths: &paths,
            java: &java,
            installing: true,
            cancel: &cancel,
            stragglers: &Stragglers::default(),
        };
        let config = a_config(ServerKind::Forge);
        lister.list(&dir, &config).await.unwrap();
        assert!(ran.exists(), "the script does not stand in for Java");
        std::fs::remove_file(&ran).unwrap();
        std::fs::remove_file(dir.join("server.properties")).unwrap();

        // Its files can be opened by name, but not listed.
        icacls(&dir, &["/deny", "*S-1-1-0:(RD)"]);
        let listed = std::fs::read_dir(&dir).map(drop);
        let source = lister.list(&dir, &config).await;
        icacls(&dir, &["/remove:d", "*S-1-1-0"]);

        assert!(listed.is_err());
        assert_eq!(source.unwrap(), SettingsSource::NotYet);
        assert!(!ran.exists());
    }

    #[test]
    fn init_takes_a_copy_only_with_the_checksum() {
        let dir = tempfile::tempdir().unwrap();
        let (jar, dest) = (dir.path().join("a.jar"), dir.path().join("b.jar"));
        std::fs::write(&jar, "abc").unwrap();
        let sha1 = |hex: &str| Hash::Sha1(hex.to_string());

        // It was the right one when it was found, and is another by now.
        let wrong = sha1("0000000000000000000000000000000000000000");
        assert!(!copy_checked(&jar, &dest, &wrong).unwrap());
        assert!(!dest.exists());

        let right = sha1("a9993e364706816aba3e25717850c26c9cd0d89d");
        assert!(copy_checked(&jar, &dest, &right).unwrap());
        assert_eq!(std::fs::read(&dest).unwrap(), b"abc");
    }

    #[test]
    fn init_cleaning_leaves_a_run_that_is_going_on() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = Paths::with_roots(&tmp.path().join("home"), &tmp.path().join("local"));
        let scratch = Scratch::new(&paths, SCRATCH, &Stragglers::default()).unwrap();
        let folder = scratch.0.clone();

        remove_scratches(&paths);

        assert!(folder.is_dir());
        drop(scratch);
        assert!(!folder.exists());
    }

    /// Has a Vanilla server at this address.
    struct Listing(String);

    #[async_trait]
    impl Provider for Listing {
        async fn versions(&self, _: &dyn Fetch) -> Result<Vec<GameVersion>> {
            Err(Error::Offline)
        }

        async fn builds(&self, _: &dyn Fetch, _: &str) -> Result<Vec<Build>> {
            Err(Error::Offline)
        }

        async fn plan(&self, _: &dyn Fetch, _: &str, _: &str) -> Result<InstallPlan> {
            Ok(InstallPlan {
                java_major: 25,
                artifact: Artifact {
                    url: self.0.clone(),
                    file_name: "server.jar".to_string(),
                    hash: None,
                    size: None,
                },
                method: crate::provider::Method::RunJar,
            })
        }
    }

    #[tokio::test]
    async fn a_newer_file_of_comments_is_left_by_a_copy() {
        let root = tempfile::tempdir().unwrap();
        let java = tool::fake_tool(root.path());
        let entries: Vec<String> = (1..=ENOUGH).map(|n| format!("key{n}=1")).collect();
        let jar = format!("write=server.properties:{}", entries.join("|"));
        let server = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::path("/server.jar"))
            .respond_with(wiremock::ResponseTemplate::new(200).set_body_string(jar))
            .mount(&server)
            .await;
        let url = format!("{}/server.jar", server.uri());
        let providers: Providers = Arc::new(move |_, _| Box::new(Listing(url.clone())));
        let paths = Paths::with_roots(&root.path().join("home"), &root.path().join("local"));
        let dir = root.path().join("server");
        std::fs::create_dir(&dir).unwrap();
        let file = dir.join(SERVER_PROPERTIES);
        std::fs::write(&file, "# old\n").unwrap();
        let http = Http::new(&paths).unwrap();
        let cancel = CancellationToken::new();
        let lister = Lister {
            http: &http,
            providers: &providers,
            limits: InitLimits::default(),
            paths: &paths,
            java: &java,
            installing: true,
            cancel: &cancel,
            stragglers: &Stragglers::default(),
        };
        // Written while the copy waits to take the place of the old one.
        let newer = b"# newer comment\n";
        let (_doing, done) = crate::store::write_while_save_waits(&file, newer.to_vec());

        let source = lister
            .copy_vanilla(&dir, &a_config(ServerKind::Paper))
            .await;
        assert!(done.get());

        // `find` writes the basic entries after no source, and not after this.
        assert_eq!(source.unwrap(), Some(SettingsSource::NotYet));
        assert_eq!(std::fs::read(&file).unwrap(), newer);
    }

    #[tokio::test]
    async fn a_list_from_a_run_that_may_still_go_on_is_not_used() {
        let root = tempfile::tempdir().unwrap();
        let java = tool::fake_tool(root.path());
        // What the fake server lists: enough to be taken.
        let entries: Vec<String> = (1..=ENOUGH).map(|n| format!("key{n}=1")).collect();
        let jar = format!("write=server.properties:{}", entries.join("|"));
        let server = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::path("/server.jar"))
            .respond_with(wiremock::ResponseTemplate::new(200).set_body_string(jar))
            .mount(&server)
            .await;
        let url = format!("{}/server.jar", server.uri());
        let providers: Providers = Arc::new(move |_, _| Box::new(Listing(url.clone())));
        let cancel = CancellationToken::new();

        for (unsure, expected) in [
            (false, SettingsSource::VanillaCopy),
            (true, SettingsSource::NotYet),
        ] {
            let home = root.path().join(unsure.to_string());
            let paths = Paths::with_roots(&home.join("home"), &home.join("local"));
            let dir = home.join("server");
            std::fs::create_dir_all(&dir).unwrap();
            // Its own server is then not run.
            std::fs::write(dir.join("eula.txt"), "eula=true\n").unwrap();
            let http = Http::new(&paths).unwrap();
            let stragglers = Stragglers::default();
            let lister = Lister {
                http: &http,
                providers: &providers,
                limits: InitLimits::default(),
                paths: &paths,
                java: &java,
                installing: true,
                cancel: &cancel,
                stragglers: &stragglers,
            };
            let config = a_config(ServerKind::Paper);

            crate::job::UNSURE.set(unsure);
            let source = lister.list(&dir, &config).await;
            crate::job::UNSURE.set(false);

            assert_eq!(source.unwrap(), expected, "{unsure}");
            let list = std::fs::read(dir.join(SERVER_PROPERTIES)).unwrap();
            let basic = basic_entries(Some(&config.game));
            assert_eq!(list == basic, unsure, "{unsure}");
            assert!(!stragglers.may_be_left(), "nothing of the server's folder");
            let scratches = std::fs::read_dir(&paths.tmp).unwrap().count();
            assert_eq!(scratches, usize::from(unsure), "{unsure}");
        }
    }
}
