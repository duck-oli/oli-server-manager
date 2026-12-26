//! Listing a server's settings before its first run.
//!
//! A server started with `--initSettings` writes its settings files and ends,
//! without an accepted EULA and without making a world. One that takes no notice
//! of it, as Forge and old versions do, gets the `server.properties` of Mojang's
//! server for the same version, and failing that the basic entries.
//!
//! The run is a tool and not a server: it is in a job, ends with the app and is
//! unknown to the `Supervisor`. Nothing it prints is logged.

use std::collections::HashSet;
use std::ffi::OsString;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::time::Duration;

use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::properties::DEFAULTS;
use super::{Properties, SERVER_PROPERTIES, read_file};
use crate::http::{Artifact, Hash, Http};
use crate::install::{Log4jFix, log4j_fix, remove, remove_patiently, tool};
use crate::java::JavaHome;
use crate::jobs::Providers;
use crate::model::{LaunchSpec, ServerConfig, ServerKind};
use crate::paths::is_file_name;
use crate::provider::bad_answer;
use crate::run::{base_options, launch_args};
use crate::store::write_atomic;
use crate::{CoreCtx, Error, Result};

/// A `server.properties` with fewer entries than this was not listed by a
/// server: the basic entries are fewer, and old versions write an empty file.
const ENOUGH: usize = 10;
/// The memory of a run that only writes files.
const HEAP: &str = "-Xmx1G";
/// How long removing the folder of a run is tried for when something holds it.
const HELD_LIMIT: Duration = Duration::from_secs(5);
/// How deep the jar of a server is looked for below Forge's folder of them.
const JAR_DEPTH: usize = 4;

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
/// says where they are from. Only cancelling and a full disk are errors.
///
/// No server is run in a folder whose EULA is accepted, and nothing in `dir` is
/// removed.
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
        tmp: &ctx.paths.tmp,
        java: &java.exe,
        installing: false,
        cancel,
    };
    lister.list(dir, config).await
}

/// What listing the settings takes.
pub(crate) struct Lister<'a> {
    pub(crate) http: &'a Http,
    /// Where the Vanilla server comes from.
    pub(crate) providers: &'a Providers,
    pub(crate) limits: InitLimits,
    /// Where the Vanilla server gets a folder of its own.
    pub(crate) tmp: &'a Path,
    pub(crate) java: &'a Path,
    /// The folder is being installed to: what a run that had to be ended began
    /// there, which may be damaged, is removed.
    pub(crate) installing: bool,
    pub(crate) cancel: &'a CancellationToken,
}

impl Lister<'_> {
    /// `init_settings` for the server in `dir`.
    pub(crate) async fn list(&self, dir: &Path, config: &ServerConfig) -> Result<SettingsSource> {
        self.cancel
            .run_until_cancelled(self.find(dir, config))
            .await
            .unwrap_or(Err(Error::Cancelled))
    }

    async fn find(&self, dir: &Path, config: &ServerConfig) -> Result<SettingsSource> {
        match count(dir) {
            Ok(entries) if entries >= ENOUGH => return Ok(SettingsSource::Own),
            Ok(_) => {}
            // What is in it cannot be told, so it is left as it is.
            Err(error) => {
                tolerate(error)?;
                return Ok(SettingsSource::NotYet);
            }
        }

        // A server that takes no notice of `--initSettings` would make a world
        // in a folder like this.
        let own = !eula_accepted(dir);
        if own {
            match self.run_own(dir, config).await {
                Ok(()) if count(dir).is_ok_and(|entries| entries >= ENOUGH) => {
                    return Ok(SettingsSource::Own);
                }
                Ok(()) => {}
                Err(error) => tolerate(error)?,
            }
        }
        // The copy of a Vanilla server is that server: after its own run it
        // would only end the same way.
        if config.kind != ServerKind::Vanilla || !own {
            match self.copy_vanilla(dir, config).await {
                Ok(Some(source)) => return Ok(source),
                Ok(None) => {}
                Err(error) => tolerate(error)?,
            }
        }

        tracing::warn!("the settings of a server are not listed until it has run");
        if let Err(error) = write_basic_entries(dir) {
            tolerate(error)?;
        }
        Ok(SettingsSource::NotYet)
    }

    async fn run_own(&self, dir: &Path, config: &ServerConfig) -> Result<()> {
        let before = self.installing.then(|| entry_names(dir)).flatten();
        let ended = self.run(dir, config).await?;
        if let (false, Some(before)) = (ended, before) {
            remove_new(dir, &before).await;
        }
        Ok(())
    }

    /// Runs the server in `dir` for its list. `false` if it had to be ended
    /// because it took too long.
    async fn run(&self, dir: &Path, config: &ServerConfig) -> Result<bool> {
        let mut command = tool::command(self.java, dir);
        command
            .arg(HEAP)
            .args(base_options(config))
            .args(launch_args(&config.launch)?)
            .args(["--initSettings", "nogui"]);
        // Only its last lines are kept, and only to know of a full disk.
        let output = tool::Output::new(None);
        let limit = self.limits.of(config.kind);
        // However it ends: the exit code says nothing about the files.
        let ran = tokio::time::timeout(limit, tool::execute(command, &output)).await;
        if output.disk_full() && !count(dir).is_ok_and(|entries| entries >= ENOUGH) {
            return Err(Error::DiskFull { need: None });
        }
        match ran {
            Ok(status) => status.map(|_| true),
            Err(_) => {
                tracing::warn!(kind = "timed out", "a run for the settings was ended");
                Ok(false)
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

        let scratch = Scratch::new(self.tmp)?;
        let jar = scratch.0.join(name);
        if !reuse(dir, &plan.artifact, &jar).await? {
            self.download(&plan.artifact, &jar).await?;
        }
        if let Some(Log4jFix::ConfigFile { artifact }) = log4j_fix(ServerKind::Vanilla, game) {
            let file = scratch.0.join(&artifact.file_name);
            self.download(&artifact, &file).await?;
        }
        let vanilla = ServerConfig {
            kind: ServerKind::Vanilla,
            loader: None,
            launch: LaunchSpec::Jar { file: name.clone() },
            ..config.clone()
        };
        let ended = self.run(&scratch.0, &vanilla).await?;
        let list = read_file(&scratch.0, SERVER_PROPERTIES)?
            // One that was cut off may be damaged.
            .filter(|list| ended && entries_of(list) >= ENOUGH);
        // Waited for here; dropping it only tries once more.
        let _ = remove_patiently(&scratch.0).await;
        let Some(list) = list else {
            return Ok(None);
        };
        // Looked at again: the download and the run took a while.
        if count(dir)? >= ENOUGH {
            return Ok(Some(SettingsSource::Own));
        }
        write_atomic(&dir.join(SERVER_PROPERTIES), &list)?;
        Ok(Some(SettingsSource::VanillaCopy))
    }

    async fn download(&self, file: &Artifact, dest: &Path) -> Result<()> {
        // Not part of the progress of an install: how large it is comes late.
        self.http
            .download(file, dest, &|_, _| {}, self.cancel)
            .await
    }
}

/// The folder the Vanilla server runs in, removed when this is let go.
struct Scratch(PathBuf);

impl Scratch {
    fn new(tmp: &Path) -> Result<Scratch> {
        let dir = tmp.join(format!("settings-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).map_err(|source| io_error(&dir, source))?;
        Ok(Scratch(dir))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        if remove(&self.0).is_ok() {
            return;
        }
        // Something such as a virus scanner holds a file. Waiting here would
        // hold up whatever else this thread does.
        let dir = self.0.clone();
        std::thread::spawn(move || {
            let start = std::time::Instant::now();
            while remove(&dir).is_err() {
                if start.elapsed() > HELD_LIMIT {
                    tracing::warn!("a folder of a run for the settings stays");
                    break;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        });
    }
}

/// Copies the jar of this checksum that Forge's installer downloaded, if `dir`
/// has one, to `dest`.
async fn reuse(dir: &Path, wanted: &Artifact, dest: &Path) -> Result<bool> {
    let Some(hash @ Hash::Sha1(_)) = wanted.hash.clone() else {
        return Ok(false);
    };
    let (mut folder, size, dest) = (dir.to_path_buf(), wanted.size, dest.to_path_buf());
    let copying = tokio::task::spawn_blocking(move || {
        for part in ["libraries", "net", "minecraft", "server"] {
            folder.push(part);
            // A link could lead anywhere.
            if !std::fs::symlink_metadata(&folder).is_ok_and(|found| found.is_dir()) {
                return Ok(false);
            }
        }
        let Some(jar) = find_jar(&folder, &hash, size, JAR_DEPTH) else {
            return Ok(false);
        };
        std::fs::copy(jar, &dest)
            .map(|_| true)
            .map_err(|source| io_error(&dest, source))
    });
    copying.await.unwrap_or(Ok(false))
}

/// The jar below `folder` that has this checksum. Links are not followed.
fn find_jar(folder: &Path, hash: &Hash, size: Option<u64>, depth: usize) -> Option<PathBuf> {
    for entry in std::fs::read_dir(folder).ok()?.flatten() {
        // The entry's own type: a link is neither.
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        let path = entry.path();
        if kind.is_dir() && depth > 0 {
            if let Some(found) = find_jar(&path, hash, size, depth - 1) {
                return Some(found);
            }
        } else if kind.is_file()
            && path.extension().is_some_and(|extension| extension == "jar")
            && size.is_none_or(|size| entry.metadata().is_ok_and(|file| file.len() == size))
            && std::fs::File::open(&path)
                .and_then(|file| hash.matches(file))
                .unwrap_or(false)
        {
            return Some(path);
        }
    }
    None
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
fn write_basic_entries(dir: &Path) -> Result<()> {
    if count(dir)? > 0 {
        return Ok(());
    }
    write_atomic(&dir.join(SERVER_PROPERTIES), DEFAULTS)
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

/// What lies in a folder. `None` if that cannot be told.
fn entry_names(dir: &Path) -> Option<HashSet<OsString>> {
    std::fs::read_dir(dir)
        .ok()?
        .map(|entry| entry.map(|entry| entry.file_name()).ok())
        .collect()
}

/// Removes what lies in `dir` and was not there `before`.
async fn remove_new(dir: &Path, before: &HashSet<OsString>) {
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        if !before.contains(&entry.file_name()) && remove_patiently(&entry.path()).await.is_err() {
            tracing::warn!("cannot remove a file of a run that was ended");
        }
    }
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
    use super::*;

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
}
