//! Changing the core of a server: its kind, its version or its build, with all
//! else of it as it is. And changing it back.
//!
//! The new core is made ready first, beside the servers, while the server may
//! run. Then the server is stopped and kept off, all of it is backed up, and
//! the files of the old core are exchanged for those of the new one, see
//! [`crate::exchange`]: whenever the program ends, the folder is as it was or
//! as it is to be, and until then the server is not started. Changing back is
//! putting that backup back.

mod worlds;

use std::collections::{BTreeMap, HashSet};
use std::fs::{File, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures_util::future::join;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;

use crate::backup::moment::{Moment, reached};
use crate::backup::restore::{
    held_in, recover_one, refuse_running, stopped, swap_in, told, unchanged,
};
use crate::backup::service::{Job, blocking, whole_bytes};
use crate::backup::world::{path_of, resolved};
use crate::backup::{Backups, Cause, Stage, Tab, What, Work, is_newer};
use crate::config::{level_name, load, world_path};
use crate::cores::{CoreFile, CoreKey, CoreList};
use crate::exchange::{
    Purpose, Rewritten, SwapStep, Unit, in_place, is_open, is_unfinished, read_whole, spot,
    unwritten,
};
use crate::files::handles::{failed, is_link};
use crate::files::runs_elsewhere;
use crate::install::{
    CoreWant, Ready, Stage as Folder, Tools, core_into, forget_core, java_major_of, launch_files,
    note_core, noted_core,
};
use crate::java::probe;
use crate::model::{ArclightLoader, JavaChoice, LaunchSpec, Server, ServerConfig, ServerKind};
use crate::paths::is_file_name;
use crate::run::{RunState, can_start_in};
use crate::store::{MAX_CONFIG, SERVER_FILE, config_bytes, read_up_to, write_json};
use crate::{Error, Result};

pub use worlds::{Move, Verdict, Why, world_moves};

/// The folder among the app's records in which it is written down how the last
/// change of a core is taken back, for each server in a file of its id.
const UNDOS: &str = "undo";
const SCHEMA: u32 = 1;
/// More than such a record takes, with the list of a core in it.
const MAX_UNDO: u64 = 16 << 20;
const CHUNK: usize = 256 * 1024;
/// What of a `server.json` says which core the server has. The rest of it is
/// what the user chose, and stays.
const OF_THE_CORE: [&str; 6] = ["kind", "loader", "game", "build", "java_major", "launch"];

/// The core that a server is to get.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoreWish {
    pub kind: ServerKind,
    pub loader: Option<ArclightLoader>,
    pub game: String,
    /// `None` takes the provider's default.
    pub build: Option<String>,
}

/// What the user should know before a core is changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Concern {
    /// The mods or plugins that are there do not work with the new kind.
    ContentStops,
    /// The version is older than the one there is: the world may not open.
    OlderVersion,
    /// The Java that the user chose is not the one the new version runs with.
    JavaDoesNotFit,
}

/// Whether the core of a server can be changed as it is wished.
#[derive(Debug)]
pub enum CanChange {
    Yes {
        concerns: Vec<Concern>,
        /// The backup that is made first is likely to take more than the
        /// backups may.
        may_exceed: bool,
    },
    No(Error),
}

/// The core a server had before its core was changed last, which it can be
/// changed back to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Undo {
    pub kind: ServerKind,
    pub loader: Option<ArclightLoader>,
    pub game: String,
    /// The whole backup that was made before the change.
    pub backup: String,
    pub at: SystemTime,
    /// Whether the folder of the backups can be looked into now. If not, as
    /// on a drive that is away, nobody knows whether the backup is there.
    pub reachable: bool,
}

/// What is written down of a change that came about.
#[derive(Serialize, Deserialize)]
struct UndoNote {
    schema: u32,
    kind: ServerKind,
    loader: Option<ArclightLoader>,
    game: String,
    backup: String,
    /// In milliseconds since 1970.
    at: u64,
    /// What the app had noted as the files of the core then, which is what
    /// they are again once the backup is back.
    core: Option<CoreList>,
    /// The core that came, with the files the app put there for it.
    comes: CoreList,
}

/// The core that is ready, in a folder beside the servers.
struct Had {
    folder: Folder,
    ready: Ready,
}

impl Backups {
    /// Whether the core of a server can be changed to what is wished, and what
    /// is to be said first. Nothing is changed, downloaded or stopped for it.
    pub async fn can_change_core(self: &Arc<Self>, id: &str, wish: &CoreWish) -> CanChange {
        let (this, server, wanted) = (self.clone(), id.to_string(), wish.clone());
        let looked = blocking(move || this.look_at_change(&server, &wanted)).await;
        let (mut concerns, looked) = match looked {
            Ok(looked) => looked,
            Err(error) => return CanChange::No(error),
        };
        if let JavaChoice::Custom { path } = &looked.java
            && !self.java_fits(path, wish).await
        {
            concerns.push(Concern::JavaDoesNotFit);
        }
        // What cannot be told is not warned of.
        let may_exceed = self.manual_would_exceed(id).await.unwrap_or(false);
        CanChange::Yes {
            concerns,
            may_exceed,
        }
    }

    /// Gives a server another core, and leaves its worlds, settings, mods and
    /// plugins as they are.
    ///
    /// The core is made ready first, which can be stopped and changes nothing.
    /// Then a server that runs is stopped, all of it is backed up, and the
    /// files are exchanged. It is not started afterwards. Whatever goes wrong,
    /// the folder is then as it was, or else [`Error::RestoreUnfinished`] says
    /// that it is not: the server is not started then until `recover`, or
    /// asking for this again, has made it so. Once the first file is moved it
    /// goes to its end or back, whoever stops it.
    pub async fn change_core(self: &Arc<Self>, id: &str, wish: CoreWish) -> Result<()> {
        let (this, server, wanted) = (self.clone(), id.to_string(), wish.clone());
        // Before anything is asked of the publisher.
        let looked = blocking(move || this.look_at_change(&server, &wanted));
        let (_, looked) = looked.await?;
        let tools = Tools::from(&self.ctx);
        let want = CoreWant {
            kind: wish.kind,
            loader: wish.loader,
            game: wish.game,
            build: wish.build,
            java: looked.java,
        };
        let server = id.to_string();
        self.run_after(
            id,
            Work::Core,
            |cancel| fetched(tools, [looked.beside, Some(looked.servers)], want, cancel),
            move |this, job, had| changed(this, job, &server, had),
        )
        .await
    }

    /// The core that the server had before its last change, if that can be
    /// taken back: until it is, or the backup that was made then is gone.
    /// Reads the disk.
    pub fn undo_of_core(&self, id: &str) -> Option<Undo> {
        let state = &self.ctx.paths.state;
        self.settle_change(id);
        let note = read_undo(&undo_file(state, id)?)?;
        let at = UNIX_EPOCH + Duration::from_millis(note.at);
        let undo = |reachable| Undo {
            kind: note.kind,
            loader: note.loader,
            game: note.game.clone(),
            backup: note.backup.clone(),
            at,
            reachable,
        };
        // Only a folder that can be looked into says that the backup is gone.
        let Ok(plans) = self.ctx.plans.get(id) else {
            return Some(undo(false));
        };
        let listed = plans.backup.dir.map(|dir| {
            let home = self.open(id, &dir)?;
            home.full_listing()
        });
        match listed {
            Some(Err(_)) => Some(undo(false)),
            Some(Ok(listing)) if listing.backups.iter().any(|one| one.id == note.backup) => {
                Some(undo(true))
            }
            Some(Ok(_)) | None => {
                forget_undo(state, id);
                None
            }
        }
    }

    /// Changes the core back to what it was before its last change: the backup
    /// that was made then is put back, all of it, as [`Self::restore`] does.
    /// What the server is now is backed up first, and what the user chose for
    /// it since stays.
    pub async fn undo_core(self: &Arc<Self>, id: &str) -> Result<()> {
        let (this, server) = (self.clone(), id.to_string());
        let read = blocking(move || {
            this.settle_change(&server);
            let file = undo_file(&this.ctx.paths.state, &server);
            Ok(file.and_then(|file| read_undo(&file)))
        });
        let note = read.await?;
        let note = note.ok_or_else(|| Error::UnknownBackup(String::new()))?;
        self.restore(id, Tab::Manual, &note.backup, What::Whole, true)
            .await?;
        let (this, server) = (self.clone(), id.to_string());
        blocking(move || {
            let state = &this.ctx.paths.state;
            // The files of the core are those from before again.
            let noted = match &note.core {
                Some(list) => note_core(state, &server, list),
                None => {
                    forget_core(state, &server);
                    Ok(())
                }
            };
            if noted.is_err() {
                tracing::warn!(server = %server, "cannot note the core that is back");
            }
            forget_undo(state, &server);
            Ok(())
        })
        .await
    }

    /// Sees to what a change left that the app did not live to the end of:
    /// it is written down before the first file is moved how it is taken
    /// back, and that counts once the server has the core that was to come.
    /// If it has not, the change was taken back, and nothing is left to undo.
    fn settle_change(&self, id: &str) {
        let state = &self.ctx.paths.state;
        let Some(file) = pending_file(state, id) else {
            return;
        };
        // While it goes on, or is not taken back yet, nothing tells which.
        let in_between = || is_open(state, id) || self.busy(id);
        let Some(note) = read_undo(&file).filter(|_| !in_between()) else {
            return;
        };
        let has_come = self.ctx.store.with_server(id, |server| {
            let unfinished = is_unfinished(state, id, &server.dir);
            Ok((!unfinished).then(|| core_of(&server.config) == note.comes.key))
        });
        match has_come {
            Ok(Some(true)) => settled(state, id, &note),
            Ok(Some(false)) => forget_pending(state, id),
            // Nobody knows now.
            Ok(None) | Err(_) => {}
        }
    }

    /// What is in the way of changing the core of a server, and else what is
    /// to be said of it.
    fn look_at_change(&self, id: &str, wish: &CoreWish) -> Result<(Vec<Concern>, Looked)> {
        // Something else is done with it, which may take long.
        if self.busy(id) {
            return Err(Error::Changing(id.to_string()));
        }
        self.ctx.store.with_server(id, |server| {
            self.moves_for(server, wish.kind)?;
            let mut concerns = Vec::new();
            if content_stops(server, wish) {
                concerns.push(Concern::ContentStops);
            }
            if is_newer(&server.config.game, &wish.game, &self.ctx.catalog) {
                concerns.push(Concern::OlderVersion);
            }
            let looked = Looked {
                java: server.config.java.clone(),
                beside: server.dir.parent().map(Path::to_path_buf),
                servers: self.ctx.store.settings().servers_dir,
            };
            Ok((concerns, looked))
        })
    }

    /// What of the world has to be moved for a server of the kind `to`.
    /// Fails if the core cannot be changed: the server runs where the app
    /// cannot stop it, its folder is not whole, or its world cannot be taken
    /// along.
    fn moves_for(&self, server: &Server, to: ServerKind) -> Result<Vec<Move>> {
        let id = &server.config.id;
        if runs_elsewhere(&server.dir) {
            return Err(Error::RunsElsewhere(id.clone()));
        }
        // Nothing can be typed to one that an earlier run of the app left.
        let now = self.supervisor.state(id).borrow().state.clone();
        if matches!(now, RunState::Left { .. } | RunState::Unknown) {
            return Err(Error::AlreadyRunning(id.clone()));
        }
        if is_unfinished(&self.ctx.paths.state, id, &server.dir) {
            return Err(Error::RestoreUnfinished(id.clone()));
        }
        // Of one that runs, the world it was started with.
        let level = match self.supervisor.world(id) {
            Some(level) => level,
            None => level_name(&load(&server.dir)?).to_string(),
        };
        let versions = self.ctx.catalog.versions(ServerKind::Vanilla, None).items;
        match world_moves(&server.dir, &level, server.config.kind, to, &versions)? {
            Verdict::Fine => Ok(Vec::new()),
            Verdict::Moves(moves) => Ok(moves),
            Verdict::Refused(why) => Err(Error::CoreChangeRefused(why)),
        }
    }

    /// Whether the Java of the user's own at `own` is the one that the core
    /// that is wished runs with. What cannot be told is not warned of.
    async fn java_fits(&self, own: &Path, wish: &CoreWish) -> bool {
        let tools = Tools::from(&self.ctx);
        let provider = (tools.providers)(wish.kind, wish.loader);
        let want = CoreWant {
            kind: wish.kind,
            loader: wish.loader,
            game: wish.game.clone(),
            build: wish.build.clone(),
            java: JavaChoice::Auto,
        };
        let needed = java_major_of(&tools, provider.as_ref(), &want).await;
        match (needed, probe(own).await) {
            (Ok(needed), Ok(has)) => needed == has,
            _ => true,
        }
    }

    /// Fails unless there is room for the backup and for the new core. What
    /// is put aside takes none: it is only renamed.
    fn check_rooms(&self, server: &Server, ready: &Ready) -> Result<()> {
        let core: u64 = ready.list.files.iter().map(|file| file.size).sum();
        let whole = whole_bytes(server)?;
        let home = self.home(&server.config.id)?;
        let root = resolved(&server.dir)?;
        if same_drive(&root, home.dir()) {
            return self.check_room(home.dir(), whole.saturating_add(core));
        }
        self.check_room(home.dir(), whole)?;
        self.check_room(&root, core)
    }
}

/// What a look at a server found that a change of its core goes by.
struct Looked {
    java: JavaChoice,
    /// The folder in which the new core is made ready: the one the server's
    /// own is in, so that it is on the same drive.
    beside: Option<PathBuf>,
    /// Where it is made ready if it cannot be there: with the new servers.
    servers: PathBuf,
}

/// Whether two folders are on the same drive, as far as their paths tell.
fn same_drive(a: &Path, b: &Path) -> bool {
    let drive = |path: &Path| {
        let real = std::fs::canonicalize(path).ok()?;
        real.components()
            .next()
            .map(|drive| drive.as_os_str().to_ascii_lowercase())
    };
    matches!((drive(a), drive(b)), (Some(a), Some(b)) if a == b)
}

/// Which mods a kind of server loads.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Mods {
    Fabric,
    Quilt,
    Forge,
    NeoForge,
}

fn mods_of(kind: ServerKind, loader: Option<ArclightLoader>) -> Option<Mods> {
    match (kind, loader) {
        (ServerKind::Fabric, _) | (ServerKind::Arclight, Some(ArclightLoader::Fabric)) => {
            Some(Mods::Fabric)
        }
        (ServerKind::Quilt, _) => Some(Mods::Quilt),
        (ServerKind::Forge, _) | (ServerKind::Arclight, Some(ArclightLoader::Forge)) => {
            Some(Mods::Forge)
        }
        (ServerKind::NeoForge, _) | (ServerKind::Arclight, Some(ArclightLoader::NeoForge)) => {
            Some(Mods::NeoForge)
        }
        _ => None,
    }
}

fn takes_plugins(kind: ServerKind) -> bool {
    use ServerKind as Kind;
    matches!(
        kind,
        Kind::Paper | Kind::Purpur | Kind::Spigot | Kind::Arclight
    )
}

/// Whether the server has mods or plugins that work now and would not with
/// the core that is wished.
fn content_stops(server: &Server, wish: &CoreWish) -> bool {
    let has_jars = |folder: &str| {
        let entries = std::fs::read_dir(server.dir.join(folder));
        entries.into_iter().flatten().flatten().any(|entry| {
            let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
            name.ends_with(".jar")
        })
    };
    let now = &server.config;
    let plugins_stop = takes_plugins(now.kind) && !takes_plugins(wish.kind);
    let mods_stop = match (
        mods_of(now.kind, now.loader),
        mods_of(wish.kind, wish.loader),
    ) {
        (None, _) => false,
        (Some(_), None) => true,
        // Quilt loads those of Fabric.
        (Some(Mods::Fabric), Some(Mods::Quilt)) => false,
        (Some(now), Some(then)) => now != then,
    };
    (plugins_stop && has_jars("plugins")) || (mods_stop && has_jars("mods"))
}

/// Makes the core that is wanted ready in a folder of its own in the first of
/// `places` that takes one, from the store or from its publisher. Nothing of
/// the server is touched.
async fn fetched(
    tools: Tools,
    places: [Option<PathBuf>; 2],
    want: CoreWant,
    cancel: CancellationToken,
) -> Result<Had> {
    tools.paths.present()?;
    let provider = (tools.providers)(want.kind, want.loader);
    let mut folder = Err(Error::FolderNotWritable(PathBuf::new()));
    for place in places.iter().flatten() {
        folder = Folder::new(&tools.paths, &tools.store, place);
        if folder.is_ok() {
            break;
        }
    }
    let folder = folder?;
    let (tx, mut told) = tokio::sync::mpsc::unbounded_channel();
    let making = async {
        // Let go once the core is there, by which the listening ends.
        let tx = tx;
        core_into(&tools, provider.as_ref(), &want, &folder, &tx, &cancel).await
    };
    // What it tells is held until it is heard.
    let listening = async { while told.recv().await.is_some() {} };
    let (ready, ()) = join(making, listening).await;
    match ready {
        Ok(ready) => Ok(Had { folder, ready }),
        Err(error) => {
            folder.discard().await;
            Err(error)
        }
    }
}

/// The rest of a change, with the core that is ready: the caller has the turn
/// of the server and that of copying.
fn changed(this: &Backups, job: &Job, id: &str, had: Had) -> Result<()> {
    let Had { folder, ready } = had;
    let state = &this.ctx.paths.state;
    // All that can be known to be in the way, before the server is stopped
    // for it.
    this.ctx.store.with_server(id, |server| {
        this.moves_for(server, ready.list.key.kind)?;
        can_start(server, &ready.launch)?;
        this.check_rooms(server, &ready)
    })?;
    job.check()?;
    let _kept = stopped(this, job, id, true)?;
    job.stage(Stage::Waiting);
    // Not over an exchange that was broken off: what that put aside would be
    // lost.
    recover_one(this, id).map_err(|error| {
        tracing::warn!(server = %id, kind = error.kind(), "cannot take back what was broken off");
        Error::RestoreUnfinished(id.to_string())
    })?;
    let noted = noted_core(state, id);
    let note = this.ctx.store.with_server(id, |server| {
        exchanged(this, job, server, &ready, folder.dir(), noted)
    })?;
    // The folder in which the core was made ready has served.
    drop(folder);
    tracing::info!(
        server = %id,
        kind = ?ready.list.key.kind,
        game = %ready.list.key.game,
        "the core is changed"
    );
    settled(state, id, &note);
    Ok(())
}

/// The change of a core has come about: what the app put into the server is
/// noted as its core, and what was written down of the change counts as the
/// way back. The server has its new core by now, so a failure undoes nothing.
fn settled(state: &Path, id: &str, note: &UndoNote) {
    if note_core(state, id, &note.comes).is_err() {
        tracing::warn!(server = %id, "cannot note the new core of a server");
    }
    let (Some(pending), Some(file)) = (pending_file(state, id), undo_file(state, id)) else {
        return;
    };
    if let Err(error) = std::fs::rename(pending, file) {
        tracing::warn!(server = %id, kind = %error.kind(), "cannot keep how the change of a core is taken back");
    }
}

/// Which core a `server.json` says the server has.
fn core_of(config: &ServerConfig) -> CoreKey {
    CoreKey {
        kind: config.kind,
        loader: config.loader,
        game: config.game.clone(),
        build: config.build.clone(),
    }
}

/// Backs the server up and exchanges its core for the one in `from`. The
/// server is off and kept so.
fn exchanged(
    this: &Backups,
    job: &Job,
    server: &Server,
    ready: &Ready,
    from: &Path,
    noted: Option<CoreList>,
) -> Result<UndoNote> {
    refuse_running(this, server)?;
    let id = &server.config.id;
    let root = resolved(&server.dir)?;
    // Once more, now that nothing writes to its world.
    let moves = this.moves_for(server, ready.list.key.kind)?;
    can_start(server, &ready.launch)?;
    let home = this.home(id)?;
    let made = this.whole_now(job, id, Cause::BeforeCoreChange, "")?;
    let held = held_in(&*home.full_contents(&made.info.id)?);
    job.check()?;
    let state = &this.ctx.paths.state;
    let note = UndoNote {
        schema: SCHEMA,
        kind: server.config.kind,
        loader: server.config.loader,
        game: server.config.game.clone(),
        backup: made.info.id,
        at: millis(made.info.at),
        core: noted,
        comes: ready.list.clone(),
    };

    let begun = swap_in(this, id, &root).new_folder(Purpose::Core)?;
    let prepared = || {
        job.stage(Stage::Copying);
        copy_core(from, begun.folder(), &ready.list.files, job)?;
        let units = planned(&root, server, &ready.list, note.core.as_ref(), &moves)?;
        // What goes is deleted in the end: all of it has to be in that backup
        // as it is.
        for unit in units.iter().filter(|unit| unit.was_there) {
            unchanged(&root, &root, &unit.at, &held)?;
        }
        let file = rewritten(server, &root, ready)?;
        // Before the first file is moved: a server that has the new core has
        // its way back, whenever the program ends.
        write_pending(state, id, &note)?;
        reached(Moment::Unrecorded);
        job.check()?;
        Ok((units, vec![file]))
    };
    let (units, files) = match prepared() {
        Ok(prepared) => prepared,
        Err(error) => {
            // Nothing of the server was touched.
            begun.discard();
            forget_pending(state, id);
            return Err(error);
        }
    };
    // Nothing goes that is not as the backup of just now has it.
    let may_go = |from: &Path, at: &str| unchanged(from, &root, at, &held);
    let on_step = |step| match step {
        SwapStep::Swapping => job.stage(Stage::Swapping),
        SwapStep::Tidying => job.stage(Stage::Tidying),
        step => told(this, step),
    };
    match begun.run(units, files, &may_go, &on_step) {
        Ok(()) => Ok(note),
        // What becomes of it is known once the folder is whole again.
        Err(error @ Error::RestoreUnfinished(_)) => Err(error),
        Err(error) => {
            forget_pending(state, id);
            Err(error)
        }
    }
}

/// Fails unless Java's launcher can open what the new core is started from in
/// the folder of the server.
fn can_start(server: &Server, launch: &LaunchSpec) -> Result<()> {
    match can_start_in(&server.dir, launch) {
        true => Ok(()),
        false => Err(Error::PathTooLong(server.dir.clone())),
    }
}

/// Copies the files of a core from the folder it was made ready in to `to`,
/// through no link and over nothing, and reads each copy once more: it is
/// what the list says, and on the disk, when this returns.
fn copy_core(from: &Path, to: &Path, files: &[CoreFile], job: &Job) -> Result<()> {
    let total: u64 = files.iter().map(|file| file.size).sum();
    let mut done = 0;
    let mut made = HashSet::new();
    for file in files {
        job.check()?;
        let (source, target) = (path_of(from, &file.path), path_of(to, &file.path));
        if let Some((folder, _)) = file.path.rsplit_once('/') {
            make_folders(to, folder, &mut made)?;
        }
        let unread = |error| failed(&source, error);
        let found = std::fs::symlink_metadata(&source).map_err(unread)?;
        if !found.is_file() || is_link(&found) {
            return Err(Error::Link {
                name: file.path.clone(),
            });
        }
        let mut reading = File::open(&source).map_err(unread)?;
        let mut writing = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&target)
            .map_err(|error| unwritten(&target, error))?;
        in_place(&target)?;
        hashed(&mut reading, unread, |piece| {
            job.check()?;
            writing
                .write_all(piece)
                .map_err(|error| unwritten(&target, error))?;
            done += piece.len() as u64;
            job.show(done, total, false);
            Ok(())
        })?;
        writing
            .sync_all()
            .map_err(|error| unwritten(&target, error))?;
        drop(writing);
        let unread = |error| failed(&target, error);
        let mut copy = File::open(&target).map_err(unread)?;
        if hashed(&mut copy, unread, |_| Ok(()))? != (file.size, file.sha256) {
            return Err(Error::HashMismatch {
                file: file.path.clone(),
            });
        }
    }
    Ok(())
}

/// Reads `file` to its end, gives each piece of it to `take`, and tells its
/// size and SHA-256.
fn hashed(
    file: &mut File,
    unread: impl Fn(std::io::Error) -> Error,
    mut take: impl FnMut(&[u8]) -> Result<()>,
) -> Result<(u64, [u8; 32])> {
    let mut piece = vec![0; CHUNK];
    let (mut size, mut hash) = (0, Sha256::new());
    loop {
        let length = match file.read(&mut piece) {
            Ok(0) => return Ok((size, hash.finalize().into())),
            Ok(length) => length,
            Err(error) if error.kind() == ErrorKind::Interrupted => continue,
            Err(error) => return Err(unread(error)),
        };
        take(&piece[..length])?;
        hash.update(&piece[..length]);
        size += length as u64;
    }
}

/// Makes the folder `at` in `to` and those it is in, as far as they are not
/// among those that were `made`.
fn make_folders(to: &Path, at: &str, made: &mut HashSet<String>) -> Result<()> {
    if made.contains(at) {
        return Ok(());
    }
    let mut folder = to.to_path_buf();
    for part in at.split('/') {
        folder.push(part);
        match std::fs::create_dir(&folder) {
            Ok(()) => {}
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
            Err(error) => return Err(unwritten(&folder, error)),
        }
        // Not through what something else made a link of meanwhile.
        in_place(&folder)?;
    }
    made.insert(at.to_string());
    Ok(())
}

/// Tells what is exchanged in the folder `root` of the server: the files of
/// the core that comes, each in its place, with whatever is there; what goes
/// of the old one; and what of the world is moved.
///
/// Of the old core only that goes which the app put there, as far as it is
/// still what it put there, and what the server was started from. All else
/// stays: what a core unpacked by itself, and what the user added.
fn planned(
    root: &Path,
    server: &Server,
    list: &CoreList,
    noted: Option<&CoreList>,
    moves: &[Move],
) -> Result<Vec<Unit>> {
    // By its place in small letters, as Windows takes both spellings for one.
    let mut units: BTreeMap<String, Unit> = BTreeMap::new();
    for file in &list.files {
        // As far as the folders on the way are there. Where one is missing,
        // it comes with all in it, as one.
        let found = spot(root, &file.path)?;
        let depth = found.at.split('/').count();
        let comes: Vec<&str> = file.path.split('/').take(depth).collect();
        let unit = Unit::new(found.at.clone(), found.is_there, Some(&comes.join("/")));
        units.entry(found.at.to_lowercase()).or_insert(unit);
    }

    let as_noted = noted.into_iter().flat_map(|noted| &noted.files);
    let as_noted = as_noted.map(|file| (file.path.clone(), Some(file)));
    let started = launch_files(&server.config.launch).iter();
    // Java reads a name that starts so as something else.
    let started = started.filter(|file| !file.starts_with(['-', '@']));
    let started = started.filter_map(|file| Some((world_path(file)?, None)));
    for (path, noted) in as_noted.chain(started) {
        // What cannot be looked at stays, as what is behind a link does.
        let Ok(found) = spot(root, &path) else {
            continue;
        };
        if !found.is_there || units.contains_key(&found.at.to_lowercase()) {
            continue;
        }
        let place = path_of(root, &found.at);
        let is_file = std::fs::symlink_metadata(&place)
            .is_ok_and(|found| found.is_file() && !is_link(&found));
        if is_file && noted.is_none_or(|noted| is_as_noted(&place, noted)) {
            units.insert(found.at.to_lowercase(), Unit::new(found.at, true, None));
        }
    }
    // What is in something that goes aside goes with it.
    let places: HashSet<String> = units.keys().cloned().collect();
    let is_within = |at: &str| {
        let mut folders = at.match_indices('/').map(|(end, _)| &at[..end]);
        folders.any(|folder| places.contains(folder))
    };
    units.retain(|at, _| !is_within(at));

    let mut units: Vec<Unit> = units.into_values().collect();
    for one in moves {
        // As the disk spells them, as far as they are there.
        units.push(Unit::moved(
            &spelled(root, &one.from)?,
            &spelled(root, &one.to)?,
        ));
    }
    Ok(units)
}

/// Whether the file at `place` is still what the app put there.
fn is_as_noted(place: &Path, noted: &CoreFile) -> bool {
    let size = std::fs::metadata(place).map(|found| found.len());
    if size.ok() != Some(noted.size) {
        return false;
    }
    let read = File::open(place).map_err(|error| failed(place, error));
    let read =
        read.and_then(|mut file| hashed(&mut file, |error| failed(place, error), |_| Ok(())));
    read.is_ok_and(|read| read == (noted.size, noted.sha256))
}

/// The place `at` in `root` as the disk spells it, as far as it is there, and
/// from there on as it was asked for.
fn spelled(root: &Path, at: &str) -> Result<String> {
    let found = spot(root, at)?;
    let there = found.at.split('/').count();
    let rest: Vec<&str> = at.split('/').skip(there).collect();
    Ok(match rest.is_empty() {
        true => found.at,
        false => format!("{}/{}", found.at, rest.join("/")),
    })
}

/// The `server.json` that says which core the server has now, and all else
/// as it is.
fn rewritten(server: &Server, root: &Path, ready: &Ready) -> Result<Rewritten> {
    let file = server.dir.join(SERVER_FILE);
    let json = |source| Error::Json {
        path: file.clone(),
        source,
    };
    let before = read_whole(&root.join(SERVER_FILE), MAX_CONFIG)?;
    let before = before.ok_or_else(|| failed(&file, ErrorKind::NotFound.into()))?;
    // As it was read, keys of a later version included.
    let mut written: Map<String, Value> = serde_json::from_slice(&before).map_err(json)?;
    let key = &ready.list.key;
    let core = ServerConfig {
        kind: key.kind,
        loader: key.loader,
        game: key.game.clone(),
        build: ready.build.clone(),
        java_major: ready.java_major,
        launch: ready.launch.clone(),
        ..server.config.clone()
    };
    let core: Map<String, Value> = serde_json::to_value(&core)
        .and_then(serde_json::from_value)
        .map_err(json)?;
    for (key, value) in core {
        if OF_THE_CORE.contains(&key.as_str()) {
            written.insert(key, value);
        }
    }
    let after = config_bytes(&file, &written)?;
    // It is still the server it was.
    let config: ServerConfig = serde_json::from_slice(&after).map_err(json)?;
    if config.id != server.config.id {
        return Err(Error::OtherServer(server.dir.clone()));
    }
    Ok(Rewritten {
        name: SERVER_FILE.to_string(),
        before: Some(before),
        after,
    })
}

fn millis(at: SystemTime) -> u64 {
    let since = at.duration_since(UNIX_EPOCH).unwrap_or_default();
    u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
}

/// Where it is written down how the last change of the core of the server
/// `id` is taken back, if that can be the name of a file.
fn undo_file(state: &Path, id: &str) -> Option<PathBuf> {
    is_file_name(id).then(|| state.join(UNDOS).join(format!("{id}.json")))
}

/// Where that is written down before the change has come about.
fn pending_file(state: &Path, id: &str) -> Option<PathBuf> {
    is_file_name(id).then(|| state.join(UNDOS).join(format!("{id}.next")))
}

fn read_undo(file: &Path) -> Option<UndoNote> {
    let bytes = read_up_to(file, MAX_UNDO).ok()?;
    let note: UndoNote = serde_json::from_slice(&bytes).ok()?;
    // A later version of the app may take it back in another way.
    (note.schema == SCHEMA && is_file_name(&note.backup)).then_some(note)
}

fn write_pending(state: &Path, id: &str, note: &UndoNote) -> Result<()> {
    let file = pending_file(state, id).ok_or_else(|| Error::BadName(id.to_string()))?;
    let folder = state.join(UNDOS);
    std::fs::create_dir_all(&folder).map_err(|error| failed(&folder, error))?;
    write_json(&file, note)
}

fn forget_pending(state: &Path, id: &str) {
    if let Some(file) = pending_file(state, id) {
        let _ = std::fs::remove_file(file);
    }
}

/// Removes what is written down of the last change of the core of a server:
/// it was taken back, its backup is gone, or the server is listed no more.
pub(crate) fn forget_undo(state: &Path, id: &str) {
    forget_pending(state, id);
    let Some(file) = undo_file(state, id) else {
        return;
    };
    if let Err(error) = std::fs::remove_file(file)
        && error.kind() != ErrorKind::NotFound
    {
        tracing::warn!(server = id, kind = %error.kind(), "the note of a changed core stays");
    }
}
