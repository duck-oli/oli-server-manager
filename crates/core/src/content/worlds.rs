//! The worlds of a server: which there are, putting one in from a folder or a
//! zip, using another one and deleting one.
//!
//! Nothing here writes into the world in use or the one before. A world that
//! comes in is put together in `.mcsm-import-*` of the server folder, and only
//! then appears under a name that nothing has. Nothing that is read from a zip
//! is trusted.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{File, OpenOptions};
use std::io::{self, BufReader, ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use tokio_util::sync::CancellationToken;
use zip::{ExtraField, ZipArchive};

use crate::backup::restore::{refuse_running, stopped};
use crate::backup::service::{Job, Stage, blocking};
use crate::backup::world::{loads_programs, path_of, resolved};
use crate::backup::{Backups, Cause, Work};
use crate::config::{level_name, load, save_changes, world_path};
use crate::core_change::{Move, Verdict, Why, world_moves};
use crate::files::handles::{failed, hold, is_sharing_violation, move_new};
use crate::files::{RelPath, Staging};
use crate::level::{LevelVersion, level_version, version_of};
use crate::model::{Server, ServerKind};
use crate::paths::{dir_name, is_file_name};
use crate::{Error, Result};

/// Is told the bytes that are done and, if it can be told, all there are, from
/// any thread.
pub type OnBytes = Arc<dyn Fn(u64, Option<u64>) + Send + Sync>;

const LEVEL_FILE: &str = "level.dat";
/// What the game writes a world to before it takes the place of the other.
const OLD_LEVEL_FILE: &str = "level.dat_old";
/// The game holds a lock on this file in a world that is open.
const LOCK_FILE: &str = "session.lock";
/// What a server may keep beside a world, and the folder in it that holds what
/// it is for.
const BESIDE: [(&str, &str); 2] = [("_nether", "DIM-1"), ("_the_end", "DIM1")];
/// What Paper keeps with the overworld since 26.1, and the others in the world
/// itself. By one of them it is told that a world is Paper's.
const PAPER_DATA: [&str; 5] = [
    "game_rules.dat",
    "scheduled_events.dat",
    "wandering_trader.dat",
    "weather.dat",
    "world_gen_settings.dat",
];
/// The name of a world while it is put together.
const STAGED: &str = "world";
/// The most entries of a zip or a folder that are looked at, and the most places
/// the entries of a zip name, their folders among them.
const MAX_ENTRIES: usize = 1_000_000;
/// The longest path a zip may name, in bytes. Every folder of every path is kept
/// in memory while a zip is looked through.
const MAX_PATH: usize = 1024;
/// How deep a path in one may go. Worlds go about ten deep.
const MAX_DEPTH: usize = 128;
/// The most that a zip may unpack to.
const MAX_BYTES: u64 = 500 << 30;
/// What is to stay free beside what is put in.
const SPARE: u64 = 256 * 1024 * 1024;
/// More than is read of a `level.dat` in a zip.
const MAX_LEVEL: u64 = 16 * 1024 * 1024;
const CHUNK: usize = 256 * 1024;

/// A world of a server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct World {
    pub name: String,
    /// The folders right in the server folder that are this world: its own, and
    /// those of the Nether and the End beside it.
    pub folders: Vec<String>,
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
/// if it has a `level.dat`; links, what the app puts together and the folders a
/// server loads programs from are none.
pub fn worlds(server: &Server) -> Result<Vec<World>> {
    let root = resolved(&server.dir)?;
    let level = level_name(&load(&server.dir)?).to_string();
    let opened = opened(&server.dir, &[level])?;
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
        if !is_own(&name) && !loads_programs(&name) {
            folders.insert(name.to_lowercase(), name);
        }
    }
    let has = |name: &str, file: &str| root.join(name).join(file).is_file();
    let is_world = |name: &str| has(name, LEVEL_FILE);
    let mut found = Vec::new();
    for (key, name) in folders.iter().filter(|(_, name)| is_world(name)) {
        let of_another = BESIDE.iter().any(|(suffix, _)| {
            let base = key.strip_suffix(suffix);
            base.and_then(|base| folders.get(base))
                .is_some_and(|base| is_world(base))
        });
        if of_another {
            continue;
        }
        let mut parts = vec![name.clone()];
        for (suffix, dimension) in BESIDE {
            let Some(beside) = folders.get(&format!("{key}{suffix}")) else {
                continue;
            };
            let is_part = is_world(beside)
                || has(beside, OLD_LEVEL_FILE)
                || root.join(beside).join(dimension).is_dir();
            if is_part {
                parts.push(beside.clone());
            }
        }
        let level = root.join(name).join(LEVEL_FILE);
        let in_use = parts.iter().any(|part| overlaps(&root.join(part), &opened));
        found.push(World {
            name: name.clone(),
            folders: parts,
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
    let mut source = Source::open(source, &CancellationToken::new())?;
    let found = source.worlds();
    Ok(found
        .into_iter()
        .map(|world| FoundWorld {
            version: source.version(&world),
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
    /// [`Error::AlreadyRunning`].
    pub async fn use_world(self: &Arc<Self>, id: &str, name: &str, may_stop: bool) -> Result<()> {
        let (server, name) = (id.to_string(), name.to_string());
        let backed_up = self
            .run(id, Work::World, move |this, job| {
                change_world(this, job, &server, &name, may_stop)
            })
            .await?;
        if backed_up {
            self.tidy_all().await;
        }
        Ok(())
    }

    /// Moves the world `name` of the server `id` to the Recycle Bin, with what
    /// is beside it. Not the one the settings name, nor one that is open:
    /// [`Error::WorldInUse`].
    pub async fn trash_world(self: &Arc<Self>, id: &str, name: &str) -> Result<()> {
        let turn = self.turn(id).await;
        let (this, id, name) = (self.clone(), id.to_string(), name.to_string());
        blocking(move || {
            let _turn = turn;
            let trashed = trash_now(&this, &id, &name);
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
            let written = format!("{name}{suffix}");
            let path = match world_path(&written) {
                Some(place) => path_of(server_dir, &place),
                // It leads elsewhere, maybe back.
                None => server_dir.join(&written),
            };
            match std::fs::canonicalize(&path) {
                Ok(real) => opened.push(real),
                Err(error)
                    if matches!(
                        error.kind(),
                        ErrorKind::NotFound | ErrorKind::NotADirectory | ErrorKind::InvalidFilename
                    ) => {}
                Err(error) => return Err(failed(&path, error)),
            }
        }
    }
    Ok(opened)
}

/// Whether the folder `path`, a resolved one, is one of the `opened`, in one, or
/// holds one.
fn overlaps(path: &Path, opened: &[PathBuf]) -> bool {
    opened
        .iter()
        .any(|open| open.starts_with(path) || path.starts_with(open))
}

/// Whether a program has the lock of the world in `folder`, as a server does for
/// every world it has open.
fn is_open(folder: &Path) -> bool {
    let read = File::open(folder.join(LOCK_FILE)).and_then(|mut file| file.read(&mut [0]));
    read.is_err_and(|error| is_sharing_violation(&error))
}

/// Whether `name` is one of what the app puts together in a server folder.
fn is_own(name: &str) -> bool {
    let own = ".mcsm-";
    name.get(..own.len())
        .is_some_and(|start| start.eq_ignore_ascii_case(own))
}

/// See [`Backups::use_world`]. The caller has the turn of the server and that of
/// copying. Tells whether a backup was made.
fn change_world(this: &Backups, job: &Job, id: &str, name: &str, may_stop: bool) -> Result<bool> {
    // Before the server is stopped for it: for one in use already none is.
    let other = this.ctx.store.with_server(id, |server| {
        let world = listed(server, name)?;
        let level = level_name(&load(&server.dir)?).to_string();
        let root = resolved(&server.dir)?;
        let used = opened(&server.dir, &[level])?;
        let is_used = used.contains(&root.join(&world.name));
        Ok((!is_used).then_some(world.name))
    })?;
    let Some(name) = other else {
        return Ok(false);
    };
    if this.restore_unfinished(id) {
        return Err(Error::RestoreUnfinished(id.to_string()));
    }
    let _stopped = stopped(this, job, id, may_stop)?;
    let _kept = this.ctx.store.reserve_change(id)?;
    job.stage(Stage::Waiting);
    // A world that is not made yet has nothing to lose.
    let has_world = this.ctx.store.with_server(id, |server| {
        refuse_running(this, server)?;
        let level = level_name(&load(&server.dir)?).to_string();
        let beside = ["", BESIDE[0].0, BESIDE[1].0];
        let is_there = |suffix: &&str| server.dir.join(format!("{level}{suffix}")).is_dir();
        Ok(!loads_programs(&level) && beside.iter().any(is_there))
    })?;
    if has_world {
        this.auto_now(job, id, Cause::BeforeWorld, true)?;
    }
    job.check()?;
    this.ctx.store.with_server_to_write(id, |server| {
        refuse_running(this, server)?;
        let change = BTreeMap::from([("level-name".to_string(), name.clone())]);
        save_changes(&server.dir, &change).map(drop)
    })?;
    // How the other one ended says nothing of this one.
    this.supervisor.has_other_world(id, false);
    Ok(has_world)
}

/// See [`Backups::trash_world`]. The caller has the turn of the server.
fn trash_now(this: &Backups, id: &str, name: &str) -> Result<()> {
    // Which also keeps the server from being started meanwhile.
    this.ctx.store.with_server_to_write(id, |server| {
        let world = listed(server, name)?;
        let mut named = vec![level_name(&load(&server.dir)?).to_string()];
        named.extend(this.supervisor.world(id));
        let opened = opened(&server.dir, &named)?;
        let root = resolved(&server.dir)?;
        let is_used = |folder: &String| {
            let path = root.join(folder);
            overlaps(&path, &opened) || is_open(&path)
        };
        if world.folders.iter().any(is_used) {
            return Err(Error::WorldInUse);
        }
        let folders = world.folders.iter().map(|folder| RelPath::parse(folder));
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
    let found = source.worlds().into_iter().find(|world| world.at == at);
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
        .any(|(suffix, _)| dir.join(format!("{STAGED}{suffix}")).is_dir());
    let data = dir
        .join(STAGED)
        .join("dimensions/minecraft/overworld/data/minecraft");
    let is_paper = PAPER_DATA.iter().any(|file| data.join(file).is_file());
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

/// What is in the folder or zip that a world is taken from.
struct Source {
    items: Vec<Item>,
    from: Origin,
    /// What a world that is all of it is called.
    name: String,
}

enum Origin {
    Folder(PathBuf),
    Zip(Box<ZipArchive<BufReader<File>>>),
}

struct Item {
    /// With `/` between the names.
    path: String,
    kind: ItemKind,
    /// Its entry in the zip.
    number: usize,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ItemKind {
    File(u64),
    Dir,
    /// Only of a folder: a zip with one is refused.
    Link,
}

/// A world as it was found in a source.
struct Spotted {
    at: String,
    name: String,
    size: u64,
    /// The folders there that are beside it, each with what its name adds.
    beside: Vec<(&'static str, String)>,
}

impl Source {
    fn open(path: &Path, cancel: &CancellationToken) -> Result<Source> {
        let meta = std::fs::metadata(path).map_err(|error| failed(path, error))?;
        let named = |name: Option<&std::ffi::OsStr>| {
            let name = name.and_then(|name| name.to_str());
            name.unwrap_or("world").to_string()
        };
        if meta.is_dir() {
            // As it is named on the disk, however it was reached.
            let real = std::fs::canonicalize(path).map_err(|error| failed(path, error))?;
            return Ok(Source {
                items: walked(&real, cancel)?,
                name: named(real.file_name()),
                from: Origin::Folder(real),
            });
        }
        let name = named(path.file_name());
        let file = File::open(path).map_err(|error| failed(path, error))?;
        let zip = ZipArchive::new(BufReader::new(file));
        let mut zip = zip.map_err(|_| Error::BadArchive(name.clone()))?;
        Ok(Source {
            items: entries(&mut zip, &name)?,
            from: Origin::Zip(Box::new(zip)),
            name: named(path.file_stem()),
        })
    }

    /// The folders with a `level.dat`, those beside one counted to it. One that
    /// is in another is part of that.
    fn worlds(&self) -> Vec<Spotted> {
        // Every folder there is, by its name in small letters.
        let mut folders: HashMap<String, &str> = HashMap::new();
        let mut files: HashSet<String> = HashSet::new();
        let mut levels = HashSet::new();
        for item in &self.items {
            let is_dir = item.kind == ItemKind::Dir;
            let own = is_dir.then_some(item.path.as_str());
            for folder in own.into_iter().chain(above(&item.path)) {
                folders.insert(folder.to_lowercase(), folder);
            }
            if matches!(item.kind, ItemKind::File(_)) {
                files.insert(item.path.to_lowercase());
                let (folder, name) = split(&item.path);
                if name.eq_ignore_ascii_case(LEVEL_FILE) {
                    levels.insert(folder);
                }
            }
        }
        let is_world = |folder: &str| levels.contains(folder);
        let mut bases: Vec<&str> = levels
            .iter()
            .copied()
            .filter(|at| {
                !above(at)
                    .chain([""])
                    .any(|up| !at.is_empty() && is_world(up))
            })
            .filter(|at| {
                !BESIDE.iter().any(|(suffix, _)| {
                    let lower = at.to_lowercase();
                    let base = lower.strip_suffix(suffix);
                    base.and_then(|base| folders.get(base))
                        .is_some_and(|base| is_world(base))
                })
            })
            .collect();
        bases.sort_unstable();
        let mut found: Vec<Spotted> = bases
            .into_iter()
            .map(|at| {
                let mut beside = Vec::new();
                for (suffix, dimension) in BESIDE.iter().filter(|_| !at.is_empty()) {
                    let Some(other) = folders.get(&format!("{}{suffix}", at.to_lowercase())) else {
                        continue;
                    };
                    let lower = other.to_lowercase();
                    let is_part = is_world(other)
                        || files.contains(&format!("{lower}/{OLD_LEVEL_FILE}"))
                        || folders.contains_key(&format!("{lower}/{}", dimension.to_lowercase()));
                    if is_part {
                        beside.push((*suffix, other.to_string()));
                    }
                }
                let name = match at {
                    "" => self.name.clone(),
                    at => split(at).1.to_string(),
                };
                Spotted {
                    at: at.to_string(),
                    name,
                    size: 0,
                    beside,
                }
            })
            .collect();
        // Which world each folder is of.
        let mut of: HashMap<String, usize> = HashMap::new();
        for (number, world) in found.iter().enumerate() {
            of.insert(world.at.clone(), number);
            for (_, other) in &world.beside {
                of.insert(other.clone(), number);
            }
        }
        for item in &self.items {
            let ItemKind::File(size) = item.kind else {
                continue;
            };
            if split(&item.path).1.eq_ignore_ascii_case(LOCK_FILE) {
                continue;
            }
            let mut up = above(&item.path).chain([""]);
            if let Some(number) = up.find_map(|folder| of.get(folder)) {
                found[*number].size += size;
            }
        }
        found
    }

    /// The version in the `level.dat` of a world there, if it can be read.
    fn version(&mut self, world: &Spotted) -> Option<LevelVersion> {
        let is_level = |item: &&Item| {
            let (folder, name) = split(&item.path);
            folder == world.at && name.eq_ignore_ascii_case(LEVEL_FILE)
        };
        let item = self.items.iter().find(is_level)?;
        match &mut self.from {
            Origin::Folder(folder) => level_version(&path_of(folder, &item.path)).ok().flatten(),
            Origin::Zip(zip) => {
                let mut bytes = Vec::new();
                let entry = zip.by_index(item.number).ok()?;
                entry.take(MAX_LEVEL).read_to_end(&mut bytes).ok()?;
                version_of(&bytes).flatten()
            }
        }
    }

    /// Writes the world and what is beside it into the empty folder `to`, as
    /// [`STAGED`] and beside that, and without the locks. No more than `room`
    /// bytes are written, and of a zip no more of a file than it says it is.
    fn unpack(
        &mut self,
        world: &Spotted,
        to: &Path,
        room: u64,
        on: &OnBytes,
        cancel: &CancellationToken,
    ) -> Result<()> {
        let own = ("", world.at.clone());
        let parts: Vec<(&str, String)> = std::iter::once(own)
            .chain(world.beside.iter().cloned())
            .collect();
        let zip_name = self.name.clone();
        let damaged = || Error::BadArchive(zip_name.clone());
        let mut buffer = vec![0; CHUNK];
        let mut done = 0u64;
        for item in &self.items {
            if cancel.is_cancelled() {
                return Err(Error::Cancelled);
            }
            let within = parts.iter().find_map(|(suffix, part)| {
                let below = match part.as_str() {
                    "" => Some(item.path.as_str()),
                    part if item.path == part => Some(""),
                    part => item.path.strip_prefix(part)?.strip_prefix('/'),
                };
                Some((suffix, below?))
            });
            let Some((suffix, below)) = within else {
                continue;
            };
            let mut target = to.join(format!("{STAGED}{suffix}"));
            target.extend(below.split('/').filter(|name| !name.is_empty()));
            let size = match item.kind {
                ItemKind::Dir => {
                    std::fs::create_dir_all(&target).map_err(|error| unwritten(&target, error))?;
                    continue;
                }
                // Followed or left out, the world would not be what it was.
                ItemKind::Link => {
                    return Err(Error::Link {
                        name: item.path.clone(),
                    });
                }
                ItemKind::File(size) => size,
            };
            if split(&item.path).1.eq_ignore_ascii_case(LOCK_FILE) {
                continue;
            }
            let folder = target.parent().unwrap_or(to);
            std::fs::create_dir_all(folder).map_err(|error| unwritten(folder, error))?;
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&target)
                .map_err(|error| unwritten(&target, error))?;
            // Of a file in a folder all is taken, whatever it was when listed.
            let mut limit = None;
            let (mut reader, modified): (Box<dyn Read + '_>, _) = match &mut self.from {
                Origin::Folder(folder) => {
                    let source = path_of(folder, &item.path);
                    let from = File::open(&source).map_err(|error| failed(&source, error))?;
                    let modified = from.metadata().and_then(|meta| meta.modified()).ok();
                    (Box::new(from), modified)
                }
                Origin::Zip(zip) => {
                    let entry = zip.by_index(item.number).map_err(|_| damaged())?;
                    let modified = written(&entry);
                    limit = Some(size);
                    (Box::new(entry), modified)
                }
            };
            loop {
                if cancel.is_cancelled() {
                    return Err(Error::Cancelled);
                }
                let length = match reader.read(&mut buffer) {
                    Ok(0) => break,
                    Ok(length) => length,
                    Err(error) if error.kind() == ErrorKind::Interrupted => continue,
                    Err(_) if limit.is_some() => return Err(damaged()),
                    Err(error) => return Err(failed(&target, error)),
                };
                // It may unpack to more than it says.
                if let Some(left) = &mut limit {
                    *left = left.checked_sub(length as u64).ok_or_else(damaged)?;
                }
                done += length as u64;
                if done > room {
                    return Err(Error::DiskFull { need: None });
                }
                file.write_all(&buffer[..length])
                    .map_err(|error| unwritten(&target, error))?;
                on(done, Some(world.size.max(done)));
            }
            if limit.is_some_and(|left| left > 0) {
                return Err(damaged());
            }
            // By this it is told when a world was played.
            if let Some(modified) = modified {
                file.set_modified(modified)
                    .map_err(|error| unwritten(&target, error))?;
            }
        }
        Ok(())
    }
}

/// When the file of an entry was written, if the zip says it to the second in a
/// way that names no time zone.
fn written<R: Read>(entry: &zip::read::ZipFile<'_, R>) -> Option<SystemTime> {
    /// From 1601, where Windows begins, to 1970, in its 100 ns.
    const TO_1970: u64 = 116_444_736_000_000_000;
    let ticks = entry.extra_data_fields().find_map(|field| match field {
        ExtraField::Ntfs(times) => Some(times.mtime()),
        _ => None,
    })?;
    let since = ticks.checked_sub(TO_1970)?;
    UNIX_EPOCH.checked_add(Duration::new(
        since / 10_000_000,
        (since % 10_000_000) as u32 * 100,
    ))
}

/// The folder of a path and its last name.
fn split(path: &str) -> (&str, &str) {
    path.rsplit_once('/').unwrap_or(("", path))
}

/// The folders a path is in, the nearest first.
fn above(path: &str) -> impl Iterator<Item = &str> {
    fn up<'a>(path: &&'a str) -> Option<&'a str> {
        path.rsplit_once('/').map(|(folder, _)| folder)
    }
    std::iter::successors(Some(path), up).skip(1)
}

/// All that is in the folder `root`, links not followed.
fn walked(root: &Path, cancel: &CancellationToken) -> Result<Vec<Item>> {
    let mut items = Vec::new();
    let mut left = vec![String::new()];
    while let Some(at) = left.pop() {
        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        let folder = path_of(root, &at);
        let unread = |error| failed(&folder, error);
        for entry in std::fs::read_dir(&folder).map_err(unread)? {
            let entry = entry.map_err(unread)?;
            let name = entry.file_name();
            let name = name
                .to_str()
                .ok_or_else(|| Error::BadName(name.to_string_lossy().into_owned()))?;
            let kind = entry.file_type().map_err(unread)?;
            if kind.is_dir() && is_own(name) {
                continue;
            }
            let path = match at.as_str() {
                "" => name.to_string(),
                at => format!("{at}/{name}"),
            };
            let kind = if kind.is_symlink() {
                ItemKind::Link
            } else if kind.is_dir() {
                if path.split('/').count() >= MAX_DEPTH {
                    return Err(Error::BadName(path));
                }
                left.push(path.clone());
                ItemKind::Dir
            } else {
                ItemKind::File(entry.metadata().map_err(unread)?.len())
            };
            if items.len() == MAX_ENTRIES {
                return Err(Error::BadArchive(name.to_string()));
            }
            items.push(Item {
                path,
                kind,
                number: 0,
            });
        }
    }
    items.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(items)
}

/// What is in a zip that is called `id`, if all of it can be unpacked into a
/// folder as it is named.
fn entries(zip: &mut ZipArchive<BufReader<File>>, id: &str) -> Result<Vec<Item>> {
    let damaged = || Error::BadArchive(id.to_string());
    if zip.len() > MAX_ENTRIES {
        return Err(damaged());
    }
    // Of two of one name the reader keeps only the last.
    if zip.has_duplicate_names() {
        return Err(Error::NamesAlike(id.to_string()));
    }
    let mut items = Vec::new();
    let mut bytes = 0u64;
    // How each place is spelled, and whether a file is there, by its name in
    // small letters.
    let mut places: HashMap<String, (String, bool)> = HashMap::new();
    for number in 0..zip.len() {
        let entry = zip.by_index_raw(number).map_err(|_| damaged())?;
        let name = entry.name().map_err(|_| damaged())?;
        let (path, is_dir) = match name.strip_suffix('/') {
            Some(path) => (path, true),
            None => (&*name, false),
        };
        let parts = path.split('/');
        let is_long = path.len() > MAX_PATH || parts.clone().count() > MAX_DEPTH;
        if is_long || !parts.clone().all(is_file_name) {
            return Err(Error::BadName(name.to_string()));
        }
        if entry.is_symlink() {
            return Err(Error::Link {
                name: path.to_string(),
            });
        }
        if entry.encrypted() {
            return Err(damaged());
        }
        let kind = if is_dir {
            ItemKind::Dir
        } else {
            bytes = bytes.saturating_add(entry.size());
            if bytes > MAX_BYTES {
                return Err(damaged());
            }
            ItemKind::File(entry.size())
        };
        // As Windows takes them: none lands on another.
        let own = (!is_dir).then_some((path, true));
        let folders = above(path).chain(is_dir.then_some(path));
        for (place, is_file) in own.into_iter().chain(folders.map(|folder| (folder, false))) {
            match places.get(&place.to_lowercase()) {
                Some((spelled, file)) if spelled.as_str() != place || *file || is_file => {
                    return Err(Error::NamesAlike(place.to_string()));
                }
                Some(_) => {}
                None => {
                    places.insert(place.to_lowercase(), (place.to_string(), is_file));
                }
            }
        }
        if places.len() > MAX_ENTRIES {
            return Err(damaged());
        }
        items.push(Item {
            path: path.to_string(),
            kind,
            number,
        });
    }
    Ok(items)
}

fn unwritten(path: &Path, error: io::Error) -> Error {
    match error.kind() {
        ErrorKind::StorageFull => Error::DiskFull { need: None },
        // Two names that Windows takes for one, such as with a short one.
        ErrorKind::AlreadyExists => {
            let name = path.file_name().unwrap_or_default();
            Error::NamesAlike(name.to_string_lossy().into_owned())
        }
        _ => failed(path, error),
    }
}
