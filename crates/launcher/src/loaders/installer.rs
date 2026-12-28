//! NeoForge and Forge, whose installers make their files. An installer is a program
//! from outside: it comes from its publisher with the hash published there, it runs in
//! a new folder of its own that stands for the user's folders to it, and what it
//! leaves is looked at before any of it goes further.

use std::collections::HashMap;
use std::fs::File;
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};

use mcsm_core::install::{Progress, Step, java_command, run_command};
use mcsm_core::job::Stragglers;
use mcsm_core::model::ServerKind;
use mcsm_core::provider::{mojang_client_sha1, provider};
use mcsm_link::{LoaderKind, is_file_name};
use serde::Deserialize;
use serde_json::Value;
use tempfile::TempDir;

use super::lay::{Made, MadeLibrary};
use super::version::{Library, MAX_VERSION, VersionFile, has_sha1, maven_path};
use super::whole::{no_link, version_path};
use super::{Job, blocking, failed};
use crate::start::{Id, is_gone, started};
use crate::{Error, Result};

/// What begins the names of the folders installers run in.
const WORK: &str = "loader-";
/// The installer's file in that folder, and the folder it installs into.
const JAR: &str = "installer.jar";
const TARGET: &str = "mc";
/// Where Forge's installer is kept to Forge's own host.
const FORGE_MAVEN: &str = "https://maven.minecraftforge.net/";

/// The folder an installer runs in, removed when this is let go, unless a program of
/// it may still work there: then an install of a later app removes it. Its name tells
/// which process it is of.
pub(super) struct Work {
    dir: Option<TempDir>,
    stragglers: Stragglers,
}

impl Work {
    /// Also removes what apps that are gone have left. What may be in use stays: the
    /// folder of another app that runs, and of this one a folder that a program of its
    /// installer may still write to.
    fn new(tmp: &Path) -> Result<Work> {
        std::fs::create_dir_all(tmp).map_err(failed(tmp))?;
        for entry in std::fs::read_dir(tmp).map_err(failed(tmp))?.flatten() {
            let owner = owner(&entry.file_name().to_string_lossy());
            // The entry's own type: a link is no folder.
            if owner.is_some_and(is_gone)
                && entry.file_type().is_ok_and(|kind| kind.is_dir())
                && std::fs::remove_dir_all(entry.path()).is_err()
            {
                tracing::warn!("cannot remove what an installer left");
            }
        }
        let number = std::process::id();
        // Zero for a start that is not told.
        let began = started(number).unwrap_or(0);
        let dir = tempfile::Builder::new()
            .prefix(&format!("{WORK}{number:x}-{began:x}-"))
            .tempdir_in(tmp)
            .map_err(failed(tmp))?;
        Ok(Work {
            dir: Some(dir),
            stragglers: Stragglers::default(),
        })
    }

    fn path(&self) -> &Path {
        self.dir.as_ref().expect("held until dropped").path()
    }
}

impl Drop for Work {
    fn drop(&mut self) {
        if self.stragglers.may_be_left()
            && let Some(dir) = self.dir.take()
        {
            // Kept, for what may still write there.
            let _ = dir.keep();
        }
    }
}

/// The process whose folder has this name, if the name tells.
fn owner(name: &str) -> Option<Id> {
    let mut parts = name.strip_prefix(WORK)?.splitn(3, '-');
    let number = u32::from_str_radix(parts.next()?, 16).ok()?;
    let began = u64::from_str_radix(parts.next()?, 16).ok()?;
    parts.next()?;
    Some(Id {
        number,
        started: (began != 0).then_some(began),
    })
}

/// What an installer says of itself in `install_profile.json`.
#[derive(Deserialize)]
struct Profile {
    version: String,
    minecraft: String,
    /// What its steps work with and what comes of them, by name.
    #[serde(default)]
    data: HashMap<String, Sided>,
    /// What the steps are run with.
    #[serde(default)]
    libraries: Vec<Library>,
}

#[derive(Deserialize)]
struct Sided {
    #[serde(default)]
    client: String,
}

/// Runs the installer of `version` in a folder of its own, and says what is to be laid
/// into the folder of the launcher.
pub(super) async fn make(
    kind: LoaderKind,
    game: &str,
    version: &str,
    id: &str,
    job: &Job,
) -> Result<Made> {
    let server = match kind {
        LoaderKind::NeoForge => ServerKind::NeoForge,
        _ => ServerKind::Forge,
    };
    // The installer of a server is that of the client too.
    let plan = provider(server, None)
        .plan(&*job.outside, game, version)
        .await?;
    let work = Work::new(&job.tmp)?;
    let folder = work.path().to_path_buf();
    let jar = folder.join(JAR);
    let on = |done: u64, total: Option<u64>| job.tell(Progress::Bytes { done, total });
    job.tell(Progress::Step(Step::Download));
    job.outside
        .download(&plan.artifact, &jar, &on, &job.cancel)
        .await?;
    let profile = profile(&jar)?;
    if profile.version != id || profile.minecraft != game {
        return Err(Error::BadLoader("the installer is of another version"));
    }
    job.tell(Progress::Step(Step::Java));
    let java = job.outside.java(plan.java_major, &on, &job.cancel).await?;

    let target = folder.join(TARGET);
    let home = folder.join("home");
    let temp = folder.join("tmp");
    for made in [&target, &home, &temp] {
        std::fs::create_dir_all(made).map_err(failed(made))?;
    }
    // Without a list of installations it takes the folder for none of a launcher's.
    let list = target.join("launcher_profiles.json");
    std::fs::write(&list, r#"{"profiles":{}}"#).map_err(failed(&list))?;
    lend_game(job, &target, game).await?;

    let mut command = java_command(&java, &folder);
    // Relative ones, as Java loses the letters of a path that the code page of Windows
    // does not have when it is given whole.
    command
        .args(["-Djava.awt.headless=true", "-Duser.home=home", "-jar", JAR])
        .env("APPDATA", &home)
        .env("LOCALAPPDATA", &home)
        .env("USERPROFILE", &home)
        .env("TEMP", &temp)
        .env("TMP", &temp);
    match kind {
        LoaderKind::NeoForge => command.args(["--install-client", TARGET]),
        _ => command.args(["--installClient", TARGET, "--mirror", FORGE_MAVEN]),
    };
    job.tell(Progress::Step(Step::Setup));
    // An installer writes its version file before it knows that it can finish, so only
    // its ending well says anything.
    run_command(command, &job.tx, &work.stragglers).await?;

    let (id, game) = (id.to_owned(), game.to_owned());
    // Hashing a large game takes a while. The folder goes along, so that it is not
    // removed while it is read.
    blocking(move || {
        let made = look(&work.path().join(TARGET), &profile, id, game)?;
        Ok(Made {
            _work: Some(work),
            ..made
        })
    })
    .await
}

/// Puts the game of the user, if it is there, where the installer would fetch it to,
/// which saves fetching it once more. Only if it is Mojang's own: an installer takes
/// a jar that is there without looking at it, and NeoForge names no hash for what it
/// makes of it.
async fn lend_game(job: &Job, target: &Path, game: &str) -> Result<()> {
    let file = Path::new("versions").join(game).join(format!("{game}.jar"));
    no_link(&job.minecraft, &file)?;
    let theirs = job.minecraft.join(&file);
    if !theirs.is_file() {
        return Ok(());
    }
    // Without the hash the installer fetches the game itself.
    let Ok(sha1) = mojang_client_sha1(&*job.outside, game).await else {
        return Ok(());
    };
    let ours = target.join(&file);
    blocking(move || {
        let folder = ours
            .parent()
            .expect("it has the name of a version before it");
        std::fs::create_dir_all(folder).map_err(failed(folder))?;
        // The copy is looked at, as theirs may be written to meanwhile.
        if std::fs::copy(&theirs, &ours).is_err() || !has_sha1(&ours, &sha1) {
            match std::fs::remove_file(&ours) {
                Err(error) if error.kind() != ErrorKind::NotFound => {
                    return Err(failed(&ours)(error).into());
                }
                _ => {}
            }
        }
        Ok(())
    })
    .await
}

fn profile(jar: &Path) -> Result<Profile> {
    let unreadable = || Error::BadLoader("the installer cannot be read");
    let file = File::open(jar).map_err(failed(jar))?;
    let mut zip = zip::ZipArchive::new(file).map_err(|_| unreadable())?;
    let entry = zip
        .by_name("install_profile.json")
        .map_err(|_| unreadable())?;
    let mut text = Vec::new();
    entry
        .take(MAX_VERSION)
        .read_to_end(&mut text)
        .map_err(|_| unreadable())?;
    let profile: Value = serde_json::from_slice(&text).map_err(|_| unreadable())?;
    // The installers of old open a window, whatever they are told.
    if profile.get("versionInfo").is_some() {
        return Err(Error::LoaderTooOld);
    }
    serde_json::from_value(profile).map_err(|_| unreadable())
}

/// Looks through what the installer left in `target`: names, links, and every hash
/// that is named for a file, by the version file and by the installer itself.
fn look(target: &Path, profile: &Profile, id: String, game: String) -> Result<Made> {
    let libraries = target.join("libraries");
    let versions = target.join("versions");
    let folder = versions.join(&id);
    for part in [target, &versions, &folder] {
        if !is_folder(part) {
            return Err(Error::BadLoader("the installer left no version"));
        }
    }
    let files = files_in(&libraries)?;

    let path = target.join(version_path(&id));
    if !std::fs::symlink_metadata(&path).is_ok_and(|found| found.is_file()) {
        return Err(Error::BadLoader("the installer left no version"));
    }
    let text = mcsm_core::store::read_up_to(&path, MAX_VERSION).map_err(failed(&path))?;
    let version: VersionFile = serde_json::from_slice(&text)
        .map_err(|_| Error::BadLoader("its version file cannot be read"))?;
    version.check(&id, &game)?;

    for listed in version.named(true)? {
        let at = libraries.join(&listed.path);
        if !at.is_file() {
            return Err(Error::BadLoader("a file it names is not there"));
        }
        if !listed.is_at(&at).map_err(failed(&at))? {
            return Err(mismatch(&at));
        }
    }
    for library in &profile.libraries {
        if let Some(listed) = library.file()? {
            let at = libraries.join(&listed.path);
            if at.is_file() && !listed.is_at(&at).map_err(failed(&at))? {
                return Err(mismatch(&at));
            }
        }
    }
    // The patched game, which not every version file names.
    if let Some(path) = data_file(profile, "PATCHED")?
        && !libraries.join(&path).is_file()
    {
        return Err(Error::BadLoader("the game was not patched"));
    }
    // No step of Forge's for 1.20.1 looks at the hash it names for that.
    for (key, value) in &profile.data {
        let Some(name) = key.strip_suffix("_SHA") else {
            continue;
        };
        let Some(path) = data_file(profile, name)? else {
            continue;
        };
        let at = libraries.join(&path);
        if at.is_file() && !has_sha1(&at, value.client.trim_matches('\'')) {
            return Err(mismatch(&at));
        }
    }

    let libraries = files
        .into_iter()
        .map(|path| MadeLibrary {
            from: libraries.join(&path),
            path,
        })
        .collect();
    Ok(Made {
        id,
        game,
        version_file: text,
        libraries,
        all: true,
        _work: None,
    })
}

/// The file of the client that `name` of the installer's data stands for, if it
/// stands for one.
fn data_file(profile: &Profile, name: &str) -> Result<Option<PathBuf>> {
    profile
        .data
        .get(name)
        .and_then(|it| it.client.strip_prefix('[')?.strip_suffix(']'))
        .map(maven_path)
        .transpose()
}

fn mismatch(file: &Path) -> Error {
    let file = file.file_name().unwrap_or_default();
    mcsm_core::Error::HashMismatch {
        file: file.to_string_lossy().into_owned(),
    }
    .into()
}

fn is_folder(path: &Path) -> bool {
    // A link to a folder is none here.
    std::fs::symlink_metadata(path).is_ok_and(|found| found.is_dir())
}

/// All files under `root`, by the way from there. A link, or a name that is none a
/// file should have, refuses all of it.
pub(super) fn files_in(root: &Path) -> Result<Vec<PathBuf>> {
    let odd = || Error::BadLoader("the installer left a link or a strange name");
    if !is_folder(root) {
        return Err(odd());
    }
    let mut files = Vec::new();
    let mut folders = vec![PathBuf::new()];
    while let Some(folder) = folders.pop() {
        let at = root.join(&folder);
        for entry in std::fs::read_dir(&at).map_err(failed(&at))? {
            let entry: std::fs::DirEntry = entry.map_err(failed(&at))?;
            let kind = entry.file_type().map_err(failed(&at))?;
            let name = entry.file_name();
            if kind.is_symlink() || !name.to_str().is_some_and(is_file_name) {
                return Err(odd());
            }
            if kind.is_dir() {
                folders.push(folder.join(name));
            } else {
                files.push(folder.join(name));
            }
        }
    }
    Ok(files)
}
