//! Changing the core of a server: its kind, its version or its build, with all
//! else of it as it is. And changing it back.
//!
//! The new core is made ready first, beside the servers, while the server may
//! run. Then the server is stopped and kept off, all of it is backed up, and
//! the files of the old core are exchanged for those of the new one, see
//! [`crate::exchange`]: whenever the program ends, the folder is as it was or
//! as it is to be, and until then the server is not started. Changing back is
//! putting that backup back.

pub(crate) mod worlds;

use std::collections::{BTreeMap, HashSet};
use std::fs::{File, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use futures_util::future::join;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;

use crate::backup::moment::{Moment, reached};
use crate::backup::restore::{
    Asked, OfCore, held_in, mark_of, recover_one, refuse_running, restore, stopped, swap_in, told,
    unchanged,
};
use crate::backup::service::{Job, blocking, whole_bytes};
use crate::backup::world::{path_of, resolved};
use crate::backup::{Backups, Cause, MayStop, Stage, Tab, What, Work, is_newer};
use crate::config::{level_name, load, world_path};
use crate::content::{Contents, Record};
use crate::cores::{CoreFile, CoreKey, CoreList};
use crate::exchange::{
    Outcome, Purpose, Rewritten, Spot, SwapStep, Unit, concluded, forget_outcome, in_place,
    is_open, is_unfinished, is_unknown, read_whole, spot, unwritten,
};
use crate::files::handles::{failed, is_link};
use crate::files::runs_elsewhere;
use crate::install::{
    CoreWant, Ready, Stage as Folder, Tools, core_into, forget_core, java_major_of, launch_files,
    note_core, noted_core,
};
use crate::java::probe;
use crate::model::{ArclightLoader, JavaChoice, LaunchSpec, Server, ServerConfig, ServerKind};
use crate::packs::Leave;
use crate::paths::{is_file_name, may_look_at};
use crate::run::{RunState, can_start_in};
use crate::store::{MAX_CONFIG, SERVER_FILE, config_bytes, read_up_to, write_atomic};
use crate::{Error, Result};

use worlds::saved_by;
pub(crate) use worlds::{DATA_FILES, Lands};
pub use worlds::{Move, Verdict, Why, refused_kinds, world_moves};

/// The folder among the app's records in which it is written down how the last
/// change of a core is taken back, for each server in a file of its id.
const UNDOS: &str = "undo";
const SCHEMA: u32 = 1;
/// What a note says that is of a modpack and not of a core alone. An app from
/// before there were such notes does not read it, and so offers no way back
/// by it: it would bring the core back and not what is noted of the contents.
const SCHEMA_PACK: u32 = 2;
/// More than such a record takes, with the list of a core in it and, for a
/// modpack, what is noted of the contents before and after: the largest pack
/// there may be has 100,000 files, each with a place of up to 200 characters
/// and a hash, in both. What is larger is not written, so that all that is
/// written is read back.
const MAX_UNDO: u64 = 256 << 20;
const CHUNK: usize = 256 * 1024;
/// What of a `server.json` says which core the server has. The rest of it is
/// what the user chose, and stays.
const OF_THE_CORE: [&str; 6] = ["kind", "loader", "game", "build", "java_major", "launch"];
/// How long at most a note that something holds is tried again, and how often.
const HELD_LIMIT: Duration = Duration::from_secs(2);
const HELD_POLL: Duration = Duration::from_millis(50);
/// What Forge and NeoForge give to Java, which is the user's to change.
const JVM_ARGS: &str = "user_jvm_args.txt";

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
        /// What was looked at for this, which [`Backups::change_core`] takes:
        /// the change is made to the server that the user was told of.
        seen: Seen,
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
    /// Whether that backup can be read now. If not, as on a drive that is
    /// away or while another program has it open, nobody knows whether it is
    /// there.
    pub reachable: bool,
}

/// What is written down of a change that came about.
#[derive(Clone, Serialize, Deserialize)]
struct UndoNote {
    schema: u32,
    kind: ServerKind,
    loader: Option<ArclightLoader>,
    game: String,
    backup: String,
    /// Which backup that is by what it holds, see `mark_of`: another one
    /// under its name is not put back for it.
    mark: String,
    /// In milliseconds since 1970.
    at: u64,
    /// What the app had noted as the files of the core then, which is what
    /// they are again once the backup is back.
    core: Option<CoreList>,
    /// The core that came, with the files the app put there for it. `None`
    /// of a modpack that came for the core there was.
    #[serde(default)]
    comes: Option<CoreList>,
    /// In the note of what is not at its end yet: what is being done.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    doing: Option<Doing>,
    /// The change is an update of the modpack of the server, with or without
    /// another core: what is noted of its contents goes with it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pack: Option<PackSide>,
}

/// What an update of a modpack adds to the note of a change: the folder and
/// what is noted of its contents are the old pack's or the new one's together.
#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct PackSide {
    /// The pack that the server had before, as the user knows it.
    pub(crate) name: String,
    pub(crate) number: Option<String>,
    /// What was noted of the contents before, and what is once the new pack
    /// is there.
    pub(crate) before: Record,
    pub(crate) after: Record,
}

/// What is written down of an update of a modpack right before its first
/// file is moved.
pub(crate) struct PackPending<'a> {
    /// The whole backup that was made before, and which one it is.
    pub(crate) backup: &'a str,
    pub(crate) mark: String,
    pub(crate) at: SystemTime,
    /// What was noted as the files of the core.
    pub(crate) core: Option<CoreList>,
    /// The core that comes with the pack, if it names another.
    pub(crate) comes: Option<CoreList>,
    /// Which exchange it is, see `Begun::mark`.
    pub(crate) exchange: &'a str,
    pub(crate) pack: PackSide,
}

/// The last change of a server that can be taken back, of its core or of its
/// modpack.
pub(crate) struct WayBack {
    pub(crate) kind: ServerKind,
    pub(crate) loader: Option<ArclightLoader>,
    pub(crate) game: String,
    pub(crate) backup: String,
    pub(crate) at: SystemTime,
    pub(crate) reachable: bool,
    /// The name and the version of the modpack it had before.
    pub(crate) pack: Option<(String, Option<String>)>,
}

/// What is being exchanged in the folder of a server for its core. With what
/// the exchange says came of it, see [`concluded`], this tells what the notes
/// of the server have to say, whenever the app ended.
#[derive(Clone, Serialize, Deserialize)]
struct Doing {
    /// The change is taken back, by its backup. Otherwise it is made.
    undo: bool,
    /// Which exchange it is, see `Begun::mark`.
    exchange: String,
}

/// How a server was when it was asked whether its core can be changed: what
/// the user agrees to is a change of that server to that core, with those
/// concerns. Nothing in it is for anyone to read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Seen(SeenAs);

#[derive(Debug, Clone, PartialEq, Eq)]
enum SeenAs {
    Server(Box<SeenServer>),
    StandIn(u64),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SeenServer {
    wish: CoreWish,
    core: CoreKey,
    /// The version of the game that saved its world last, as far as the
    /// world tells: `None` if it cannot be read.
    world: Option<Option<String>>,
    /// Which Java the user chose for it: by that it is told whether the
    /// one of the new core fits.
    java: JavaChoice,
    /// What the folder and the list of versions say is to be told.
    concerns: Vec<Concern>,
    /// The backup and the time of the change that could be taken back.
    undo: Option<(String, u64)>,
}

impl Seen {
    /// For a backend that only shows what the app looks like: a value that
    /// is equal to those of the same number and to nothing else.
    #[doc(hidden)]
    pub fn stand_in(number: u64) -> Seen {
        Seen(SeenAs::StandIn(number))
    }
}

/// The core that is ready, in a folder beside the servers.
pub(crate) struct Had {
    pub(crate) folder: Folder,
    pub(crate) ready: Ready,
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
            && !self.java_fits(path, &looked.dir, wish).await
        {
            concerns.push(Concern::JavaDoesNotFit);
        }
        // What cannot be told is not warned of.
        let may_exceed = self.manual_would_exceed(id).await.unwrap_or(false);
        CanChange::Yes {
            concerns,
            may_exceed,
            seen: looked.seen,
        }
    }

    /// Gives a server another core, and leaves its worlds, settings, mods and
    /// plugins as they are.
    ///
    /// The core is made ready first, which can be stopped and changes nothing.
    /// Then a server that runs is stopped, all of it is backed up, and the
    /// files are exchanged. It is not started afterwards. Whatever goes wrong,
    /// the folder is then as it was, or else [`Error::RestoreUnfinished`] says
    /// that it is not: the server is not started then until `recover` has
    /// made it so, at the next start of the app. Once the first file is moved it
    /// goes to its end or back, whoever stops it.
    ///
    /// `seen` is what [`Self::can_change_core`] gave with its yes, to which
    /// the user agreed. If the server is not that any more, here or when its
    /// turn comes, nothing is stopped or changed and it is
    /// [`Error::Changing`]: it has another core or a world of another
    /// version, another change of it can be taken back, or there is something
    /// else to be said first.
    ///
    /// The server can be started while the core is made ready. Unless it
    /// `may_stop` the server, one that is on when its turn comes is left on:
    /// that is [`Error::AlreadyRunning`], and nothing is changed. With leave to
    /// stop one run, another one is left on too: that is [`Error::RunSince`].
    pub async fn change_core(
        self: &Arc<Self>,
        id: &str,
        wish: CoreWish,
        seen: Seen,
        may_stop: impl Into<MayStop>,
    ) -> Result<()> {
        let may_stop = may_stop.into();
        self.note_core_stop(id, false);
        let (this, server, wanted) = (self.clone(), id.to_string(), wish.clone());
        // Before anything is asked of the publisher.
        let looked = blocking(move || this.look_at_change(&server, &wanted));
        let (_, looked) = looked.await?;
        if looked.seen != seen {
            return Err(Error::Changing(id.to_string()));
        }
        // All of the server is backed up before its core is exchanged: nothing
        // is fetched if that takes rights.
        self.ask_ahead(id).await?;
        let tools = Tools::from(&self.ctx);
        let want = CoreWant {
            kind: wish.kind,
            loader: wish.loader,
            game: wish.game.clone(),
            build: wish.build.clone(),
            java: looked.java,
        };
        let server = id.to_string();
        self.run_after(
            id,
            Work::Core,
            |cancel, _| fetched(tools, [looked.beside, Some(looked.servers)], want, cancel),
            move |this, job, had| changed(this, job, &server, had, (&wish, &seen), may_stop),
        )
        .await
    }

    /// The core that the server had before its last change, if that can be
    /// taken back: until it is, or the backup that was made then is gone.
    /// Reads the disk, and changes nothing that a job of the server is at.
    pub fn undo_of_core(&self, id: &str) -> Option<Undo> {
        let back = self.way_back_of(id, false)?;
        Some(Undo {
            kind: back.kind,
            loader: back.loader,
            game: back.game,
            backup: back.backup,
            at: back.at,
            reachable: back.reachable,
        })
    }

    /// The last change of the server, if that can be taken back and is of
    /// its modpack as `of_pack` says: there is one way back, of whichever
    /// came last. Reads the disk, and changes nothing that a job of the
    /// server is at.
    pub(crate) fn way_back_of(&self, id: &str, of_pack: bool) -> Option<WayBack> {
        let state = &self.ctx.paths.state;
        // What a change or an undo left to be noted comes first: until then
        // what is written down may be of the change before.
        // So does what a backup that was put back said of the contents.
        if may_be_there(&pending_file(state, id)?) || self.ctx.contents.has_restored(id) {
            return None;
        }
        let file = undo_file(state, id)?;
        let note = read_undo(&file)?;
        if note.pack.is_some() != of_pack {
            return None;
        }
        let at = UNIX_EPOCH + Duration::from_millis(note.at);
        let back = |reachable| WayBack {
            kind: note.kind,
            loader: note.loader,
            game: note.game.clone(),
            backup: note.backup.clone(),
            at,
            reachable,
            pack: note
                .pack
                .as_ref()
                .map(|pack| (pack.name.clone(), pack.number.clone())),
        };
        // Only a backup folder that is known and there says that the backup
        // is gone. A plan that is missing names none.
        let dir = self.ctx.plans.get(id).ok();
        let dir = dir.and_then(|plans| plans.backup.dir);
        let Some(dir) = dir.filter(|dir| dir.is_dir()) else {
            return Some(back(false));
        };
        let Ok(home) = self.open(id, &dir) else {
            return Some(back(false));
        };
        match home.full_contents(&note.backup) {
            Ok(contents) if mark_of(&*contents) == note.mark => return Some(back(true)),
            // Another one under its name, none of this server, or none at all.
            Ok(_) | Err(Error::UnknownBackup(_)) => {}
            // It cannot be read just now, which says nothing of whether it
            // is there.
            Err(_) => return Some(back(false)),
        }
        // Not under the hands of a job, which may write another just now: it
        // sees to the note itself.
        let Some(_turn) = self.turn_now(id) else {
            return Some(back(false));
        };
        // Nor what a job wrote down and could not settle since it was looked
        // for above.
        if may_be_there(&pending_file(state, id)?) {
            return None;
        }
        let is_it = |now: UndoNote| (now.backup, now.at) == (note.backup.clone(), note.at);
        if read_undo(&file).is_some_and(is_it) {
            forget_undo(state, id);
        }
        None
    }

    /// Changes the core back to what it was before its last change: the backup
    /// that was made then is put back, all of it, as [`Self::restore`] does.
    /// What the server is now is backed up first, and what the user chose for
    /// it since stays.
    ///
    /// `undo` is what [`Self::undo_of_core`] told and the user agreed to. If
    /// that is not what can be taken back when its turn comes, as after
    /// another change, nothing is done and it is [`Error::Changing`]. The
    /// backup has to be the very one that was made then. Nor is it waited
    /// for a copy that is being made of the server: that is
    /// [`Error::Changing`] too.
    /// Without `may_stop` a server that is on is not stopped for it, as with
    /// a restore, and with leave to stop one run no other one is.
    pub async fn undo_core(
        self: &Arc<Self>,
        id: &str,
        undo: &Undo,
        may_stop: impl Into<MayStop>,
    ) -> Result<()> {
        let may_stop = may_stop.into();
        if self.is_copied(id) {
            return Err(Error::Changing(id.to_string()));
        }
        let (server, agreed) = (id.to_string(), undo.clone());
        self.run(id, Work::Restore, move |this, job| {
            let is_it = |note: &UndoNote| note.pack.is_none() && is_agreed(note, &agreed);
            undone(this, job, &server, &is_it, &may_stop.into())
        })
        .await
    }

    /// What is in the way of changing the core of a server, and else what is
    /// to be said of it.
    fn look_at_change(&self, id: &str, wish: &CoreWish) -> Result<(Vec<Concern>, Looked)> {
        // Something else is done with it, which may take long.
        if self.busy(id) {
            return Err(Error::Changing(id.to_string()));
        }
        // What the last change left to be noted is seen to first, or nothing
        // is begun.
        if pends(&self.ctx, id) {
            let turn = self.turn_now(id);
            let turn = turn.ok_or_else(|| Error::Changing(id.to_string()))?;
            settle(self, id)?;
            drop(turn);
        }
        self.ctx.store.with_server(id, |server| {
            self.moves_for(server, wish.kind, false)?;
            let seen = self.seen(server, wish);
            let looked = Looked {
                java: server.config.java.clone(),
                dir: server.dir.clone(),
                beside: server.dir.parent().map(Path::to_path_buf),
                servers: self.ctx.store.settings().servers_dir,
                seen: Seen(SeenAs::Server(Box::new(seen.clone()))),
            };
            Ok((seen.concerns, looked))
        })
    }

    /// How the server is for whoever wishes it another core.
    fn seen(&self, server: &Server, wish: &CoreWish) -> SeenServer {
        let state = &self.ctx.paths.state;
        let id = &server.config.id;
        let mut concerns = Vec::new();
        if content_stops(server, wish) {
            concerns.push(Concern::ContentStops);
        }
        if is_newer(&server.config.game, &wish.game, &self.ctx.catalog) {
            concerns.push(Concern::OlderVersion);
        }
        let undo = undo_file(state, id).and_then(|file| read_undo(&file));
        let world = self.level_of(server);
        let world = world.and_then(|level| saved_by(&server.dir, &level));
        SeenServer {
            wish: wish.clone(),
            core: core_of(&server.config),
            world: world.ok(),
            java: server.config.java.clone(),
            concerns,
            undo: undo.map(|note| (note.backup, note.at)),
        }
    }

    /// The name of the world of a server: of one that runs, the world it was
    /// started with.
    fn level_of(&self, server: &Server) -> Result<String> {
        match self.supervisor.world(&server.config.id) {
            Some(level) => Ok(level),
            None => Ok(level_name(&load(&server.dir)?).to_string()),
        }
    }

    /// What of the world has to be moved for a server of the kind `to`.
    /// Fails if the core cannot be changed: the server runs where the app
    /// cannot stop it, its folder is not whole, or its world cannot be taken
    /// along.
    ///
    /// Until it `is_stopped` for this, a server that this app runs is one
    /// that can be: the game has the lock of its world then, as it has for
    /// whoever else runs it.
    pub(crate) fn moves_for(
        &self,
        server: &Server,
        to: ServerKind,
        is_stopped: bool,
    ) -> Result<Vec<Move>> {
        let id = &server.config.id;
        let now = self.supervisor.state(id).borrow().state.clone();
        // Nothing can be typed to one that an earlier run of the app left.
        let is_left = matches!(now, RunState::Left { .. } | RunState::Unknown)
            || (now.is_off() && self.supervisor.in_use(server));
        if is_left {
            return Err(Error::AlreadyRunning(id.clone()));
        }
        if (is_stopped || now.is_off()) && runs_elsewhere(&server.dir) {
            return Err(Error::RunsElsewhere(id.clone()));
        }
        if is_unfinished(&self.ctx.paths.state, id, &server.dir) {
            return Err(Error::RestoreUnfinished(id.clone()));
        }
        way_back(server, None)?;
        let level = self.level_of(server)?;
        let versions = self.ctx.catalog.versions(ServerKind::Vanilla, None).items;
        match world_moves(&server.dir, &level, server.config.kind, to, &versions)? {
            Verdict::Fine => Ok(Vec::new()),
            Verdict::Moves(moves) => Ok(moves),
            Verdict::Refused(why) => Err(Error::CoreChangeRefused(why)),
        }
    }

    /// Notes what a change of the modpack of a server left to be noted, and
    /// brings what is noted of its contents up to a whole backup that was put
    /// back: before the server is started, or its contents are changed.
    /// [`Error::PackUnsettled`] if that cannot be done now, also for a note
    /// that cannot be read and may be of a modpack,
    /// [`Error::RestoreUnfinished`] while the folder is between two, and
    /// [`Error::Changing`] while a job of the server has its turn: until that
    /// has noted it, nothing goes by what is noted.
    pub(crate) fn settle_pack(&self, id: &str) -> Result<()> {
        if !pends(&self.ctx, id) {
            return Ok(());
        }
        let turn = self.turn_now(id);
        let _turn = turn.ok_or_else(|| Error::Changing(id.to_string()))?;
        match settle(self, id) {
            // What is noted of the core alone keeps the server from nothing.
            Err(Error::CoreUnsettled(_)) => Ok(()),
            settled => settled,
        }
    }

    /// Whether the Java of the user's own at `own` is the one that the core
    /// that is wished runs with. What cannot be told is not warned of.
    ///
    /// `own` is what the `server.json` in `server_dir` names, and the folder
    /// may be anybody's: it is run only where [`may_look_at`] allows it.
    pub(crate) async fn java_fits(&self, own: &Path, server_dir: &Path, wish: &CoreWish) -> bool {
        if !may_look_at(own, server_dir) {
            return true;
        }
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
    /// The server's own folder.
    dir: PathBuf,
    /// The folder in which the new core is made ready: the one the server's
    /// own is in, so that it is on the same drive.
    beside: Option<PathBuf>,
    /// Where it is made ready if it cannot be there: with the new servers.
    servers: PathBuf,
    seen: Seen,
}

/// Whether two folders are on the same drive, as far as their paths tell.
pub(crate) fn same_drive(a: &Path, b: &Path) -> bool {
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
pub(crate) async fn fetched(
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
fn changed(
    this: &Backups,
    job: &Job,
    id: &str,
    had: Had,
    (wish, seen): (&CoreWish, &Seen),
    may_stop: MayStop,
) -> Result<()> {
    let Had { folder, ready } = had;
    let state = &this.ctx.paths.state;
    // Not over what the last one left to be noted.
    settle(this, id)?;
    // All that can be known to be in the way, before the server is stopped
    // for it.
    this.ctx.store.with_server(id, |server| {
        // The user agreed to the change of another server than it is by now,
        // or was told other things of it.
        let now = Seen(SeenAs::Server(Box::new(this.seen(server, wish))));
        if now != *seen {
            return Err(Error::Changing(id.to_string()));
        }
        this.moves_for(server, ready.list.key.kind, false)?;
        refuse_folders(&resolved(&server.dir)?, &ready.list)?;
        can_start(server, &ready.launch)?;
        this.check_rooms(server, &ready)
    })?;
    job.check()?;
    let kept = stopped(this, job, id, may_stop);
    if job.has_stopped() {
        this.note_core_stop(id, true);
    }
    let _kept = kept?;
    job.stage(Stage::Waiting);
    // From before it is looked at what goes until all is over nobody writes
    // into the folder for the user, as when a backup is put back.
    let _alone = this.ctx.store.reserve_exchange(id, || job.check())?;
    // Not over an exchange that was broken off: what that put aside would be
    // lost.
    let (_, kept) = recover_one(this, id).map_err(|error| {
        tracing::warn!(server = %id, kind = error.kind(), "cannot take back what was broken off");
        Error::RestoreUnfinished(id.to_string())
    })?;
    // Nobody is told here: whoever asked for this change hears of this one.
    if !kept.is_empty() {
        let kept_beside = kept.len();
        tracing::info!(server = %id, kept_beside, "took back what was broken off before the core is changed");
    }
    // Nothing is done with the contents meanwhile, as with any exchange of
    // the whole folder.
    let _unchanged = this.ctx.contents.alone_for_exchange(id)?;
    settle(this, id)?;
    let noted = noted_core(state, id);
    let done = this.ctx.store.with_server(id, |server| {
        exchanged(this, job, server, &ready, folder.dir(), noted)
    });
    // The folder in which the core was made ready has served.
    drop(folder);
    // Whatever came of it: the notes say so before the turn is given up. If
    // they cannot, that is seen to before anything else of the kind begins.
    let _ = settle(this, id);
    done?;
    tracing::info!(
        server = %id,
        kind = ?ready.list.key.kind,
        game = %ready.list.key.game,
        "the core is changed"
    );
    Ok(())
}

/// The rest of taking a change back: the caller has the turn of the server and
/// that of copying.
fn undone(
    this: &Backups,
    job: &Job,
    id: &str,
    is_agreed: &dyn Fn(&UndoNote) -> bool,
    leave: &Leave,
) -> Result<()> {
    let state = &this.ctx.paths.state;
    // Not by a note that may be of the change before the last, nor by a way
    // back that goes with what a backup said of the contents.
    settle(this, id)?;
    let stale = || Error::Changing(id.to_string());
    let chosen = || undo_file(state, id).and_then(|file| read_undo(&file));
    // What can be taken back by now is not what the user agreed to.
    let note = chosen().filter(|note| is_agreed(note)).ok_or_else(stale)?;
    let at = (note.backup.clone(), note.at);
    let chosen = || match chosen() {
        Some(now) if (now.backup.clone(), now.at) == at => Ok(()),
        _ => Err(stale()),
    };
    // Written down right before the first file is moved, with the exchange
    // that it is: a server that has its old core again has no way back to
    // take any more, whenever the program ends.
    let begun = |exchange: &str| {
        let doing = Some(Doing {
            undo: true,
            exchange: exchange.to_string(),
        });
        write_pending(
            state,
            id,
            &UndoNote {
                doing,
                ..note.clone()
            },
        )
    };
    let asked = Asked {
        tab: Tab::Manual,
        backup: &note.backup,
        what: What::Whole,
        of_core: Some(OfCore {
            mark: &note.mark,
            begun: &begun,
            pack: note.pack.is_some(),
            chosen: &chosen,
        }),
    };
    let done = restore(this, job, id, asked, leave.may_stop);
    if done.is_ok() {
        // As after any whole backup that is put back: the world is the one
        // of before the change, whatever became of a run since.
        this.supervisor.has_other_world(id, false);
    }
    let settled = settle(this, id);
    // The folder has the old pack, and what is noted of its contents is
    // still of the new one: that is told, and seen to before anything else.
    if let (Ok(()), Err(error @ Error::PackUnsettled(_))) = (&done, settled) {
        return Err(error);
    }
    done
}

/// Takes the last update of the modpack of a server back, as [`undone`] does
/// with a change of its core: by the whole backup `backup` that was made at
/// `at`, before the update. What is noted of the contents goes back with it.
pub(crate) fn pack_undone(
    this: &Backups,
    job: &Job,
    id: &str,
    (backup, at): (&str, SystemTime),
    leave: &Leave,
) -> Result<()> {
    let is_it = |note: &UndoNote| {
        note.pack.is_some() && (note.backup.as_str(), note.at) == (backup, millis(at))
    };
    // Not over what waits for the next start, which is of the new pack, but
    // what the user gave up: before anything is stopped, and until all is
    // noted.
    let contents = &this.ctx.contents;
    let _unchanged = contents.hold_for_exchange(id, leave.gives_up.as_ref())?;
    undone(this, job, id, &is_it, leave)
}

/// Writes down an update of a modpack that is about to be exchanged, as a
/// change of the core is: a server that has the new pack has its way back,
/// and what is noted of it, whenever the program ends.
pub(crate) fn note_pack_pending(state: &Path, server: &Server, pending: PackPending) -> Result<()> {
    let note = UndoNote {
        schema: SCHEMA_PACK,
        kind: server.config.kind,
        loader: server.config.loader,
        game: server.config.game.clone(),
        backup: pending.backup.to_string(),
        mark: pending.mark,
        at: millis(pending.at),
        core: pending.core,
        comes: pending.comes,
        doing: Some(Doing {
            undo: false,
            exchange: pending.exchange.to_string(),
        }),
        pack: Some(pending.pack),
    };
    write_pending(state, &server.config.id, &note)
}

/// Whether `note` is of the change that the user was told can be taken back.
fn is_agreed(note: &UndoNote, agreed: &Undo) -> bool {
    let told = (
        agreed.kind,
        agreed.loader,
        agreed.game.as_str(),
        agreed.backup.as_str(),
        millis(agreed.at),
    );
    (
        note.kind,
        note.loader,
        note.game.as_str(),
        note.backup.as_str(),
        note.at,
    ) == told
}

/// Brings what is noted of the core of a server up to what came of the last
/// change of it, or of taking one back: which files the app put there, and
/// whether a change can be taken back. That is written down with the
/// exchange, see [`concluded`], so it can be done whenever the program ended,
/// and as often as it is asked.
///
/// Each step is one that can be done again, and what says that there is
/// something to settle goes last: wherever this ends, the next time leads to
/// the same. It fails, and leaves all for the next time, if a note cannot be
/// read or a step cannot be done: [`Error::CoreUnsettled`]. A note that
/// cannot be read is never taken for one that is not there.
///
/// Only for whoever has the turn of the server: between the first note of a
/// job and its exchange this would take the note for one that never began.
///
/// Then what a whole backup that was put back said of the contents is noted
/// in the same way, see [`Contents::settle_restored`]:
/// [`Error::PackUnsettled`] while that cannot be.
///
/// [`Contents::settle_restored`]: crate::content::Contents::settle_restored
/// What waited for the contents and went with the exchange goes first of all:
/// only what is noted here says that it is over.
pub(crate) fn settle(this: &Backups, id: &str) -> Result<()> {
    end_gone(this, id)?;
    settle_core(this, id)?;
    this.ctx.contents.settle_restored(id).map_err(|error| {
        tracing::warn!(server = %id, kind = error.kind(), "what a backup said of the contents is not noted");
        match error {
            Error::RestoreUnfinished(_) => error,
            _ => Error::PackUnsettled(id.to_string()),
        }
    })
}

/// Whether something may be written down that [`settle`] has to see to.
pub(crate) fn pends(ctx: &crate::CoreCtx, id: &str) -> bool {
    let pending = pending_file(&ctx.paths.state, id);
    pending.is_some_and(|file| may_be_there(&file)) || ctx.contents.has_restored(id)
}

/// Whether what is noted of the contents of a server may not be that of its folder
/// yet: an update of its modpack, or a whole backup that was put back, waits to be
/// noted. Says so too where it cannot be told. What waits of a core alone does not
/// count. For who reads what is noted without the turn of the server.
pub(crate) fn pack_pends(contents: &Contents, id: &str) -> bool {
    let of_pack = |file: PathBuf| match read_note(&file) {
        Ok(note) => note.is_some_and(|note| note.pack.is_some()),
        // As `settle_core` takes it.
        Err(_) => contents.has_pack(id) != Some(false),
    };
    contents.has_restored(id) || pending_file(contents.state(), id).is_some_and(of_pack)
}

fn end_gone(this: &Backups, id: &str) -> Result<()> {
    let limit = this.options.held_limit.min(HELD_LIMIT);
    let ended = patiently(limit, || this.ctx.contents.end_gone(id));
    ended.map_err(|error| {
        tracing::warn!(server = %id, kind = error.kind(), "what waited of the old pack is not removed");
        Error::PackUnsettled(id.to_string())
    })
}

fn settle_core(this: &Backups, id: &str) -> Result<()> {
    let state = &this.ctx.paths.state;
    let (Some(pending), Some(undo)) = (pending_file(state, id), undo_file(state, id)) else {
        return Ok(());
    };
    let limit = this.options.held_limit.min(HELD_LIMIT);
    let told = |error: Error, of_pack: bool| {
        tracing::warn!(server = %id, kind = error.kind(), "what is noted of a core is not settled");
        match of_pack {
            true => Error::PackUnsettled(id.to_string()),
            false => Error::CoreUnsettled(id.to_string()),
        }
    };
    let note = match read_note(&pending) {
        Ok(None) => return Ok(()),
        Ok(Some(note)) => note,
        Err(error) => {
            // Nobody knows what it is of, unless no modpack is noted of the
            // server: then it is of its core. What cannot be read of that
            // says nothing.
            let of_core = this.ctx.contents.has_pack(id) == Some(false);
            // What `settle_or_drop` left where the way back could not go.
            let is_left = std::fs::metadata(&pending).is_ok_and(|note| note.len() == 0);
            // No later try reads it: nobody will know what it was of, so no
            // way back is offered by what is there. One that may be of a
            // modpack says whose the files are: it stays, and all waits for
            // it, until all of a backup is put back.
            if is_damaged(&error) && (of_core || is_left) {
                return drop_both(state, id, limit).map_err(|error| told(error, false));
            }
            return Err(told(error, !of_core));
        }
    };
    // A modpack whose notes are not settled is told as such: what is noted
    // of the contents is of the other pack until then.
    let of_pack = note.pack.is_some();
    let unsettled = |error: Error| told(error, of_pack);
    // While the folder is between the two, nothing tells which it will be.
    if is_open(state, id) {
        return Err(Error::RestoreUnfinished(id.to_string()));
    }
    let exchange = note.doing.as_ref().map(|doing| doing.exchange.as_str());
    let said = match concluded(state, id) {
        Ok(said) => said,
        Err(error) if is_damaged(&error) => {
            drop_both(state, id, limit).map_err(unsettled)?;
            forget_outcome(state, id);
            return Ok(());
        }
        Err(error) => return Err(unsettled(error)),
    };
    let said = said.filter(|(mark, _)| is_unknown(mark) || Some(mark.as_str()) == exchange);
    let takes_back = note.doing.as_ref().is_some_and(|doing| doing.undo);
    let step = || reached(Moment::Settling);
    let becomes_undo = || {
        let renamed = || std::fs::rename(&pending, &undo).map_err(|error| failed(&undo, error));
        patiently(limit, renamed)
    };
    // What is noted of the contents is of the pack that the folder has.
    let contents = &this.ctx.contents;
    let pack = note.pack.as_ref();
    let done = match (said.as_ref().map(|(_, outcome)| *outcome), takes_back) {
        // One of which nothing is said never got to its first file.
        (None | Some(Outcome::TakenBack), _) => Ok(()),
        // The way back of the change that came is the one to offer.
        (Some(Outcome::Came), false) => {
            let noted = match &note.comes {
                Some(list) => note_core(state, id, list),
                None => Ok(()),
            };
            let noted = noted.and_then(|()| match pack {
                Some(pack) => contents.replace_record(id, pack.after.clone()),
                None => Ok(()),
            });
            noted.and_then(|()| {
                step();
                becomes_undo()
            })
        }
        // The folder may hold some of both cores. The backup that was made
        // for this change is the one that mends it: not the one before it.
        // Which files are the app's nobody knows, so that stays as noted.
        (Some(Outcome::Lost), false) => becomes_undo(),
        // The same of a change that was being taken back: its backup mends
        // the folder still.
        (Some(Outcome::Lost), true) => Ok(()),
        // The files of the core are those from before again, and the way
        // back is taken: it goes before what says that it was.
        (Some(Outcome::Came), true) => {
            let noted = match &note.core {
                Some(list) => note_core(state, id, list),
                None => forget_core(state, id),
            };
            let noted = noted.and_then(|()| match pack {
                Some(pack) => contents.replace_record(id, pack.before.clone()),
                None => Ok(()),
            });
            noted.and_then(|()| {
                step();
                patiently(limit, || removed(&undo))
            })
        }
    };
    done.map_err(unsettled)?;
    step();
    patiently(limit, || removed(&pending)).map_err(unsettled)?;
    step();
    if said.is_some() {
        forget_outcome(state, id);
    }
    Ok(())
}

/// [`settle`] for a backup that is put back, which waits for nothing that is
/// noted of the core. If the notes cannot be settled now, the way back goes
/// with what is pending: the exchange that follows takes away what tells how
/// the last change ended, and the next `settle` would offer the way back of
/// the change before it. A folder that is still between two is left to
/// whoever takes that back.
///
/// Not so with what an update of a modpack left to be noted: that says whose
/// the files are, and where those of the user's are kept. A backup is not put
/// back over it: [`Error::PackUnsettled`].
///
/// Only where `whole` says that all of the folder comes from the backup,
/// and what is noted of its contents with it, a note that nobody will ever
/// read goes, whatever it was of.
pub(crate) fn settle_or_drop(this: &Backups, id: &str, whole: bool) -> Result<()> {
    // Nor is anything exchanged before what the last exchange took with it is
    // gone, whatever comes: the next one takes away what says that it is over.
    end_gone(this, id)?;
    let state = &this.ctx.paths.state;
    let is_lost = || {
        let read = pending_file(state, id).map(|file| read_note(&file));
        whole && matches!(read, Some(Err(error)) if is_damaged(&error))
    };
    match settle(this, id) {
        Err(error @ Error::PackUnsettled(_)) if !is_lost() => return Err(error),
        Err(Error::CoreUnsettled(_) | Error::PackUnsettled(_)) => {}
        _ => return Ok(()),
    }
    let limit = this.options.held_limit.min(HELD_LIMIT);
    if drop_both(state, id, limit).is_ok() {
        return Ok(());
    }
    // The way back could not go: what is pending is made one that nothing
    // reads, by which both go the next time.
    tracing::warn!(server = %id, "the way back of a core stays to be removed");
    if let Some(pending) = pending_file(state, id) {
        let _ = std::fs::write(pending, b"");
    }
    Ok(())
}

/// Removes the way back of the last update of the modpack of a server, if
/// that is the one there is: the folder is of another moment by now.
/// One that cannot be read now is not taken for none; one that nobody will
/// read is offered by nothing, and stays.
pub(crate) fn forget_pack_undo(state: &Path, id: &str) -> Result<()> {
    let Some(file) = undo_file(state, id) else {
        return Ok(());
    };
    match read_note(&file) {
        Ok(Some(note)) if note.pack.is_some() => removed(&file),
        Err(error) if !is_damaged(&error) => Err(error),
        _ => Ok(()),
    }
}

/// Removes the way back of a change and then what is pending, never the
/// second alone: nothing is offered by a note that nobody can vouch for.
fn drop_both(state: &Path, id: &str, limit: Duration) -> Result<()> {
    let (Some(pending), Some(undo)) = (pending_file(state, id), undo_file(state, id)) else {
        return Ok(());
    };
    patiently(limit, || removed(&undo))?;
    patiently(limit, || removed(&pending))
}

/// Whether a note could be read and says what nothing writes: no later try
/// mends that.
fn is_damaged(error: &Error) -> bool {
    matches!(error, Error::Io { source, .. } if source.kind() == ErrorKind::InvalidData)
}

/// Tries `work` again for a while as long as something holds the file it is
/// about, as a virus scanner does with what was just written.
fn patiently(limit: Duration, mut work: impl FnMut() -> Result<()>) -> Result<()> {
    let end = Instant::now() + limit;
    loop {
        let is_held = |error: &Error| match error {
            Error::InUse { .. } => true,
            Error::Io { source, .. } => source.kind() == ErrorKind::PermissionDenied,
            _ => false,
        };
        match work() {
            Err(error) if is_held(&error) && Instant::now() < end => {
                std::thread::sleep(HELD_POLL);
            }
            done => return done,
        }
    }
}

/// [`settle`] for every server, when the app starts: none has a job yet. One
/// that has by now sees to it itself.
pub(crate) fn settle_all(this: &Backups) {
    for (id, _) in this.ctx.store.folders() {
        if let Some(_turn) = this.turn_now(&id) {
            // What fails is tried again before the next job of the server.
            let _ = settle(this, &id);
        }
    }
}

/// Removes a file, if it is there.
fn removed(file: &Path) -> Result<()> {
    match std::fs::remove_file(file) {
        Err(error) if error.kind() != ErrorKind::NotFound => Err(failed(file, error)),
        _ => Ok(()),
    }
}

/// Whether something is at `file`, or may be for all that can be told.
fn may_be_there(file: &Path) -> bool {
    !matches!(std::fs::symlink_metadata(file), Err(error) if error.kind() == ErrorKind::NotFound)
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
/// server is off and kept so. What is noted of it is left for [`settle`].
fn exchanged(
    this: &Backups,
    job: &Job,
    server: &Server,
    ready: &Ready,
    from: &Path,
    noted: Option<CoreList>,
) -> Result<()> {
    refuse_running(this, server)?;
    let id = &server.config.id;
    let root = resolved(&server.dir)?;
    // Once more, now that nothing writes to its world.
    let moves = this.moves_for(server, ready.list.key.kind, true)?;
    can_start(server, &ready.launch)?;
    let home = this.home(id)?;
    let made = this.whole_now(job, id, Cause::BeforeCoreChange, "")?;
    let (held, mark) = {
        let contents = home.full_contents(&made.info.id)?;
        (held_in(&*contents), mark_of(&*contents))
    };
    // The way back is this very backup: it has to hold what starts the server.
    way_back(server, Some(&held))?;
    job.check()?;
    let state = &this.ctx.paths.state;

    let begun = swap_in(this, id, &root).new_folder(Purpose::Core)?;
    let note = UndoNote {
        schema: SCHEMA,
        kind: server.config.kind,
        loader: server.config.loader,
        game: server.config.game.clone(),
        backup: made.info.id,
        mark,
        at: millis(made.info.at),
        core: noted,
        comes: Some(ready.list.clone()),
        doing: Some(Doing {
            undo: false,
            exchange: begun.mark().to_string(),
        }),
        pack: None,
    };
    let prepared = || {
        job.stage(Stage::Copying);
        copy_core(from, begun.folder(), &ready.list.files, job)?;
        let plan = planned(&root, server, &ready.list, note.core.as_ref(), &moves)?;
        // What goes is deleted in the end: all of it has to be in that backup
        // as it is.
        for unit in plan.units.iter().filter(|unit| unit.was_there) {
            unchanged(&root, &root, &unit.at, &held)?;
        }
        let file = rewritten(server, &root, ready)?;
        // Since it was stopped another program may have started it, which
        // nothing here prevents.
        refuse_running(this, server)?;
        // Before the first file is moved: a server that has the new core has
        // its way back, whenever the program ends.
        write_pending(state, id, &note)?;
        reached(Moment::Unrecorded);
        Ok((plan.units, plan.stays, vec![file]))
    };
    let (units, stays, files) = match prepared() {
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
        SwapStep::Tidying => job.stage(Stage::Tidying),
        step => told(this, step),
    };
    // Nor is it done before all that came is what its publisher made, where
    // it lies now: until here something could still write to it.
    let came = || is_whole(&root, &ready.list, &stays);
    let begun = begun.checking(came).unless(|| job.last_look());
    begun.run(units, files, &may_go, &on_step)
}

/// Fails unless the change of the core of `server` can be taken back: what
/// the server is started from now has to be in the backup that is made for the
/// change, or putting that back would leave a server that does not start, and
/// is refused only once the server is stopped for it. A backup holds plain
/// files, and follows no link. Asked of the folder before anything is done,
/// and of what the backup `held` once it is made.
pub(crate) fn way_back(server: &Server, held: Option<&crate::backup::restore::Held>) -> Result<()> {
    let refused = |file: &str| Error::CoreChangeRefused(Why::NoWayBack(file.to_string()));
    let files = launch_files(&server.config.launch);
    if files.is_empty() {
        return Err(refused(SERVER_FILE));
    }
    let root = resolved(&server.dir)?;
    for file in files {
        // Java reads a name that starts so as something else.
        let place = world_path(file).filter(|_| !file.starts_with(['-', '@']));
        let place = place.ok_or_else(|| refused(file))?;
        // As the disk spells it, which is how a backup lists it: Windows
        // starts a file by a name in other letters too. Not by another name
        // altogether, though: a short name is the disk's to give, and what
        // is unpacked from a backup can get another.
        let is_named = |found: &Spot| found.at.to_lowercase() == place.to_lowercase();
        let found = spot(&root, &place).ok();
        let found = found.filter(|found| found.is_there && is_named(found));
        let is_held = match (held, found) {
            (_, None) => false,
            (Some(held), Some(found)) => held.get(&found.at).is_some_and(Option::is_some),
            (None, Some(found)) => {
                let found = found_at(&root, &found.at).ok();
                found.is_some_and(|found| found.is_file() && !is_link(&found))
            }
        };
        if !is_held {
            return Err(refused(&place));
        }
    }
    Ok(())
}

/// Fails unless every file of the core `list` is in the server folder `root`
/// as the list has it, but those that `stay` as the user has them.
pub(crate) fn is_whole(root: &Path, list: &CoreList, stay: &HashSet<String>) -> Result<()> {
    for file in &list.files {
        let place = path_of(root, &file.path);
        let unread = |error| failed(&place, error);
        let found = std::fs::symlink_metadata(&place).map_err(unread)?;
        // What stays is the user's, with whatever is in it. It has to be
        // there: the new core may be started from it.
        if stay.contains(&file.path.to_lowercase()) {
            match found.is_file() && !is_link(&found) {
                true => continue,
                false => return Err(unread(ErrorKind::NotFound.into())),
            }
        }
        let read = match found.is_file() && !is_link(&found) {
            true => hashed(&mut File::open(&place).map_err(unread)?, unread, |_| Ok(()))?,
            false => (0, [0; 32]),
        };
        if read != (file.size, file.sha256) {
            return Err(Error::HashMismatch {
                file: file.path.clone(),
            });
        }
    }
    Ok(())
}

/// Fails unless Java's launcher can open what the new core is started from in
/// the folder of the server.
pub(crate) fn can_start(server: &Server, launch: &LaunchSpec) -> Result<()> {
    match can_start_in(&server.dir, launch) {
        true => Ok(()),
        false => Err(Error::PathTooLong(server.dir.clone())),
    }
}

/// Copies the files of a core from the folder it was made ready in to `to`,
/// through no link and over nothing, and reads each copy once more: it is
/// what the list says, and on the disk, when this returns.
pub(crate) fn copy_core(from: &Path, to: &Path, files: &[CoreFile], job: &Job) -> Result<()> {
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

/// What is exchanged in the folder of a server for another core.
pub(crate) struct Plan {
    pub(crate) units: Vec<Unit>,
    /// The files of the new core that do not come, by their places in small
    /// letters: what the user has there stays.
    pub(crate) stays: HashSet<String>,
}

/// What is at the place `at` of the server folder `root`, a link itself.
fn found_at(root: &Path, at: &str) -> Result<std::fs::Metadata> {
    let place = path_of(root, at);
    std::fs::symlink_metadata(&place).map_err(|error| failed(&place, error))
}

/// Fails if a folder is where a file of the core `list` comes in the server
/// folder `root`: it would go aside with all in it, which may be a world.
/// Only a folder that is missing comes as one, with all in it.
pub(crate) fn refuse_folders(root: &Path, list: &CoreList) -> Result<()> {
    for file in &list.files {
        let found = spot(root, &file.path)?;
        if found.is_there && found_at(root, &found.at)?.is_dir() {
            return Err(Error::CoreChangeRefused(Why::FolderInTheWay(found.at)));
        }
    }
    Ok(())
}

/// Tells what is exchanged in the folder `root` of the server: the files of
/// the core that comes, each in its place, with whatever file is there; what
/// goes of the old one; and what of the world is moved.
///
/// Of the old core only that goes which the app put there, as far as it is
/// still what it put there, and what the server was started from. All else
/// stays: what a core unpacked by itself, and what the user added. So do the
/// arguments for Java that the user wrote, whatever the new core brings.
pub(crate) fn planned(
    root: &Path,
    server: &Server,
    list: &CoreList,
    noted: Option<&CoreList>,
    moves: &[Move],
) -> Result<Plan> {
    refuse_folders(root, list)?;
    // By its place in small letters, as Windows takes both spellings for one.
    let mut units: BTreeMap<String, Unit> = BTreeMap::new();
    let mut stays = HashSet::new();
    for file in &list.files {
        // As far as the folders on the way are there. Where one is missing,
        // it comes with all in it, as one.
        let found = spot(root, &file.path)?;
        if found.is_there && is_users_own(root, &found.at, noted)? {
            stays.insert(file.path.to_lowercase());
            continue;
        }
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
        // Nor does anything go that stays for the core that comes.
        let at = found.at.to_lowercase();
        if !found.is_there || units.contains_key(&at) || stays.contains(&at) {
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
        let (from, to) = (spelled(root, &one.from)?, spelled(root, &one.to)?);
        units.push(match one.over {
            // What is there goes aside, and is deleted in the end as what
            // goes of the old core is: only as the backup has it.
            true => Unit::moved_over(&from, &to),
            false => Unit::moved(&from, &to),
        });
    }
    Ok(Plan { units, stays })
}

/// Whether the file at `at` in the server folder `root` holds the arguments
/// for Java as the user wrote them: it is not the one that the app put there
/// with the core that is `noted`. Where nothing is noted nobody knows, and it
/// is taken for the user's.
fn is_users_own(root: &Path, at: &str, noted: Option<&CoreList>) -> Result<bool> {
    if !at.eq_ignore_ascii_case(JVM_ARGS) {
        return Ok(false);
    }
    let found = found_at(root, at)?;
    if !found.is_file() || is_link(&found) {
        return Ok(false);
    }
    let mut noted = noted.into_iter().flat_map(|noted| &noted.files);
    let noted = noted.find(|file| file.path.eq_ignore_ascii_case(at));
    Ok(!noted.is_some_and(|noted| is_as_noted(&path_of(root, at), noted)))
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
pub(crate) fn rewritten(server: &Server, root: &Path, ready: &Ready) -> Result<Rewritten> {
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

/// The note at `file`, `None` if there is none. One that cannot be read, or
/// is not one of this version of the app, is an error: it is not for this to
/// say that nothing is there.
fn read_note(file: &Path) -> Result<Option<UndoNote>> {
    read_note_up_to(file, MAX_UNDO)
}

/// [`read_note`] of a note of at most `limit` bytes.
fn read_note_up_to(file: &Path, limit: u64) -> Result<Option<UndoNote>> {
    let bytes = match read_up_to(file, limit) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(failed(file, error)),
    };
    let note = serde_json::from_slice::<UndoNote>(&bytes).ok();
    // A later version of the app may take it back in another way.
    let is_known = |note: &UndoNote| match &note.pack {
        None => note.schema == SCHEMA && note.comes.is_some(),
        Some(_) => note.schema == SCHEMA_PACK,
    };
    let note = note.filter(|note| is_known(note) && is_file_name(&note.backup));
    note.map(Some)
        .ok_or_else(|| failed(file, ErrorKind::InvalidData.into()))
}

/// The note at `file`, if it can be offered: one that is there and read.
fn read_undo(file: &Path) -> Option<UndoNote> {
    read_note(file).ok().flatten()
}

fn write_pending(state: &Path, id: &str, note: &UndoNote) -> Result<()> {
    let file = pending_file(state, id).ok_or_else(|| Error::BadName(id.to_string()))?;
    let folder = state.join(UNDOS);
    std::fs::create_dir_all(&folder).map_err(|error| failed(&folder, error))?;
    write_note(&file, note, MAX_UNDO)
}

/// The note as it is written. Fails for one of more than `limit` bytes,
/// which would not be read back.
fn note_bytes(file: &Path, note: &UndoNote, limit: u64) -> Result<Vec<u8>> {
    let bytes = serde_json::to_vec(note).map_err(|source| Error::Json {
        path: file.to_path_buf(),
        source,
    })?;
    if bytes.len() as u64 > limit {
        return Err(failed(file, ErrorKind::FileTooLarge.into()));
    }
    Ok(bytes)
}

/// Writes the note to `file`, unless it is of more than `limit` bytes: then
/// nothing is written.
fn write_note(file: &Path, note: &UndoNote, limit: u64) -> Result<()> {
    write_atomic(file, &note_bytes(file, note, limit)?)
}

pub(crate) fn forget_pending(state: &Path, id: &str) {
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

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::content::{Record, Sha512};
    use crate::packs::PackNote;

    /// What is noted of contents of a pack with `count` files.
    fn record_of(count: usize) -> Record {
        let files = (0..count).map(|number| (format!("config/{number}.toml"), Sha512([7; 64])));
        let note = PackNote {
            project: None,
            slug: None,
            name: "Cobble".to_string(),
            version: None,
            number: None,
            files: files.collect(),
            of_core: Vec::new(),
            settings: None,
            projects: BTreeMap::new(),
            players: None,
            sided: true,
            curseforge: Default::default(),
        };
        Record {
            pack: serde_json::to_value(note).ok(),
            ..Record::default()
        }
    }

    fn note_of(count: usize) -> UndoNote {
        UndoNote {
            schema: SCHEMA_PACK,
            kind: ServerKind::Fabric,
            loader: None,
            game: "1.21.1".to_string(),
            backup: "a.zip".to_string(),
            mark: String::new(),
            at: 0,
            core: None,
            comes: None,
            doing: Some(Doing {
                undo: false,
                exchange: "x".to_string(),
            }),
            pack: Some(PackSide {
                name: "Cobble".to_string(),
                number: None,
                before: record_of(count),
                after: record_of(count),
            }),
        }
    }

    #[test]
    fn the_note_of_two_large_packs_is_read_back() {
        let dir = tempfile::tempdir().unwrap();
        // 140,000 hashes are more than 16 MiB of text.
        write_pending(dir.path(), "a", &note_of(70_000)).unwrap();
        let file = pending_file(dir.path(), "a").unwrap();
        assert!(std::fs::metadata(&file).unwrap().len() > 16 << 20);

        let read = read_note(&file).unwrap().expect("it is there");
        let pack = read.pack.unwrap();
        let noted: PackNote = serde_json::from_value(pack.after.pack.unwrap()).unwrap();
        assert_eq!(noted.files.len(), 70_000);
    }

    #[test]
    fn a_note_that_would_not_be_read_back_is_not_written() {
        let dir = tempfile::tempdir().unwrap();
        let file = pending_file(dir.path(), "a").unwrap();
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        let note = note_of(100);
        let bytes = note_bytes(&file, &note, u64::MAX).unwrap().len() as u64;

        // Just what fits is written and read.
        write_note(&file, &note, bytes).unwrap();
        assert!(read_note_up_to(&file, bytes).unwrap().is_some());
        std::fs::remove_file(&file).unwrap();

        // One byte less, and nothing is written.
        let refused = write_note(&file, &note, bytes - 1);
        assert!(refused.is_err(), "{refused:?}");
        assert!(!file.exists());
    }
}
