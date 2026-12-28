//! The way over the official launcher: one version and one entry are written into
//! its folder, and it is opened. The user presses play there.
//!
//! What is read there belongs to the user, or was fetched for them, and the launcher
//! may write at any time. So a list of installations is only exchanged for one that
//! was made of what stands there at that moment, and never while the launcher is
//! open: it would write its own over it when it closes.

use std::io::ErrorKind;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use mcsm_core::store::{read_up_to, write_atomic, write_atomic_if};
use serde_json::{Map, Value, json};
use windows_sys::Win32::System::SystemInformation::GetSystemTime;

use super::profiles::{Entry, ID, with_entry, without_entry};
use super::{Installed, Launch, Pc, Ready, Running, Start, Started, ThisPc};
use crate::{Error, Result};

/// The lists of installations: that of the old launcher, and the one the launcher of
/// the Store has beside it.
const OLD_LIST: &str = "launcher_profiles.json";
const STORE_LIST: &str = "launcher_profiles_microsoft_store.json";
/// Much more than either takes, with a picture for each installation.
const MAX_LIST: u64 = 64 * 1024 * 1024;
const MAX_VERSION: u64 = 16 * 1024 * 1024;
/// How often a list that changes meanwhile is begun anew.
const TRIES: u32 = 5;
/// The folder either launcher is in, and what begins that of the one of the Store.
const FOLDER: &str = "minecraft launcher";
const PACKAGE: &str = "microsoft.4297127d64ec6_";

/// The arguments of the versions before 1.13, which are one line. A file that
/// inherits such a version must have all of it.
const LINE: &str = "--username ${auth_player_name} --version ${version_name} --gameDir ${game_directory} --assetsDir ${assets_root} --assetIndex ${assets_index_name} --uuid ${auth_uuid} --accessToken ${auth_access_token}";
const LINE_FROM_1_9: &str = "--userType ${user_type} --versionType ${version_type}";
const LINE_BEFORE_1_9: &str = "--userProperties ${user_properties} --userType ${user_type}";

#[derive(Clone)]
pub struct Official {
    minecraft: PathBuf,
    backups: PathBuf,
    pc: Arc<dyn Pc>,
}

impl Official {
    /// `minecraft` is the folder of the official launcher, `.minecraft`. Its lists of
    /// installations are kept in `backups` as they were before the first change.
    pub fn new(minecraft: PathBuf, backups: PathBuf) -> Official {
        Official::on(Arc::new(ThisPc), minecraft, backups)
    }

    /// As [`Official::new`], on a PC that is given.
    pub fn on(pc: Arc<dyn Pc>, minecraft: PathBuf, backups: PathBuf) -> Official {
        Official {
            minecraft,
            backups,
            pc,
        }
    }

    /// Takes our entry and our version away again. Everything else stays.
    pub fn remove(&self) -> Result<()> {
        if let Some(open) = self.open_now() {
            return Err(Error::NotReady(open));
        }
        self.edit_lists(without_entry, || Ok(()))?;
        let folder = self.version_folder();
        gone(&folder, std::fs::remove_dir_all(&folder))
    }

    fn start_now(&self, launch: &Launch) -> Result<Started> {
        match self.ready() {
            Ready::Yes => {}
            not => return Err(Error::NotReady(not)),
        }
        // The one that has been used, if there are both.
        let launcher = self
            .pc
            .installed()
            .into_iter()
            .find(|it| self.minecraft.join(list_of(it)).is_file())
            .ok_or(Error::NeverOpened)?;
        let version = self.version(launch)?;
        let entry = Entry {
            name: "oli launcher",
            kind: "custom",
            game_dir: launch.game_dir.to_str().ok_or(Error::BadFolder)?.to_owned(),
            java_args: version.java_args,
            last_version_id: ID,
            last_used: now(),
        };
        self.edit_lists(
            |text| with_entry(text, &entry),
            || self.write_version(&version.file),
        )?;
        let started = Started::new(&launch.game_dir, version.left_out);
        if self.pc.open(&launcher) {
            Ok(started)
        } else {
            Err(Error::NotOpened)
        }
    }

    /// What must be closed first.
    fn open_now(&self) -> Option<Ready> {
        let running = match self.pc.running() {
            Ok(running) => running,
            Err(error) => {
                // Rather asked to close it than lose what it writes.
                tracing::warn!(code = error.raw_os_error(), "cannot see what runs");
                return Some(Ready::LauncherOpen);
            }
        };
        let places = self.places();
        let is = |it: &Running, names: [&str; 2], unknown: bool| {
            names.iter().any(|name| it.name.eq_ignore_ascii_case(name))
                && it
                    .program
                    .as_deref()
                    .map_or(unknown, |program| is_official(program, &places))
        };
        let game = |it| is(it, ["javaw.exe", "java.exe"], false);
        let launcher = |it| is(it, ["MinecraftLauncher.exe", "Minecraft.exe"], true);
        if running.iter().any(game) {
            Some(Ready::GameOpen)
        } else if running.iter().any(launcher) {
            Some(Ready::LauncherOpen)
        } else {
            None
        }
    }

    /// Folders the programs of the official launcher and its Java are in, besides
    /// those that are known by their name.
    fn places(&self) -> Vec<String> {
        let old = self.pc.installed().into_iter().filter_map(|it| match it {
            Installed::Old(program) => program.parent().map(Path::to_path_buf),
            Installed::Store => None,
        });
        old.chain([self.minecraft.join("runtime")])
            .map(|folder| lower(&folder) + r"\")
            .collect()
    }

    /// Changes each list there is. All are understood before `between` is done and
    /// the first is changed.
    fn edit_lists(
        &self,
        edit: impl Fn(&[u8]) -> Option<Vec<u8>>,
        between: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        let mut lists = Vec::new();
        for name in [OLD_LIST, STORE_LIST] {
            if let Some(text) = read(&self.minecraft.join(name), MAX_LIST)? {
                edit(&text).ok_or(Error::StrangeProfiles(name))?;
                lists.push(name);
            }
        }
        between()?;
        lists
            .into_iter()
            .try_for_each(|name| self.edit_list(name, &edit))
    }

    fn edit_list(&self, name: &'static str, edit: impl Fn(&[u8]) -> Option<Vec<u8>>) -> Result<()> {
        let path = self.minecraft.join(name);
        let backup = self.backups.join(name);
        let first = !backup.exists();
        let changed = || mcsm_core::Error::ChangedOnDisk(path.clone());
        for _ in 0..TRIES {
            let before = read(&path, MAX_LIST)?.ok_or_else(changed)?;
            let after = edit(&before).ok_or(Error::StrangeProfiles(name))?;
            if after == before {
                return Ok(());
            }
            if first {
                std::fs::create_dir_all(&self.backups).map_err(io(&self.backups))?;
                write_atomic(&backup, &before)?;
            }
            let mut opened = None;
            let saved = write_atomic_if(&path, &after, || {
                opened = self.open_now();
                let now = read(&path, MAX_LIST)?;
                if opened.is_none() && now.as_ref() == Some(&before) {
                    Ok(())
                } else {
                    Err(changed())
                }
            });
            if let Some(open) = opened {
                return Err(Error::NotReady(open));
            }
            match saved {
                Err(mcsm_core::Error::ChangedOnDisk(_)) => {}
                saved => return Ok(saved?),
            }
        }
        Err(changed().into())
    }

    fn version_folder(&self) -> PathBuf {
        self.minecraft.join("versions").join(ID)
    }

    /// The file of the version `id`, `None` if there is none.
    fn version_file(&self, id: &str) -> Result<Option<Map<String, Value>>> {
        let path = self.minecraft.join("versions").join(id);
        read(&path.join(format!("{id}.json")), MAX_VERSION)?
            .map(|text| serde_json::from_slice(&text).map_err(|_| Error::NoVersion))
            .transpose()
    }

    /// Our version for this start.
    fn version(&self, launch: &Launch) -> Result<Version> {
        let id = &launch.version;
        if !is_version_id(id) {
            return Err(Error::NoVersion);
        }
        // A copy of the loader's file, not one that inherits it: that would be two
        // steps to the game, which nobody promises to work.
        let (game, mut file) = match game_number(id) {
            Some(number) => {
                let file = json!({"inheritsFrom": id, "type": "release"});
                (number, file.as_object().cloned().unwrap_or_default())
            }
            None => {
                let file = self.version_file(id)?.ok_or(Error::NoVersion)?;
                let game = file.get("inheritsFrom").and_then(Value::as_str);
                (game.and_then(game_number).ok_or(Error::NoVersion)?, file)
            }
        };
        file.insert("id".into(), ID.into());

        let server = join(&game, launch.address);
        let mut java_args: Vec<String> = vec![format!("-Xmx{}M", launch.memory_mb)];
        // The file of an old version has no place for options, and the launcher parts
        // the text in the entry at each space.
        let old = game[..] < [1, 13][..];
        let (options, left_out) = launch
            .jvm
            .iter()
            .cloned()
            .partition(|it| can_be_passed(it) && !(old && it.contains(char::is_whitespace)));
        if old {
            let line = match file.get("minecraftArguments").and_then(Value::as_str) {
                Some(line) => line.to_owned(),
                None => self.line_of(&file, &game)?,
            };
            let line = format!("{line} {}", server.join(" "));
            file.insert("minecraftArguments".into(), line.into());
            java_args.extend(options);
        } else {
            let arguments = file.entry("arguments").or_insert_with(|| json!({}));
            for (key, more) in [("game", server), ("jvm", options)] {
                let all = arguments
                    .as_object_mut()
                    .ok_or(Error::NoVersion)?
                    .entry(key)
                    .or_insert_with(|| json!([]));
                all.as_array_mut()
                    .ok_or(Error::NoVersion)?
                    .extend(more.into_iter().map(Value::from));
            }
        }
        Ok(Version {
            file,
            java_args: java_args.join(" "),
            left_out,
        })
    }

    /// The arguments of the old version `file` inherits: its own, or if the launcher
    /// has not fetched it yet, those it is known to have.
    fn line_of(&self, file: &Map<String, Value>, game: &[u32]) -> Result<String> {
        let id = file.get("inheritsFrom").and_then(Value::as_str);
        let id = id.filter(|id| is_version_id(id)).ok_or(Error::NoVersion)?;
        if let Some(file) = self.version_file(id)?
            && let Some(line) = file.get("minecraftArguments").and_then(Value::as_str)
        {
            return Ok(line.to_owned());
        }
        if game < &[1, 7, 10][..] {
            return Err(Error::NoVersion);
        }
        let rest = if game < &[1, 9][..] {
            LINE_BEFORE_1_9
        } else {
            LINE_FROM_1_9
        };
        Ok(format!("{LINE} {rest}"))
    }

    fn write_version(&self, file: &Map<String, Value>) -> Result<()> {
        let folder = self.version_folder();
        std::fs::create_dir_all(&folder).map_err(io(&folder))?;
        // The launcher puts the game beside the file. That of another version must
        // not be taken for this one's.
        let same = self
            .version_file(ID)
            .is_ok_and(|old| old.is_some_and(|old| old["inheritsFrom"] == file["inheritsFrom"]));
        if !same {
            let jar = folder.join(format!("{ID}.jar"));
            gone(&jar, std::fs::remove_file(&jar))?;
        }
        let text = Value::Object(file.clone()).to_string();
        Ok(write_atomic(
            &folder.join(format!("{ID}.json")),
            text.as_bytes(),
        )?)
    }
}

#[async_trait]
impl Start for Official {
    fn ready(&self) -> Ready {
        if let Some(open) = self.open_now() {
            open
        } else if self.pc.installed().is_empty() {
            Ready::NoLauncher
        } else {
            Ready::Yes
        }
    }

    async fn start(&self, launch: &Launch) -> Result<Started> {
        let (official, launch) = (self.clone(), launch.clone());
        // It waits for files that another program has open.
        tokio::task::spawn_blocking(move || official.start_now(&launch))
            .await
            .unwrap_or_else(|failed| std::panic::resume_unwind(failed.into_panic()))
    }
}

/// What is written for one start.
struct Version {
    file: Map<String, Value>,
    java_args: String,
    left_out: Vec<String>,
}

fn list_of(launcher: &Installed) -> &'static str {
    match launcher {
        Installed::Store => STORE_LIST,
        Installed::Old(_) => OLD_LIST,
    }
}

/// How a version of the game is told to join a server.
fn join(game: &[u32], address: SocketAddr) -> Vec<String> {
    if game >= &[1, 20][..] {
        vec!["--quickPlayMultiplayer".into(), address.to_string()]
    } else {
        vec![
            "--server".into(),
            address.ip().to_string(),
            "--port".into(),
            address.port().to_string(),
        ]
    }
}

/// Whether an option for Java arrives as the one it is. The launcher fills in what
/// stands in `${}`, such as the token of the account, and how it writes a quote into
/// its command is not known: with one, or a backslash at the end of what it puts in
/// quotes itself, one option could become others.
fn can_be_passed(option: &str) -> bool {
    !option.is_empty()
        && !option.contains("${")
        && !option.contains(|c: char| c == '"' || c.is_control())
        && !(option.ends_with('\\') && option.contains(char::is_whitespace))
}

/// Whether it can be the name of a version, and not our own: one folder, never a way
/// to another.
fn is_version_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 200
        && !id.ends_with('.')
        && !id.eq_ignore_ascii_case(ID)
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._+-".contains(c))
}

/// The number of a version of the game, such as `1.20.1`, `1.20-pre1` or `23w14a`,
/// to be compared with others. `None` for anything else, such as a loader's.
fn game_number(id: &str) -> Option<Vec<u32>> {
    if let Some((year, week)) = id.split_once('w') {
        let week = week.get(..2).filter(|_| week.len() == 3)?;
        let at = year.parse::<u32>().ok()? * 100 + week.parse::<u32>().ok()?;
        // The weeks in which the arguments became other ones.
        return Some(match at {
            2314.. => vec![1, 20],
            1743.. => vec![1, 13],
            _ => vec![0],
        });
    }
    let (number, stage) = id.split_once('-').unwrap_or((id, "rc"));
    if !["pre", "rc", "snapshot"]
        .iter()
        .any(|it| stage.starts_with(it))
    {
        return None;
    }
    let number: Option<Vec<u32>> = number.split('.').map(|part| part.parse().ok()).collect();
    number.filter(|number| number.len() > 1)
}

fn lower(path: &Path) -> String {
    path.to_string_lossy().to_lowercase()
}

/// Whether a program is in one of the folders of the official launcher.
fn is_official(program: &Path, places: &[String]) -> bool {
    let program = lower(program);
    places.iter().any(|place| program.starts_with(place))
        || program
            .split('\\')
            .any(|part| part == FOLDER || part.starts_with(PACKAGE))
}

/// `None` when there is no such file.
fn read(path: &Path, limit: u64) -> Result<Option<Vec<u8>>, mcsm_core::Error> {
    match read_up_to(path, limit) {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(io(path)(error)),
    }
}

fn io(path: &Path) -> impl FnOnce(std::io::Error) -> mcsm_core::Error {
    let path = path.to_path_buf();
    |source| mcsm_core::Error::Io { path, source }
}

/// What came of removing something that may not have been there.
fn gone(path: &Path, removed: std::io::Result<()>) -> Result<()> {
    match removed {
        Err(error) if error.kind() != ErrorKind::NotFound => Err(io(path)(error).into()),
        _ => Ok(()),
    }
}

/// The time as the launcher writes it.
fn now() -> String {
    let mut time = Default::default();
    // SAFETY: `time` outlives the call.
    unsafe { GetSystemTime(&mut time) };
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
        time.wYear,
        time.wMonth,
        time.wDay,
        time.wHour,
        time.wMinute,
        time.wSecond,
        time.wMilliseconds
    )
}
