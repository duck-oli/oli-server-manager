//! The worlds of a server: which there are, putting one in from a folder or a
//! zip, using another one and deleting one.
//!
//! Nothing here writes into the world in use or the one before. A world that
//! comes in is put together in `.mcsm-import-*` of the server folder, and only
//! then appears under a name that nothing has. Nothing that is read from a zip
//! is trusted.

mod source;
mod started;

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use tokio_util::sync::CancellationToken;

use crate::backup::restore::{refuse_running, stopped};
use crate::backup::service::{Job, Stage, blocking};
use crate::backup::world::{loads_programs, path_of, resolved};
use crate::backup::{Backups, Cause, MayStop, Work};
use crate::config::{level_name, load, save_changes, world_path};
use crate::core_change::{DATA_FILES, Lands, Move, Verdict, Why, world_moves};
use crate::files::handles::{
    Identity, failed, hold, identity, is_sharing_violation, locate_directory, move_new,
};
use crate::files::{RelPath, Staging};
use crate::level::{LevelVersion, level_version};
use crate::model::{Server, ServerKind};
use crate::paths::{dir_name, may_look_at};
use crate::{Error, Result};
use source::Source;
use started::StartedFrom;

use super::OnBytes;

const LEVEL_FILE: &str = "level.dat";
/// The game holds a lock on this file in a world that is open.
const LOCK_FILE: &str = "session.lock";
/// What a server may keep beside a world: what its name adds to that of the
/// world, and the folder in it that holds what it is for, as it was made before
/// 26.1 and as it is since then.
const BESIDE: [(&str, &str, &str); 2] = [
    ("_nether", "DIM-1", "dimensions/minecraft/the_nether"),
    ("_the_end", "DIM1", "dimensions/minecraft/the_end"),
];
/// What a folder holds that has an overworld of its own.
const OVERWORLD: [&str; 2] = ["region", "dimensions/minecraft/overworld"];
/// The name of a world while it is put together.
const STAGED: &str = "world";
/// What is to stay free beside what is put in.
const SPARE: u64 = 256 * 1024 * 1024;

/// Which folder one is, whatever it is called by then.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FolderId(Identity);

impl FolderId {
    /// One with a number of one's own, for what stands in for the folders.
    #[doc(hidden)]
    pub fn stand_in(number: u64) -> FolderId {
        FolderId((0, number, 0))
    }
}

/// A world of a server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct World {
    pub name: String,
    /// The folders right in the server folder that are this world: its own, and
    /// those of the Nether and the End beside it.
    pub folders: Vec<String>,
    /// Which folders these are, one for each.
    pub ids: Vec<FolderId>,
    /// Whether the settings have the server open it.
    pub in_use: bool,
    /// When its `level.dat` was written last.
    pub last_played: Option<SystemTime>,
    /// The version that saved it, if it says.
    pub version: Option<LevelVersion>,
}

/// A world in a folder or a zip that can be put into a server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FoundWorld {
    /// Where it is there, with `/` between the names. Empty if it is all of it.
    pub at: String,
    pub name: String,
    /// What it takes once it is put in.
    pub size: u64,
    pub version: Option<LevelVersion>,
}

/// A world that was put into a server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PutWorld {
    /// The name it has there, which may be another than it came with.
    pub name: String,
    /// Why it is as it came, where this kind of server may not find its Nether
    /// or End.
    pub as_it_is: Option<Why>,
}

/// The worlds right in the server folder, the one in use first. A folder is one
/// if it has a `level.dat`; links, what the app puts together, the folders a
/// server loads programs from and those that hold what it is started from are
/// none. The Nether and the End beside a world are part of it where they are made
/// as the games make them.
pub fn worlds(server: &Server) -> Result<Vec<World>> {
    let root = resolved(&server.dir)?;
    let level = level_name(&load(&server.dir)?).to_string();
    let opened = opened(&server.dir, &[level])?;
    let started = StartedFrom::of(server, &root)?;
    let unread = |error| failed(&root, error);
    // By their names in small letters, as Windows takes a name in any.
    let mut folders = BTreeMap::new();
    for entry in std::fs::read_dir(&root).map_err(unread)? {
        let entry = entry.map_err(unread)?;
        // A link is neither a folder nor a file here.
        if !entry.file_type().map_err(unread)?.is_dir() {
            continue;
        }
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if !is_own(&name) && !loads_programs(&name) && !started.is_in(&root.join(&name)) {
            folders.insert(name.to_lowercase(), name);
        }
    }
    let is_world = |key: &str| {
        let name = folders.get(key);
        name.is_some_and(|name| root.join(name).join(LEVEL_FILE).is_file())
    };
    let has = |key: &str, folder: &str| {
        let name = folders.get(key);
        name.is_some_and(|name| root.join(name).join(folder).is_dir())
    };
    let mut found = Vec::new();
    for (key, name) in &folders {
        if !is_world(key) || is_beside(key, &is_world, &has) {
            continue;
        }
        let mut parts = vec![name.clone()];
        for (suffix, ..) in BESIDE {
            let other = format!("{key}{suffix}");
            if is_beside(&other, &is_world, &has) {
                parts.extend(folders.get(&other).cloned());
            }
        }
        let level = root.join(name).join(LEVEL_FILE);
        let ids = parts
            .iter()
            .map(|part| identity(&root.join(part)).map(FolderId))
            .collect::<Result<Vec<_>>>()?;
        let in_use = parts.iter().any(|part| overlaps(&root.join(part), &opened));
        found.push(World {
            name: name.clone(),
            folders: parts,
            ids,
            in_use,
            last_played: std::fs::metadata(&level)
                .and_then(|meta| meta.modified())
                .ok(),
            version: level_version(&level).ok().flatten(),
        });
    }
    // Stable, so the others stay by name.
    found.sort_by_key(|world| !world.in_use);
    Ok(found)
}

/// What the folders of `world` take. A link in them is not followed.
pub fn world_size(server: &Server, world: &World, cancel: &CancellationToken) -> Result<u64> {
    let root = resolved(&server.dir)?;
    let mut left: Vec<PathBuf> = world.folders.iter().map(|name| root.join(name)).collect();
    let mut size = 0;
    while let Some(folder) = left.pop() {
        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        let entries = match std::fs::read_dir(&folder) {
            Ok(entries) => entries,
            // A running server takes away what it does not need.
            Err(error) if error.kind() == ErrorKind::NotFound => continue,
            Err(error) => return Err(failed(&folder, error)),
        };
        for entry in entries {
            let entry = entry.map_err(|error| failed(&folder, error))?;
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            if meta.is_dir() {
                left.push(entry.path());
            } else if meta.is_file() {
                size += meta.len();
            }
        }
    }
    Ok(size)
}

/// The worlds in a folder or a zip, wherever they are in it. A zip that leads
/// out of itself, holds a link or a name Windows cannot keep, or two that it
/// takes for one, is refused as a whole.
pub fn worlds_in(source: &Path) -> Result<Vec<FoundWorld>> {
    let cancel = CancellationToken::new();
    let found = Source::open(source, &cancel)?.worlds(&cancel)?;
    Ok(found
        .into_iter()
        .map(|world| FoundWorld {
            version: world.version,
            at: world.at,
            name: world.name,
            size: world.size,
        })
        .collect())
}

impl Backups {
    /// Puts the world that is at `at` of the folder or zip `source` into the
    /// server `id`, which may be on, as [`worlds_in`] found it there. It gets a
    /// number if its name is taken. The Nether and the End go to where the kind
    /// of server looks for them, where that is known.
    ///
    /// Until all of it is there nothing of it is seen, and nothing is left of
    /// one that fails or is stopped by `cancel`.
    pub async fn put_world(
        self: &Arc<Self>,
        id: &str,
        source: &Path,
        at: &str,
        on: OnBytes,
        cancel: CancellationToken,
    ) -> Result<PutWorld> {
        let (this, server, source, at) = (
            self.clone(),
            id.to_string(),
            source.to_path_buf(),
            at.to_string(),
        );
        let stop = cancel.clone();
        let staged = blocking(move || unpacked(&this, &server, &source, &at, &on, &stop)).await?;
        // Not while a backup is put back or the core changes, after which the
        // server may look elsewhere for the Nether and the End.
        let turn = cancel.run_until_cancelled(self.turn(id)).await;
        let (this, server) = (self.clone(), id.to_string());
        // What was put together goes there too if this gives up.
        blocking(move || {
            let _turn = turn.ok_or(Error::Cancelled)?;
            let put = placed(&this, &server, staged, &cancel);
            this.has_changed();
            put
        })
        .await
    }

    /// Has the server `id` open the world `name` from its next start on. The
    /// world it opens now is backed up first, and stays where it is; if that
    /// fails nothing is changed.
    ///
    /// A server that runs is stopped for it, and is not started afterwards.
    /// Unless it `may_stop` the server, one that is on is left on: that is
    /// [`Error::AlreadyRunning`], or [`Error::RunSince`] with leave to stop
    /// another run than it has.
    pub async fn use_world(
        self: &Arc<Self>,
        id: &str,
        name: &str,
        may_stop: impl Into<MayStop>,
    ) -> Result<()> {
        let may_stop = may_stop.into();
        let (server, name) = (id.to_string(), name.to_string());
        let backed_up = self
            .run(id, Work::World, move |this, job| {
                change_world(this, job, &server, &name, may_stop)
            })
            .await?;
        if backed_up {
            self.tidy_all(true).await;
        }
        Ok(())
    }

    /// Moves the world `seen` of the server `id` to the Recycle Bin, with what
    /// is beside it. Not the one the settings name, nor one that is open:
    /// [`Error::WorldInUse`].
    pub async fn trash_world(self: &Arc<Self>, id: &str, seen: &World) -> Result<()> {
        let turn = self.turn(id).await;
        let (this, id, seen) = (self.clone(), id.to_string(), seen.clone());
        blocking(move || {
            let _turn = turn;
            let trashed = trash_now(&this, &id, &seen);
            this.has_changed();
            trashed
        })
        .await
    }
}

/// The world `name` of the server, [`Error::Changed`] if it has none so called.
fn listed(server: &Server, name: &str) -> Result<World> {
    let wanted = name.to_lowercase();
    let mut all = worlds(server)?.into_iter();
    all.find(|world| world.name.to_lowercase() == wanted)
        .ok_or_else(|| Error::Changed {
            name: name.to_string(),
        })
}

/// The places a server with these as `level-name` opens, as they really are: a
/// name can be a short one, or lead through a link.
fn opened(server_dir: &Path, level_names: &[String]) -> Result<Vec<PathBuf>> {
    let mut opened = Vec::new();
    for name in level_names {
        for suffix in ["", BESIDE[0].0, BESIDE[1].0] {
            opened.extend(real_place(server_dir, &format!("{name}{suffix}"))?);
        }
    }
    Ok(opened)
}

/// Where what is `written` as a `level-name` really is, if anything is there.
fn real_place(server_dir: &Path, written: &str) -> Result<Option<PathBuf>> {
    let Some(path) = written_path(server_dir, written) else {
        return Ok(None);
    };
    match std::fs::canonicalize(&path) {
        Ok(real) => Ok(Some(real)),
        Err(error) if is_nothing(&error) => Ok(None),
        Err(error) => Err(failed(&path, error)),
    }
}

/// Whether the folder of the world `level` is there. What cannot be looked at
/// may be it: that is an error.
fn is_made(server_dir: &Path, level: &str) -> Result<bool> {
    let Some(path) = written_path(server_dir, level) else {
        return Ok(false);
    };
    match std::fs::symlink_metadata(&path) {
        // A link is there, wherever it leads: a backup says that it takes none.
        Ok(meta) => Ok(!meta.is_file()),
        Err(error) if is_nothing(&error) => Ok(false),
        Err(error) => Err(failed(&path, error)),
    }
}

/// The path of what is `written` as a `level-name`, unless it is one that is not
/// looked at: then nothing is taken to be there.
fn written_path(server_dir: &Path, written: &str) -> Option<PathBuf> {
    match world_path(written) {
        Some(place) => Some(path_of(server_dir, &place)),
        // It leads elsewhere, maybe back.
        None => Some(server_dir.join(written)).filter(|path| may_look_at(path, server_dir)),
    }
}

/// Whether `error` says that there is nothing at a place.
fn is_nothing(error: &std::io::Error) -> bool {
    matches!(
        error.kind(),
        ErrorKind::NotFound | ErrorKind::NotADirectory | ErrorKind::InvalidFilename
    )
}

/// Whether the folder `key`, its name in small letters, belongs to the world
/// beside it: it is made as the Nether or the End of one, and what its name adds
/// is added to that of a world which belongs to none itself. `has` tells whether
/// a folder is in one of them.
fn is_beside(key: &str, is_world: &dyn Fn(&str) -> bool, has: &dyn Fn(&str, &str) -> bool) -> bool {
    BESIDE.iter().any(|(suffix, old, new)| {
        key.strip_suffix(suffix).is_some_and(|base| {
            (has(key, old) || has(key, new))
                && !OVERWORLD.iter().any(|folder| has(key, folder))
                && is_world(base)
                && !is_beside(base, is_world, has)
        })
    })
}

/// Whether the folder `path`, a resolved one, is one of the `opened`, in one, or
/// holds one.
fn overlaps(path: &Path, opened: &[PathBuf]) -> bool {
    opened
        .iter()
        .any(|open| open.starts_with(path) || path.starts_with(open))
}

/// Whether a program has the lock of the world in `folder`, as a server does for
/// every world it has open. One that cannot be looked at may be open: that is an
/// error.
fn is_open(folder: &Path) -> Result<bool> {
    let lock = folder.join(LOCK_FILE);
    match File::open(&lock).and_then(|mut file| file.read(&mut [0])) {
        Ok(_) => Ok(false),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) if is_sharing_violation(&error) => Ok(true),
        Err(error) => Err(failed(&lock, error)),
    }
}

/// Whether `name` is one of what the app puts together in a server folder.
fn is_own(name: &str) -> bool {
    let own = ".mcsm-";
    name.get(..own.len())
        .is_some_and(|start| start.eq_ignore_ascii_case(own))
}

/// See [`Backups::use_world`]. The caller has the turn of the server and that of
/// copying. Tells whether a backup was made.
fn change_world(
    this: &Backups,
    job: &Job,
    id: &str,
    name: &str,
    may_stop: MayStop,
) -> Result<bool> {
    // Before the server is stopped for it: for one in use already none is.
    let other = this.ctx.store.with_server(id, |server| {
        let world = listed(server, name)?;
        let level = level_name(&load(&server.dir)?).to_string();
        let root = resolved(&server.dir)?;
        // Only what the settings name: one beside it may be a world of its own.
        let used = real_place(&server.dir, &level)?;
        let folder = root.join(&world.name);
        if used.as_ref() == Some(&folder) {
            return Ok(None);
        }
        // Which folder it is, by which it is known again after the backup.
        let chosen = locate_directory(&folder).map_err(|error| failed(&folder, error))?;
        Ok(Some((world.name, chosen.0)))
    })?;
    let Some((name, chosen)) = other else {
        return Ok(false);
    };
    if this.restore_unfinished(id) {
        return Err(Error::RestoreUnfinished(id.to_string()));
    }
    // Before it is stopped: afterwards nothing tells what it was started with.
    let ran = this.supervisor.world(id);
    // Nor is it stopped if the backup that is made before the change takes
    // rights. None is made of a world that never was.
    let to_lose = ran.is_some()
        || this.ctx.store.with_server(id, |server| {
            let properties = load(&server.dir)?;
            is_made(&server.dir, level_name(&properties))
        })?;
    if to_lose {
        this.ask_for_backup_folder(id)?;
    }
    let _stopped = stopped(this, job, id, may_stop)?;
    let _kept = this.ctx.store.reserve_change(id)?;
    job.stage(Stage::Waiting);
    // The backup is to hold the world that ran, or else the one the settings
    // name. Only one that was never made has nothing to lose.
    let has_world = this.ctx.store.with_server(id, |server| {
        refuse_running(this, server)?;
        let level = match &ran {
            Some(level) => level.clone(),
            None => level_name(&load(&server.dir)?).to_string(),
        };
        let is_made = is_made(&server.dir, &level)?;
        // The server ran with it: it is gone, which is not that there was none.
        if !is_made && ran.is_some() {
            return Err(Error::NoWorld);
        }
        Ok(is_made)
    })?;
    if has_world {
        this.auto_of_world(job, id, Cause::BeforeWorld, true, ran.as_deref())?;
    }
    job.check()?;
    this.ctx.store.with_server_to_write(id, |server| {
        refuse_running(this, server)?;
        // The backup took a while: a world that is named and not there is made
        // anew by the game.
        let folder = resolved(&server.dir)?.join(&name);
        let is_still = match locate_directory(&folder) {
            Ok(found) => found.0 == chosen && folder.join(LEVEL_FILE).is_file(),
            Err(error) if is_nothing(&error) => false,
            Err(error) => return Err(failed(&folder, error)),
        };
        if !is_still {
            return Err(Error::Changed { name: name.clone() });
        }
        let change = BTreeMap::from([("level-name".to_string(), name.clone())]);
        save_changes(&server.dir, &change).map(drop)
    })?;
    // How the other one ended says nothing of this one.
    this.supervisor.has_other_world(id, false);
    Ok(has_world)
}

/// See [`Backups::trash_world`]. The caller has the turn of the server.
fn trash_now(this: &Backups, id: &str, seen: &World) -> Result<()> {
    // Which also keeps the server from being started meanwhile.
    this.ctx.store.with_server_to_write(id, |server| {
        // Looked at anew: what the server is started from may be in one by now.
        let world = listed(server, &seen.name)?;
        // The yes was for the folders that were there when it was asked.
        if world.ids != seen.ids {
            return Err(Error::Changed {
                name: seen.name.clone(),
            });
        }
        let mut named = vec![level_name(&load(&server.dir)?).to_string()];
        named.extend(this.supervisor.world(id));
        let opened = opened(&server.dir, &named)?;
        let root = resolved(&server.dir)?;
        for folder in &world.folders {
            let path = root.join(folder);
            if overlaps(&path, &opened) || is_open(&path)? {
                return Err(Error::WorldInUse);
            }
        }
        let folders = world.folders.iter().zip(&seen.ids);
        let folders = folders.map(|(folder, id)| Ok((RelPath::parse(folder)?, id.0)));
        let folders = folders.collect::<Result<Vec<_>>>()?;
        let mut files = this.ctx.store.files(server, this.supervisor.in_use(server));
        if let Some(bin) = &this.options.bin {
            files = files.with_bin(bin.clone());
        }
        // Its guards take every folder with a `level.dat` for one in use.
        files.trash_checked(&folders)
    })
}

/// A world that is put together in a server folder and not seen yet.
struct Staged {
    // Before the folder it is in is let go of.
    staging: Staging,
    _root: File,
    /// What is beside [`STAGED`] there, by the suffix.
    beside: Vec<&'static str>,
    /// The name it comes with.
    name: String,
}

fn unpacked(
    this: &Backups,
    id: &str,
    source: &Path,
    at: &str,
    on: &OnBytes,
    cancel: &CancellationToken,
) -> Result<Staged> {
    let mut source = Source::open(source, cancel)?;
    let found = source.worlds(cancel)?.into_iter();
    let found = { found }.find(|world| world.at == at);
    let world = found.ok_or_else(|| Error::Changed {
        name: at.rsplit('/').next().unwrap_or(at).to_string(),
    })?;
    this.ctx.store.with_server(id, |server| {
        let root = resolved(&server.dir)?;
        let held = hold(&root)?;
        let need = world.size.saturating_add(SPARE);
        let free = this.free_at(&root);
        if free.is_some_and(|free| free < need) {
            return Err(Error::DiskFull { need: Some(need) });
        }
        let staging = Staging::new(&root, Some(this.ctx.paths.state.clone()))?.for_unpacked();
        let room = free.map_or(u64::MAX, |free| free - SPARE);
        source.unpack(&world, staging.path(), room, on, cancel)?;
        Ok(Staged {
            staging,
            _root: held,
            beside: world.beside.iter().map(|(suffix, _)| *suffix).collect(),
            name: world.name.clone(),
        })
    })
}

/// Arranges what was unpacked for the kind of server that is there, and gives it
/// a name that nothing has. The caller has the turn of the server.
fn placed(
    this: &Backups,
    id: &str,
    staged: Staged,
    cancel: &CancellationToken,
) -> Result<PutWorld> {
    this.ctx.store.with_server_to_write(id, |server| {
        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        let dir = staged.staging.path();
        let as_it_is = arranged(this, dir, server.config.kind)?;
        let root = resolved(&server.dir)?;
        // A server that is on may be about to make its own.
        let mut running: Vec<String> = this.supervisor.world(id).into_iter().collect();
        if this.supervisor.in_use(server) {
            running.push(level_name(&load(&server.dir)?).to_string());
        }
        let name = free_name(&root, &staged.name, &running);
        // The Nether and the End first, so that the world appears with them.
        let parts = staged.beside.iter().copied().chain([""]);
        let mut moved: Vec<(PathBuf, PathBuf)> = Vec::new();
        for suffix in parts {
            let from = dir.join(format!("{STAGED}{suffix}"));
            let to = root.join(format!("{name}{suffix}"));
            if let Err(error) = move_new(&from, &to) {
                for (from, to) in moved {
                    // What cannot go back stays as a folder of its own.
                    let _ = move_new(&to, &from);
                }
                return Err(error);
            }
            moved.push((from, to));
        }
        Ok(PutWorld { name, as_it_is })
    })
}

/// The name a world that is called `wanted` gets in the server folder `root`: one
/// that nothing has, that no server loads programs from, that is not what a
/// server keeps beside another world, and that neither is nor has beside it what
/// the server has `open`.
fn free_name(root: &Path, wanted: &str, open: &[String]) -> String {
    let wanted = match is_own(wanted) {
        // It would not be seen.
        true => format!("_{wanted}"),
        false => wanted.to_string(),
    };
    let is_there = |name: &str| std::fs::symlink_metadata(root.join(name)).is_ok();
    let beside = [BESIDE[0].0, BESIDE[1].0];
    let taken = |name: &str| {
        let lower = name.to_lowercase();
        let all = ["", beside[0], beside[1]].map(|suffix| format!("{lower}{suffix}"));
        let is_of_another = beside.iter().any(|suffix| {
            let base = lower.strip_suffix(suffix);
            base.is_some_and(|base| !base.is_empty() && is_there(base))
        });
        let is_open = open.iter().any(|open| {
            let open = open.to_lowercase();
            all.contains(&open) || beside.iter().any(|s| lower == format!("{open}{s}"))
        });
        loads_programs(name) || all.iter().any(|name| is_there(name)) || is_of_another || is_open
    };
    dir_name(&wanted, &taken)
}

/// Moves what was unpacked into `dir` to where a server of the kind `to` looks
/// for it, by the one table of [`world_moves`]. Which kind it comes from is told
/// by how it is laid out. Says why it is as it came where the table does not
/// know.
fn arranged(this: &Backups, dir: &Path, to: ServerKind) -> Result<Option<Why>> {
    use ServerKind as Kind;
    let versions = this.ctx.catalog.versions(Kind::Vanilla, None).items;
    let is_split = BESIDE
        .iter()
        .any(|(suffix, ..)| dir.join(format!("{STAGED}{suffix}")).is_dir());
    let data = dir
        .join(STAGED)
        .join("dimensions/minecraft/overworld/data/minecraft");
    // What Paper alone keeps there: its clock of the world others have too.
    let is_paper = DATA_FILES
        .iter()
        .any(|(file, lands)| *lands == Lands::Free && data.join(file).is_file());
    // Before 26.1 Paper and Spigot kept a world alike.
    let is_new_spigot = || {
        let verdict = world_moves(dir, STAGED, Kind::Spigot, Kind::Vanilla, &versions);
        matches!(verdict, Ok(Verdict::Refused(Why::SpigotWorld)))
    };
    let from = if is_split && to == Kind::Spigot {
        Kind::Spigot
    } else if is_paper {
        Kind::Paper
    } else if !is_split {
        Kind::Vanilla
    } else if is_new_spigot() {
        Kind::Spigot
    } else {
        Kind::Paper
    };
    let moves = match world_moves(dir, STAGED, from, to, &versions) {
        Ok(Verdict::Fine) => return Ok(None),
        Ok(Verdict::Moves(moves)) => moves,
        Ok(Verdict::Refused(why)) => return Ok(Some(why)),
        // What version it is of cannot be told.
        Err(Error::BadLevelFile(_)) => return Ok(Some(Why::UnknownVersion)),
        Err(error) => return Err(error),
    };
    for Move { from, to, .. } in moves {
        let (from, to) = (path_of(dir, &from), path_of(dir, &to));
        if let Some(parent) = to.parent() {
            std::fs::create_dir_all(parent).map_err(|error| failed(parent, error))?;
        }
        // Over a file only where the table says so.
        std::fs::rename(&from, &to).map_err(|error| failed(&from, error))?;
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A path of the space of devices stands for one of the network here: it is
    /// on no drive of this PC either, and there is something at it to be found.
    fn by_no_drive(path: &Path) -> String {
        let named = format!(r"\\.\{}", path.display());
        assert!(Path::new(&named).exists(), "{named}");
        named
    }

    /// The settings of a folder of somebody else's can name any computer, which
    /// would be told who asks when a folder of its is looked at.
    #[test]
    fn a_level_name_that_leads_off_the_drives_of_this_pc_is_not_looked_at() {
        let temp = tempfile::tempdir().unwrap();
        let server = temp.path().join("server");
        let other = temp.path().join("other");
        std::fs::create_dir(&server).unwrap();
        std::fs::create_dir(&other).unwrap();
        let named = by_no_drive(&other);

        assert_eq!(real_place(&server, &named).unwrap(), None);
        assert!(!is_made(&server, &named).unwrap());
        // One that leaves the folder on a drive of this PC is looked at.
        assert!(real_place(&server, r"..\other").unwrap().is_some());
        assert!(is_made(&server, r"..\other").unwrap());
    }

    /// A server that is kept on a share goes on as it did.
    #[test]
    fn what_lies_in_the_server_folder_is_looked_at_wherever_that_is() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(temp.path().join("server/world")).unwrap();
        let server = PathBuf::from(by_no_drive(&temp.path().join("server")));
        let full = server.join("World").display().to_string();

        for written in ["world", full.as_str()] {
            assert!(real_place(&server, written).unwrap().is_some(), "{written}");
            assert!(is_made(&server, written).unwrap(), "{written}");
        }
    }
}
