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
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use async_trait::async_trait;
use mcsm_core::store::{read_up_to, write_atomic, write_atomic_unheld};
use serde_json::{Map, Value, json};
use windows_sys::Win32::System::SystemInformation::GetSystemTime;

use super::pc::{LAUNCHER, is_java};
use super::profiles::{Entry, ID, game_dir, with_entry, without_entry};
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

/// The names of the programs of both launchers.
const PROGRAMS: [&str; 2] = [LAUNCHER, "Minecraft.exe"];
/// The file among the backups that says which version the game beside ours is of.
const JAR_OF: &str = "jar-of";

/// What our version is called once it is on its way out.
const GONE: &str = "oli-launcher.gone";
/// The most memory that is given when the PC does not tell how much it has.
const MEMORY_UNKNOWN: u32 = 4096;

/// Clones of one share its turn: only one of them starts or removes at a time.
#[derive(Clone)]
pub struct Official {
    minecraft: PathBuf,
    backups: PathBuf,
    pc: Arc<dyn Pc>,
    turn: Arc<tokio::sync::Mutex<()>>,
    /// Where the old launcher was seen running, as it can lie anywhere.
    seen: Arc<Mutex<Option<PathBuf>>>,
    /// How many starts there were.
    starts: Arc<AtomicU64>,
}

/// A file that was changed, to be taken back if what follows fails.
struct Done {
    path: PathBuf,
    /// `None` if there was none.
    before: Option<Vec<u8>>,
    after: Vec<u8>,
}

impl Official {
    /// `minecraft` is the folder of the official launcher, `.minecraft`. In `backups`
    /// its lists of installations are kept as they were before the first change, and
    /// beside them as they were before the last one.
    pub fn new(minecraft: PathBuf, backups: PathBuf) -> Official {
        Official::on(Arc::new(ThisPc), minecraft, backups)
    }

    /// As [`Official::new`], on a PC that is given.
    pub fn on(pc: Arc<dyn Pc>, minecraft: PathBuf, backups: PathBuf) -> Official {
        Official {
            minecraft,
            backups,
            pc,
            turn: Arc::default(),
            seen: Arc::default(),
            starts: Arc::default(),
        }
    }

    /// Takes our entry and our version away again. Everything else stays. If it stops
    /// half way, the next call does the rest.
    pub async fn remove(&self) -> Result<()> {
        self.in_turn(Official::remove_now).await
    }

    /// Does `work` once nobody else is at it. It waits for files that others have open,
    /// so it has a thread of its own, and goes on to its end there with its turn even
    /// if nobody waits for it any more.
    async fn in_turn<T: Send + 'static>(
        &self,
        work: impl FnOnce(&Official) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let turn = self.turn.clone().lock_owned().await;
        let official = self.clone();
        tokio::task::spawn_blocking(move || {
            let _turn = turn;
            work(&official)
        })
        .await
        .unwrap_or_else(|failed| std::panic::resume_unwind(failed.into_panic()))
    }

    fn remove_now(&self) -> Result<()> {
        let folders = self.game_folders();
        self.may_write(&folders)?;
        let lists = self.lists(&without_entry)?;
        let mut done = Vec::new();
        for name in lists {
            self.settle_backup(name)?;
            if let Err(error) = self.edit_list(name, &without_entry, &folders, &mut done) {
                self.take_back(done, &folders);
                return Err(error);
            }
        }
        // Only now that nothing names it any more.
        self.forget_jar()?;
        self.may_write(&folders)?;
        let leaving = self.minecraft.join("versions").join(GONE);
        gone(&leaving, std::fs::remove_dir_all(&leaving))?;
        // In one step, so that never half a version has its name.
        let folder = self.version_folder();
        gone(&folder, std::fs::rename(&folder, &leaving))?;
        gone(&leaving, std::fs::remove_dir_all(&leaving))
    }

    fn start_now(&self, launch: &Launch) -> Result<Started> {
        let mut folders = self.game_folders();
        folders.push(plain(&launch.game_dir));
        self.may_write(&folders)?;
        let installed = self.installed();
        if installed.is_empty() {
            return Err(Error::NotReady(Ready::NoLauncher));
        }
        // The one that has been used, if there are both.
        let launcher = installed
            .into_iter()
            .find(|it| self.minecraft.join(list_of(it)).is_file())
            .ok_or(Error::NeverOpened)?;
        let version = self.version(launch)?;
        let entry = Entry {
            name: "oli launcher",
            kind: "custom",
            game_dir: launch.game_dir.to_str().ok_or(Error::BadFolder)?.to_owned(),
            java_args: version.java_args.clone(),
            last_version_id: ID,
            last_used: now(),
        };
        let mut done = Vec::new();
        if let Err(error) = self.write(&version.file, &entry, &folders, &mut done) {
            self.take_back(done, &folders);
            return Err(error);
        }
        let started = Started::new(self, &launch.game_dir, version.left_out);
        if self.pc.open(&launcher) {
            Ok(started)
        } else {
            Err(Error::NotOpened)
        }
    }

    /// Writes our version and then our entry into each list, which is all understood
    /// before the first is changed.
    fn write(
        &self,
        version: &Map<String, Value>,
        entry: &Entry,
        folders: &[String],
        done: &mut Vec<Done>,
    ) -> Result<()> {
        let edit = |text: &[u8]| with_entry(text, entry);
        let lists = self.lists(&edit)?;
        std::fs::create_dir_all(&self.backups).map_err(io(&self.backups))?;
        for name in &lists {
            self.settle_backup(name)?;
            self.find_first_backup(name)?;
        }

        let folder = self.version_folder();
        let path = folder.join(format!("{ID}.json"));
        let before = read(&path, MAX_VERSION)?;
        let after = Value::Object(version.clone()).to_string().into_bytes();
        self.may_write(folders)?;
        std::fs::create_dir_all(&folder).map_err(io(&folder))?;
        // Told of before it is there, so that also the folder goes again.
        done.push(Done {
            path: path.clone(),
            before: before.clone(),
            after: after.clone(),
        });
        if !self.exchange(&path, before.as_deref(), &after, folders)? {
            return Err(mcsm_core::Error::ChangedOnDisk(path).into());
        }

        for name in &lists {
            self.edit_list(name, &edit, folders, done)?;
        }
        self.remove_other_jar(version, folders)?;
        // What the first change that has worked replaced. Until it is written, the one
        // of the last change is the same.
        for name in &lists {
            let first = self.backups.join(name);
            let list = self.minecraft.join(name);
            if let Some(Done {
                before: Some(text), ..
            }) = done.iter().find(|it| it.path == list)
                && !first.exists()
            {
                write_atomic(&first, text)?;
            }
        }
        Ok(())
    }

    /// Whether nothing is in the way of writing: no link, and neither the launcher nor
    /// the game is open. Asked again before each thing that is written or removed.
    fn may_write(&self, folders: &[String]) -> Result<()> {
        let version = self.version_folder();
        let versions = self.minecraft.join("versions");
        for (name, path) in [
            (OLD_LIST, self.minecraft.join(OLD_LIST)),
            (STORE_LIST, self.minecraft.join(STORE_LIST)),
            ("versions", versions),
            (r"versions\oli-launcher", version),
        ] {
            if std::fs::symlink_metadata(path).is_ok_and(|it| it.file_type().is_symlink()) {
                return Err(Error::Linked(name));
            }
        }
        match self.open_now(folders) {
            Some(open) => Err(Error::NotReady(open)),
            None => Ok(()),
        }
    }

    /// Puts `after` in the place of a file that is still as it was `before`. `false` if
    /// it is not.
    ///
    /// A launcher that opens, or writes, in the moment between the last look and the
    /// exchange is not noticed: Windows cannot do both in one step. Such a launcher has
    /// read one of the two lists whole, and what was replaced as we saw it is among the
    /// backups.
    fn exchange(
        &self,
        path: &Path,
        before: Option<&[u8]>,
        after: &[u8],
        folders: &[String],
    ) -> Result<bool> {
        let mut refused = None;
        let saved = write_atomic_unheld(path, after, || {
            refused = self.may_write(folders).err();
            if refused.is_none() && read(path, MAX_LIST)?.as_deref() == before {
                Ok(())
            } else {
                Err(mcsm_core::Error::ChangedOnDisk(path.to_path_buf()))
            }
        });
        if let Some(error) = refused {
            return Err(error);
        }
        match saved {
            Err(mcsm_core::Error::ChangedOnDisk(_)) => Ok(false),
            saved => Ok(saved.map(|()| true)?),
        }
    }

    /// The lists there are, if `edit` understands each of them.
    fn lists(&self, edit: &dyn Fn(&[u8]) -> Option<Vec<u8>>) -> Result<Vec<&'static str>> {
        let mut lists = Vec::new();
        for name in [OLD_LIST, STORE_LIST] {
            if let Some(text) = read(&self.minecraft.join(name), MAX_LIST)? {
                edit(&text).ok_or(Error::StrangeProfiles(name))?;
                lists.push(name);
            }
        }
        Ok(lists)
    }

    fn edit_list(
        &self,
        name: &'static str,
        edit: &dyn Fn(&[u8]) -> Option<Vec<u8>>,
        folders: &[String],
        done: &mut Vec<Done>,
    ) -> Result<()> {
        let path = self.minecraft.join(name);
        let changed = || mcsm_core::Error::ChangedOnDisk(path.clone());
        for _ in 0..TRIES {
            let before = read(&path, MAX_LIST)?.ok_or_else(changed)?;
            let after = edit(&before).ok_or(Error::StrangeProfiles(name))?;
            if after == before {
                return Ok(());
            }
            std::fs::create_dir_all(&self.backups).map_err(io(&self.backups))?;
            // It is the last backup only once it was replaced.
            let next = self.next_backup(name);
            write_atomic(&next, &before)?;
            let exchanged = self.exchange(&path, Some(&before), &after, folders);
            if !matches!(exchanged, Ok(true)) {
                // If it stays, the next change sees that it is of no use.
                let _ = std::fs::remove_file(&next);
            }
            if exchanged? {
                done.push(Done {
                    path,
                    before: Some(before),
                    after,
                });
                let last = self.last_backup(name);
                std::fs::rename(&next, &last).map_err(io(&last))?;
                return Ok(());
            }
        }
        Err(changed().into())
    }

    /// Takes back what was done, the last first, where it is still as we left it. Once
    /// something stays, what was done before it does too, as they belong together.
    fn take_back(&self, done: Vec<Done>, folders: &[String]) {
        let version = self.version_folder();
        for Done {
            path,
            before,
            after,
        } in done.into_iter().rev()
        {
            let ours = path.starts_with(&version);
            let taken = if !ours {
                let before = before.unwrap_or_default();
                self.exchange(&path, Some(&after), &before, folders)
            } else {
                // Only we write this file, so it goes back also under a launcher that
                // has opened meanwhile: its lists name the version from before.
                take_back_version(&path, before.as_deref(), &after)
            };
            if !matches!(taken, Ok(true)) {
                tracing::warn!("a change for the official launcher could not be taken back");
                return;
            }
        }
    }

    fn last_backup(&self, name: &str) -> PathBuf {
        self.backups.join(format!("{name}.last"))
    }

    /// Where a list is kept while it is being replaced.
    fn next_backup(&self, name: &str) -> PathBuf {
        self.backups.join(format!("{name}.next"))
    }

    /// Sees to what a crash has left of a change. If the list is still what was to be
    /// replaced, it was not. Otherwise that is the last backup.
    fn settle_backup(&self, name: &str) -> Result<()> {
        let next = self.next_backup(name);
        let Some(kept) = read(&next, MAX_LIST)? else {
            return Ok(());
        };
        if read(&self.minecraft.join(name), MAX_LIST)? == Some(kept) {
            gone(&next, std::fs::remove_file(&next))
        } else {
            let last = self.last_backup(name);
            Ok(std::fs::rename(&next, &last).map_err(io(&last))?)
        }
    }

    /// Makes up for a first backup that a crash right after the first change kept from
    /// being made: what that change replaced is still there as the last one.
    fn find_first_backup(&self, name: &str) -> Result<()> {
        let first = self.backups.join(name);
        if first.exists() {
            return Ok(());
        }
        let has_ours = |text: &[u8]| without_entry(text).is_some_and(|without| without != text);
        let list = read(&self.minecraft.join(name), MAX_LIST)?;
        let last = read(&self.last_backup(name), MAX_LIST)?;
        if let (Some(list), Some(last)) = (list, last)
            && has_ours(&list)
            && !has_ours(&last)
        {
            write_atomic(&first, &last)?;
        }
        Ok(())
    }

    /// What must be closed first. `folders` are those a game of ours works in.
    fn open_now(&self, folders: &[String]) -> Option<Ready> {
        let Some(running) = self.running() else {
            // Rather asked to close it than lose what it writes.
            return Some(Ready::LauncherOpen);
        };
        let is_launcher = |it: &Running| {
            PROGRAMS
                .iter()
                .any(|name| it.name.eq_ignore_ascii_case(name))
        };
        if self.game(&running, folders).is_some() {
            Some(Ready::GameOpen)
        } else if running.iter().any(is_launcher) {
            Some(Ready::LauncherOpen)
        } else {
            None
        }
    }

    /// What runs, `None` if Windows does not tell. Notes where the old launcher is.
    pub(super) fn running(&self) -> Option<Vec<Running>> {
        let running = match self.pc.running() {
            Ok(running) => running,
            Err(error) => {
                tracing::warn!(code = error.raw_os_error(), "cannot see what runs");
                return None;
            }
        };
        let old = running
            .iter()
            .filter(|it| it.name.eq_ignore_ascii_case(LAUNCHER))
            .find_map(|it| it.program.clone());
        if old.is_some() {
            *self.seen.lock().unwrap_or_else(PoisonError::into_inner) = old;
        }
        Some(running)
    }

    /// The game among what runs that works in one of `folders`. If Windows does not
    /// tell where one works, one with the Java of the official launcher is taken for it.
    pub(super) fn game<'a>(
        &self,
        running: &'a [Running],
        folders: &[String],
    ) -> Option<&'a Running> {
        let places = self.places();
        running
            .iter()
            .filter(|it| is_java(&it.name))
            .find(|it| match (&it.folder, &it.program) {
                (Some(folder), _) => folders.contains(&plain(folder)),
                (None, Some(program)) => is_official(program, &places),
                (None, None) => false,
            })
    }

    /// The number of a start that begins now.
    pub(super) fn next_start(&self) -> u64 {
        self.starts.fetch_add(1, Ordering::Relaxed) + 1
    }

    pub(super) fn last_start(&self) -> u64 {
        self.starts.load(Ordering::Relaxed)
    }

    /// The launchers there are, also one that only was seen running.
    fn installed(&self) -> Vec<Installed> {
        let mut installed = self.pc.installed();
        let seen = self.seen.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(program) = seen.clone()
            && !installed.iter().any(|it| matches!(it, Installed::Old(_)))
        {
            installed.push(Installed::Old(program));
        }
        installed
    }

    /// The folders the Java of the launchers can be in, besides those that are known by
    /// their name.
    fn places(&self) -> Vec<String> {
        let old = self.installed().into_iter().filter_map(|it| match it {
            Installed::Old(program) => program.parent().map(Path::to_path_buf),
            Installed::Store => None,
        });
        old.chain([self.minecraft.join("runtime")])
            .map(|folder| plain(&folder) + r"\")
            .collect()
    }

    /// The folders our entries have the game in.
    fn game_folders(&self) -> Vec<String> {
        [OLD_LIST, STORE_LIST]
            .iter()
            .filter_map(|name| read(&self.minecraft.join(name), MAX_LIST).ok()?)
            .filter_map(|text| game_dir(&text))
            .map(|folder| plain(Path::new(&folder)))
            .collect()
    }

    /// Removes the game the launcher has put beside our version if it is of another one,
    /// so that it is not taken for this one's. That is written down apart from the
    /// version: a crash on the way must not make an old game look like the new one.
    fn remove_other_jar(&self, version: &Map<String, Value>, folders: &[String]) -> Result<()> {
        let game = version
            .get("inheritsFrom")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let note = self.backups.join(JAR_OF);
        if read(&note, MAX_VERSION)?.as_deref() == Some(game.as_bytes()) {
            return Ok(());
        }
        self.forget_jar()?;
        self.may_write(folders)?;
        let jar = self.version_folder().join(format!("{ID}.jar"));
        gone(&jar, std::fs::remove_file(&jar))?;
        // Without it the game is only fetched once more.
        if write_atomic(&note, game.as_bytes()).is_err() {
            tracing::warn!("cannot note which version the game is of");
        }
        Ok(())
    }

    fn forget_jar(&self) -> Result<()> {
        let note = self.backups.join(JAR_OF);
        gone(&note, std::fs::remove_file(&note))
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
        let most = self.pc.memory_mb().unwrap_or(MEMORY_UNKNOWN);
        let mut java_args = vec![format!("-Xmx{}M", launch.memory_mb.min(most))];
        // The file of an old version has no place for options, and the launcher parts
        // the text in the entry at each space.
        let old = game[..] < [1, 13][..];
        let (options, left_out) = launch.jvm.iter().cloned().partition(|it| {
            can_be_passed(it) && !sets_memory(it) && !(old && it.contains(char::is_whitespace))
        });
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
}

#[async_trait]
impl Start for Official {
    fn ready(&self) -> Ready {
        if let Some(open) = self.open_now(&self.game_folders()) {
            open
        } else if self.installed().is_empty() {
            Ready::NoLauncher
        } else {
            Ready::Yes
        }
    }

    async fn start(&self, launch: &Launch) -> Result<Started> {
        let launch = launch.clone();
        self.in_turn(move |official| official.start_now(&launch))
            .await
    }
}

/// Puts our version back as it was before, or away if there was none. `false` if it is
/// not what we have written.
fn take_back_version(path: &Path, before: Option<&[u8]>, after: &[u8]) -> Result<bool> {
    let now = read(path, MAX_VERSION)?;
    if now.as_deref() == before {
        // It never came to be written.
    } else if now.as_deref() != Some(after) {
        return Ok(false);
    } else if let Some(before) = before {
        write_atomic(path, before)?;
    } else {
        gone(path, std::fs::remove_file(path))?;
    }
    if before.is_none()
        && let Some(folder) = path.parent()
    {
        // Only if nothing else is in it.
        let _ = std::fs::remove_dir(folder);
    }
    Ok(true)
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

/// Whether an option says how much memory Java takes. That is for the user to choose:
/// one of these could undo it, or keep Java from starting beside it.
fn sets_memory(option: &str) -> bool {
    const SHORT: [&str; 5] = ["-Xmx", "-Xms", "-Xmn", "-mx", "-ms"];
    const LONG: [&str; 13] = [
        "MaxHeapSize",
        "InitialHeapSize",
        "MinHeapSize",
        "SoftMaxHeapSize",
        "NewSize",
        "MaxNewSize",
        "MaxRAM",
        "MaxRAMPercentage",
        "InitialRAMPercentage",
        "MinRAMPercentage",
        "MaxRAMFraction",
        "InitialRAMFraction",
        "MinRAMFraction",
    ];
    SHORT.iter().any(|it| option.starts_with(it))
        || option == "-XX:+AggressiveHeap"
        || option
            .strip_prefix("-XX:")
            .and_then(|it| it.split_once('='))
            .is_some_and(|(name, _)| LONG.contains(&name))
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
    if let [y1, y2, b'w', w1, w2, b'a'..=b'z'] = id.as_bytes()
        && [y1, y2, w1, w2].iter().all(|it| it.is_ascii_digit())
    {
        // The weeks in which the arguments became other ones. Texts of one length are
        // in the order of their numbers.
        return Some(match &id[..5] {
            week if week >= "23w14" => vec![1, 20],
            week if week >= "17w43" => vec![1, 13],
            _ => vec![0],
        });
    }
    let short = |text: &str, most: usize| {
        let digits = (1..=most).contains(&text.len()) && text.bytes().all(|it| it.is_ascii_digit());
        digits.then(|| text.parse().ok()).flatten()
    };
    let (number, stage) = id.split_once('-').map_or((id, None), |(a, b)| (a, Some(b)));
    if let Some(stage) = stage {
        let of = ["pre", "rc", "snapshot"]
            .iter()
            .find_map(|it| stage.strip_prefix(it))?;
        let _: u32 = short(of.strip_prefix('-').unwrap_or(of), 2)?;
    }
    let number: Option<Vec<u32>> = number.split('.').map(|part| short(part, 3)).collect();
    number.filter(|number| (2..=3).contains(&number.len()))
}

/// A path to be compared with others: where it leads, if it is there, without what
/// Windows takes for the same.
pub(super) fn plain(path: &Path) -> String {
    let path = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let text = path.to_string_lossy().to_lowercase().replace('/', r"\");
    let text = text.strip_prefix(r"\\?\").unwrap_or(&text);
    text.trim_end_matches('\\').to_owned()
}

/// Whether a program is in one of the folders of the official launcher.
fn is_official(program: &Path, places: &[String]) -> bool {
    let program = plain(program);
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
