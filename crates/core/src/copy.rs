//! Copying a server into a new one, with what the user chose of it. The new
//! server is made in a folder of its own beside the other servers, as a new one
//! is, and gets its name only once it is whole.
//!
//! Of the server that is copied, files are only read.

mod pick;

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs::File;
use std::io::{self, ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use tokio::sync::mpsc::UnboundedSender;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::backup::auto::{Meter, Untaken, fill, from_ticks, gather, is_as_read, open, take};
use crate::backup::full::in_background;
use crate::backup::world::{
    self, Seen, Worlds, WorldsWhole, is_below, may_be_left_out, path_of, resolved, walk,
};
use crate::backup::{Backups, Progress as Reading};
use crate::config::{Properties, level_name, load};
use crate::content::{Copied, copy_notes, drop_notes};
use crate::cores::{CoreList, is_core};
use crate::files::handles::stamp_of;
use crate::http::long_path;
use crate::install::{
    InstallWarning, Progress, Stage, Step, TILE_COLORS, Tools, file_error, inside, launch_files,
    note_core, noted_core, remove,
};
use crate::model::{Server, ServerConfig, ServerKind};
use crate::plans::{AUTO_BACKUP, PlanStore, Plans, Schedule};
use crate::run::{DEFAULT_PORT, arg_files, split_args};
use crate::store::{PortGuard, Store, write_atomic, write_config};
use crate::{CoreCtx, Error, Result};

pub(crate) use pick::{Part, part_of};

/// What is to stay free beside the copy.
const SPARE: u64 = 256 * 1024 * 1024;
const CHUNK: usize = 256 * 1024;
const PROPERTIES_FILE: &str = "server.properties";
const EULA_FILE: &str = "eula.txt";
/// How many ports are passed over for the game of a copy before one is taken as
/// it comes.
const PORT_TRIES: usize = 64;

/// What a server listens at beside the game, if it is told to: the setting that
/// says so, the one with the port, and the port the game takes without one.
type Listener = (&'static str, &'static str, u16);
const RCON: Listener = ("enable-rcon", "rcon.port", 25575);
const QUERY: Listener = ("enable-query", "query.port", DEFAULT_PORT);
/// Without a port of its own the game picks one that is free.
const MANAGEMENT: Listener = ("management-server-enabled", "management-server-port", 0);

/// What of a server goes into its copy. What it is started from, its memory and
/// its Java always do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CopyPick {
    pub world: bool,
    /// Mods, plugins and what they keep, data packs, and all that is nothing else.
    pub content: bool,
    pub settings: bool,
    pub ops: bool,
    pub whitelist: bool,
    pub bans: bool,
    /// How it is backed up, and its schedules.
    pub plans: bool,
}

impl Default for CopyPick {
    fn default() -> CopyPick {
        CopyPick {
            world: true,
            content: true,
            settings: true,
            ops: true,
            whitelist: true,
            bans: true,
            plans: false,
        }
    }
}

/// What the user chose for the copy of a server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CopyRequest {
    /// The id of the server that is copied.
    pub from: String,
    pub name: String,
    pub pick: CopyPick,
    /// Whether the user ticked the EULA themselves, for the new server.
    pub eula_accepted: bool,
    /// Where the copy's folder is made. `None` is the one of the app settings.
    pub parent_dir: Option<PathBuf>,
}

/// How much of a server there is to copy, in bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CopySizes {
    pub world: u64,
    /// With all that can be chosen.
    pub all: u64,
}

/// What a copy of the server `id` would take. Reads its folder through.
pub async fn copy_sizes(ctx: &CoreCtx, id: &str) -> Result<CopySizes> {
    let (store, state, id) = (ctx.store.clone(), ctx.paths.state.clone(), id.to_string());
    let weighing = tokio::task::spawn_blocking(move || {
        store.with_server(&id, |server| {
            let worlds = worlds_of(server)?;
            let sorting = Sorting::of(server, &worlds, noted_core(&state, &id).as_ref());
            let mut sizes = CopySizes { world: 0, all: 0 };
            for (path, seen) in walk(&resolved(&server.dir)?, &[String::new()])?.files {
                match sorting.part(&path) {
                    Part::Never => continue,
                    Part::World => sizes.world += seen.size,
                    _ => {}
                }
                sizes.all += seen.size;
            }
            Ok(sizes)
        })
    });
    weighing.await.unwrap_or_else(|_| Err(broke_off()))
}

/// Copies a server and lists the copy, which is not started. Failing or being
/// cancelled leaves nothing behind, as with a server that is installed. A server
/// that runs is told not to save while it is read, and to save again however
/// this ends.
///
/// `tx` holds what was not received yet, so it has to be read while this runs.
pub(crate) async fn copy_from(
    tools: &Tools,
    backups: &Arc<Backups>,
    req: CopyRequest,
    tx: UnboundedSender<Progress>,
    cancel: CancellationToken,
) -> Result<Server> {
    let copy = Copy {
        tools,
        backups,
        req: &req,
        tx: &tx,
        cancel: &cancel,
    };
    copy.run().await
}

struct Copy<'a> {
    tools: &'a Tools,
    backups: &'a Arc<Backups>,
    req: &'a CopyRequest,
    tx: &'a UnboundedSender<Progress>,
    cancel: &'a CancellationToken,
}

/// What was read of the server that is copied.
struct Taken {
    config: ServerConfig,
    /// What its `level-name` says, or said when it was started.
    level_name: String,
    /// What the app noted as the core it put there.
    core: Option<CoreList>,
    /// What the server is started with, as far as it has that: the copy cannot
    /// do without any of it.
    started: Vec<String>,
    /// How many links were not followed.
    links: usize,
    /// How many files the running server kept to itself.
    left_out: usize,
}

impl Copy<'_> {
    async fn run(&self) -> Result<Server> {
        // Only the user's own yes is ever written.
        if !self.req.eula_accepted {
            return Err(Error::EulaNotAccepted);
        }
        let tools = self.tools;
        tools.paths.present()?;
        if tools.store.dir(&self.req.from).is_none() {
            return Err(Error::UnknownServer(self.req.from.clone()));
        }
        // Before anything is made: plans that cannot be read are not taken for
        // none, when the user asked for them.
        let plans = self.plans()?;
        let parent = match &self.req.parent_dir {
            Some(parent) => parent.clone(),
            None => tools.store.settings().servers_dir,
        };
        // Shared with the thread that reads the server, which goes on to its end
        // whatever becomes of this: the folder is there for as long.
        let stage = Arc::new(Stage::for_copy(&tools.paths, &tools.store, &parent)?);
        match self.work(&stage, &plans).await {
            Ok((server, taken)) => {
                // Its folder has moved. Nothing is waited for from here on: a
                // caller that lets go now would not learn of the server that is
                // listed.
                drop(stage);
                self.note(&server.config.id, taken.core.as_ref());
                Ok(server)
            }
            Err(error) => {
                if let Some(stage) = Arc::into_inner(stage) {
                    stage.discard().await;
                }
                Err(error)
            }
        }
    }

    async fn work(&self, stage: &Arc<Stage>, plans: &Plans) -> Result<(Server, Taken)> {
        let (tools, req) = (self.tools, self.req);
        self.send(Progress::Step(Step::Copy));
        self.check(stage).await?;
        let shown = Arc::new(Shown::new(self.tx.clone()));
        let taken = self.read(stage, &shown).await?;
        shown.over();
        // A copy that is listed can be started.
        // Joined to the spelling that is taken as written, as when they were
        // copied.
        let dir = long_path(stage.dir()).map_err(|source| file_error(stage.dir(), source))?;
        for file in &taken.started {
            if !path_of(&dir, file).is_file() {
                return Err(file_error(Path::new(file), ErrorKind::NotFound.into()));
            }
        }
        for (count, warning) in [
            (taken.links, InstallWarning::LinksLeftOut as fn(u32) -> _),
            (taken.left_out, InstallWarning::FilesLeftOut),
        ] {
            if count > 0 {
                let count = u32::try_from(count).unwrap_or(u32::MAX);
                self.send(Progress::Warning(warning(count)));
            }
        }

        let store = &tools.store;
        let config = ServerConfig {
            id: Uuid::new_v4().to_string(),
            name: req.name.clone(),
            color: (store.servers().len() % TILE_COLORS) as u8,
            // A list this has made itself is not one the server has written.
            settings_ready: taken.config.settings_ready && req.pick.settings,
            ..taken.config.clone()
        };
        // Held to the end of this, by which the server is listed with it.
        let listed = Listening::of(store);
        let port = free_game_port(store, &listed.reached);
        // Without the world and its data packs nothing of the copy is tied
        // to the world that was read: the name in its settings stays.
        let read = (req.pick.world || req.pick.content).then_some(taken.level_name.as_str());
        write_settings(stage.dir(), (&taken.level_name, read), port.port(), listed)?;
        self.send(Progress::Step(Step::Finish));
        // Only reached with the user's own yes.
        write_atomic(&stage.dir().join(EULA_FILE), b"eula=true\n")?;
        write_config(stage.dir(), &config)?;
        // Written down under the id the copy will have, before it is listed:
        // whenever the app ends there is no copy, or one with its plans. A
        // copy whose plans cannot be written is not listed. Plans are never
        // read from the folder of a server, which can come from anyone.
        tools.plans.change(&config.id, |new| {
            *new = plans.clone();
            Ok(())
        })?;
        // What is off went along as the files are. What is known of them,
        // and what waits to be changed with the kept files it needs, goes by
        // the new id, and as the plans before the copy is listed: a copy
        // that lacks some of it is not listed.
        let state = &tools.paths.state;
        if req.pick.content {
            // Asked for only here: without the contents the server it is of
            // may be taken off the list by now.
            let from = store.dir(&req.from);
            let from = from.ok_or_else(|| Error::UnknownServer(req.from.clone()))?;
            let copied = |id, dir| Copied { id, dir };
            let (from, to) = (copied(&req.from, &from), copied(&config.id, stage.dir()));
            if let Err(error) = copy_notes(state, &from, &to) {
                store.unless_has(&config.id, || drop_notes(state, &config.id));
                return Err(error);
            }
        }
        let id = (&*tools.plans, config.id.as_str());
        let notes = req.pick.content.then_some(state.as_path());
        let listed = list(stage, store, id, notes, &req.name, self.cancel, |_| {}).await;
        Ok((listed?, taken))
    }

    /// Whether the copy can be started where it goes, has all it is started with,
    /// and has the room. Nothing is written, and the server is not told anything.
    async fn check(&self, stage: &Arc<Stage>) -> Result<()> {
        let (tools, backups) = (self.tools.clone(), self.backups.clone());
        let (req, stage) = (self.req.clone(), stage.clone());
        let checking = tokio::task::spawn_blocking(move || {
            tools.store.with_server(&req.from, |server| {
                for file in launch_files(&server.config.launch) {
                    stage.check_length(&tools.store, &req.name, None, file)?;
                }
                let worlds = worlds_of(server)?;
                let core = noted_core(&tools.paths.state, &req.from);
                let sorting = Sorting::of(server, &worlds, core.as_ref());
                let root = resolved(&server.dir)?;
                let walked = walk(&root, &[String::new()])?;
                sorting.refuse_links(&walked.links)?;
                // Before anything is read: a server that lacks what it is
                // started from gives no copy that starts.
                let lacks = |file: &&String| !path_of(&root, file).is_file();
                if let Some(file) = sorting.started.iter().find(lacks) {
                    return Err(file_error(Path::new(file), ErrorKind::NotFound.into()));
                }
                let wanted = walked
                    .files
                    .iter()
                    .filter(|(path, _)| sorting.wants(&req.pick, path));
                let bytes: u64 = wanted.map(|(_, seen)| seen.size).sum();
                let need = bytes.saturating_add(SPARE);
                match backups.free_at(stage.dir()) {
                    Some(free) if free < need => Err(Error::DiskFull { need: Some(need) }),
                    _ => Ok(()),
                }
            })
        });
        checking.await.unwrap_or_else(|_| Err(broke_off()))
    }

    /// Copies what was chosen into the stage, while the server does not change.
    async fn read(&self, stage: &Arc<Stage>, shown: &Arc<Shown>) -> Result<Taken> {
        let (stage, shown) = (stage.clone(), shown.clone());
        let (state, pick) = (self.tools.paths.state.clone(), self.req.pick);
        let read = move |server: &Server, worlds: &Worlds, running: bool, p: &Reading| {
            let reading = Read {
                to: stage.dir(),
                pick: &pick,
                running,
                shown: &shown,
            };
            let core = noted_core(&state, &server.config.id);
            reading.take(server, worlds, core, p)
        };
        self.backups
            .read_for_copy(&self.req.from, self.cancel, read)
            .await
    }

    /// The plans the copy begins with.
    fn plans(&self) -> Result<Plans> {
        if !self.req.pick.plans {
            return Ok(Plans::for_new_server());
        }
        let mut plans = self.tools.plans.get(&self.req.from)?;
        // A backup folder is of one server.
        plans.backup.dir = None;
        for schedule in &mut plans.schedules {
            // The automatic backups are known by their id.
            if schedule.id != AUTO_BACKUP {
                schedule.id = Schedule::new_id();
            }
            schedule.last = None;
        }
        Ok(plans)
    }

    /// Changing the core later takes away what the app put in, which is in the
    /// copy as it is in the server that was copied.
    fn note(&self, id: &str, core: Option<&CoreList>) {
        if let Some(core) = core
            && note_core(&self.tools.paths.state, id, core).is_err()
        {
            tracing::warn!(server = id, "cannot note the core of a copy");
        }
    }

    fn send(&self, progress: Progress) {
        // No one may be listening any more.
        let _ = self.tx.send(progress);
    }
}

/// The worlds of a server as its settings name them now.
fn worlds_of(server: &Server) -> Result<Worlds> {
    world::find(&server.dir, level_name(&load(&server.dir)?))
}

fn broke_off() -> Error {
    Error::Io {
        path: PathBuf::new(),
        source: io::Error::other("the copy of a server broke off"),
    }
}

/// Tells which files of a server are of what.
struct Sorting<'a> {
    worlds: &'a Worlds,
    kind: ServerKind,
    /// What the server is started with and what the app put in as its core, in
    /// lower case.
    core: HashSet<String>,
    /// What the server is started with: the files of its launch, and those its
    /// JVM options name.
    started: Vec<String>,
}

impl<'a> Sorting<'a> {
    fn of(server: &Server, worlds: &'a Worlds, noted: Option<&CoreList>) -> Sorting<'a> {
        let launch = launch_files(&server.config.launch).iter();
        let mut started: Vec<String> = launch.map(|file| file.replace('\\', "/")).collect();
        // Java ends at once if one of these is missing. One that leads out of the
        // folder is not the server's to take along.
        let options = split_args(&server.config.jvm_args).unwrap_or_default();
        let named = arg_files(&options).filter_map(|file| inside(&server.dir, file, "").ok());
        started.extend(named);
        let noted = noted.iter().flat_map(|list| &list.files);
        let places = started.iter().chain(noted.map(|file| &file.path));
        Sorting {
            worlds,
            kind: server.config.kind,
            core: places.map(|place| place.to_lowercase()).collect(),
            started,
        }
    }

    fn part(&self, path: &str) -> Part {
        // Wherever it is and whatever it is called.
        if self.core.contains(&path.to_lowercase()) {
            return Part::Core;
        }
        part_of(path, &self.worlds.folders, &|path| is_core(self.kind, path))
    }

    /// Fails if one of `links`, which are not followed, is of the core or has
    /// a place of the core below it: the copy would be listed and not start.
    fn refuse_links(&self, links: &[String]) -> Result<()> {
        let is_of_core = |link: &&String| {
            let holds = |place: &String| pick::below(place, link).is_some();
            self.part(link) == Part::Core
                || self.part(&below_link(link)) == Part::Core
                || self.core.iter().any(holds)
        };
        match links.iter().find(is_of_core) {
            Some(link) => Err(Error::Link { name: link.clone() }),
            None => Ok(()),
        }
    }

    /// Whether the user is told that a copy with this choice went without what
    /// the link at `path` leads to.
    fn misses_link(&self, pick: &CopyPick, path: &str) -> bool {
        // What is below it would never go along.
        let is_wanted = self.wants(pick, path) && self.part(&below_link(path)) != Part::Never;
        // Or something of another part lies there by its name, as the
        // settings of Paper do in a folder of content.
        is_wanted || pick::known_below(path).any(|known| self.wants(pick, known))
    }

    /// Whether a copy with this choice takes what is at `path`.
    fn wants(&self, pick: &CopyPick, path: &str) -> bool {
        match self.part(path) {
            Part::World => pick.world,
            // Without its world a data pack waits where the new one is made, and
            // only the world the server starts with is made anew.
            Part::Content => pick.content && (pick.world || !self.is_of_a_side_world(path)),
            Part::Settings => pick.settings,
            Part::Ops => pick.ops,
            Part::Whitelist => pick.whitelist,
            Part::Bans => pick.bans,
            Part::Core => true,
            Part::Never => false,
        }
    }

    /// Whether `path` is in a world other than the one `level-name` names.
    fn is_of_a_side_world(&self, path: &str) -> bool {
        let Worlds {
            level_name,
            folders,
        } = self.worlds;
        let mut others = folders
            .iter()
            .filter(|world| !world.eq_ignore_ascii_case(level_name));
        others.any(|world| pick::below(path, world).is_some())
    }
}

/// A place below a link, to ask what the files there would be of.
fn below_link(link: &str) -> String {
    format!("{link}/-")
}

/// Tells the watchers how many bytes are read. A server that ends meanwhile is
/// read anew, and may have more by then: what is told never goes back, and is
/// of the amount that was there at first.
struct Shown {
    tx: UnboundedSender<Progress>,
    /// What was told last, and of how much.
    told: Mutex<(u64, Option<u64>)>,
}

impl Shown {
    fn new(tx: UnboundedSender<Progress>) -> Shown {
        Shown {
            tx,
            told: Mutex::default(),
        }
    }

    fn bytes(&self, done: u64, total: u64) {
        let mut told = self.told.lock().unwrap_or_else(PoisonError::into_inner);
        let total = *told.1.get_or_insert(total);
        told.0 = told.0.max(done.min(total));
        let _ = self.tx.send(Progress::Bytes {
            done: told.0,
            total: Some(total),
        });
    }

    /// All is read.
    fn over(&self) {
        let done = self.told.lock().unwrap_or_else(PoisonError::into_inner).0;
        let _ = self.tx.send(Progress::Bytes { done, total: None });
    }
}

/// One reading of a server into the stage.
struct Read<'a> {
    /// The folder of the stage.
    to: &'a Path,
    pick: &'a CopyPick,
    running: bool,
    shown: &'a Shown,
}

impl Read<'_> {
    /// Copies what was chosen of `server`, which does not save or cannot be
    /// started. What an earlier reading left in the stage goes first.
    fn take(
        &self,
        server: &Server,
        worlds: &Worlds,
        core: Option<CoreList>,
        p: &Reading,
    ) -> Result<Taken> {
        empty(self.to)?;
        let root = resolved(&server.dir)?;
        let sorting = Sorting::of(server, worlds, core.as_ref());
        let on = |done, total| {
            self.shown.bytes(done, total);
            // Looks whether the server is ending, which writes to its world.
            (p.on)(done, total);
        };
        let meter = Meter::new(&on);
        let mut copier = Copier {
            root: &root,
            to: self.to,
            to_as_written: long_path(self.to).map_err(|source| file_error(self.to, source))?,
            cancel: p.cancel,
            meter: &meter,
            put: BTreeMap::new(),
            buffer: vec![0; CHUNK],
        };
        let (links, left_out) =
            in_background(|| self.gather(&root, worlds, &sorting, &mut copier))?;
        // All of it, there or not: a copy that lacks one would be listed and
        // would not start.
        let started = sorting.started.clone();
        Ok(Taken {
            config: server.config.clone(),
            level_name: worlds.level_name.clone(),
            core,
            started,
            links,
            left_out,
        })
    }

    /// Looks through the server until nothing new is there, as a whole backup
    /// does. Tells how many links and how many files it went without.
    fn gather(
        &self,
        root: &Path,
        worlds: &Worlds,
        sorting: &Sorting,
        copier: &mut Copier,
    ) -> Result<(usize, usize)> {
        let all = &worlds.folders;
        let wanted = |path: &str| sorting.wants(self.pick, path);
        let mut links = 0;
        let mut left = BTreeSet::new();
        let mut whole = WorldsWhole::of(all);
        let still_gone = gather(root, &[String::new()], |mut walked| {
            if self.pick.world {
                // It would look like a whole world without being one.
                whole.look(&walked)?;
            }
            sorting.refuse_links(&walked.links)?;
            let missed = |link: &&String| sorting.misses_link(self.pick, link);
            links = walked.links.iter().filter(missed).count();
            copier.follow(all, &walked.files);
            walked.files.retain(|(path, _)| {
                wanted(path) && !copier.put.contains_key(path) && !left.contains(path)
            });
            if walked.files.is_empty() {
                return Ok((false, Vec::new()));
            }
            copier
                .meter
                .expect(walked.files.iter().map(|(_, seen)| seen.size).sum());
            let mut gone = Vec::new();
            for (path, _) in walked.files {
                match copier.copy(&path) {
                    Ok(true) => {}
                    Ok(false) => gone.push(path),
                    Err(why) => self.leave(&mut left, sorting, &path, why)?,
                }
            }
            Ok((true, gone))
        })?;
        for name in still_gone.into_iter().filter(|name| wanted(name)) {
            self.leave(
                &mut left,
                sorting,
                &name,
                Error::WorldChanging(name.clone()),
            )?;
        }
        // The copy would have nothing in place of the world there is.
        whole.check()?;
        Ok((links, left.len()))
    }

    /// Goes without `path`, which could not be taken for `why`. Fails with that
    /// where nothing may be missed: of a server that is off, of a world, and of
    /// what the server is started from.
    fn leave(
        &self,
        left: &mut BTreeSet<String>,
        sorting: &Sorting,
        path: &str,
        why: Error,
    ) -> Result<()> {
        let worlds = &sorting.worlds.folders;
        let of_the_core = sorting.part(path) == Part::Core;
        if !may_be_left_out(self.running, worlds, path, &why) || of_the_core {
            return Err(why);
        }
        left.insert(path.to_string());
        Ok(())
    }
}

/// Copies files of the server at `root` to the same places below `to`.
struct Copier<'a> {
    root: &'a Path,
    to: &'a Path,
    /// `to` in the spelling that Windows takes as it is written, at any
    /// length. Places are joined to this one: a server can be made to write a
    /// file with the name of a device, which would be the device otherwise,
    /// and the file would be missing in the copy without a word.
    to_as_written: PathBuf,
    cancel: &'a CancellationToken,
    meter: &'a Meter<'a>,
    /// The files that are copied, as they were read.
    put: BTreeMap<String, Seen>,
    buffer: Vec<u8>,
}

impl Copier<'_> {
    /// Takes back the copies of files that are not among `files` any more,
    /// which are there now, and of those of `worlds` that are others by now, to
    /// be read again. What else a server has changes all the time and is left as
    /// it was read.
    fn follow(&mut self, worlds: &[String], files: &[(String, Seen)]) {
        let there: BTreeMap<&str, Seen> = files
            .iter()
            .map(|(path, now)| (path.as_str(), *now))
            .collect();
        let (root, to) = (self.root, &self.to_as_written);
        self.put.retain(|path, read| {
            let of_a_world = || worlds.iter().any(|world| is_below(path, world));
            let stays = there
                .get(path.as_str())
                .is_some_and(|now| !of_a_world() || is_as_read(&path_of(root, path), *now, *read));
            if !stays {
                // If it stays, the file fails that takes its place.
                let _ = std::fs::remove_file(path_of(to, path));
            }
            stays
        });
    }

    /// Copies the file at `path`, more than once if it changes meanwhile.
    /// `false` if it is gone.
    fn copy(&mut self, path: &str) -> Result<bool> {
        let at = path_of(self.root, path);
        let plain = path_of(self.to, path);
        let unwritten = |source| file_error(&plain, source);
        // The stage is deeper than the server will be.
        let target = path_of(&self.to_as_written, path);
        if let Some(folder) = target.parent() {
            std::fs::create_dir_all(folder).map_err(unwritten)?;
        }
        let read = take(path, &at, || {}, || self.copy_once(&at, &target))?;
        let Some(read) = read else {
            return Ok(false);
        };
        self.put.insert(path.to_string(), read);
        Ok(true)
    }

    /// Copies one file. `None` if it changed meanwhile, and then nothing of it
    /// is left in the copy.
    fn copy_once(&mut self, at: &Path, target: &Path) -> Result<Option<Seen>, Untaken> {
        self.check()?;
        let mut from = open(at).map_err(Untaken::Unread)?;
        // Asked of the file itself: its folder has an old size and time of one
        // that is open, as those of a running server are.
        let before = stamp_of(&from).map_err(Untaken::Unread)?;
        let Some((size, modified)) = before.file else {
            // A folder has taken its place.
            return Err(Untaken::Unread(ErrorKind::NotFound.into()));
        };
        let unwritten = |source| Untaken::Failed(file_error(target, source));
        let mut to = File::create_new(target).map_err(unwritten)?;
        let mut copy = || -> Result<bool, Untaken> {
            let mut left = size;
            while left > 0 {
                self.check()?;
                let wanted = left.min(self.buffer.len() as u64) as usize;
                let length =
                    fill(&mut from, &mut self.buffer[..wanted]).map_err(Untaken::Unread)?;
                if length == 0 {
                    return Ok(false);
                }
                to.write_all(&self.buffer[..length]).map_err(unwritten)?;
                self.meter.add(length as u64);
                left -= length as u64;
            }
            Ok(stamp_of(&from).map_err(Untaken::Unread)? == before)
        };
        let copied = copy();
        if matches!(copied, Ok(true)) {
            // As a file that is moved keeps it. Nothing depends on it.
            let _ = to.set_modified(from_ticks(modified));
            return Ok(Some(Seen { size, modified }));
        }
        drop(to);
        let _ = std::fs::remove_file(target);
        copied.map(|_| None)
    }

    fn check(&self) -> Result<()> {
        if self.cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        Ok(())
    }
}

/// Removes all that is in the folder of a stage.
fn empty(dir: &Path) -> Result<()> {
    let unreadable = |source| file_error(dir, source);
    for entry in std::fs::read_dir(dir).map_err(unreadable)? {
        let path = entry.map_err(unreadable)?.path();
        remove(&path).map_err(|source| file_error(&path, source))?;
    }
    Ok(())
}

/// Gives the copy in `dir` ports of its own. One that came without settings gets
/// a list of its own, which names the world the copy has.
///
/// `port` is for the game. What else the copy listens at keeps its port unless
/// one of the `listed` servers listens there too, and gets the next one that is
/// free if so: the server that was copied is listed, so each of these is another.
///
/// `level_name` is the world the server had when it was read, and `read` is
/// that name if something of that world came along: then the copy opens it,
/// whatever its settings say.
fn write_settings(
    dir: &Path,
    (level_name, read): (&str, Option<&str>),
    port: u16,
    listed: Listening,
) -> Result<()> {
    let file = dir.join(PROPERTIES_FILE);
    let mut settings = match std::fs::read(&file) {
        Ok(bytes) => Properties::parse(&bytes),
        Err(error) if error.kind() == ErrorKind::NotFound => {
            let mut new = Properties::parse(b"");
            new.set("level-name", level_name);
            new
        }
        Err(error) => return Err(file_error(&file, error)),
    };
    // The world that was read is the one the copy opens: a server that runs
    // may have another name set for its next start, and would begin a new
    // world there with the one it had lying beside.
    if let Some(read) = read.filter(|read| crate::config::level_name(&settings) != *read) {
        settings.set("level-name", read);
    }
    settings.set("server-port", &port.to_string());
    let Listening {
        mut reached,
        mut asked,
    } = listed;
    reached.insert(port);
    own_port(&mut settings, &RCON, &mut reached);
    own_port(&mut settings, &MANAGEMENT, &mut reached);
    own_port(&mut settings, &QUERY, &mut asked);
    write_atomic(&file, &settings.to_bytes())
}

/// The ports the listed servers listen at.
struct Listening {
    /// For the game, RCON and the management server, which are reached the same
    /// way.
    reached: HashSet<u16>,
    /// For the query, which is reached another way.
    asked: HashSet<u16>,
}

impl Listening {
    /// Reads the settings of every listed server.
    fn of(store: &Store) -> Listening {
        let folders = store.folders();
        let listed: Vec<Properties> = folders.iter().flat_map(|(_, dir)| load(dir)).collect();
        let on = |listener: Listener| {
            let ports = listed.iter().filter_map(move |of| port_of(of, &listener));
            ports.collect::<HashSet<u16>>()
        };
        let mut reached = on(RCON);
        reached.extend(on(MANAGEMENT));
        reached.extend(listed.iter().map(game_port));
        Listening {
            reached,
            asked: on(QUERY),
        }
    }
}

/// Lists the copy in `stage` by `name`. Its plans are written down under the
/// id it will have, both in `planned`, and what was taken along of its contents
/// is in the state's folder `notes`, if it was. `between` is called once the
/// folder has its name and before it is listed.
async fn list(
    stage: &Stage,
    store: &Store,
    planned: (&PlanStore, &str),
    notes: Option<&Path>,
    name: &str,
    cancel: &CancellationToken,
    between: impl FnMut(&Path),
) -> Result<Server> {
    let error = match stage.publish_with(store, name, cancel, between).await {
        Ok(server) => return Ok(server),
        Err(error) => error,
    };
    let (plans, id) = planned;
    // An error does not say that the copy is not listed: another can have
    // listed the folder in the moment it had its name, and then the plans and
    // what was taken along are that server's. If nobody has the id and this
    // fails too, what stays is a small record that nothing reads.
    let forget = || {
        if let Some(state) = notes {
            drop_notes(state, id);
        }
        plans.forget(id)
    };
    if store
        .unless_has(id, forget)
        .is_some_and(|gone| gone.is_err())
    {
        tracing::warn!("the plans of a copy that failed stay");
    }
    Err(error)
}

/// A port for the game of a copy that no listed server listens at, for whatever
/// it does: the store looks only at the ports of the games. Held until dropped.
fn free_game_port<'a>(store: &'a Store, taken: &HashSet<u16>) -> PortGuard<'a> {
    let mut passed = Vec::new();
    loop {
        let port = store.free_port();
        if !taken.contains(&port.port()) || passed.len() == PORT_TRIES {
            return port;
        }
        // Held meanwhile, so that the store gives the next one.
        passed.push(port);
    }
}

/// The port the game listens at.
fn game_port(settings: &Properties) -> u16 {
    let port = settings.get("server-port");
    port.and_then(|port| port.parse().ok())
        .unwrap_or(DEFAULT_PORT)
}

/// The port of a listener that is on and has one.
fn port_of(settings: &Properties, (switch, key, usual): &Listener) -> Option<u16> {
    if settings.get(switch) != Some("true") {
        return None;
    }
    let port = settings.get(key).and_then(|port| port.parse().ok());
    Some(port.unwrap_or(*usual)).filter(|port| *port != 0)
}

/// Moves a listener that is on to the next port that is not `taken`, if its own
/// is, and takes that.
fn own_port(settings: &mut Properties, listener: &Listener, taken: &mut HashSet<u16>) {
    let Some(port) = port_of(settings, listener) else {
        return;
    };
    let free = (port..=u16::MAX).find(|port| !taken.contains(port));
    let free = free.unwrap_or(port);
    if free != port {
        settings.set(listener.1, &free.to_string());
    }
    taken.insert(free);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::import::Seen;
    use crate::paths::Paths;

    /// A copy that is ready to be listed as the server `a`, with its plans.
    struct Ready {
        _root: tempfile::TempDir,
        paths: Paths,
        store: Store,
        plans: PlanStore,
        stage: Stage,
    }

    impl Ready {
        fn new() -> Ready {
            let root = tempfile::tempdir().unwrap();
            let paths = Paths::with_roots(&root.path().join("home"), &root.path().join("local"));
            let store = Store::open(&paths).unwrap();
            let stage = Stage::for_copy(&paths, &store, &paths.servers).unwrap();
            let config = serde_json::json!({
                "schema": 1, "id": "a", "name": "a", "kind": "paper", "loader": null,
                "game": "26.4.1", "build": "1", "java": "auto", "java_major": 25,
                "memory_mb": 1024, "jvm_args": "", "launch": { "jar": { "file": "s.jar" } },
                "color": 0
            });
            std::fs::write(stage.dir().join("server.json"), config.to_string()).unwrap();
            let plans = PlanStore::open(&paths);
            let keeps = |plans: &mut Plans| {
                plans.backup.keep_days = Some(7);
                Ok(())
            };
            plans.change("a", keeps).unwrap();
            Ready {
                _root: root,
                paths,
                store,
                plans,
                stage,
            }
        }

        async fn list(&self, between: impl FnMut(&Path)) -> Result<Server> {
            let cancel = CancellationToken::new();
            let planned = (&self.plans, "a");
            let notes = Some(self.paths.state.as_path());
            list(
                &self.stage,
                &self.store,
                planned,
                notes,
                "a",
                &cancel,
                between,
            )
            .await
        }

        /// What was taken along of what friends get.
        fn friends_files(&self) -> [PathBuf; 2] {
            let friends = self.paths.state.join("friends");
            [friends.join("a.json"), friends.join("a").join("pack")]
        }

        fn take_along(&self) {
            let [record, copies] = self.friends_files();
            std::fs::create_dir_all(&copies).unwrap();
            std::fs::write(record, "{}").unwrap();
        }

        fn has_plans(&self) -> bool {
            self.paths.state.join("plans").join("a.json").is_file()
        }
    }

    /// Someone lists the folder in the moment before the copy does: the copy
    /// ends with an error, and yet there is a server with its id.
    #[tokio::test]
    async fn a_copy_that_another_listed_meanwhile_keeps_its_plans() {
        let ready = Ready::new();
        ready.take_along();
        let relist = |dir: &Path| {
            let seen = Seen::of(dir).unwrap();
            ready.store.relist(dir, &seen).unwrap();
        };
        let listed = ready.list(relist).await;
        assert!(matches!(listed, Err(Error::AlreadyListed(_))), "{listed:?}");
        assert_eq!(ready.store.ids(), ["a"]);
        assert!(ready.has_plans());
        assert_eq!(ready.plans.get("a").unwrap().backup.keep_days, Some(7));
        // And what friends get of that server.
        assert!(ready.friends_files().iter().all(|one| one.exists()));
    }

    #[tokio::test]
    async fn a_copy_that_nobody_listed_leaves_no_plans() {
        let ready = Ready::new();
        ready.take_along();
        let spoil = |dir: &Path| std::fs::remove_file(dir.join("server.json")).unwrap();
        let listed = ready.list(spoil).await;
        assert!(listed.is_err());
        assert_eq!(ready.store.ids(), [] as [&str; 0]);
        assert!(!ready.has_plans());
        assert!(!ready.friends_files().iter().any(|one| one.exists()));
    }

    /// The folder that was asked about is the one the copy goes to, also when
    /// the settings were changed since.
    #[tokio::test]
    async fn a_copy_goes_to_the_folder_of_the_request() {
        let dir = tempfile::tempdir().unwrap();
        let mut paths = Paths::with_roots(&dir.path().join("home"), &dir.path().join("local"));
        let drive = crate::rights::testing::stand_in(dir.path(), &mut paths);
        let backups = crate::backup::service::tests::one_server_with(paths);
        let chosen = drive.join("chosen");
        let tools = Tools::from(&backups.ctx);
        let req = CopyRequest {
            from: "a".to_string(),
            name: "b".to_string(),
            pick: CopyPick::default(),
            eula_accepted: true,
            parent_dir: Some(chosen.clone()),
        };
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let _locked = crate::rights::testing::Locked::new(&drive);

        let told = copy_from(&tools, &backups, req, tx, CancellationToken::new()).await;

        assert!(
            matches!(&told, Err(Error::NeedsRights { folder, .. }) if *folder == chosen),
            "{told:?}"
        );
    }

    #[tokio::test]
    async fn a_copy_says_that_rights_are_needed_before_anything_is_read() {
        let dir = tempfile::tempdir().unwrap();
        let mut paths = Paths::with_roots(&dir.path().join("home"), &dir.path().join("local"));
        let drive = crate::rights::testing::stand_in(dir.path(), &mut paths);
        let backups = crate::backup::service::tests::one_server_with(paths);
        let mut settings = backups.ctx.store.settings();
        settings.servers_dir = drive.join("servers");
        backups.ctx.store.save_settings(&settings).unwrap();
        let tools = Tools::from(&backups.ctx);
        let req = CopyRequest {
            from: "a".to_string(),
            name: "b".to_string(),
            pick: CopyPick::default(),
            eula_accepted: true,
            parent_dir: None,
        };
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let _locked = crate::rights::testing::Locked::new(&drive);

        let told = copy_from(&tools, &backups, req, tx, CancellationToken::new()).await;

        assert!(
            matches!(&told, Err(Error::NeedsRights { folder, .. }) if *folder == settings.servers_dir),
            "{told:?}"
        );
        assert_eq!(rx.try_recv().ok(), None);
        assert_eq!(backups.ctx.store.ids(), ["a"]);
    }
}
