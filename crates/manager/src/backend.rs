//! What the screens ask of the core. [`CoreBackend`] is the real one; tests and
//! `--demo` use [`crate::demo::DemoBackend`].
//!
//! No call here that can wait runs on the thread that draws: the store's lock
//! can be held for two seconds while a save waits, and disks and networks take
//! their time. Such a call gives a [`Fut`] whose work runs on tokio.

use std::{
    collections::{HashMap, HashSet},
    future::Future,
    io::Read as _,
    net::{IpAddr, Ipv4Addr},
    path::{Path, PathBuf},
    pin::Pin,
    sync::{
        Arc, Mutex, MutexGuard, PoisonError, Weak,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, SystemTime},
};

use crate::{
    app::friends::RELEASED,
    autostart,
    each::Each,
    installed,
    itself::{Looks, Needs, Starts},
    lan::{join_address, lan_ip},
    link::{
        Busy, Link, Moves, Processes, States,
        chosen::{self, Choices, Put, Sent},
    },
    messages::{Notice, explain},
    notices,
    open::{self, OpenError, Place},
    pages::add_server::KINDS,
    update::{After, Exchange},
    win,
};
use async_trait::async_trait;
// The firewall has an `Asked` of its own.
use mcsm_core::friends::{Added, AskFirst, Asked as Unlisted, Defaults, Friends, Waited};
use mcsm_core::{
    CoreCtx, Error, Result,
    backup::{
        self, Auto, BackupJob, Backups, Cause, Chosen, MayStop, Tab, TakenBack, What,
        full::FullMade, keep::Doomed, place::BadPlace,
    },
    catalog::{Cached, Catalog},
    config::{self, Change, ConfigFile, Document},
    content::{
        self, ChangeId, Contents, Done, Edit, Item, ItemId, Left, Looked, OnBytes, Own,
        choose::Choice,
        modrinth::{self, Modrinth},
        worlds::{self, FoundWorld, PutWorld, World},
    },
    copy::{CopyRequest, CopySizes, copy_sizes},
    core_change::{CanChange, Concern, CoreWish, Undo as CoreUndo, refused_kinds},
    cores::Cores,
    files::{CopiedIn, FileEntry, Imported, OnConflict, RelPath, ServerFiles, TextFile, Undo},
    http::Http,
    import::{self, Folder, ImportRequest, Seen},
    install::{InstallRequest, clean_leftovers},
    java::{self, JavaHome, JavaNeed, JavaStore},
    jobs::{JobView, Jobs},
    layout::{Layout, LayoutChange, LayoutStore},
    metrics::Overview,
    model::{ArclightLoader, JavaChoice, JavaVendor, LaunchSpec, Server, ServerConfig, ServerKind},
    packs::{
        CanUpdate, Leave, PackAbout, PackChanged, PackRequest, PackUndo, Read as PackRead, Source,
        forget_kept_settings, kept_settings, pack_about, read_kept,
    },
    paths::{Paths, may_look_at},
    people::{self, Account, Found, Names, People, lists, live},
    ping::Players,
    places::{self, Kind, Spots, can_write},
    plans::{BackupPlan, PlanStore, Plans, Power, Schedule, Step, TimeOfDay, When},
    provider::{Build, GameVersion},
    reach::{
        self, Answer, Found as FoundOutside, Held, Kept, Lookout, News, NotAllowed, Outside,
        OwnPort, Port, PortKey, ServerSays, Started, Wall,
        firewall::{self, Asked},
    },
    rights::{self, Need, Use},
    run::{
        ConsoleLine, Orphan, ProcessId, RunSnapshot, RunState, RunsWith, StartError, Supervisor,
    },
    schedule::{Ahead, Hands, Running, Schedules, Told, WindowsClock},
    store::{AppSettings, Listed, Store, write_atomic},
    update::{Feed, Places, Release, Version},
    web_files::{self, WebFile, gone_of, watch_folder},
};
use mcsm_link::Place as FilePlace;
use tokio::{
    runtime::Handle,
    sync::{broadcast, watch},
    task::JoinHandle,
};
use tokio_util::sync::CancellationToken;

/// Already runs on tokio, so it is safe to await from GPUI.
pub type Fut<T> = Pin<Box<dyn Future<Output = T> + Send + 'static>>;

/// Where the settings of a plugin or mod are: a folder, and the file in it
/// where they are a single one.
pub type Settings = (RelPath, Option<String>);

/// How often the lists of versions and builds are read again.
const CATALOG_INTERVAL: Duration = Duration::from_secs(3600);
/// The most a `server-icon.png` may weigh. The game makes them 64×64.
const MAX_ICON: u64 = 1024 * 1024;
/// The most it may be wide or high.
const MAX_ICON_SIDE: u32 = 1024;
/// Since when no schedule was begun, for the app that is started again.
const HELD_FILE: &str = "schedules-held.json";
/// Names the servers that stopped and are still to be backed up for that, one a
/// line.
const NOTE_FILE: &str = "backup-on-start.txt";
/// How long after a note could not be written it is tried again while Windows ends.
const NOTE_AGAIN: Duration = Duration::from_millis(250);
/// Follows the name of one that did not end in order, or of which that is not known.
const UNCLEAN: &str = "\tunclean";

/// The fields of a server's `server.json` that the settings page changed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ServerChanges {
    pub name: Option<String>,
    pub java: Option<JavaChoice>,
    pub memory_mb: Option<u32>,
    pub jvm_args: Option<String>,
}

impl ServerChanges {
    pub fn apply(&self, config: &mut ServerConfig) {
        if let Some(name) = &self.name {
            config.name.clone_from(name);
        }
        if let Some(java) = &self.java {
            config.java.clone_from(java);
        }
        if let Some(memory) = self.memory_mb {
            config.memory_mb = memory;
        }
        if let Some(options) = &self.jvm_args {
            config.jvm_args.clone_from(options);
        }
    }
}

/// A listed server as the screens see it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServerEntry {
    Ok {
        server: Server,
        /// The `server-icon.png` of the folder, if it has one.
        icon: Option<Arc<[u8]>>,
    },
    /// The folder is listed but the server cannot be read from it.
    Broken {
        id: String,
        dir: PathBuf,
        why: BrokenWhy,
    },
}

/// What the user saw when they chose what to copy into a server's folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Confirmed {
    /// The server was off.
    pub off: bool,
    pub last_run: Option<u64>,
    /// What they said yes to replacing, if they were asked.
    pub entries: Option<Vec<FileEntry>>,
}

/// Why a listed server cannot be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BrokenWhy {
    /// The folder itself is not there.
    Missing,
    /// Its `server.json` cannot be read.
    Unreadable,
    /// The folder holds another server than the listed one.
    OtherServer,
    /// Its drive does not answer. That is not for good: it is read again soon.
    Hangs,
}

/// Why there is no address to give to friends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoAddress {
    NoNetwork,
    /// The port is 0, so Windows picks another one at every start.
    RandomPort,
    /// What says the port cannot be read.
    Unknown,
    /// `server-ip` lets only this PC in.
    OnlyThisPc,
    /// `server-ip` is not an address of this PC.
    NotThisPc,
    /// `server-ip` is a name, of which no address is known.
    Name,
    /// `server-ip` is an address that counts on one link only.
    OnlyThisLink,
}

/// What one call to [`FilesApi::trash`] moved, for [`FilesApi::undo`]. The
/// demo has no Recycle Bin, so it numbers what it took instead.
#[derive(Debug, Clone)]
pub enum Removed {
    Core(Undo),
    Demo(u64),
}

/// What a folder that new servers would be made in is like.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParentFolder {
    pub writable: bool,
    /// OneDrive copies what is in it, which can damage a world.
    pub one_drive: bool,
    /// It belongs to the app, which empties it without asking.
    pub own: bool,
    /// What the core asks about before a server is made there, if it cannot
    /// be written to: `Need::Nothing` for another reason than rights.
    pub rights: Need,
}

/// Where the app keeps Java or the cache.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct KeptIn {
    /// The folder the user chose, if they did.
    pub chosen: Option<PathBuf>,
    /// Why it cannot be used now, if so. No server is started then.
    pub wrong: Option<Notice>,
}

/// A change to the schedules of one server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScheduleChange {
    Add(Template),
    Save(Schedule),
    Delete(String),
    SetInterval(Option<When>),
}

/// What a new schedule can start from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Template {
    DailyRestart,
    Empty,
}

/// Applies `change` to `plans`. Saving a schedule keeps its stored `last`.
pub(crate) fn apply_schedule_change(plans: &mut Plans, change: ScheduleChange) -> Result<()> {
    match change {
        ScheduleChange::Add(template) => {
            let id = Schedule::new_id();
            let schedule = match template {
                Template::DailyRestart => Schedule {
                    id,
                    name: "매일 다시 시작".to_string(),
                    on: true,
                    when: When::Daily {
                        at: TimeOfDay { hour: 6, minute: 0 },
                    },
                    steps: vec![
                        Step::Say {
                            text: "5분 뒤 서버를 다시 시작합니다".to_string(),
                        },
                        Step::Wait { seconds: 300 },
                        Step::Power {
                            action: Power::Restart,
                        },
                    ],
                    only_running: true,
                    last: None,
                },
                Template::Empty => Schedule {
                    id,
                    name: "새 예약".to_string(),
                    on: false,
                    when: When::Daily {
                        at: TimeOfDay { hour: 6, minute: 0 },
                    },
                    steps: Vec::new(),
                    only_running: true,
                    last: None,
                },
            };
            plans.schedules.push(schedule);
            Ok(())
        }
        ScheduleChange::Save(mut schedule) => {
            schedule.check()?;
            if let Some(existing) = plans.schedules.iter_mut().find(|one| one.id == schedule.id) {
                schedule.last = existing.last.clone();
                *existing = schedule;
            }
            Ok(())
        }
        ScheduleChange::Delete(id) => {
            plans.schedules.retain(|one| one.id != id);
            Ok(())
        }
        ScheduleChange::SetInterval(when) => {
            plans.set_auto_backup(when);
            Ok(())
        }
    }
}

/// The methods of [`ServerFiles`], each on the thread pool.
pub trait FilesApi: Send + Sync {
    fn list(&self, dir: RelPath) -> Fut<Result<Vec<FileEntry>>>;
    fn search(&self, query: String, limit: usize) -> Fut<Result<Vec<(RelPath, FileEntry)>>>;
    fn create_dir(&self, at: RelPath) -> Fut<Result<()>>;
    fn rename(&self, from: RelPath, name: String) -> Fut<Result<()>>;
    fn trash(&self, paths: Vec<RelPath>, confirmed: bool) -> Fut<Result<Removed>>;
    fn delete_for_good(&self, paths: Vec<RelPath>, confirmed: bool) -> Fut<Result<()>>;
    fn undo(&self, removed: Removed) -> Fut<Result<()>>;
    fn import(
        &self,
        sources: Vec<PathBuf>,
        into: RelPath,
        on_conflict: OnConflict,
        confirmed: Confirmed,
    ) -> Fut<Result<Imported>>;
    fn read_text(&self, path: RelPath) -> Fut<Result<TextFile>>;
    fn write_text(&self, path: RelPath, original: TextFile, text: String) -> Fut<Result<TextFile>>;
}

/// What a yes to a change of a core was given of, which [`Backend::change_core`]
/// takes back.
pub use mcsm_core::core_change::Seen as CoreSeen;

/// How a change of the lists of players is taken back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WayBack {
    Lists(lists::Undo),
    /// Of the demo, which touches no files: the change that takes it back.
    Demo(lists::Edit),
    /// Puts back one who was taken off the list of those who came.
    Asked(Waited),
    /// The same of the demo.
    DemoAsked(Unlisted),
}

/// What came of changing the lists of a server, or of sending a player away.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Changed {
    /// It is as asked. No way back where there is none now: a running server
    /// whose commands cannot bring back what was there.
    Done(Option<WayBack>),
    /// The server did not take it. `said` are the first lines its console had,
    /// and none where nothing was sent to it.
    NotTaken { said: Vec<String>, sent: bool },
    /// The server did not take a name it has never had. It can be added while
    /// the server is off.
    NewName,
}

/// What the page of the connection shows of a server, read anew each time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Connection {
    pub kept: Kept,
    pub says: ServerSays,
    /// The ports of the server, that of the game first.
    pub ports: Vec<Port>,
    /// The port of Geyser that is asked about, where it can be.
    pub bedrock: Option<u16>,
    /// For each port, the name of another server that runs and has it, where
    /// this one does not run.
    pub taken: Vec<Option<String>>,
    /// The addresses of this PC at home and of its router.
    pub lan: Option<Ipv4Addr>,
    pub gateway: Option<Ipv4Addr>,
    /// What the firewall can be asked for: the Java of this server, if there is one,
    /// and the ports that are to be open.
    pub asked: Option<Asked>,
    /// What the firewall does, where the page asks: `None` otherwise.
    pub wall: Option<Wall>,
    /// The ports that the user does not want open or took out of the list, and that
    /// a rule of the app's own still lets in. None that another server needs.
    pub left_open: Vec<PortKey>,
    /// Those of them that a server with this Java listens at now: they cannot be
    /// closed before it is off.
    pub left_in_use: Vec<PortKey>,
    /// The UDP port of the manager that friends of this server come to, where there
    /// is a link. It works without a router that lets it through.
    pub friends: Option<u16>,
}

/// What the start of a server found that the user is to be told of its address.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddressNews {
    pub server: String,
    pub news: News,
}

/// What the user changes of what is kept of a connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConnectionChange {
    /// The domain to give out, or `None` for the address of the home.
    Domain(Option<(String, Option<u16>)>),
    AddPort(OwnPort),
    RemovePort(PortKey),
    /// Whether a port is one of those to open.
    OpenPort(PortKey, bool),
}

/// One whom something cuts off, as far as it is known who that is.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Who {
    /// The name in the game, in small letters.
    Named(String),
    /// The launcher of a friend who has not said who plays there.
    Friend([u8; 32]),
    /// The server of this id counts them and names them not.
    Unnamed(String, usize),
}

impl Who {
    pub fn named(name: &str) -> Who {
        Who::Named(name.to_lowercase())
    }
}

pub trait Backend: 'static {
    /// Every listed server, also those that cannot be read.
    fn servers(&self) -> Fut<Vec<ServerEntry>>;
    /// Whether one of the last list is there only as it was read before, as its drive does
    /// not answer now.
    fn list_is_late(&self) -> bool {
        false
    }
    fn settings(&self) -> Fut<AppSettings>;
    fn save_settings(&self, settings: AppSettings) -> Fut<Result<()>>;

    /// What is shown of how friends reach the server. Reads files and asks
    /// Windows, and nobody outside.
    fn connection(&self, id: &str) -> Fut<Result<Connection>>;
    /// Asks the two services outside, and keeps nothing. Dropping it ends the
    /// requests.
    fn check_outside(&self, id: &str) -> Fut<Result<FoundOutside>>;
    /// Keeps what [`Backend::check_outside`] found.
    fn note_check(&self, id: &str, found: FoundOutside) -> Fut<Result<()>>;
    fn change_connection(&self, id: &str, change: ConnectionChange) -> Fut<Result<()>>;
    /// Lets the server's Java through the firewall of Windows, which asks the
    /// user, in front of the window `owner`. The app's own rules for this Java that
    /// no server needs any more go with it.
    ///
    /// `asked` is what the user saw. If the server has another Java or other ports
    /// by now, it is [`NotAllowed::Changed`] and Windows is not asked.
    fn allow_in_firewall(
        &self,
        id: &str,
        asked: Asked,
        over_block: bool,
        owner: Option<isize>,
    ) -> Fut<Result<()>>;
    /// Takes away the app's own rule for one of [`Connection::left_open`], as above.
    /// It is [`NotAllowed::Changed`] too if a server needs the port by now or listens
    /// there.
    fn close_in_firewall(
        &self,
        id: &str,
        asked: Asked,
        port: PortKey,
        owner: Option<isize>,
    ) -> Fut<Result<()>>;
    /// What the starts of servers found of their addresses, from now on.
    fn address_news(&self) -> broadcast::Receiver<AddressNews>;
    /// Whether `folder` can be used for `what`, as the core asks before a work
    /// begins: `Error::NeedsRights` or `Error::NoRights` if not.
    fn check_folder_rights(&self, folder: PathBuf, what: Use) -> Fut<Result<()>>;
    /// Has an administrator give the user `folder`. Windows asks for it in
    /// front of the window `owner`, and this takes until it is answered.
    fn allow_folder(&self, folder: PathBuf, what: Use, owner: Option<isize>) -> Fut<Result<()>>;
    /// [`Self::check_folder_rights`] for the folder that the next backup of a
    /// server is made in, if there is none yet. Makes nothing.
    fn check_backup_folder(&self, id: &str) -> Fut<Result<()>>;
    /// Why the automatic backup was to be made that failed as the job `job`.
    /// It is given once. Never waits.
    fn take_backup_cause(&self, job: u64) -> Option<Cause>;
    /// The ports of a server that is off which something else has: asked before
    /// it is started by hand. Nothing where it cannot be told.
    fn ports_held(&self, id: &str) -> Fut<Vec<Held>>;

    /// Who is there, who was there and who is on a list of the server.
    fn people(&self, id: &str) -> Fut<Result<People>>;
    /// By command while the server runs, in its files while it is off.
    fn edit_people(&self, id: &str, edit: lists::Edit) -> Fut<Result<Changed>>;
    fn undo_people(&self, id: &str, way: WayBack) -> Fut<Result<Changed>>;
    /// Sends away someone who is connected to a running server.
    fn kick(&self, id: &str, name: String, reason: Option<String>) -> Fut<Result<Changed>>;
    /// Bans a player and the address they are connected from, of a running
    /// server.
    fn ban_with_ip(&self, id: &str, who: Account, reason: Option<String>) -> Fut<Result<Changed>>;
    /// Whom a name stands for on the server.
    fn find_player(&self, id: &str, name: String) -> Fut<Result<Found>>;
    /// Whom the name of `who`, a row of the players, stands for now: see
    /// [`Names::anew`].
    fn player_anew(&self, id: &str, who: Account) -> Fut<Result<Found>>;

    /// What `borrow` gives must be copied and let go at once.
    fn state(&self, id: &str) -> watch::Receiver<RunSnapshot>;
    /// A server that is off is looked at as long as someone keeps the receiver.
    fn overview(&self, id: &str) -> Fut<watch::Receiver<Overview>>;
    /// The user sees what this server uses from now on, or that of none. It is read
    /// at the pace they chose, the others at one of their own.
    fn sees(&self, id: Option<&str>);
    /// The user sees the room of this server from now on, or that of none: how
    /// large its folder is and what its drive has left. Nothing else has a folder
    /// counted but [`Self::recount`].
    fn sees_room(&self, id: Option<&str>);
    fn console(&self, id: &str) -> (Vec<ConsoleLine>, broadcast::Receiver<ConsoleLine>);
    /// The world a running server was started with.
    fn world(&self, id: &str) -> Option<String>;
    /// Counts the folder of a server again after something in it changed.
    fn recount(&self, id: &str);

    fn start(&self, id: &str, ignore_low_memory: bool) -> Fut<Result<(), StartError>>;
    /// Stops the run `run` of a server, `None` for one that is off, and starts
    /// it. `Error::Cancelled` if another run is there by then, or that one was
    /// told to stop by someone else: it is left alone.
    fn restart(&self, id: &str, run: Option<u64>) -> Fut<Result<(), StartError>>;
    /// Writes the user's own yes to the EULA into the server's `eula.txt` and
    /// starts it.
    fn start_agreeing(&self, id: &str, ignore_low_memory: bool) -> Fut<Result<(), StartError>>;
    /// Returns when the process has ended, however long that takes, and the
    /// server is backed up if it is to be when it stops.
    fn stop(&self, id: &str) -> Fut<Result<()>>;
    /// Ends a server only if it is still stopping since `since`. Only ever on
    /// the user's own word: the world can be damaged.
    fn kill_stopping(&self, id: &str, since: SystemTime) -> Fut<Result<()>>;
    /// Types a line into the console of the run `run`, and of no other.
    fn send(&self, id: &str, run: Option<u64>, command: &str) -> Fut<Result<()>>;
    /// Whether any start is let in from now on, whoever asks for it. If not, those
    /// under way are given up. For the end of the app, from when it is decided.
    fn take_starts(&self, takes: bool);
    /// Whether no change waits any more until the tidying behind a backup lets go of its
    /// server: for a close of the window that ends the app once the presses are through.
    /// `take_starts(false)` does it too.
    fn end_waits(&self, ends: bool);
    /// The servers whose start is under way, from when it was asked for until the
    /// server says so itself.
    fn starting(&self) -> HashSet<String>;
    /// `take_starts(false)` for an end of the app that is not decided yet: only
    /// if nothing is `in_the_way`, which is asked while no start gets past.
    /// Gives whether starts are taken no more. If they still are, none was
    /// given up for the asking. No friend gets into a game meanwhile either.
    fn end_starts_unless(&self, in_the_way: &mut dyn FnMut() -> bool) -> bool;
    /// Tells all servers to stop and waits, at most for `limit`. None is ended.
    /// This is for when Windows ends: none is backed up as it stops, which is
    /// made up for at the next start of the app.
    fn stop_all(&self, limit: Duration) -> Fut<()>;
    /// Windows goes on after all. What `stop_all` left out is done now.
    fn session_goes_on(&self);
    /// Returns once the end of the last run of a server is seen to, however it
    /// came about: it is backed up by then, if it is to be when it stops. Until
    /// then the app does not end.
    fn settled(&self, id: &str) -> Fut<()>;

    /// Never waits.
    fn versions(&self, kind: ServerKind, loader: Option<ArclightLoader>) -> Cached<GameVersion>;
    /// Never waits. `None`: the builds of this version were never read.
    fn builds(
        &self,
        kind: ServerKind,
        loader: Option<ArclightLoader>,
        game: &str,
    ) -> Option<Cached<Build>>;
    fn catalog_changed(&self) -> watch::Receiver<u64>;
    fn refresh_builds(
        &self,
        kind: ServerKind,
        loader: Option<ArclightLoader>,
        game: &str,
    ) -> Fut<Result<()>>;
    /// Reads all lists behind the screen, now and every hour from now on.
    fn refresh_catalog(&self);

    fn inspect_folder(&self, dir: PathBuf) -> Fut<Result<(Seen, Folder)>>;
    fn relist(&self, dir: PathBuf, seen: Seen) -> Fut<Result<Server>>;
    fn import(&self, request: ImportRequest) -> u64;
    fn install(&self, request: InstallRequest) -> u64;
    fn jobs(&self) -> watch::Receiver<Vec<JobView>>;
    /// The last lines a job's installer printed, for the screen only.
    fn job_output(&self, id: u64) -> Vec<String>;
    fn cancel_job(&self, id: u64);
    /// The id of the new try, if there is one.
    fn retry_job(&self, id: u64) -> Option<u64>;
    fn clear_finished_jobs(&self);

    /// Copies a server into a new one, shown and stopped as an install is, and
    /// gives the job's id.
    fn copy_server(&self, request: CopyRequest) -> u64;
    /// How much of the server `id` there is to copy.
    fn copy_sizes(&self, id: &str) -> Fut<Result<CopySizes>>;

    fn config_files(&self, id: &str) -> Fut<Vec<ConfigFile>>;
    /// Whether there are more of them behind links, which are not followed.
    fn config_links(&self, id: &str) -> Fut<bool>;
    fn read_config(&self, id: &str, file: &ConfigFile) -> Fut<Result<Document>>;
    fn save_config(
        &self,
        id: &str,
        file: &ConfigFile,
        changes: Vec<Change>,
    ) -> Fut<Result<Document>>;
    fn save_config_raw(
        &self,
        id: &str,
        file: &ConfigFile,
        original: String,
        edited: String,
    ) -> Fut<Result<Document>>;

    fn files(&self, id: &str) -> Arc<dyn FilesApi>;
    /// Writes the changed fields into the `server.json` of `id`, as it is by
    /// then.
    fn update(&self, id: &str, changes: ServerChanges) -> Fut<Result<()>>;
    fn forget(&self, id: &str) -> Fut<Result<()>>;
    fn trash(&self, id: &str) -> Fut<Result<()>>;
    fn probe_java(&self, exe: PathBuf) -> Fut<Result<u32>>;
    /// The Java of this vendor and version that is installed.
    fn installed_java(&self, vendor: JavaVendor, major: u32) -> Fut<Option<JavaHome>>;
    /// Opens the folder of the app's logs with Explorer.
    fn open_logs(&self) -> Fut<std::result::Result<(), OpenError>>;
    /// Opens the licenses of what others made and is in the app.
    fn open_notices(&self) -> Fut<std::result::Result<(), OpenError>>;
    /// The memory of this PC in MB.
    fn memory_total(&self) -> Fut<u32>;
    /// Whether a server can be made in `dir`, which need not be there yet.
    fn check_parent(&self, dir: PathBuf) -> Fut<ParentFolder>;
    /// Where friends on the same network join this server.
    fn address(&self, id: &str) -> Fut<std::result::Result<String, NoAddress>>;
    /// Opens something of the server's folder with Explorer or the user's program
    /// for text.
    fn open(&self, id: &str, place: Place) -> Fut<std::result::Result<(), OpenError>>;
    /// Removes what installs that were cut off left behind.
    fn clean_leftovers(&self) -> Fut<()>;
    fn orphans(&self) -> Fut<Vec<Orphan>>;
    fn kill_orphan(&self, orphan: &Orphan) -> Fut<Result<()>>;

    /// A version of the app newer than this one, if there is one.
    fn look_for_update(&self) -> Fut<Result<Option<Release>>>;
    /// Puts it beside the app. The channel tells how many bytes have arrived.
    fn fetch_update(&self, release: &Release) -> (watch::Receiver<u64>, Fut<Result<()>>);
    /// Gives up the fetching under way.
    fn cancel_update(&self);
    /// It is to be put in place when the app has ended, which it is about to.
    fn arm_update(&self, release: &Release);

    /// Where Java and the cache are, in this order.
    fn kept_in(&self) -> Fut<[KeptIn; 2]>;
    /// Moves what there is of it. The app then has to start again, which
    /// [`Backend::arm_restart`] sees to. If it fails nothing has changed. No schedule
    /// begins meanwhile, and what was due does after the start:
    /// [`Error::ScheduleGoesOn`] while one goes on.
    fn move_place(&self, kind: Kind, to: PathBuf) -> Fut<Result<()>>;
    /// The app is to be started again when it has ended, which it is about to.
    fn arm_restart(&self);

    // Schedules
    fn plans(&self, id: &str) -> Fut<Result<Plans>>;
    fn change_schedules(&self, id: &str, change: ScheduleChange) -> Fut<Result<Plans>>;
    fn schedule_next(&self, id: &str) -> HashMap<String, SystemTime>;
    fn run_schedule(&self, id: &str, schedule: &str) -> Fut<Result<()>>;
    fn stop_schedule(&self, id: &str, schedule: &str);
    fn running_schedules(&self) -> watch::Receiver<Vec<Running>>;
    /// The runs that failed and the servers that crash again and again.
    fn schedules_told(&self) -> broadcast::Receiver<Told>;
    /// Whether a schedule is due before this much time has gone by. Never waits.
    fn schedule_due(&self, within: Duration) -> bool;
    /// The same, asked of the schedules themselves by the clock as it is now.
    fn schedule_due_now(&self, within: Duration) -> Fut<bool>;
    /// Whether a server that crashed is still to be started again. Never waits.
    fn is_reviving(&self) -> bool;
    /// Whether the app has to stay for the schedules although no server is on.
    /// Never waits.
    fn schedules_keep_app(&self) -> bool;

    // Backups
    /// The servers whose folder was made what it was before a backup was being
    /// put back into it when the app ended, and those of which that could not
    /// be done: they are not started. Told once, when all of them were seen to,
    /// before which no server is listed or started.
    /// What became of the folders in which a backup was being put back when
    /// the app ended: made what they were, with the names of what was kept
    /// beside there, or not.
    fn recovered(&self) -> Fut<Vec<(String, Result<Vec<String>>)>>;
    /// The same of the servers that were getting another core when the app
    /// ended, told once.
    fn core_changes_recovered(&self) -> Fut<Vec<(String, Result<Vec<String>>)>>;
    /// The servers that run and may not be saving their world.
    fn maybe_not_saving(&self) -> Fut<Vec<String>>;
    /// Whether a restore has left the folder of a server half done, as it is now.
    fn restore_unfinished(&self, id: &str) -> Fut<bool>;
    fn backups(&self, id: &str) -> Fut<Result<backup::Overview>>;
    /// What is done with the backups. One that has ended is listed until the next
    /// one of its server begins.
    fn backup_jobs(&self) -> watch::Receiver<Vec<BackupJob>>;
    /// Those that failed since this was asked last, whatever is listed by now.
    fn take_failed_backups(&self) -> Vec<BackupJob>;
    /// The mods, plugins and data packs that were to be changed before a
    /// server was started and were left as they are, by the id of the server,
    /// each with its name and the reason, since this was asked last.
    fn take_content_left(&self) -> Vec<(String, Vec<Left>)>;
    /// The mods, plugins or data packs of a server, from its folders and what
    /// is noted of them: nothing waits for the internet.
    fn contents(&self, id: &str, kind: content::Kind) -> Fut<Result<Vec<Item>>>;
    /// Asks Modrinth what the files are and whether there is something newer.
    fn look_for_content_updates(&self, id: &str) -> Fut<Result<()>>;
    /// How many updates a server has, as of the last look. Reads nothing.
    fn content_updates(&self, id: &str) -> usize;
    /// Changes whenever `contents` or `content_updates` may give something else.
    fn content_changed(&self) -> watch::Receiver<u64>;
    /// How many changes wait for the next start of a server.
    fn content_waiting(&self, id: &str) -> Fut<usize>;
    /// `content_waiting`, with the change that was asked for last: by it a
    /// question about what waits knows it again.
    fn content_waits(&self, id: &str) -> Fut<(usize, Option<ChangeId>)>;
    /// One page of what Modrinth finds.
    fn search_content(&self, query: modrinth::Query) -> Fut<Result<modrinth::Page>>;
    /// The projects of which a server has something of this kind, or is to have
    /// once what waits is done.
    fn content_projects(&self, id: &str, kind: content::Kind) -> Fut<Result<HashSet<String>>>;
    /// The versions that one from Modrinth can be changed to, the newest first.
    fn content_versions(&self, id: &str, item: ItemId) -> Fut<Result<Vec<modrinth::Version>>>;
    /// The picture at this address of Modrinth's, to be drawn. Fetching it is
    /// given up once the answer is dropped.
    fn content_icon(&self, url: String) -> Fut<Result<Vec<u8>>>;
    /// What putting in a version of a project takes. Without a `version`, the
    /// one that fits best.
    fn choose_content(
        &self,
        id: &str,
        kind: content::Kind,
        project: String,
        version: Option<String>,
    ) -> Fut<Result<Choice>>;
    /// What changing this very file to another version takes.
    fn choose_content_over(
        &self,
        id: &str,
        kind: content::Kind,
        item: ItemId,
        version: String,
    ) -> Fut<Result<Choice>>;
    /// What updating these takes. Those without an update are passed over.
    fn choose_updates(&self, id: &str, items: Vec<ItemId>) -> Fut<Result<Choice>>;
    /// Changes the contents of a server, all of it or nothing: at once while it
    /// is off, and right before its next start while it is on.
    fn change_content(&self, id: &str, edits: Vec<Edit>) -> Fut<Result<Done>>;
    fn take_back_content(&self, id: &str, change: ChangeId) -> Fut<Result<content::Told>>;
    /// The last change of a server, if it has not been on since.
    fn content_failed_after(&self, id: &str) -> Fut<Option<ChangeId>>;
    /// Gives up what waits for a server, so that it starts as it is.
    fn drop_content_waiting(&self, id: &str) -> Fut<Result<()>>;
    /// Where the settings of a plugin or mod are, if it has made any.
    fn content_settings(&self, id: &str, item: ItemId) -> Fut<Result<Option<Settings>>>;

    // Modpacks
    /// The versions of a modpack of Modrinth's that a server can be made of,
    /// newest first.
    fn modpack_versions(&self, project: &str) -> Fut<Result<Vec<modrinth::Version>>>;
    /// What a modpack is, before a server is made of it: Modrinth's is
    /// downloaded into the cache first. Dropping the future gives it up.
    fn look_at_pack(&self, source: Source) -> Fut<Result<PackRead>>;
    /// Makes a server of a modpack, shown and stopped as an install is, and
    /// gives the job's id.
    fn make_pack(&self, request: PackRequest) -> u64;
    /// The modpack that a server was made of, if it was made of one.
    fn pack_about(&self, id: &str) -> Fut<Option<PackAbout>>;
    /// A newer version of the modpack of a server, if Modrinth has one.
    fn newer_pack(&self, id: &str) -> Fut<Result<Option<modrinth::Version>>>;
    /// What is to be said before the modpack of a server is exchanged for
    /// `to`, or why it cannot be.
    /// `gives_up` is as in [`Leave`].
    fn can_update_pack(&self, id: &str, to: Source, gives_up: Option<ChangeId>) -> Fut<CanUpdate>;
    /// Exchanges the modpack of a server, with what the user `agreed` to of
    /// what `can_update_pack` said. Only what the `leave` says is stopped or
    /// given up for it.
    fn update_pack(
        &self,
        id: &str,
        to: Source,
        agreed: Vec<Concern>,
        leave: Leave,
    ) -> Fut<Result<PackChanged>>;
    /// The modpack the server had before its last update, if that can be
    /// taken back.
    fn pack_undo(&self, id: &str) -> Fut<Option<PackUndo>>;
    fn undo_pack(&self, id: &str, undo: PackUndo, leave: Leave) -> Fut<Result<()>>;
    /// The files of the user's own that updates of the modpack took the place
    /// of, by their places.
    fn kept_files(&self, id: &str) -> Fut<Vec<String>>;
    /// Sends them to the Recycle Bin, if they are still those that were
    /// asked about: [`Error::Changed`] if not.
    fn forget_kept_files(&self, id: &str, asked: Vec<String>) -> Fut<Result<()>>;
    fn read_kept(&self, id: &str, name: &str) -> Fut<Result<TextFile>>;

    // What is downloaded in the browser
    /// What has come into the user's downloads folder from now on and is whole,
    /// the last one first: watched until the receiver is dropped. It is closed
    /// if the folder cannot be watched.
    fn watch_downloads(&self) -> watch::Receiver<Vec<WebFile>>;
    /// Which of these files are not there any more.
    fn gone_files(&self, files: Vec<PathBuf>) -> Fut<Vec<PathBuf>>;

    // What the user puts in by hand, and the worlds
    /// Whether what was let go of is a folder.
    fn is_folder(&self, path: PathBuf) -> Fut<bool>;
    /// What a file, folder or address is, before anything of the server is
    /// changed. See [`Contents::look_at`].
    fn look_at(
        &self,
        id: &str,
        own: Own,
        on: OnBytes,
        cancel: CancellationToken,
    ) -> Fut<Result<Looked>>;
    /// Whether the user is still to be told that a file of their own is a
    /// program that the server runs.
    fn must_warn(&self, id: &str) -> Fut<bool>;
    /// Notes that the user was told.
    fn warned(&self, id: &str) -> Fut<()>;
    /// The worlds of a server, the one in use first.
    fn worlds(&self, id: &str) -> Fut<Result<Vec<World>>>;
    fn world_size(&self, id: &str, world: World, cancel: CancellationToken) -> Fut<Result<u64>>;
    /// The worlds in a folder or a zip.
    fn worlds_in(&self, source: PathBuf) -> Fut<Result<Vec<FoundWorld>>>;
    fn put_world(
        &self,
        id: &str,
        source: PathBuf,
        at: String,
        on: OnBytes,
        cancel: CancellationToken,
    ) -> Fut<Result<PutWorld>>;
    /// `may_stop`: the server is stopped for it if it runs.
    fn use_world(&self, id: &str, name: &str, may_stop: MayStop) -> Fut<Result<()>>;
    /// To the Recycle Bin, if the folders of `world` are those still.
    fn trash_world(&self, id: &str, world: World) -> Fut<Result<()>>;
    /// Changes whenever `backups` or `maybe_not_saving` may give something else.
    fn backups_changed(&self) -> watch::Receiver<u64>;
    /// How much is done with the backups, or was asked for and has not begun:
    /// counted from the moment it is asked for. The app looks at this itself
    /// when it is about to leave, and does not while it is more than nothing.
    fn backup_work(&self) -> watch::Receiver<usize>;
    fn back_up(&self, id: &str, note: String) -> Fut<Result<FullMade>>;
    fn back_up_auto(&self, id: &str, cause: Cause) -> Fut<Result<Auto>>;
    fn cancel_backup(&self, job: u64);
    fn delete_backup(&self, id: &str, tab: Tab, backup: &str) -> Fut<Result<()>>;
    fn keep_backup(&self, id: &str, backup: &str, kept: bool) -> Fut<Result<()>>;
    fn note_backup(&self, id: &str, backup: &str, note: String) -> Fut<Result<()>>;
    fn export_backup(&self, id: &str, backup: &str, to: PathBuf) -> Fut<Result<()>>;
    /// Without leave to stop it, a server that is on is not stopped for it, and
    /// [`Error::AlreadyRunning`] comes instead; without leave to give up what waits
    /// for the files that go, [`Error::ContentWaits`].
    fn restore_backup(
        &self,
        id: &str,
        tab: Tab,
        backup: Chosen,
        what: What,
        leave: Leave,
    ) -> Fut<Result<()>>;
    /// Which automatic backups would go with this plan, the oldest first.
    fn backup_plan_deletes(&self, id: &str, plan: BackupPlan) -> Fut<Result<Vec<Doomed>>>;
    fn manual_would_exceed(&self, id: &str) -> Fut<Result<bool>>;
    fn set_backup_plan(&self, id: &str, plan: BackupPlan, take_along: bool) -> Fut<Result<()>>;
    /// Shows a whole backup in Explorer, selected in its folder: only one that
    /// is listed.
    fn show_backup(&self, id: &str, backup: &str) -> Fut<std::result::Result<(), OpenError>>;
    /// Opens the folder of the backups of a server in Explorer.
    fn open_backup_folder(&self, id: &str) -> Fut<std::result::Result<(), OpenError>>;
    /// Whether a backup of the game version `backup` is from a later one than
    /// `now`, so that its world may not open.
    fn newer_game(&self, backup: &str, now: &str) -> Fut<bool>;

    fn starts_with_windows(&self) -> Fut<Result<bool>>;
    fn set_starts_with_windows(&self, on: bool) -> Fut<Result<()>>;

    /// What the backups of all servers take.
    fn total_backup_bytes(&self) -> Fut<Result<u64>>;
    /// Which automatic backups go after the next one that is made if those of
    /// all servers may take `limit_gb` together, the oldest first.
    fn total_backup_deletes(&self, limit_gb: u32) -> Fut<Result<Vec<Doomed>>>;

    // The core of a server
    /// Whether the core of a server can be changed to this, and what is to
    /// be said first. Nothing is changed for it. A yes comes with what was
    /// looked at, for `change_core`.
    fn can_change_core(&self, id: &str, wish: CoreWish) -> Fut<CanChange>;
    /// The kinds that the server cannot be changed to at all, as its world is,
    /// with why. Reads the disk.
    fn refused_core_kinds(&self, id: &str) -> Fut<Vec<(ServerKind, Error)>>;
    /// Changes the core after a backup of all of the server, which is stopped
    /// for it if it runs and is not started afterwards. It is among
    /// [`Backend::backup_jobs`], by which it is stopped while that can be.
    ///
    /// `seen` is what the yes of `can_change_core` came with, to which the
    /// user agreed. If the server is another by now, or there is something
    /// else to say of the change, it is `Error::Changing` and nothing is
    /// done: it is asked and confirmed anew.
    ///
    /// The server can be started while the new core is got. Without
    /// `may_stop`, one that is on when the change comes to it is not stopped,
    /// and [`Error::AlreadyRunning`] comes instead. With leave to stop one run,
    /// another one is `Error::RunSince`. Once the core is there, a
    /// start that is owed for a crash waits, and is given up if the core is
    /// changed: a changed server is not started by itself.
    fn change_core(
        &self,
        id: &str,
        wish: CoreWish,
        seen: CoreSeen,
        may_stop: MayStop,
    ) -> Fut<Result<()>>;
    /// Whether the last change of the core stopped the server, however that
    /// change ended.
    fn was_stopped_for_core(&self, id: &str) -> bool;
    /// The core the server had before its last change, while that can be
    /// taken back.
    fn undo_of_core(&self, id: &str) -> Fut<Option<CoreUndo>>;
    /// Puts back the backup that was made before the core was changed last:
    /// `undo` is what `undo_of_core` told and the user agreed to. If that is
    /// not what can be taken back any more it is `Error::Changing`. The `leave`
    /// and a start that is owed for a crash are as with `restore_backup`.
    fn undo_core(&self, id: &str, undo: CoreUndo, leave: Leave) -> Fut<Result<()>>;
    /// How many cores are kept, and what they take in bytes.
    fn kept_cores(&self) -> Fut<(usize, u64)>;
    /// Removes the cores that are kept, but those in use right now.
    fn empty_cores(&self) -> Fut<Result<()>>;

    // Layout
    fn layout(&self) -> Fut<Layout>;
    fn change_layout(&self, change: LayoutChange) -> Fut<Result<Layout>>;

    /// The link that all friends are given, made now if there was none.
    fn invite_link(&self) -> Fut<Result<String>>;
    /// A link in the place of the one before: who came by that one is cut off and
    /// not let in again.
    fn renew_link(&self) -> Fut<Result<String>>;
    /// How many launchers are on now, also those that are only open.
    fn friends(&self) -> watch::Receiver<usize>;
    /// How many the end of the app cuts off, by what is so at this moment: all on the
    /// servers that it stops, and on one that goes on, as an earlier run left it, those
    /// whose game goes through this app. Each once.
    fn cut_off_by_end(&self) -> HashSet<Who>;
    /// Whom a new link cuts off now: those whose game goes through this app.
    fn cut_off_by_new_link(&self) -> HashSet<Who>;
    /// Whether a friend may begin a game through this app from now on. For the end of
    /// the app: from when it is looked whom it cuts off. [`Self::take_starts`] does it
    /// too.
    fn let_games_in(&self, may: bool);
    /// Those who came to the server and are not on its whitelist, the latest first.
    ///
    /// Name and number are what their launcher says, and anybody with the link
    /// can say any: `claimed` is never what is put on a list. [화이트리스트에 추가]
    /// looks the number up by the name, as the page of the players does.
    fn asked(&self, id: &str) -> Fut<Vec<Unlisted>>;
    /// Takes one of them off that list. Gives what puts them back with
    /// [`Self::undo_people`], if they were on it.
    fn forget_asked(&self, id: &str, name: &str) -> Fut<Result<Option<WayBack>>>;
    /// Whether the app shows anything of the launcher.
    fn launcher_shown(&self) -> bool;
    /// How many servers friends see.
    fn shown_to_friends(&self) -> Fut<usize>;
    /// What the host chose of a server for friends, and what is in their way.
    fn choices(&self, id: &str) -> Fut<Result<Choices>>;
    /// What friends get of the server now. New files are hashed and asked about
    /// at Modrinth.
    fn sent_to_friends(&self, id: &str) -> Fut<Result<Sent>>;
    fn show_to_friends(&self, id: &str, shown: bool) -> Fut<Result<()>>;
    /// What is to be asked about the file before it goes in for friends: it is
    /// told not to be for their game, or of another kind than `place`, or it
    /// takes the place of what is there.
    fn asks_for_friends(
        &self,
        id: &str,
        place: FilePlace,
        file: PathBuf,
    ) -> Fut<Result<Option<AskFirst>>>;
    /// Puts a file of the host's own in for friends.
    fn put_for_friends(&self, id: &str, place: FilePlace, file: PathBuf) -> Fut<Result<Put>>;
    /// Puts in a project of Modrinth's, with what it needs. Nothing where no
    /// version of it fits.
    fn put_found_for_friends(
        &self,
        id: &str,
        place: FilePlace,
        project: String,
        title: String,
    ) -> Fut<Result<Vec<Put>>>;
    /// Takes back what was put in.
    fn unput_for_friends(&self, id: &str, puts: Vec<Put>) -> Fut<Result<()>>;
    /// Takes a file out of what is for friends only, to be put back with
    /// [`Self::give_back_to_friends`].
    fn take_from_friends(&self, id: &str, place: FilePlace, name: String) -> Fut<Result<Added>>;
    fn give_back_to_friends(&self, id: &str, gone: Added) -> Fut<Result<()>>;
    fn friends_must(&self, id: &str, place: FilePlace, name: String, must: bool)
    -> Fut<Result<()>>;
    fn set_friends_defaults(&self, id: &str, defaults: Defaults) -> Fut<Result<()>>;
    /// Sets `prevent-proxy-connections` of the server to `false`.
    fn allow_proxies(&self, id: &str) -> Fut<Result<()>>;
    /// Why friends cannot come, although a link was made. Told once, after the
    /// start of the app is through with it.
    fn link_trouble(&self) -> Fut<Option<Error>>;
}

/// Whether only this PC can reach the server, which listens at `ip`. A name
/// that was not looked up is judged by what the settings say of it.
fn keeps_to_this_pc(store: &Store, id: &str, ip: Option<IpAddr>) -> bool {
    match ip {
        Some(ip) => ip.to_canonical().is_loopback(),
        None => server_of(store, id).is_ok_and(|server| ServerSays::of(&server.dir).only_here),
    }
}

fn server_of(store: &Store, id: &str) -> Result<Server> {
    let server = match store.server(id) {
        Some(Listed::Ok(server)) => Some(server),
        _ => None,
    };
    server.ok_or_else(|| Error::UnknownServer(id.to_string()))
}

/// The ports of the server: that of the game as it listens, not as the file
/// says now.
pub(crate) fn ports_of(server: &Server, kept: &Kept, supervisor: &Supervisor) -> Vec<Port> {
    let mut ports = reach::ports(&server.dir, kept);
    let listening = supervisor.listening(&server.config.id).ok();
    let listening = listening.map(|(port, _)| port).filter(|port| *port > 0);
    if let (Some(port), Some(first)) = (listening, ports.first_mut()) {
        first.number = port;
    }
    ports
}

/// The Java a start of the server would take now: the one the user picked, or
/// else its vendor's, or another's that stands in for that. None before one
/// was ever fetched.
fn java_of_a_start(ctx: &CoreCtx, server: &Server) -> Option<PathBuf> {
    let config = &server.config;
    if let JavaChoice::Custom { path } = &config.java {
        // Asked first: the page is as before a Java was fetched for one that is
        // not looked at.
        let there = may_look_at(path, &server.dir) && path.is_file();
        return there.then(|| path.clone());
    }
    let default = ctx.store.settings().java_vendor;
    let vendor = java::resolve(&config.java, default, config.java_major).unwrap_or(default);
    let found = ctx.java.may_run_with(vendor, config.java_major);
    found.map(|java| java.exe)
}

/// The Java of the server that the firewall can be told of: the one it runs
/// with, as far as that is told, or else that of a start.
fn java_of(ctx: &CoreCtx, supervisor: &Supervisor, server: &Server) -> Option<PathBuf> {
    match supervisor.runs_with(server) {
        RunsWith::Program(java) => Some(java),
        RunsWith::Nothing | RunsWith::Unsure => java_of_a_start(ctx, server),
    }
}

/// Those of `ours`, the ports that rules of the app let the Java of `asked` be
/// reached at, that no server in the list needs any more. None, if that cannot be
/// told of every server.
fn needless(
    ctx: &CoreCtx,
    supervisor: &Supervisor,
    asked: &Asked,
    ours: &[PortKey],
) -> Vec<PortKey> {
    let mut left = ours.to_vec();
    left.retain(|port| !asked.ports().contains(port));
    if left.is_empty() {
        return left;
    }
    for listed in ctx.store.servers() {
        let Listed::Ok(server) = listed else {
            return Vec::new();
        };
        // What it runs with now, and what its next start would take.
        let now = java_of(ctx, supervisor, &server);
        let next = java_of_a_start(ctx, &server);
        if now.is_none() && next.is_none() {
            continue;
        }
        let Ok(kept) = ctx.reach.read(&server.config.id) else {
            return Vec::new();
        };
        // As it listens now, and as it will after its next start.
        let mut ports = ports_of(&server, &kept, supervisor);
        ports.extend(reach::ports(&server.dir, &kept));
        for java in [now, next].into_iter().flatten() {
            let needs = Asked::of(&java, &ports);
            if needs.is_same_java(asked) {
                left.retain(|port| !needs.ports().contains(port));
            }
        }
    }
    left
}

/// The same, for a run that is not about these ports: none, as long as a server runs
/// with this Java, or may, or is being prepared for its start. It can listen where its
/// files do not say so any more.
fn needless_at_rest(
    ctx: &CoreCtx,
    supervisor: &Supervisor,
    asked: &Asked,
    ours: &[PortKey],
) -> Vec<PortKey> {
    let mut left = needless(ctx, supervisor, asked, ours);
    let busy = ctx.store.servers().iter().any(|listed| match listed {
        Listed::Ok(server) => match supervisor.runs_with(server) {
            RunsWith::Nothing => false,
            RunsWith::Program(java) => asked.is_program(&java),
            RunsWith::Unsure => true,
        },
        _ => true,
    });
    if busy {
        return Vec::new();
    }
    // Such as one that a server started and left behind.
    left.retain(|port| !asked.listens_at(*port));
    left
}

/// What the firewall can be asked for now, if it is still about the Java of `seen`.
fn asked_now(ctx: &CoreCtx, supervisor: &Supervisor, id: &str, seen: &Asked) -> Result<Asked> {
    let server = server_of(&ctx.store, id)?;
    let ports = ports_of(&server, &ctx.reach.get(id), supervisor);
    let asked = java_of(ctx, supervisor, &server).map(|java| Asked::of(&java, &ports));
    asked
        .filter(|asked| asked.is_same_java(seen))
        .ok_or(Error::Firewall(NotAllowed::Changed))
}

/// Reads what is shown of a connection. Files and Windows are asked: not for
/// the thread that draws.
fn connection_of(ctx: &CoreCtx, supervisor: &Supervisor, id: &str) -> Result<Connection> {
    let server = server_of(&ctx.store, id)?;
    let kept = ctx.reach.get(id).newest();
    let ports = ports_of(&server, &kept, supervisor);
    let server_port = ports.first().map_or(25565, |port| port.number);
    // Only before it is started is it told that another has a port of its.
    let others = match supervisor.state(id).borrow().state.is_off() {
        true => ports_of_the_running(ctx, supervisor, id),
        false => Vec::new(),
    };
    let taken = ports.iter().map(|port| reach::taken(port, &others));
    let taken = taken.collect();
    // The firewall is read only where the page says something of it.
    let looks = kept
        .checked(server_port)
        .is_some_and(|checked| checked.java != Answer::Open);
    let left = !kept.closed().is_empty() || !kept.taken_out().is_empty();
    let asked = java_of(ctx, supervisor, &server).map(|java| Asked::of(&java, &ports));
    let look = asked.as_ref().filter(|_| looks || left);
    let look = look.map(|asked| (asked, firewall::look(asked)));
    let mut left_open = look.as_ref().map_or_else(Vec::new, |(asked, look)| {
        needless(ctx, supervisor, asked, &look.ours)
    });
    // Of others, this page has nothing to say.
    left_open.retain(|key| {
        let is_it = |port: &Port| (port.number, port.proto) == (key.number, key.proto);
        ports.iter().any(is_it) || kept.taken_out().contains(key)
    });
    let mut left_in_use = left_open.clone();
    left_in_use.retain(|key| asked.as_ref().is_some_and(|asked| asked.listens_at(*key)));
    let wall = look.filter(|_| looks).map(|(_, look)| look.wall);
    let friends = Friends::open(&ctx.paths);
    let friends = friends
        .shown(id)
        .then(|| friends.port(false).ok().flatten());
    Ok(Connection {
        friends: friends.flatten(),
        says: ServerSays::of(&server.dir),
        bedrock: reach::bedrock_ping(&server.dir),
        lan: lan_ip(),
        gateway: reach::gateway(),
        asked,
        wall,
        left_open,
        left_in_use,
        taken,
        ports,
        kept,
    })
}

/// The servers that run, but `id`.
fn running_but(ctx: &CoreCtx, supervisor: &Supervisor, id: &str) -> Vec<Server> {
    let others = ctx
        .store
        .servers()
        .into_iter()
        .filter_map(|listed| match listed {
            Listed::Ok(server) if server.config.id != id => Some(server),
            _ => None,
        });
    others
        .filter(|other| !supervisor.state(&other.config.id).borrow().state.is_off())
        .collect()
}

/// The names and ports of the servers that run, but `id`.
fn ports_of_the_running(
    ctx: &CoreCtx,
    supervisor: &Supervisor,
    id: &str,
) -> Vec<(String, Vec<Port>)> {
    running_but(ctx, supervisor, id)
        .iter()
        .map(|other| {
            let kept = ctx.reach.get(&other.config.id);
            let ports = ports_of(other, &kept, supervisor);
            (other.config.name.clone(), ports)
        })
        .collect()
}

/// The ports of a server that is off which a server that runs or another program
/// has. Files and Windows are asked: not for the thread that draws.
fn held_of(ctx: &CoreCtx, supervisor: &Supervisor, id: &str) -> Result<Vec<Held>> {
    let server = server_of(&ctx.store, id)?;
    let kept = ctx.reach.get(id);
    let ports = ports_of(&server, &kept, supervisor);
    // The address it is told to listen at.
    let at = |id: &str| supervisor.listening(id).ok().and_then(|(_, at)| at);
    let others: Vec<reach::Other> = running_but(ctx, supervisor, id)
        .iter()
        .map(|other| {
            let kept = ctx.reach.get(&other.config.id);
            reach::Other {
                name: other.config.name.clone(),
                ports: ports_of(other, &kept, supervisor),
                at: at(&other.config.id),
            }
        })
        .collect();
    Ok(reach::held(&ports, at(id), &others))
}

/// Whom a look at the address asks.
fn outside_of(ctx: &CoreCtx) -> Outside {
    let outside = Outside::new(ctx.http.clone());
    // No test asks the real service: one that is to be answered says who.
    #[cfg(test)]
    let outside = outside.with_sources("http://127.0.0.1:9", "http://127.0.0.1:9");
    outside
}

/// What a check asks about.
pub(crate) struct Asks {
    pub(crate) domain: Option<String>,
    pub(crate) port: u16,
    bedrock: Option<u16>,
    pub(crate) answers: bool,
    /// The firewall blocks now, which a "no" would then be of.
    pub(crate) shut_here: bool,
    /// Nobody but this PC gets to it.
    pub(crate) only_here: bool,
}

pub(crate) fn asks_of(ctx: &CoreCtx, supervisor: &Supervisor, id: &str) -> Result<Asks> {
    let server = server_of(&ctx.store, id)?;
    let kept = ctx.reach.get(id);
    let ports = ports_of(&server, &kept, supervisor);
    let server_port = ports.first().map_or(25565, |port| port.number);
    let says = ServerSays::of(&server.dir);
    let java = java_of(ctx, supervisor, &server);
    let wall = java.map(|java| firewall::look(&Asked::of(&java, &ports)).wall);
    let blocked = matches!(wall, Some(Wall::Blocked { .. }));
    Ok(Asks {
        shut_here: says.only_here || blocked,
        only_here: says.only_here,
        port: kept.asked_port(server_port),
        bedrock: reach::bedrock_ping(&server.dir),
        answers: says.answers,
        domain: kept.domain,
    })
}

/// The error of a task that broke off.
fn broke_off() -> Error {
    Error::Io {
        path: PathBuf::new(),
        source: std::io::Error::other("the task broke off"),
    }
}

/// Runs a start unless a stop is asked for after it was, whichever of the two
/// tokio gets to first. `stops` hears of those stops.
async fn unless_stopped(
    mut stops: watch::Receiver<u64>,
    start: impl Future<Output = Result<(), StartError>>,
    stop_again: impl Future<Output = Result<()>>,
) -> Result<(), StartError> {
    let started = tokio::select! {
        // One that is there already goes first. Letting go of a start gives it
        // up, and does nothing to a process.
        biased;
        Ok(()) = stops.changed() => return Err(Error::Cancelled.into()),
        started = start => started,
    };
    // One that came while the process was being made may have found nothing.
    if started.is_ok() && stops.has_changed().unwrap_or(false) {
        stop_again.await?;
    }
    started
}

/// Runs `work` on tokio's threads for blocking calls. `broke` stands in if it
/// panics.
fn blocking<T: Send + 'static>(
    runtime: &Handle,
    broke: fn() -> T,
    work: impl FnOnce() -> T + Send + 'static,
) -> Fut<T> {
    let task = runtime.spawn_blocking(work);
    Box::pin(async move { task.await.unwrap_or_else(|_| broke()) })
}

fn result<T: Send + 'static, E: From<Error> + Send + 'static>(
    runtime: &Handle,
    work: impl FnOnce() -> std::result::Result<T, E> + Send + 'static,
) -> Fut<std::result::Result<T, E>> {
    let task = runtime.spawn_blocking(work);
    Box::pin(async move { task.await.unwrap_or_else(|_| Err(broke_off().into())) })
}

/// Ends a task whose answer nobody waits for any more.
struct AbortOnDrop<T>(JoinHandle<T>);

impl<T> Drop for AbortOnDrop<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

fn task<T: Send + 'static, E: From<Error> + Send + 'static>(
    runtime: &Handle,
    work: impl Future<Output = std::result::Result<T, E>> + Send + 'static,
) -> Fut<std::result::Result<T, E>> {
    let task = runtime.spawn(work);
    Box::pin(async move { task.await.unwrap_or_else(|_| Err(broke_off().into())) })
}

/// Whether a file can be made in the folder that `dir` is or would be made in,
/// and whether OneDrive has a hand in it. Leaves nothing behind. Both the path
/// as written and where it leads are looked at.
fn look_at_parent(dir: &Path, one_drives: &[PathBuf]) -> ParentFolder {
    let there = dir.ancestors().find(|folder| folder.exists());
    // A junction or a short name can hide where it really is.
    let leads_to = there.and_then(|there| {
        let real = std::fs::canonicalize(there).ok()?;
        Some(real.join(dir.strip_prefix(there).ok()?))
    });
    let real_roots: Vec<PathBuf> = one_drives
        .iter()
        .filter_map(|root| std::fs::canonicalize(root).ok())
        .collect();
    let one_drive = lies_in_one_drive(dir, one_drives)
        || leads_to.is_some_and(|real| lies_in_one_drive(&real, &real_roots));
    ParentFolder {
        writable: dir.is_absolute() && there.is_some_and(can_write),
        one_drive,
        own: false,
        rights: Need::Nothing,
    }
}

/// Whether `dir` is below one of `roots` or a folder called as OneDrive's are.
fn lies_in_one_drive(dir: &Path, roots: &[PathBuf]) -> bool {
    let lower = |path: &Path| -> Vec<String> {
        path.components()
            .map(|part| part.as_os_str().to_string_lossy().to_lowercase())
            .collect()
    };
    let parts = lower(dir);
    roots
        .iter()
        .map(|root| lower(root))
        .any(|root| !root.is_empty() && parts.starts_with(&root))
        || parts
            .iter()
            .any(|part| part == "onedrive" || part.starts_with("onedrive - "))
}

/// The folder of a listed server, also one that cannot be read. Asked of the
/// list alone: the settings of no server are read for it.
fn listed_dir(store: &Store, id: &str) -> Option<PathBuf> {
    store.dir(id)
}

fn ctx_of(paths: &Paths) -> Result<CoreCtx> {
    let http = Arc::new(Http::new(paths)?);
    let store = Arc::new(Store::open(paths)?);
    Ok(CoreCtx {
        contents: Contents::new(
            paths,
            store.clone(),
            http.clone(),
            Modrinth::new(http.clone()),
        ),
        store,
        java: Arc::new(JavaStore::new(paths)),
        catalog: Catalog::open(paths, http.clone()),
        jobs: Arc::new(Jobs::new()),
        layout: Arc::new(LayoutStore::open(paths)),
        plans: Arc::new(PlanStore::open(paths)),
        cores: Cores::open(paths),
        reach: mcsm_core::reach::Reach::open(paths),
        paths: paths.clone(),
        http,
    })
}

/// The way back of a change that was made: `by_command` of a running server,
/// which not every change has.
fn way_back(back: Option<lists::Undo>, by_command: bool) -> Option<WayBack> {
    let back = back.filter(|back| !by_command || back.can_be_told());
    back.map(WayBack::Lists)
}

/// What a running server told of a change.
fn changed(told: live::Told) -> Changed {
    match told {
        live::Told::Done(back) => Changed::Done(way_back(back, true)),
        live::Told::NotTaken { said, sent } => Changed::NotTaken { said, sent },
        live::Told::NewName => Changed::NewName,
    }
}

/// Every listed server, as the screens see it. One whose drive does not answer is as it
/// was read last, which is said with it.
async fn list(store: Arc<Store>, each: Arc<Each<Option<ServerEntry>>>) -> (Vec<ServerEntry>, bool) {
    let reads = store.clone();
    let read = move |id: &str| Some(entry(reads.server(id)?));
    let read = each.read(store.ids(), read, || {}).await;
    let late = read.late;
    let entries = read.each.into_iter().filter_map(|(id, read)| {
        read.unwrap_or_else(|| {
            let dir = store.dir(&id)?;
            let why = BrokenWhy::Hangs;
            Some(ServerEntry::Broken { id, dir, why })
        })
    });
    (entries.collect(), late)
}

fn entry(listed: Listed) -> ServerEntry {
    match listed {
        Listed::Ok(server) => ServerEntry::Ok {
            icon: icon_of(&server.dir),
            server,
        },
        Listed::Broken { id, dir, other, .. } => ServerEntry::Broken {
            why: match other {
                true => BrokenWhy::OtherServer,
                false if dir.is_dir() => BrokenWhy::Unreadable,
                false => BrokenWhy::Missing,
            },
            id,
            dir,
        },
    }
}

/// The icon of a server folder, if it is a plain PNG file of a sensible size.
fn icon_of(dir: &Path) -> Option<Arc<[u8]>> {
    let path = dir.join("server-icon.png");
    let found = std::fs::symlink_metadata(&path).ok()?;
    if !found.is_file() || found.len() > MAX_ICON {
        return None;
    }
    let mut bytes = Vec::new();
    std::fs::File::open(&path)
        .ok()?
        .take(MAX_ICON + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    let fits = bytes.len() as u64 <= MAX_ICON && has_small_sides(&bytes);
    fits.then(|| bytes.into())
}

/// Whether this is a PNG that says it is no larger than an icon. Room for the size
/// it claims is made before the picture is read, and the app ends if there is none.
fn has_small_sides(png: &[u8]) -> bool {
    // The mark of a PNG, then the length and the name of its first part, which
    // begins with the width and the height.
    let is_png = png.starts_with(b"\x89PNG\r\n\x1a\n") && png.get(12..16) == Some(b"IHDR");
    let side = |at: usize| {
        let bytes = png.get(at..at + 4)?.try_into().ok()?;
        Some(u32::from_be_bytes(bytes))
    };
    let small = |side: Option<u32>| side.is_some_and(|side| (1..=MAX_ICON_SIDE).contains(&side));
    is_png && small(side(16)) && small(side(20))
}

type OpenFiles = Mutex<HashMap<String, Arc<CoreFiles>>>;

/// Makes the files of this server be opened anew when they are used next: what
/// is listed now may be another folder that looks the same. Does not wait for
/// what is under way in them.
fn open_anew(files: &OpenFiles, id: &str) {
    let files = files.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(files) = files.get(id) {
        files.anew.fetch_add(1, Ordering::SeqCst);
    }
}

pub struct CoreBackend {
    ctx: CoreCtx,
    supervisor: Arc<Supervisor>,
    runtime: Handle,
    /// One per server, which remembers what the Recycle Bin refused.
    files: Arc<OpenFiles>,
    /// The servers with their backups, as the schedules use them too.
    joined: Arc<Joined>,
    schedules: Arc<Schedules>,
    /// When the schedules are due, as it was looked at last.
    outlook: Arc<Outlook>,
    /// What goes on as long as this is there.
    tasks: Vec<JoinHandle<()>>,
    feed: Feed,
    /// What friends come through, once a link was made.
    link: Arc<Link>,
    /// What was read of each server for the list.
    reads: Arc<Each<Option<ServerEntry>>>,
    /// See [`Backend::list_is_late`].
    late: Arc<AtomicBool>,
    /// Gives up the fetching of a new version.
    fetching: Mutex<CancellationToken>,
    /// What is to be done when the app has ended.
    armed: Arc<Mutex<Option<After>>>,
    /// Keeps starts from going on until it says `false`, so that a test can
    /// let a stop run first.
    #[cfg(test)]
    held: Mutex<Option<watch::Receiver<bool>>>,
}

impl CoreBackend {
    pub fn new(ctx: CoreCtx, runtime: Handle) -> CoreBackend {
        CoreBackend::with(ctx, runtime, backup::service::Options::default(), RELEASED)
    }

    /// Before this returns nothing is done with a server. On tokio it first makes
    /// the folders whole in which a backup was being put back, and only then are
    /// servers listed and started, by the user or by a schedule. Only with the
    /// launcher `released` is the door for friends opened.
    fn with(
        ctx: CoreCtx,
        runtime: Handle,
        options: backup::service::Options,
        released: bool,
    ) -> CoreBackend {
        let supervisor = {
            // Its tasks go here.
            let _here = runtime.enter();
            Supervisor::new(ctx.clone())
        };
        let backups = Backups::with_options(ctx.clone(), supervisor.clone(), options);
        let joined = Arc::new_cyclic(|me| Joined {
            me: me.clone(),
            ctx: ctx.clone(),
            supervisor: supervisor.clone(),
            backups,
            runtime: runtime.clone(),
            stops: Mutex::default(),
            ready: watch::Sender::new(false),
            recovered: Mutex::default(),
            core_recovered: Mutex::default(),
            content_left: Mutex::default(),
            content_last: Mutex::default(),
            restarted: Mutex::default(),
            restored: watch::Sender::default(),
            seen_to: Mutex::default(),
            looked_at: Mutex::default(),
            session: Mutex::new(false),
            closing: Mutex::default(),
            games_held: Mutex::default(),
            starting: Arc::default(),
            turns: Mutex::default(),
            noting: Mutex::default(),
            unmet: Mutex::default(),
            in_hand: watch::Sender::new(0),
            lookout: Arc::new(Mutex::new(Arc::new(Lookout::new(outside_of(&ctx))))),
            starts: Arc::default(),
            address_news: broadcast::Sender::new(16),
            #[cfg(test)]
            stand_ins: Mutex::default(),
            #[cfg(test)]
            processes: Mutex::default(),
            #[cfg(test)]
            players: Mutex::default(),
            #[cfg(test)]
            slow: Mutex::default(),
            #[cfg(test)]
            stops_begun: AtomicU64::new(0),
        });
        let store = ctx.store.clone();
        let schedules = Schedules::new(
            ctx.plans.clone(),
            joined.clone(),
            Arc::new(WindowsClock),
            // Read anew each time, so that what the user chooses counts at once.
            Arc::new(move || store.settings()),
        );
        schedules.take_up(&ctx.paths.state.join(HELD_FILE));
        let outlook: Arc<Outlook> = Arc::default();
        // It hears from here on, before there is anything to tell.
        let mut told = schedules.looked();
        let (starting, working) = (joined.clone(), schedules.clone());
        let looking = outlook.clone();
        // In hand from now on, before any of it has begun and until the last
        // of it is over or breaks off: the app does not leave meanwhile.
        let in_hand = InHand::of(&joined);
        let work = runtime.spawn(async move {
            let whole = starting.recover().await;
            look_ahead(&working, &looking).await;
            if whole {
                starting.note_unseen().await;
            }
            starting.ready.send_replace(true);
            // What Windows left out when it ended, beside the schedules. Not
            // from folders of which it is not known whether they are whole.
            tokio::spawn(async move {
                if whole {
                    starting.back_up_noted().await;
                }
                drop(in_hand);
                // Behind all else, and nothing waits for it.
                starting.backups.look_again().await;
            });
            working.work().await;
        });
        let states: States = {
            let joined = joined.clone();
            Arc::new(move |id: &str| joined.state_of(id))
        };
        let processes: Processes = {
            let joined = joined.clone();
            Arc::new(move |id: &str, run| joined.process_of(id, run))
        };
        let moves: Moves = {
            let joined = joined.clone();
            Arc::new(move |id: &str| joined.backups.moves_files(id))
        };
        let busy: Busy = {
            let joined = joined.clone();
            Arc::new(move || {
                let starts = |id: &str| {
                    let state = joined.state_of(id);
                    let starts = matches!(state.borrow().state, RunState::Starting { .. });
                    starts
                };
                // From when it was asked for, and also a copy or a new server.
                if !locked(&joined.starting).is_empty()
                    || *joined.in_hand.borrow() > 0
                    || joined.ctx.jobs.active() > 0
                {
                    return true;
                }
                let ids = joined.ctx.store.ids();
                ids.iter().any(|id| starts(id) || joined.backups.busy(id))
            })
        };
        let (on, at) = (supervisor.clone(), runtime.clone());
        let of = states.clone();
        let link = Link::new(ctx.clone(), on, states, processes, moves, busy, at);
        let comes_from = link.clone();
        let looks = Looks::new(Needs {
            ctx: ctx.clone(),
            supervisor: supervisor.clone(),
            states: of,
            moves: Arc::new(move || comes_from.moves()),
            lookout: joined.lookout.clone(),
            starts: joined.starts.clone(),
            news: joined.address_news.clone(),
        });
        let itself = runtime.spawn(looks.run());
        let (opening, ready) = (link.clone(), joined.clone());
        // Once the folders are whole, as for the servers. Before the release
        // nobody comes, also by a link that was left.
        let door = runtime.spawn(async move {
            ready.until_ready().await;
            match released {
                true => opening.start().await,
                false => opening.stay_shut(),
            }
        });
        let (awaited, looked, looking) = (joined.clone(), schedules.clone(), outlook.clone());
        let look = runtime.spawn(async move {
            awaited.until_ready().await;
            drop(awaited);
            // The schedules tell when it may be another: an app in which nothing
            // happens is not woken each second for it.
            while told.changed().await.is_ok() {
                looking.changes.fetch_add(1, Ordering::SeqCst);
                look_ahead(&looked, &looking).await;
            }
        });
        CoreBackend {
            supervisor,
            ctx,
            runtime,
            files: Arc::default(),
            joined,
            schedules,
            outlook,
            tasks: vec![work, look, door, itself],
            feed: feed(),
            link,
            reads: Default::default(),
            late: Arc::default(),
            fetching: Mutex::default(),
            armed: Arc::default(),
            #[cfg(test)]
            held: Mutex::default(),
        }
    }

    /// Replaces whom the looks at the address ask, for tests.
    #[cfg(test)]
    fn looks_with(&self, outside: Outside) {
        *locked(&self.joined.lookout) = Arc::new(Lookout::new(outside));
    }

    #[cfg(test)]
    fn hold_starts(&self) -> watch::Sender<bool> {
        let gate = watch::Sender::new(true);
        *self.held.lock().unwrap() = Some(gate.subscribe());
        gate
    }

    /// Takes leave of the friends who are on, for the end of the app. Begins only
    /// when it is waited for.
    pub fn close_link(&self) -> Fut<()> {
        let link = self.link.clone();
        Box::pin(async move { link.close().await })
    }

    #[cfg(test)]
    pub(crate) fn link_port(&self) -> u16 {
        self.runtime.block_on(self.link.port())
    }

    #[cfg(test)]
    pub(crate) fn stand_in(&self, id: &str, states: watch::Receiver<RunSnapshot>) {
        self.joined.stand_in(id, states);
    }

    #[cfg(test)]
    pub(crate) fn stand_in_process(&self, id: &str, pid: u32) {
        locked(&self.joined.processes).insert(id.to_string(), pid);
    }

    #[cfg(test)]
    pub(crate) fn hold_lists(&self, made: Duration) {
        self.link.hold_lists(made);
    }

    /// The turn that a start of the server has to wait for.
    #[cfg(test)]
    pub(crate) fn turn_of(&self, id: &str) -> Arc<tokio::sync::Mutex<()>> {
        self.joined.turn_of(id)
    }

    #[cfg(test)]
    pub(crate) fn stand_in_players(&self, id: &str, players: Option<Players>) {
        let mut all = locked(&self.joined.players);
        match players {
            Some(players) => all.insert(id.to_string(), players),
            None => all.remove(id),
        };
    }

    #[cfg(test)]
    pub(crate) fn slow_to_be_read(&self, id: &str, slow: Arc<Mutex<()>>) {
        locked(&self.joined.slow).insert(id.to_string(), slow);
    }

    #[cfg(test)]
    pub(crate) fn contents_here(&self) -> Arc<Contents> {
        self.ctx.contents.clone()
    }

    #[cfg(test)]
    pub(crate) fn link(&self) -> Arc<Link> {
        self.link.clone()
    }

    #[cfg(test)]
    pub(crate) fn store(&self) -> &Store {
        &self.ctx.store
    }

    /// Where it is said what is to be done when the app has ended.
    pub fn armed(&self) -> Arc<Mutex<Option<After>>> {
        self.armed.clone()
    }

    fn arm(&self, after: Option<After>) {
        *self.armed.lock().unwrap_or_else(PoisonError::into_inner) = after;
    }

    fn fetching(&self) -> MutexGuard<'_, CancellationToken> {
        self.fetching.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Has a task of the backups run once the folders are whole.
    fn with_backups<T, F>(
        &self,
        work: impl FnOnce(Arc<Backups>) -> F + Send + 'static,
    ) -> Fut<Result<T>>
    where
        T: Send + 'static,
        F: Future<Output = Result<T>> + Send,
    {
        let joined = self.joined.clone();
        // From now on, on the thread that asks: it has not begun, and counts.
        let in_hand = InHand::of(&joined);
        task(&self.runtime, async move {
            joined.until_ready().await;
            let done = work(joined.backups.clone()).await;
            drop(in_hand);
            done
        })
    }

    /// Opens what the backups say is there, once they have said where.
    fn open_of_backups(
        &self,
        place: Fut<Result<(PathBuf, Place)>>,
    ) -> Fut<std::result::Result<(), OpenError>> {
        let opened = self.runtime.spawn(async move {
            let (dir, place) = place.await.map_err(|error| match error {
                Error::UnknownBackup(_) | Error::BackupPlace(BadPlace::Missing) => OpenError::Gone,
                Error::BackupPlace(BadPlace::Link) | Error::Link { .. } => OpenError::Link,
                _ => OpenError::Failed,
            })?;
            let opened = tokio::task::spawn_blocking(move || open::open(&dir, &place));
            opened.await.unwrap_or(Err(OpenError::Failed))
        });
        Box::pin(async move { opened.await.unwrap_or(Err(OpenError::Failed)) })
    }

    /// Whether the clock or the time zone is another since it was looked at what is due.
    /// Then it is looked again, beside what is done here.
    fn look_again_by_another_clock(&self) -> bool {
        let known = locked(&self.outlook.known);
        let is_other = known
            .as_ref()
            .is_some_and(|known| !self.schedules.is_by_this_clock(known));
        drop(known);
        if is_other && !self.outlook.waits.swap(true, Ordering::SeqCst) {
            let (schedules, outlook) = (self.schedules.clone(), self.outlook.clone());
            self.runtime
                .spawn_blocking(move || look_ahead_now(&schedules, &outlook, None));
        }
        is_other
    }

    /// Looks anew once this is called, with all that was done before then.
    fn looks_ahead(&self) -> impl FnOnce() + Send + 'static {
        let (schedules, outlook) = (self.schedules.clone(), self.outlook.clone());
        move || {
            outlook.changes.fetch_add(1, Ordering::SeqCst);
            let since = outlook.looks.load(Ordering::SeqCst);
            look_ahead_now(&schedules, &outlook, Some(since));
        }
    }

    /// By the name that the friend has said, if they have.
    fn who_is(&self, friend: [u8; 32]) -> Who {
        let name = self.link.name_of(&friend);
        name.map_or(Who::Friend(friend), |name| Who::named(&name))
    }

    /// Whether friends get into a game now: not while the app or Windows ends, nor
    /// while it is looked whom the end cuts off.
    fn settle_games(&self) {
        // Held throughout, so that what is looked at last is what holds.
        let held = locked(&self.joined.games_held);
        let closing = *locked(&self.joined.closing);
        let session = *locked(&self.joined.session);
        self.link.games().let_in(!(*held || closing || session));
    }

    /// Runs a start or restart. That it was asked for is noted before this
    /// returns, on the thread that asks, so that a stop asked for later counts
    /// whatever tokio runs first.
    fn start_of(
        &self,
        id: &str,
        start: impl Future<Output = Result<(), StartError>> + Send + 'static,
    ) -> Fut<Result<(), StartError>> {
        let stops = self.joined.hears_stops(id);
        // From the press on, and not only once there is a process.
        let starting = StartingOne::of(&self.joined, id);
        let (supervisor, id) = (self.supervisor.clone(), id.to_string());
        #[cfg(test)]
        let held = self.held.lock().unwrap().clone();
        task(&self.runtime, async move {
            #[cfg(test)]
            if let Some(mut held) = held {
                let _ = held.wait_for(|held| !*held).await;
            }
            let started = unless_stopped(stops, start, async move { supervisor.stop(&id).await });
            let started = started.await;
            drop(starting);
            started
        })
    }

    /// Opens what the app keeps under `paths`. Reads a few small files, and
    /// neither the network nor a server.
    pub fn open(paths: &Paths, runtime: Handle) -> Result<CoreBackend> {
        // Behind: the disk can take its time, and the start does not wait for it.
        let swept = paths.clone();
        runtime.spawn_blocking(move || java::sweep(&swept));
        Ok(CoreBackend::new(ctx_of(paths)?, runtime))
    }

    /// The same, as it was before the launcher was released.
    #[cfg(test)]
    pub(crate) fn open_unreleased(paths: &Paths, runtime: Handle) -> Result<CoreBackend> {
        let options = backup::service::Options::default();
        Ok(CoreBackend::with(ctx_of(paths)?, runtime, options, false))
    }

    /// The same, with these options for the backups.
    #[cfg(test)]
    pub(crate) fn open_with(
        paths: &Paths,
        runtime: Handle,
        options: backup::service::Options,
    ) -> Result<CoreBackend> {
        Ok(CoreBackend::with(ctx_of(paths)?, runtime, options, true))
    }

    /// The same, with this service in the place of Modrinth.
    #[cfg(test)]
    pub(crate) fn open_beside(
        paths: &Paths,
        runtime: Handle,
        modrinth: String,
    ) -> Result<CoreBackend> {
        let mut ctx = ctx_of(paths)?;
        let modrinth = Modrinth::at(ctx.http.clone(), modrinth);
        ctx.contents = Contents::new(paths, ctx.store.clone(), ctx.http.clone(), modrinth);
        Ok(CoreBackend::new(ctx, runtime))
    }

    /// Runs `work` on the folder of a server. What `writes` is not run on one
    /// that a backup is being put back into, or was when the app ended.
    fn config<T: Send + 'static>(
        &self,
        id: &str,
        writes: bool,
        work: impl FnOnce(&Path) -> Result<T> + Send + 'static,
    ) -> Fut<Result<T>> {
        let (store, id) = (self.ctx.store.clone(), id.to_string());
        result(&self.runtime, move || match writes {
            true => store.with_server_to_write(&id, |server| work(&server.dir)),
            false => store.with_server(&id, |server| work(&server.dir)),
        })
    }
}

impl Backend for CoreBackend {
    fn servers(&self) -> Fut<Vec<ServerEntry>> {
        let (store, joined) = (self.ctx.store.clone(), self.joined.clone());
        let (looks_ahead, reads) = (self.looks_ahead(), self.reads.clone());
        let late = self.late.clone();
        let listed = self.runtime.spawn(async move {
            // A folder that is between how it was and a backup is not shown as
            // it is.
            joined.until_ready().await;
            let (listed, is_late) = list(store, reads).await;
            late.store(is_late, Ordering::SeqCst);
            // A new one can have brought schedules along.
            tokio::task::spawn_blocking(looks_ahead).await?;
            Ok::<_, tokio::task::JoinError>(listed)
        });
        Box::pin(async move { listed.await.ok().and_then(Result::ok).unwrap_or_default() })
    }

    fn list_is_late(&self) -> bool {
        self.late.load(Ordering::SeqCst)
    }

    fn settings(&self) -> Fut<AppSettings> {
        let store = self.ctx.store.clone();
        // Only if reading panics, which it has no reason to.
        let broke = || AppSettings {
            servers_dir: PathBuf::new(),
            java_vendor: Default::default(),
            close: Default::default(),
            nav_folded: false,
            tray_notice_shown: false,
            look_pace: Default::default(),
            restart_after_crash: false,
            backups_limit_gb: None,
            asked_outside: false,
            looks_itself: false,
            look_at_address: true,
            keep_awake: true,
        };
        blocking(&self.runtime, broke, move || store.settings())
    }

    fn save_settings(&self, settings: AppSettings) -> Fut<Result<()>> {
        let (store, supervisor) = (self.ctx.store.clone(), self.supervisor.clone());
        result(&self.runtime, move || {
            store.save_settings(&settings)?;
            supervisor.set_pace(settings.look_pace);
            Ok(())
        })
    }

    fn connection(&self, id: &str) -> Fut<Result<Connection>> {
        let (ctx, supervisor) = (self.ctx.clone(), self.supervisor.clone());
        let (link, id) = (self.link.clone(), id.to_string());
        result(&self.runtime, move || {
            let mut connection = connection_of(&ctx, &supervisor, &id)?;
            connection.friends = connection.friends.filter(|port| link.listens_at(*port));
            Ok(connection)
        })
    }

    fn check_outside(&self, id: &str) -> Fut<Result<FoundOutside>> {
        let (ctx, supervisor) = (self.ctx.clone(), self.supervisor.clone());
        let id = id.to_string();
        let task = self.runtime.spawn(async move {
            let http = ctx.http.clone();
            let asks = tokio::task::spawn_blocking(move || asks_of(&ctx, &supervisor, &id));
            let asks = asks.await.unwrap_or_else(|_| Err(broke_off()))?;
            let outside = Outside::new(http);
            let domain = asks.domain.as_deref();
            let mut found = outside
                .look(domain, asks.port, asks.bedrock, asks.answers)
                .await;
            found.shut_here = asks.shut_here;
            Ok(found)
        });
        // Nobody waits for the answer of one that is let go.
        let task = AbortOnDrop(task);
        Box::pin(async move {
            let mut task = task;
            let done = (&mut task.0).await;
            done.unwrap_or_else(|_| Err(broke_off()))
        })
    }

    fn note_check(&self, id: &str, found: FoundOutside) -> Fut<Result<()>> {
        let (store, reach) = (self.ctx.store.clone(), self.ctx.reach.clone());
        let id = id.to_string();
        result(&self.runtime, move || {
            let inside = lan_ip();
            reach.change(&store, &id, |kept| kept.note(&found, inside))?;
            Ok(())
        })
    }

    fn change_connection(&self, id: &str, change: ConnectionChange) -> Fut<Result<()>> {
        let (store, reach) = (self.ctx.store.clone(), self.ctx.reach.clone());
        let id = id.to_string();
        result(&self.runtime, move || {
            reach.change(&store, &id, |kept| match change {
                ConnectionChange::Domain(domain) => kept.set_domain(domain),
                ConnectionChange::AddPort(port) => {
                    kept.add_port(port);
                }
                ConnectionChange::RemovePort(key) => kept.remove_port(key),
                ConnectionChange::OpenPort(key, open) => kept.set_open(key, open),
            })?;
            Ok(())
        })
    }

    fn allow_in_firewall(
        &self,
        id: &str,
        asked: Asked,
        over_block: bool,
        owner: Option<isize>,
    ) -> Fut<Result<()>> {
        let (ctx, supervisor) = (self.ctx.clone(), self.supervisor.clone());
        let id = id.to_string();
        result(&self.runtime, move || {
            if asked_now(&ctx, &supervisor, &id, &asked)? != asked {
                return Err(Error::Firewall(NotAllowed::Changed));
            }
            let needless = |ours: &[PortKey]| needless_at_rest(&ctx, &supervisor, &asked, ours);
            firewall::allow(&asked, needless, over_block, owner)
        })
    }

    fn close_in_firewall(
        &self,
        id: &str,
        asked: Asked,
        port: PortKey,
        owner: Option<isize>,
    ) -> Fut<Result<()>> {
        let (ctx, supervisor) = (self.ctx.clone(), self.supervisor.clone());
        let id = id.to_string();
        result(&self.runtime, move || {
            let now = asked_now(&ctx, &supervisor, &id, &asked)?;
            let needed = needless(&ctx, &supervisor, &now, &[port]).is_empty();
            if needed || now.listens_at(port) {
                return Err(Error::Firewall(NotAllowed::Changed));
            }
            firewall::close(&now, port, owner)
        })
    }

    fn check_folder_rights(&self, folder: PathBuf, what: Use) -> Fut<Result<()>> {
        let paths = self.ctx.paths.clone();
        result(&self.runtime, move || rights::check(&paths, &folder, what))
    }

    fn allow_folder(&self, folder: PathBuf, what: Use, owner: Option<isize>) -> Fut<Result<()>> {
        let paths = self.ctx.paths.clone();
        // It waits for the user, on a thread of its own.
        result(&self.runtime, move || {
            rights::allow(&paths, &folder, what, owner)
        })
    }

    fn check_backup_folder(&self, id: &str) -> Fut<Result<()>> {
        let id = id.to_string();
        self.with_backups(move |backups| async move { backups.ask_ahead(&id).await })
    }

    fn take_backup_cause(&self, job: u64) -> Option<Cause> {
        self.joined.backups.take_cause(job)
    }

    fn address_news(&self) -> broadcast::Receiver<AddressNews> {
        self.joined.address_news.subscribe()
    }

    fn ports_held(&self, id: &str) -> Fut<Vec<Held>> {
        let (ctx, supervisor) = (self.ctx.clone(), self.supervisor.clone());
        let id = id.to_string();
        // The start is under way with this look.
        let starting = StartingOne::of(&self.joined, &id);
        // What cannot be read is no reason to ask.
        let held = blocking(&self.runtime, Vec::new, move || {
            held_of(&ctx, &supervisor, &id).unwrap_or_default()
        });
        Box::pin(async move {
            let held = held.await;
            drop(starting);
            held
        })
    }

    fn people(&self, id: &str) -> Fut<Result<People>> {
        let (store, supervisor) = (self.ctx.store.clone(), self.supervisor.clone());
        let id = id.to_string();
        let task = self.runtime.spawn(async move {
            let (is_on, run) = {
                let now = supervisor.state(&id);
                let now = now.borrow();
                let is_on = matches!(
                    now.state,
                    RunState::Running { .. } | RunState::Stopping { .. }
                );
                (is_on, now.run)
            };
            // Those of this run: what is read of a process comes later than its
            // state, and can still be of the one before.
            let online = match is_on {
                true => {
                    let overview = supervisor.overview(&id);
                    let overview = overview.borrow();
                    let names = (overview.run == run).then(|| overview.players.names.clone());
                    names.unwrap_or_default()
                }
                false => Vec::new(),
            };
            tokio::task::spawn_blocking(move || {
                let dir =
                    listed_dir(&store, &id).ok_or_else(|| Error::UnknownServer(id.clone()))?;
                people::people(&dir, &online)
            })
            .await
            .unwrap_or_else(|_| Err(broke_off()))
        });
        Box::pin(async move { task.await.unwrap_or_else(|_| Err(broke_off())) })
    }

    fn edit_people(&self, id: &str, edit: lists::Edit) -> Fut<Result<Changed>> {
        let (joined, id) = (self.joined.clone(), id.to_string());
        task(&self.runtime, async move {
            // Not while a restore that was cut off is being put right.
            joined.until_ready().await;
            let supervisor = joined.supervisor.clone();
            if !supervisor.state(&id).borrow().state.is_off() {
                let told = supervisor.tell_lists(&id, &edit).await?;
                return Ok(changed(told));
            }
            tokio::task::spawn_blocking(move || {
                let back = supervisor.edit_lists(&id, &edit)?;
                Ok(Changed::Done(way_back(back, false)))
            })
            .await
            .unwrap_or_else(|_| Err(broke_off()))
        })
    }

    fn undo_people(&self, id: &str, way: WayBack) -> Fut<Result<Changed>> {
        if let WayBack::Asked(waited) = way {
            let link = self.link.clone();
            return result(&self.runtime, move || {
                link.restore_asked(&waited)?;
                Ok(Changed::Done(None))
            });
        }
        let WayBack::Lists(back) = way else {
            // Only the demo makes another one.
            return Box::pin(async { Err(Error::Cancelled) });
        };
        let (joined, id) = (self.joined.clone(), id.to_string());
        task(&self.runtime, async move {
            joined.until_ready().await;
            let supervisor = joined.supervisor.clone();
            if !supervisor.state(&id).borrow().state.is_off() {
                let told = supervisor.tell_undo(&id, &back).await?;
                return Ok(changed(told));
            }
            tokio::task::spawn_blocking(move || {
                supervisor.undo_lists(&id, &back)?;
                Ok(Changed::Done(None))
            })
            .await
            .unwrap_or_else(|_| Err(broke_off()))
        })
    }

    fn kick(&self, id: &str, name: String, reason: Option<String>) -> Fut<Result<Changed>> {
        let (supervisor, id) = (self.supervisor.clone(), id.to_string());
        task(&self.runtime, async move {
            let told = supervisor.kick(&id, &name, reason.as_deref()).await?;
            Ok(changed(told))
        })
    }

    fn ban_with_ip(&self, id: &str, who: Account, reason: Option<String>) -> Fut<Result<Changed>> {
        let (supervisor, id) = (self.supervisor.clone(), id.to_string());
        task(&self.runtime, async move {
            let told = supervisor.ban_with_ip(&id, &who, reason.as_deref()).await?;
            Ok(changed(told))
        })
    }

    fn find_player(&self, id: &str, name: String) -> Fut<Result<Found>> {
        let (store, id) = (self.ctx.store.clone(), id.to_string());
        let names = Names::new(self.ctx.http.clone());
        task(&self.runtime, async move {
            let dir = tokio::task::spawn_blocking(move || {
                listed_dir(&store, &id).ok_or(Error::UnknownServer(id))
            });
            let dir = dir.await.unwrap_or_else(|_| Err(broke_off()))?;
            names.find(&dir, &name).await
        })
    }

    fn player_anew(&self, id: &str, who: Account) -> Fut<Result<Found>> {
        let (store, id) = (self.ctx.store.clone(), id.to_string());
        let names = Names::new(self.ctx.http.clone());
        task(&self.runtime, async move {
            let dir = tokio::task::spawn_blocking(move || {
                listed_dir(&store, &id).ok_or(Error::UnknownServer(id))
            });
            let dir = dir.await.unwrap_or_else(|_| Err(broke_off()))?;
            names.anew(&dir, &who).await
        })
    }

    fn state(&self, id: &str) -> watch::Receiver<RunSnapshot> {
        self.supervisor.state(id)
    }

    fn overview(&self, id: &str) -> Fut<watch::Receiver<Overview>> {
        let (supervisor, id) = (self.supervisor.clone(), id.to_string());
        let closed = || watch::channel(Overview::default()).1;
        blocking(&self.runtime, closed, move || supervisor.overview(&id))
    }

    // On the thread that draws: its locks are only ever held for a moment.
    fn sees(&self, id: Option<&str>) {
        self.supervisor.look_at(id);
    }

    // As `sees`.
    fn sees_room(&self, id: Option<&str>) {
        self.supervisor.look_at_room(id);
    }

    // On the thread that draws: its lock is only ever held for the push of a
    // line, and the copy under it is a bounded one.
    fn console(&self, id: &str) -> (Vec<ConsoleLine>, broadcast::Receiver<ConsoleLine>) {
        self.supervisor.console(id)
    }

    fn world(&self, id: &str) -> Option<String> {
        self.supervisor.world(id)
    }

    fn recount(&self, id: &str) {
        self.supervisor.recount(id);
    }

    fn start(&self, id: &str, ignore_low_memory: bool) -> Fut<Result<(), StartError>> {
        let (joined, id) = (self.joined.clone(), id.to_string());
        let of = id.clone();
        self.start_of(&of, async move {
            joined.start_when_free(&id, ignore_low_memory).await
        })
    }

    fn restart(&self, id: &str, run: Option<u64>) -> Fut<Result<(), StartError>> {
        let (joined, id) = (self.joined.clone(), id.to_string());
        let of = id.clone();
        self.start_of(&of, async move { joined.restart(&id, run).await })
    }

    fn start_agreeing(&self, id: &str, ignore_low_memory: bool) -> Fut<Result<(), StartError>> {
        let (joined, id) = (self.joined.clone(), id.to_string());
        let (store, of) = (self.ctx.store.clone(), id.clone());
        self.start_of(&of, async move {
            joined.until_ready().await;
            joined.takes_starts()?;
            // The yes is written into a folder that nothing else changes, as the
            // start itself waits for that.
            let mut again = Again::new();
            loop {
                joined.backups.until_free(&id).await;
                let (store, accepting) = (store.clone(), id.clone());
                let accepted = tokio::task::spawn_blocking(move || store.accept_eula(&accepting));
                match accepted.await.map_err(|_| broke_off())? {
                    Err(Error::Changing(_)) if again.after_changing(joined.backups.busy(&id)) => {}
                    accepted => break accepted?,
                }
            }
            joined.start_when_free(&id, ignore_low_memory).await
        })
    }

    fn stop(&self, id: &str) -> Fut<Result<()>> {
        self.joined.gives_up_starts(id, true);
        let (joined, id) = (self.joined.clone(), id.to_string());
        task(
            &self.runtime,
            async move { joined.stop_for_good(&id).await },
        )
    }

    fn kill_stopping(&self, id: &str, since: SystemTime) -> Fut<Result<()>> {
        let (supervisor, id) = (self.supervisor.clone(), id.to_string());
        result(&self.runtime, move || supervisor.kill_stopping(&id, since))
    }

    fn send(&self, id: &str, run: Option<u64>, command: &str) -> Fut<Result<()>> {
        let supervisor = self.supervisor.clone();
        let (id, command) = (id.to_string(), command.to_string());
        result(&self.runtime, move || match run {
            Some(run) => supervisor.send_to(&id, run, &command),
            None => Err(Error::NotRunning(id)),
        })
    }

    fn end_waits(&self, ends: bool) {
        self.joined.backups.end_waits(ends);
    }

    fn take_starts(&self, takes: bool) {
        self.end_waits(!takes);
        *locked(&self.joined.closing) = !takes;
        if takes {
            *locked(&self.joined.games_held) = false;
        }
        self.settle_games();
        if !takes {
            for starts in self.joined.stops().values() {
                starts.send_modify(|_| ());
            }
        }
    }

    fn starting(&self) -> HashSet<String> {
        locked(&self.joined.starting).keys().cloned().collect()
    }

    fn end_starts_unless(&self, in_the_way: &mut dyn FnMut() -> bool) -> bool {
        // No game begins either from before the look.
        self.let_games_in(false);
        let ends = {
            // Held while it is looked: a start that comes meanwhile waits for
            // the answer, and one that waits for its turn hears of nothing.
            let mut closing = locked(&self.joined.closing);
            let ends = !in_the_way();
            *closing |= ends;
            ends
        };
        self.let_games_in(true);
        if ends {
            self.take_starts(false);
        }
        ends
    }

    fn stop_all(&self, limit: Duration) -> Fut<()> {
        // First of all no start is taken any more, whoever asks for it: one
        // that is asked for from now on sees this, and one that is under way
        // hears of the stop.
        *locked(&self.joined.session) = true;
        self.settle_games();
        for starts in self.joined.stops().values() {
            starts.send_modify(|count| *count += 1);
        }
        let (supervisor, joined) = (self.supervisor.clone(), self.joined.clone());
        let began = std::time::Instant::now();
        let task = self.runtime.spawn(async move {
            let mut stopping = std::pin::pin!(supervisor.stop_all());
            // Windows may have gone on meanwhile, and a server may have been
            // started since: then nothing is stopped. Every server is told to
            // stop before the end can be called off, so none that is started
            // after that is among them.
            let (running, told) = {
                let still_ends = locked(&joined.session);
                if !*still_ends {
                    return;
                }
                #[cfg(test)]
                joined.stops_begun.fetch_add(1, Ordering::SeqCst);
                let running = supervisor.running();
                let mut context = std::task::Context::from_waker(std::task::Waker::noop());
                (running, stopping.as_mut().poll(&mut context))
            };
            // Beside it: a disk that hangs does not keep a server from saving its
            // world. Whoever sees one end from now on passes over its backup.
            let leaving = joined.clone();
            let noted = async {
                let left = tokio::task::spawn_blocking(move || leaving.leave_note(running));
                if left.await.is_err() {
                    tracing::warn!("the servers to back up were not noted");
                }
                joined.until_noted().await;
            };
            let stopped = async {
                if told.is_pending() {
                    stopping.await;
                }
                // One that ended just before is noted by whoever sees to its end.
                joined.until_all_seen_to().await;
                joined.until_noted().await;
            };
            let all = async { tokio::join!(noted, stopped) };
            let left = limit.saturating_sub(began.elapsed());
            if tokio::time::timeout(left, all).await.is_err() {
                tracing::warn!("some servers have not stopped yet, or are not noted");
            }
        });
        Box::pin(async move {
            let _ = task.await;
        })
    }

    fn session_goes_on(&self) {
        let ended = std::mem::take(&mut *locked(&self.joined.session));
        self.settle_games();
        if ended {
            let joined = self.joined.clone();
            let in_hand = InHand::of(&joined);
            self.runtime.spawn(async move {
                joined.back_up_noted().await;
                drop(in_hand);
            });
        }
    }

    fn settled(&self, id: &str) -> Fut<()> {
        let (joined, id) = (self.joined.clone(), id.to_string());
        let seen_to = self.runtime.spawn(async move {
            let last = joined.state_of(&id).borrow().last_run;
            if let Some(run) = last {
                joined.until_seen_to(&id, run).await;
            }
        });
        Box::pin(async move {
            let _ = seen_to.await;
        })
    }

    fn versions(&self, kind: ServerKind, loader: Option<ArclightLoader>) -> Cached<GameVersion> {
        self.ctx.catalog.versions(kind, loader)
    }

    fn builds(
        &self,
        kind: ServerKind,
        loader: Option<ArclightLoader>,
        game: &str,
    ) -> Option<Cached<Build>> {
        self.ctx.catalog.builds(kind, loader, game)
    }

    fn catalog_changed(&self) -> watch::Receiver<u64> {
        self.ctx.catalog.changed()
    }

    fn refresh_builds(
        &self,
        kind: ServerKind,
        loader: Option<ArclightLoader>,
        game: &str,
    ) -> Fut<Result<()>> {
        let (catalog, game) = (self.ctx.catalog.clone(), game.to_string());
        task(&self.runtime, async move {
            catalog.refresh_builds(kind, loader, &game).await
        })
    }

    fn refresh_catalog(&self) {
        let catalog = self.ctx.catalog.clone();
        self.runtime.spawn(async move {
            loop {
                catalog.refresh_all().await;
                tokio::time::sleep(CATALOG_INTERVAL).await;
            }
        });
    }

    fn inspect_folder(&self, dir: PathBuf) -> Fut<Result<(Seen, Folder)>> {
        let (paths, store) = (self.ctx.paths.clone(), self.ctx.store.clone());
        result(&self.runtime, move || import::inspect(&paths, &store, &dir))
    }

    fn relist(&self, dir: PathBuf, seen: Seen) -> Fut<Result<Server>> {
        let (store, files) = (self.ctx.store.clone(), self.files.clone());
        result(&self.runtime, move || {
            let listed = store.relist(&dir, &seen);
            if let Ok(server) = &listed {
                open_anew(&files, &server.config.id);
            }
            listed
        })
    }

    fn import(&self, request: ImportRequest) -> u64 {
        let _runtime = self.runtime.enter();
        self.ctx.jobs.start_import(self.ctx.clone(), request)
    }

    fn install(&self, request: InstallRequest) -> u64 {
        let _runtime = self.runtime.enter();
        self.ctx.jobs.start_install(self.ctx.clone(), request)
    }

    fn jobs(&self) -> watch::Receiver<Vec<JobView>> {
        self.ctx.jobs.watch()
    }

    fn job_output(&self, id: u64) -> Vec<String> {
        self.ctx.jobs.output(id)
    }

    fn cancel_job(&self, id: u64) {
        self.ctx.jobs.cancel(id);
    }

    fn retry_job(&self, id: u64) -> Option<u64> {
        let _runtime = self.runtime.enter();
        self.ctx.jobs.retry(id)
    }

    fn clear_finished_jobs(&self) {
        self.ctx.jobs.clear_finished();
    }

    fn copy_server(&self, request: CopyRequest) -> u64 {
        let _runtime = self.runtime.enter();
        let backups = self.joined.backups.clone();
        self.ctx.jobs.start_copy(self.ctx.clone(), backups, request)
    }

    fn copy_sizes(&self, id: &str) -> Fut<Result<CopySizes>> {
        let (ctx, id) = (self.ctx.clone(), id.to_string());
        task(&self.runtime, async move { copy_sizes(&ctx, &id).await })
    }

    fn config_files(&self, id: &str) -> Fut<Vec<ConfigFile>> {
        let (store, id) = (self.ctx.store.clone(), id.to_string());
        blocking(&self.runtime, Vec::new, move || {
            store
                .with_server(&id, |server| {
                    Ok(config::discover(&server.dir, server.config.kind))
                })
                .unwrap_or_default()
        })
    }

    fn config_links(&self, id: &str) -> Fut<bool> {
        let (store, id) = (self.ctx.store.clone(), id.to_string());
        blocking(
            &self.runtime,
            || false,
            move || {
                store
                    .with_server(&id, |server| {
                        Ok(config::has_links(&server.dir, server.config.kind))
                    })
                    .unwrap_or_default()
            },
        )
    }

    fn read_config(&self, id: &str, file: &ConfigFile) -> Fut<Result<Document>> {
        let file = file.clone();
        self.config(id, false, move |dir| config::read(dir, &file))
    }

    fn save_config(
        &self,
        id: &str,
        file: &ConfigFile,
        changes: Vec<Change>,
    ) -> Fut<Result<Document>> {
        let file = file.clone();
        let (supervisor, id) = (self.supervisor.clone(), id.to_string());
        result(&self.runtime, move || {
            supervisor.save_config(&id, &file, &changes)
        })
    }

    fn save_config_raw(
        &self,
        id: &str,
        file: &ConfigFile,
        original: String,
        edited: String,
    ) -> Fut<Result<Document>> {
        let file = file.clone();
        let (supervisor, id) = (self.supervisor.clone(), id.to_string());
        result(&self.runtime, move || {
            supervisor.save_config_raw(&id, &file, &original, &edited)
        })
    }

    fn files(&self, id: &str) -> Arc<dyn FilesApi> {
        let mut files = self.files.lock().unwrap_or_else(PoisonError::into_inner);
        let files = files.entry(id.to_string()).or_insert_with(|| {
            Arc::new(CoreFiles {
                id: id.to_string(),
                store: self.ctx.store.clone(),
                supervisor: self.supervisor.clone(),
                runtime: self.runtime.clone(),
                anew: Arc::default(),
                open: Arc::default(),
                turn: Arc::default(),
            })
        });
        files.clone()
    }

    fn update(&self, id: &str, changes: ServerChanges) -> Fut<Result<()>> {
        let (store, id) = (self.ctx.store.clone(), id.to_string());
        result(&self.runtime, move || {
            store.change(&id, |config| changes.apply(config))
        })
    }

    fn forget(&self, id: &str) -> Fut<Result<()>> {
        let (store, id) = (self.ctx.store.clone(), id.to_string());
        let (files, backups) = (self.files.clone(), self.joined.backups.clone());
        let (contents, link) = (self.ctx.contents.clone(), self.link.clone());
        let supervisor = self.supervisor.clone();
        result(&self.runtime, move || {
            left_by_backups(&backups, &id)?;
            supervisor.removing(&id, || store.forget(&id))?;
            open_anew(&files, &id);
            link.forget_server(&id);
            // Its folder stays, and may be added again.
            contents.unlist(&id);
            Ok(())
        })
    }

    fn trash(&self, id: &str) -> Fut<Result<()>> {
        let (store, id) = (self.ctx.store.clone(), id.to_string());
        let (files, backups) = (self.files.clone(), self.joined.backups.clone());
        let (contents, link) = (self.ctx.contents.clone(), self.link.clone());
        let supervisor = self.supervisor.clone();
        result(&self.runtime, move || {
            left_by_backups(&backups, &id)?;
            supervisor.removing(&id, || store.trash(&id))?;
            open_anew(&files, &id);
            link.forget_server(&id);
            contents.forget(&id);
            Ok(())
        })
    }

    fn probe_java(&self, exe: PathBuf) -> Fut<Result<u32>> {
        task(&self.runtime, async move { java::probe(&exe).await })
    }

    fn installed_java(&self, vendor: JavaVendor, major: u32) -> Fut<Option<JavaHome>> {
        let java = self.ctx.java.clone();
        blocking(
            &self.runtime,
            || None,
            move || java.find(vendor, major, JavaNeed::Run),
        )
    }

    fn open_logs(&self) -> Fut<std::result::Result<(), OpenError>> {
        let logs = self.ctx.paths.logs.clone();
        blocking(
            &self.runtime,
            || Err(OpenError::Failed),
            move || open::open(&logs, &Place::Folder(RelPath::root())),
        )
    }

    fn open_notices(&self) -> Fut<std::result::Result<(), OpenError>> {
        let paths = self.ctx.paths.clone();
        blocking(
            &self.runtime,
            || Err(OpenError::Failed),
            move || notices::show(&paths),
        )
    }

    fn memory_total(&self) -> Fut<u32> {
        blocking(&self.runtime, || 0, win::memory_mb)
    }

    fn check_parent(&self, dir: PathBuf) -> Fut<ParentFolder> {
        let unknown = || ParentFolder {
            writable: false,
            one_drive: false,
            own: false,
            rights: Need::Nothing,
        };
        let one_drives = ["OneDrive", "OneDriveConsumer", "OneDriveCommercial"]
            .into_iter()
            .filter_map(std::env::var_os)
            .map(PathBuf::from)
            .collect::<Vec<_>>();
        let (store, paths) = (self.ctx.store.clone(), self.ctx.paths.clone());
        blocking(&self.runtime, unknown, move || {
            let own = matches!(store.check_parent(&dir), Err(Error::OwnFolder(_)));
            let looked = look_at_parent(&dir, &one_drives);
            // Only what cannot be written to is asked about.
            let rights = match own || looked.writable {
                true => Need::Nothing,
                false => match rights::check(&paths, &dir, Use::Servers) {
                    Err(Error::NeedsRights { .. }) => Need::Rights,
                    Err(Error::NoRights(why)) => Need::Never(why),
                    _ => Need::Nothing,
                },
            };
            ParentFolder {
                own,
                rights,
                ..looked
            }
        })
    }

    fn address(&self, id: &str) -> Fut<std::result::Result<String, NoAddress>> {
        let (supervisor, reach) = (self.supervisor.clone(), self.ctx.reach.clone());
        let id = id.to_string();
        blocking(
            &self.runtime,
            || Err(NoAddress::Unknown),
            move || match supervisor.listening(&id) {
                Ok((0, _)) => Err(NoAddress::RandomPort),
                Ok((port, ip)) => match join_address(port, ip) {
                    Err(NoAddress::OnlyThisPc) => Err(NoAddress::OnlyThisPc),
                    // What was found to work from outside goes before.
                    at_home => {
                        let kept = reach.get(&id).newest();
                        kept.confirmed(port, lan_ip()).map_or(at_home, Ok)
                    }
                },
                Err(_) => Err(NoAddress::Unknown),
            },
        )
    }

    fn open(&self, id: &str, place: Place) -> Fut<std::result::Result<(), OpenError>> {
        let (store, id) = (self.ctx.store.clone(), id.to_string());
        blocking(
            &self.runtime,
            || Err(OpenError::Failed),
            move || {
                // A server that cannot be read can still be shown.
                let dir = listed_dir(&store, &id).ok_or(OpenError::Gone)?;
                open::open(&dir, &place)
            },
        )
    }

    fn clean_leftovers(&self) -> Fut<()> {
        let paths = self.ctx.paths.clone();
        let tidied = blocking(
            &self.runtime,
            || (),
            move || {
                if let Ok(places) = own_places() {
                    places.clean_new();
                    installed::note_version(places.exe(), Version::own());
                }
                clean_leftovers(&paths);
                places::clean(&paths);
            },
        );
        let (cores, runtime) = (self.ctx.cores.clone(), self.runtime.clone());
        let (contents, backups) = (self.ctx.contents.clone(), self.joined.backups.clone());
        Box::pin(async move {
            tidied.await;
            // After that, and waited for by nobody: it can be much to delete.
            expire_cores(&runtime, cores);
            runtime.spawn_blocking(move || {
                contents.expire();
                contents.expire_packs(&backups);
            });
        })
    }

    fn orphans(&self) -> Fut<Vec<Orphan>> {
        let supervisor = self.supervisor.clone();
        blocking(&self.runtime, Vec::new, move || supervisor.orphans())
    }

    fn kill_orphan(&self, orphan: &Orphan) -> Fut<Result<()>> {
        let (supervisor, orphan) = (self.supervisor.clone(), orphan.clone());
        result(&self.runtime, move || supervisor.kill_orphan(&orphan))
    }

    fn look_for_update(&self) -> Fut<Result<Option<Release>>> {
        let (feed, http) = (self.feed.clone(), self.ctx.http.clone());
        task(&self.runtime, async move {
            feed.look(&http, Version::own()).await
        })
    }

    fn fetch_update(&self, release: &Release) -> (watch::Receiver<u64>, Fut<Result<()>>) {
        let cancel = CancellationToken::new();
        let before = std::mem::replace(&mut *self.fetching(), cancel.clone());
        before.cancel();
        let (done, hears) = watch::channel(0);
        let (feed, http) = (self.feed.clone(), self.ctx.http.clone());
        let release = release.clone();
        let fetched = task(&self.runtime, async move {
            let places = own_places()?;
            let on = move |bytes, _| {
                done.send_replace(bytes);
            };
            feed.fetch(&http, &release, &places, &on, &cancel).await
        });
        (hears, fetched)
    }

    fn cancel_update(&self) {
        self.fetching().cancel();
    }

    fn arm_update(&self, release: &Release) {
        let armed = own_places().map(|places| {
            After::Exchange(Exchange {
                places,
                release: release.clone(),
            })
        });
        self.arm(armed.ok());
    }

    fn kept_in(&self) -> Fut<[KeptIn; 2]> {
        let paths = self.ctx.paths.clone();
        blocking(&self.runtime, Default::default, move || {
            [Kind::Java, Kind::Cache].map(|kind| KeptIn {
                chosen: paths.chosen(kind).map(Path::to_path_buf),
                wrong: paths.kind_present(kind).err().map(|error| explain(&error)),
            })
        })
    }

    fn move_place(&self, kind: Kind, to: PathBuf) -> Fut<Result<()>> {
        let (paths, catalog) = (self.ctx.paths.clone(), self.ctx.catalog.clone());
        let schedules = self.schedules.clone();
        let moves = move || {
            let present = Spots::present(&paths);
            let mut wanted = present.clone();
            match kind {
                Kind::Java => wanted.java.clone_from(&to),
                Kind::Cache => wanted.cache.clone_from(&to),
            }
            places::check(&paths, &present, &wanted)?;
            catalog.keep_on_disk(false);
            places::change(&paths, kind, &to).inspect_err(|_| catalog.keep_on_disk(true))
        };
        let state = self.ctx.paths.state.clone();
        result(&self.runtime, move || {
            // The app is started again after it, which would stop a server that one
            // has started. What is due meanwhile begins then.
            if !schedules.hold(&state.join(HELD_FILE))? {
                return Err(Error::ScheduleGoesOn);
            }
            moves().inspect_err(|_| schedules.go_on())
        })
    }

    fn arm_restart(&self) {
        self.arm(Some(After::Restart));
    }

    // Schedules

    fn plans(&self, id: &str) -> Fut<Result<Plans>> {
        let (plans, id) = (self.ctx.plans.clone(), id.to_string());
        let looks_ahead = self.looks_ahead();
        result(&self.runtime, move || {
            let read = plans.get(&id);
            // When they are due is shown beside them.
            looks_ahead();
            read
        })
    }

    fn change_schedules(&self, id: &str, change: ScheduleChange) -> Fut<Result<Plans>> {
        let (plans, id) = (self.ctx.plans.clone(), id.to_string());
        let looks_ahead = self.looks_ahead();
        result(&self.runtime, move || {
            let changed = plans.change(&id, |plans| apply_schedule_change(plans, change));
            looks_ahead();
            changed
        })
    }

    fn schedule_next(&self, id: &str) -> HashMap<String, SystemTime> {
        self.look_again_by_another_clock();
        let known = locked(&self.outlook.known);
        let known = known.as_ref();
        known
            .and_then(|known| known.due.get(id).cloned())
            .unwrap_or_default()
    }

    fn run_schedule(&self, id: &str, schedule: &str) -> Fut<Result<()>> {
        let schedules = self.schedules.clone();
        let (id, schedule) = (id.to_string(), schedule.to_string());
        result(&self.runtime, move || schedules.run_now(&id, &schedule))
    }

    fn stop_schedule(&self, id: &str, schedule: &str) {
        let schedules = self.schedules.clone();
        let (id, schedule) = (id.to_string(), schedule.to_string());
        // It asks for the list of servers, which can take a moment.
        self.runtime
            .spawn_blocking(move || schedules.stop(&id, &schedule));
    }

    fn running_schedules(&self) -> watch::Receiver<Vec<Running>> {
        self.schedules.running()
    }

    fn schedules_told(&self) -> broadcast::Receiver<Told> {
        self.schedules.told()
    }

    fn schedule_due(&self, within: Duration) -> bool {
        // By another clock any can be, until it is looked again.
        self.look_again_by_another_clock() || self.outlook.is_due(SystemTime::now() + within)
    }

    fn schedule_due_now(&self, within: Duration) -> Fut<bool> {
        let (schedules, outlook) = (self.schedules.clone(), self.outlook.clone());
        let since = outlook.looks.load(Ordering::SeqCst);
        let asked = self.runtime.spawn_blocking(move || {
            look_ahead_now(&schedules, &outlook, Some(since));
            outlook.is_due(SystemTime::now() + within)
        });
        // Rather wait than miss one.
        Box::pin(async move { asked.await.unwrap_or(true) })
    }

    fn is_reviving(&self) -> bool {
        self.schedules.is_reviving()
    }

    fn schedules_keep_app(&self) -> bool {
        // Until it is known, the app stays rather than miss a schedule.
        let known = locked(&self.outlook.known);
        let Some(keepers) = known.as_ref().map(|known| known.keepers.clone()) else {
            return true;
        };
        drop(known);
        // What runs is asked now: it can be another since that was looked at.
        !self.schedules.running().borrow().is_empty()
            || keepers.keep_app(|id| self.joined.state_of(id))
    }

    // Backups

    fn recovered(&self) -> Fut<Vec<(String, Result<Vec<String>>)>> {
        let joined = self.joined.clone();
        let told = self.runtime.spawn(async move {
            joined.until_ready().await;
            std::mem::take(&mut *locked(&joined.recovered))
        });
        Box::pin(async move { told.await.unwrap_or_default() })
    }

    fn core_changes_recovered(&self) -> Fut<Vec<(String, Result<Vec<String>>)>> {
        let joined = self.joined.clone();
        let told = self.runtime.spawn(async move {
            joined.until_ready().await;
            std::mem::take(&mut *locked(&joined.core_recovered))
        });
        Box::pin(async move { told.await.unwrap_or_default() })
    }

    fn maybe_not_saving(&self) -> Fut<Vec<String>> {
        let backups = self.joined.backups.clone();
        blocking(&self.runtime, Vec::new, move || backups.maybe_not_saving())
    }

    fn restore_unfinished(&self, id: &str) -> Fut<bool> {
        let (backups, id) = (self.joined.backups.clone(), id.to_string());
        // What cannot be looked at may be half done.
        blocking(
            &self.runtime,
            || true,
            move || backups.restore_unfinished(&id),
        )
    }

    fn backups(&self, id: &str) -> Fut<Result<backup::Overview>> {
        let id = id.to_string();
        self.with_backups(move |backups| async move { backups.overview(&id).await })
    }

    fn backup_jobs(&self) -> watch::Receiver<Vec<BackupJob>> {
        self.joined.backups.jobs()
    }

    fn take_failed_backups(&self) -> Vec<BackupJob> {
        self.joined.backups.take_failed()
    }

    fn take_content_left(&self) -> Vec<(String, Vec<Left>)> {
        std::mem::take(&mut *locked(&self.joined.content_left))
    }

    fn contents(&self, id: &str, kind: content::Kind) -> Fut<Result<Vec<Item>>> {
        let (contents, id) = (self.ctx.contents.clone(), id.to_string());
        task(&self.runtime, async move { contents.list(&id, kind).await })
    }

    fn look_for_content_updates(&self, id: &str) -> Fut<Result<()>> {
        let (contents, id) = (self.ctx.contents.clone(), id.to_string());
        task(&self.runtime, async move {
            contents.look_for_updates(&id).await
        })
    }

    fn content_updates(&self, id: &str) -> usize {
        self.ctx.contents.updates(id)
    }

    fn content_changed(&self) -> watch::Receiver<u64> {
        self.ctx.contents.changed()
    }

    fn content_waiting(&self, id: &str) -> Fut<usize> {
        let (contents, id) = (self.ctx.contents.clone(), id.to_string());
        blocking(&self.runtime, || 0, move || contents.waiting(&id))
    }

    fn content_waits(&self, id: &str) -> Fut<(usize, Option<ChangeId>)> {
        let (contents, id) = (self.ctx.contents.clone(), id.to_string());
        let none = || (0, None);
        blocking(&self.runtime, none, move || contents.waiting_as(&id))
    }

    fn search_content(&self, query: modrinth::Query) -> Fut<Result<modrinth::Page>> {
        let contents = self.ctx.contents.clone();
        task(&self.runtime, async move { contents.search(&query).await })
    }

    fn content_projects(&self, id: &str, kind: content::Kind) -> Fut<Result<HashSet<String>>> {
        let (contents, id) = (self.ctx.contents.clone(), id.to_string());
        task(
            &self.runtime,
            async move { contents.projects(&id, kind).await },
        )
    }

    fn content_versions(&self, id: &str, item: ItemId) -> Fut<Result<Vec<modrinth::Version>>> {
        let (contents, id) = (self.ctx.contents.clone(), id.to_string());
        task(
            &self.runtime,
            async move { contents.versions(&id, &item).await },
        )
    }

    fn modpack_versions(&self, project: &str) -> Fut<Result<Vec<modrinth::Version>>> {
        let (contents, project) = (self.ctx.contents.clone(), project.to_string());
        task(&self.runtime, async move {
            contents.modpack_versions(&project).await
        })
    }

    fn look_at_pack(&self, source: Source) -> Fut<Result<PackRead>> {
        let contents = self.ctx.contents.clone();
        let cancel = CancellationToken::new();
        let stop = cancel.clone();
        let looking = self
            .runtime
            .spawn(async move { contents.look_at_pack(&source, &stop).await });
        // What it downloads goes on in another task, which the token ends.
        let looking = (AbortOnDrop(looking), cancel.drop_guard());
        Box::pin(async move {
            let (mut looking, _stop) = looking;
            let done = (&mut looking.0).await;
            done.unwrap_or_else(|_| Err(broke_off()))
        })
    }

    fn make_pack(&self, request: PackRequest) -> u64 {
        let _runtime = self.runtime.enter();
        self.ctx.jobs.start_pack(self.ctx.clone(), request)
    }

    fn pack_about(&self, id: &str) -> Fut<Option<PackAbout>> {
        let (ctx, id) = (self.ctx.clone(), id.to_string());
        blocking(&self.runtime, || None, move || pack_about(&ctx, &id))
    }

    fn newer_pack(&self, id: &str) -> Fut<Result<Option<modrinth::Version>>> {
        let (backups, id) = (self.joined.backups.clone(), id.to_string());
        task(&self.runtime, async move { backups.newer_pack(&id).await })
    }

    fn can_update_pack(&self, id: &str, to: Source, gives_up: Option<ChangeId>) -> Fut<CanUpdate> {
        let (backups, id) = (self.joined.backups.clone(), id.to_string());
        let asked = self
            .runtime
            .spawn(async move { backups.can_update_pack(&id, &to, gives_up.as_ref()).await });
        // Given up with whoever waits for it: the pack's file is not had for
        // nobody.
        struct Asked(tokio::task::AbortHandle);
        impl Drop for Asked {
            fn drop(&mut self) {
                self.0.abort();
            }
        }
        let waited = Asked(asked.abort_handle());
        Box::pin(async move {
            let _waited = waited;
            asked.await.unwrap_or_else(|_| CanUpdate::No(broke_off()))
        })
    }

    fn update_pack(
        &self,
        id: &str,
        to: Source,
        agreed: Vec<Concern>,
        leave: Leave,
    ) -> Fut<Result<PackChanged>> {
        let (backups, id) = (self.joined.backups.clone(), id.to_string());
        task(&self.runtime, async move {
            backups.update_pack(&id, to, &agreed, leave).await
        })
    }

    fn pack_undo(&self, id: &str) -> Fut<Option<PackUndo>> {
        let (backups, id) = (self.joined.backups.clone(), id.to_string());
        blocking(&self.runtime, || None, move || backups.undo_of_pack(&id))
    }

    fn undo_pack(&self, id: &str, undo: PackUndo, leave: Leave) -> Fut<Result<()>> {
        let (backups, id) = (self.joined.backups.clone(), id.to_string());
        task(&self.runtime, async move {
            backups.undo_pack(&id, &undo, leave).await
        })
    }

    fn kept_files(&self, id: &str) -> Fut<Vec<String>> {
        let (ctx, id) = (self.ctx.clone(), id.to_string());
        blocking(&self.runtime, Vec::new, move || kept_settings(&ctx, &id))
    }

    fn forget_kept_files(&self, id: &str, asked: Vec<String>) -> Fut<Result<()>> {
        let (ctx, id) = (self.ctx.clone(), id.to_string());
        result(&self.runtime, move || {
            forget_kept_settings(&ctx, &id, &asked)
        })
    }

    fn read_kept(&self, id: &str, name: &str) -> Fut<Result<TextFile>> {
        let (ctx, id, name) = (self.ctx.clone(), id.to_string(), name.to_string());
        result(&self.runtime, move || read_kept(&ctx, &id, &name))
    }

    fn content_icon(&self, url: String) -> Fut<Result<Vec<u8>>> {
        let contents = self.ctx.contents.clone();
        let fetching = self.runtime.spawn(async move { contents.icon(&url).await });
        let fetching = AbortOnDrop(fetching);
        Box::pin(async move {
            let mut fetching = fetching;
            let done = (&mut fetching.0).await;
            done.unwrap_or_else(|_| Err(broke_off()))
        })
    }

    fn choose_content(
        &self,
        id: &str,
        kind: content::Kind,
        project: String,
        version: Option<String>,
    ) -> Fut<Result<Choice>> {
        let (contents, id) = (self.ctx.contents.clone(), id.to_string());
        task(&self.runtime, async move {
            let version = version.as_deref();
            contents.choose(&id, kind, &project, version).await
        })
    }

    fn choose_content_over(
        &self,
        id: &str,
        kind: content::Kind,
        item: ItemId,
        version: String,
    ) -> Fut<Result<Choice>> {
        let (contents, id) = (self.ctx.contents.clone(), id.to_string());
        task(&self.runtime, async move {
            contents.choose_over(&id, kind, &item, &version).await
        })
    }

    fn choose_updates(&self, id: &str, items: Vec<ItemId>) -> Fut<Result<Choice>> {
        let (contents, id) = (self.ctx.contents.clone(), id.to_string());
        task(&self.runtime, async move {
            contents.choose_updates(&id, &items).await
        })
    }

    fn change_content(&self, id: &str, edits: Vec<Edit>) -> Fut<Result<Done>> {
        let (contents, joined) = (self.ctx.contents.clone(), self.joined.clone());
        let id = id.to_string();
        task(&self.runtime, async move {
            // Not while a restore that was cut off is being put right.
            joined.until_ready().await;
            let on = Arc::new(|_, _| {});
            let cancel = CancellationToken::new();
            contents
                .change(&joined.backups, &id, edits, on, cancel)
                .await
        })
    }

    fn take_back_content(&self, id: &str, change: ChangeId) -> Fut<Result<content::Told>> {
        let (contents, joined) = (self.ctx.contents.clone(), self.joined.clone());
        let id = id.to_string();
        task(&self.runtime, async move {
            joined.until_ready().await;
            contents.take_back(&joined.backups, &id, change).await
        })
    }

    fn content_failed_after(&self, id: &str) -> Fut<Option<ChangeId>> {
        let (contents, id) = (self.ctx.contents.clone(), id.to_string());
        blocking(&self.runtime, || None, move || contents.failed_after(&id))
    }

    fn drop_content_waiting(&self, id: &str) -> Fut<Result<()>> {
        let (contents, joined) = (self.ctx.contents.clone(), self.joined.clone());
        let id = id.to_string();
        task(&self.runtime, async move {
            joined.until_ready().await;
            contents.drop_waiting(&joined.backups, &id).await
        })
    }

    fn content_settings(&self, id: &str, item: ItemId) -> Fut<Result<Option<Settings>>> {
        let (contents, id) = (self.ctx.contents.clone(), id.to_string());
        task(&self.runtime, async move {
            contents.settings_of(&id, &item).await
        })
    }

    fn is_folder(&self, path: PathBuf) -> Fut<bool> {
        blocking(&self.runtime, || false, move || path.is_dir())
    }

    fn look_at(
        &self,
        id: &str,
        own: Own,
        on: OnBytes,
        cancel: CancellationToken,
    ) -> Fut<Result<Looked>> {
        let (contents, id) = (self.ctx.contents.clone(), id.to_string());
        task(&self.runtime, async move {
            contents.look_at(&id, own, on, cancel).await
        })
    }

    fn watch_downloads(&self) -> watch::Receiver<Vec<WebFile>> {
        let (tell, told) = watch::channel(Vec::new());
        self.runtime
            .spawn(watch_folder(web_files::downloads_folder, tell));
        told
    }

    fn gone_files(&self, files: Vec<PathBuf>) -> Fut<Vec<PathBuf>> {
        blocking(&self.runtime, Vec::new, move || gone_of(files))
    }

    fn must_warn(&self, id: &str) -> Fut<bool> {
        let (contents, id) = (self.ctx.contents.clone(), id.to_string());
        blocking(&self.runtime, || true, move || contents.must_warn(&id))
    }

    fn warned(&self, id: &str) -> Fut<()> {
        let (contents, id) = (self.ctx.contents.clone(), id.to_string());
        blocking(&self.runtime, || (), move || contents.warned(&id))
    }

    fn worlds(&self, id: &str) -> Fut<Result<Vec<World>>> {
        let (store, id) = (self.ctx.store.clone(), id.to_string());
        result(&self.runtime, move || {
            let server = store.with_server(&id, |server| Ok(server.clone()))?;
            worlds::worlds(&server)
        })
    }

    fn world_size(&self, id: &str, world: World, cancel: CancellationToken) -> Fut<Result<u64>> {
        let (store, id) = (self.ctx.store.clone(), id.to_string());
        result(&self.runtime, move || {
            // Not under the store: a large world takes long to count.
            let server = store.with_server(&id, |server| Ok(server.clone()))?;
            worlds::world_size(&server, &world, &cancel)
        })
    }

    fn worlds_in(&self, source: PathBuf) -> Fut<Result<Vec<FoundWorld>>> {
        result(&self.runtime, move || worlds::worlds_in(&source))
    }

    fn put_world(
        &self,
        id: &str,
        source: PathBuf,
        at: String,
        on: OnBytes,
        cancel: CancellationToken,
    ) -> Fut<Result<PutWorld>> {
        // Not counted as work of the backups: the app waits for it by its own
        // list, which says what it is.
        let (id, joined) = (id.to_string(), self.joined.clone());
        task(&self.runtime, async move {
            joined.until_ready().await;
            let backups = &joined.backups;
            backups.put_world(&id, &source, &at, on, cancel).await
        })
    }

    fn use_world(&self, id: &str, name: &str, may_stop: MayStop) -> Fut<Result<()>> {
        let (id, name) = (id.to_string(), name.to_string());
        let joined = self.joined.clone();
        self.with_backups(move |backups| async move {
            // A start that is owed for a crash is called off, as when a backup
            // is put back: the world it would open is another by then.
            let held = async {};
            let changing = backups.use_world(&id, &name, may_stop);
            joined.calling_off_start(&id, held, changing).await
        })
    }

    fn trash_world(&self, id: &str, world: World) -> Fut<Result<()>> {
        let id = id.to_string();
        self.with_backups(move |backups| async move { backups.trash_world(&id, &world).await })
    }

    fn backups_changed(&self) -> watch::Receiver<u64> {
        self.joined.backups.changed()
    }

    fn backup_work(&self) -> watch::Receiver<usize> {
        self.joined.in_hand.subscribe()
    }

    fn back_up(&self, id: &str, note: String) -> Fut<Result<FullMade>> {
        let id = id.to_string();
        self.with_backups(move |backups| async move { backups.manual(&id, &note).await })
    }

    fn back_up_auto(&self, id: &str, cause: Cause) -> Fut<Result<Auto>> {
        let (id, joined) = (id.to_string(), self.joined.clone());
        self.with_backups(move |_| async move { joined.auto(&id, cause).await })
    }

    fn cancel_backup(&self, job: u64) {
        self.joined.backups.cancel(job);
    }

    fn delete_backup(&self, id: &str, tab: Tab, backup: &str) -> Fut<Result<()>> {
        let (id, backup) = (id.to_string(), backup.to_string());
        self.with_backups(move |backups| async move { backups.delete(&id, tab, &backup).await })
    }

    fn keep_backup(&self, id: &str, backup: &str, kept: bool) -> Fut<Result<()>> {
        let (id, backup) = (id.to_string(), backup.to_string());
        self.with_backups(move |backups| async move { backups.keep(&id, &backup, kept).await })
    }

    fn note_backup(&self, id: &str, backup: &str, note: String) -> Fut<Result<()>> {
        let (id, backup) = (id.to_string(), backup.to_string());
        self.with_backups(move |backups| async move { backups.set_note(&id, &backup, &note).await })
    }

    fn export_backup(&self, id: &str, backup: &str, to: PathBuf) -> Fut<Result<()>> {
        let (id, backup) = (id.to_string(), backup.to_string());
        self.with_backups(move |backups| async move { backups.export(&id, &backup, &to).await })
    }

    fn restore_backup(
        &self,
        id: &str,
        tab: Tab,
        backup: Chosen,
        what: What,
        leave: Leave,
    ) -> Fut<Result<()>> {
        let id = id.to_string();
        let joined = self.joined.clone();
        let restoring = Restoring::new(&joined, &id);
        self.with_backups(move |backups| async move {
            let restored = backups.restore(&id, tab, backup, what, leave).await;
            restoring.over(restored.is_ok());
            restored
        })
    }

    fn backup_plan_deletes(&self, id: &str, plan: BackupPlan) -> Fut<Result<Vec<Doomed>>> {
        let id = id.to_string();
        self.with_backups(
            move |backups| async move { backups.would_delete_which(&id, &plan).await },
        )
    }

    fn manual_would_exceed(&self, id: &str) -> Fut<Result<bool>> {
        let id = id.to_string();
        self.with_backups(move |backups| async move { backups.manual_would_exceed(&id).await })
    }

    fn set_backup_plan(&self, id: &str, plan: BackupPlan, take_along: bool) -> Fut<Result<()>> {
        let id = id.to_string();
        self.with_backups(
            move |backups| async move { backups.set_plan(&id, plan, take_along).await },
        )
    }

    fn show_backup(&self, id: &str, backup: &str) -> Fut<std::result::Result<(), OpenError>> {
        let (id, backup) = (id.to_string(), backup.to_string());
        self.open_of_backups(self.with_backups(move |backups| async move {
            let (dir, at) = backups.whole_place(&id, &backup).await?;
            Ok((dir, Place::Show(at)))
        }))
    }

    fn open_backup_folder(&self, id: &str) -> Fut<std::result::Result<(), OpenError>> {
        let id = id.to_string();
        self.open_of_backups(self.with_backups(move |backups| async move {
            let dir = backups.folder_place(&id).await?;
            Ok((dir, Place::Folder(RelPath::root())))
        }))
    }

    fn newer_game(&self, backup: &str, now: &str) -> Fut<bool> {
        let (backup, now) = (backup.to_string(), now.to_string());
        let catalog = self.ctx.catalog.clone();
        blocking(
            &self.runtime,
            || false,
            move || backup::is_newer(&backup, &now, &catalog),
        )
    }

    fn starts_with_windows(&self) -> Fut<Result<bool>> {
        result(&self.runtime, || {
            let exe = own_exe()?;
            autostart::is_on(autostart::RUN, &exe).map_err(of_windows)
        })
    }

    fn set_starts_with_windows(&self, on: bool) -> Fut<Result<()>> {
        result(&self.runtime, move || {
            let exe = own_exe()?;
            autostart::set(autostart::RUN, &exe, on).map_err(of_windows)
        })
    }

    // Layout

    fn layout(&self) -> Fut<Layout> {
        let (layout, store) = (self.ctx.layout.clone(), self.ctx.store.clone());
        blocking(&self.runtime, Layout::default, move || {
            let listed = store.ids();
            layout.get(&listed)
        })
    }

    fn change_layout(&self, change: LayoutChange) -> Fut<Result<Layout>> {
        let (layout, store) = (self.ctx.layout.clone(), self.ctx.store.clone());
        result(&self.runtime, move || {
            let listed = store.ids();
            layout.change(&listed, &change)
        })
    }

    fn total_backup_bytes(&self) -> Fut<Result<u64>> {
        self.with_backups(|backups| async move { Ok(backups.total_bytes().await) })
    }

    fn total_backup_deletes(&self, limit_gb: u32) -> Fut<Result<Vec<Doomed>>> {
        self.with_backups(move |backups| async move { backups.total_doomed(limit_gb).await })
    }

    // The core of a server

    fn can_change_core(&self, id: &str, wish: CoreWish) -> Fut<CanChange> {
        let id = id.to_string();
        let asked = self.with_backups(move |backups| async move {
            Ok(backups.can_change_core(&id, &wish).await)
        });
        Box::pin(async move { asked.await.unwrap_or_else(CanChange::No) })
    }

    fn refused_core_kinds(&self, id: &str) -> Fut<Vec<(ServerKind, Error)>> {
        let (store, catalog) = (self.ctx.store.clone(), self.ctx.catalog.clone());
        let (supervisor, id) = (self.supervisor.clone(), id.to_string());
        blocking(&self.runtime, Vec::new, move || {
            let refused = store.with_server(&id, |server| {
                // Of one that runs, the world it was started with.
                let running = supervisor.world(&id);
                let versions = catalog.versions(ServerKind::Vanilla, None).items;
                let from = server.config.kind;
                Ok(refused_kinds(&server.dir, running, from, &KINDS, &versions))
            });
            let refused = refused.unwrap_or_default().into_iter();
            refused
                .map(|(kind, why)| (kind, Error::CoreChangeRefused(why)))
                .collect()
        })
    }

    fn change_core(
        &self,
        id: &str,
        wish: CoreWish,
        seen: CoreSeen,
        may_stop: MayStop,
    ) -> Fut<Result<()>> {
        let id = id.to_string();
        let joined = self.joined.clone();
        self.with_backups(move |backups| async move {
            // Until the core is there nothing of the server is held, and a
            // start that is owed goes on.
            let held = past_fetching(&backups, &id);
            let changing = backups.change_core(&id, wish, seen, may_stop);
            joined.calling_off_start(&id, held, changing).await
        })
    }

    fn was_stopped_for_core(&self, id: &str) -> bool {
        self.joined.backups.was_stopped_for_core(id)
    }

    fn undo_of_core(&self, id: &str) -> Fut<Option<CoreUndo>> {
        let id = id.to_string();
        let asked = self.with_backups(move |backups| async move {
            // It reads the disk.
            let read = tokio::task::spawn_blocking(move || backups.undo_of_core(&id));
            read.await.map_err(|_| broke_off())
        });
        Box::pin(async move { asked.await.ok().flatten() })
    }

    fn undo_core(&self, id: &str, undo: CoreUndo, leave: Leave) -> Fut<Result<()>> {
        let id = id.to_string();
        let joined = self.joined.clone();
        self.with_backups(move |backups| async move {
            let undoing = backups.undo_core(&id, &undo, leave);
            joined
                .calling_off_start(&id, std::future::ready(()), undoing)
                .await
        })
    }

    fn kept_cores(&self) -> Fut<(usize, u64)> {
        let cores = self.ctx.cores.clone();
        blocking(&self.runtime, Default::default, move || cores.totals())
    }

    fn empty_cores(&self) -> Fut<Result<()>> {
        let cores = self.ctx.cores.clone();
        result(&self.runtime, move || cores.empty())
    }

    fn invite_link(&self) -> Fut<Result<String>> {
        let link = self.link.clone();
        task(&self.runtime, async move { link.invite().await })
    }

    fn renew_link(&self) -> Fut<Result<String>> {
        let link = self.link.clone();
        task(&self.runtime, async move { link.renew().await })
    }

    fn friends(&self) -> watch::Receiver<usize> {
        self.link.count()
    }

    fn cut_off_by_end(&self) -> HashSet<Who> {
        let mut all = HashSet::new();
        for id in self.ctx.store.ids() {
            let state = self.joined.state_of(&id).borrow().state.clone();
            let told = match state {
                RunState::Left { .. } => None,
                state if state.is_ours() => self.joined.players_told(&id),
                _ => continue,
            };
            match told {
                Some(players) => {
                    let unnamed = (players.online as usize).saturating_sub(players.names.len());
                    all.extend((0..unnamed).map(|ix| Who::Unnamed(id.clone(), ix)));
                    all.extend(players.names.iter().map(|name| Who::named(name)));
                }
                // Nobody else tells who is there.
                None => {
                    let friends = self.link.games().of(&id).into_iter();
                    all.extend(friends.map(|one| self.who_is(one)));
                }
            }
        }
        all
    }

    fn cut_off_by_new_link(&self) -> HashSet<Who> {
        // By their launchers, whatever the servers say of their players: it is the
        // connections that are cut.
        let friends = self.link.games().friends().into_iter();
        friends.map(Who::Friend).collect()
    }

    fn let_games_in(&self, may: bool) {
        *locked(&self.joined.games_held) = !may;
        self.settle_games();
    }

    fn asked(&self, id: &str) -> Fut<Vec<Unlisted>> {
        let (link, id) = (self.link.clone(), id.to_string());
        blocking(&self.runtime, Vec::new, move || link.asked(&id))
    }

    fn forget_asked(&self, id: &str, name: &str) -> Fut<Result<Option<WayBack>>> {
        let (link, id, name) = (self.link.clone(), id.to_string(), name.to_string());
        result(&self.runtime, move || {
            let gone = link.forget_asked(&id, &name)?;
            Ok(gone.map(WayBack::Asked))
        })
    }

    fn launcher_shown(&self) -> bool {
        RELEASED
    }

    fn shown_to_friends(&self) -> Fut<usize> {
        let ctx = self.ctx.clone();
        blocking(&self.runtime, || 0, move || chosen::shown_count(&ctx))
    }

    fn choices(&self, id: &str) -> Fut<Result<Choices>> {
        let (ctx, id) = (self.ctx.clone(), id.to_string());
        result(&self.runtime, move || chosen::choices(&ctx, &id))
    }

    fn sent_to_friends(&self, id: &str) -> Fut<Result<Sent>> {
        let (ctx, id) = (self.ctx.clone(), id.to_string());
        task(&self.runtime, chosen::sent(ctx, id))
    }

    fn show_to_friends(&self, id: &str, shown: bool) -> Fut<Result<()>> {
        let (ctx, link, id) = (self.ctx.clone(), self.link.clone(), id.to_string());
        result(&self.runtime, move || {
            let saved = Friends::open(&ctx.paths).show(&id, shown);
            link.shows_others();
            saved
        })
    }

    fn asks_for_friends(
        &self,
        id: &str,
        place: FilePlace,
        file: PathBuf,
    ) -> Fut<Result<Option<AskFirst>>> {
        let (contents, id) = (self.ctx.contents.clone(), id.to_string());
        task(&self.runtime, async move {
            contents.asks_for_friends(&id, place, file).await
        })
    }

    fn put_for_friends(&self, id: &str, place: FilePlace, file: PathBuf) -> Fut<Result<Put>> {
        let (ctx, id) = (self.ctx.clone(), id.to_string());
        result(&self.runtime, move || {
            chosen::put_file(&ctx, &id, place, file)
        })
    }

    fn put_found_for_friends(
        &self,
        id: &str,
        place: FilePlace,
        project: String,
        title: String,
    ) -> Fut<Result<Vec<Put>>> {
        let (ctx, id) = (self.ctx.clone(), id.to_string());
        task(
            &self.runtime,
            chosen::put_found(ctx, id, place, project, title),
        )
    }

    fn unput_for_friends(&self, id: &str, puts: Vec<Put>) -> Fut<Result<()>> {
        let (ctx, id) = (self.ctx.clone(), id.to_string());
        result(&self.runtime, move || chosen::take_back(&ctx, &id, puts))
    }

    fn take_from_friends(&self, id: &str, place: FilePlace, name: String) -> Fut<Result<Added>> {
        let (ctx, id) = (self.ctx.clone(), id.to_string());
        result(&self.runtime, move || {
            Friends::open(&ctx.paths).set_aside(&id, place, &name)
        })
    }

    fn give_back_to_friends(&self, id: &str, gone: Added) -> Fut<Result<()>> {
        let (ctx, id) = (self.ctx.clone(), id.to_string());
        result(&self.runtime, move || {
            Friends::open(&ctx.paths).put_back(&id, gone)
        })
    }

    fn friends_must(
        &self,
        id: &str,
        place: FilePlace,
        name: String,
        must: bool,
    ) -> Fut<Result<()>> {
        let (ctx, id) = (self.ctx.clone(), id.to_string());
        result(&self.runtime, move || {
            Friends::open(&ctx.paths).must(&id, place, &name, must)
        })
    }

    fn set_friends_defaults(&self, id: &str, defaults: Defaults) -> Fut<Result<()>> {
        let (ctx, id) = (self.ctx.clone(), id.to_string());
        result(&self.runtime, move || {
            Friends::open(&ctx.paths).set_defaults(&id, defaults)
        })
    }

    fn allow_proxies(&self, id: &str) -> Fut<Result<()>> {
        let (ctx, id) = (self.ctx.clone(), id.to_string());
        let supervisor = self.supervisor.clone();
        result(&self.runtime, move || {
            chosen::allow_proxies(&ctx, &supervisor, &id)
        })
    }

    fn link_trouble(&self) -> Fut<Option<Error>> {
        let link = self.link.clone();
        let trouble = self.runtime.spawn(async move { link.trouble().await });
        Box::pin(async move { trouble.await.ok().flatten() })
    }
}

impl Drop for CoreBackend {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
    }
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    // Nothing behind these is left half done by a panic.
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// When the schedules are due, kept for the thread that draws: asking the
/// schedules themselves can wait for the list of servers.
#[derive(Default)]
struct Outlook {
    /// `None` until it was looked at.
    known: Mutex<Option<Ahead>>,
    /// Held during a look, so that an earlier one does not take the place of a later.
    looking: Mutex<()>,
    /// How many looks are over.
    looks: AtomicU64,
    /// How often something was changed of what they look at, and how much of that the last
    /// look knew as it began.
    changes: AtomicU64,
    known_changes: AtomicU64,
    /// One is to come for the sake of the clock.
    waits: AtomicBool,
}

impl Outlook {
    fn is_due(&self, by: SystemTime) -> bool {
        let known = locked(&self.known);
        let mut due = known.iter().flat_map(|known| known.due.values());
        due.any(|of| of.values().any(|due| *due <= by))
    }
}

/// Looks anew, but for what another look has found meanwhile: `since` is how many were over
/// when this was asked for. That one has to be by the clock of now, and to have begun after
/// the last change.
fn look_ahead_now(schedules: &Schedules, outlook: &Outlook, since: Option<u64>) {
    let _one = locked(&outlook.looking);
    outlook.waits.store(false, Ordering::SeqCst);
    let is_later = since.is_none_or(|since| outlook.looks.load(Ordering::SeqCst) > since);
    let is_known = locked(&outlook.known)
        .as_ref()
        .is_some_and(|known| schedules.is_by_this_clock(known));
    let changes = outlook.changes.load(Ordering::SeqCst);
    let is_whole = outlook.known_changes.load(Ordering::SeqCst) == changes;
    if is_later && is_known && is_whole {
        return;
    }
    let now = schedules.ahead();
    *locked(&outlook.known) = Some(now);
    outlook.known_changes.store(changes, Ordering::SeqCst);
    outlook.looks.fetch_add(1, Ordering::SeqCst);
}

async fn look_ahead(schedules: &Arc<Schedules>, outlook: &Arc<Outlook>) {
    let (schedules, outlook) = (schedules.clone(), outlook.clone());
    let since = outlook.looks.load(Ordering::SeqCst);
    let looked =
        tokio::task::spawn_blocking(move || look_ahead_now(&schedules, &outlook, Some(since)));
    let _ = looked.await;
}

/// What `work` finds of the folders in which a backup was being put back, or
/// a core was being changed, when the app ended.
async fn recovered_by(
    work: impl FnOnce() -> Vec<(String, TakenBack, Result<Vec<String>>)> + Send + 'static,
) -> Vec<(String, TakenBack, Result<Vec<String>>)> {
    let recovered = tokio::task::spawn_blocking(work).await;
    // It broke off: which folders are not whole is not known. That is told, of
    // no server in particular.
    recovered.unwrap_or_else(|_| vec![(String::new(), TakenBack::Restore, Err(broke_off()))])
}

/// Something is done with the backups, or is about to be, as long as this is
/// there.
struct InHand(watch::Sender<usize>);

impl InHand {
    fn of(joined: &Joined) -> InHand {
        joined.in_hand.send_modify(|count| *count += 1);
        InHand(joined.in_hand.clone())
    }
}

impl Drop for InHand {
    fn drop(&mut self) {
        self.0.send_modify(|count| *count -= 1);
    }
}

/// A start of this server is under way as long as this is there.
struct StartingOne(Arc<Mutex<HashMap<String, usize>>>, String);

impl StartingOne {
    fn of(joined: &Joined, id: &str) -> StartingOne {
        *locked(&joined.starting).entry(id.to_string()).or_default() += 1;
        StartingOne(joined.starting.clone(), id.to_string())
    }
}

impl Drop for StartingOne {
    fn drop(&mut self) {
        let mut all = locked(&self.0);
        if let Some(count) = all.get_mut(&self.1) {
            *count -= 1;
            if *count == 0 {
                all.remove(&self.1);
            }
        }
    }
}

/// Whether what was refused because the folder of its server is being changed
/// is tried again.
struct Again(bool);

impl Again {
    fn new() -> Again {
        Again(true)
    }

    /// `busy`: a backup still has the folder, which is waited for.
    /// One that has just ended refused it in that moment: once more, and no
    /// more often.
    fn after_changing(&mut self, busy: bool) -> bool {
        busy || std::mem::take(&mut self.0)
    }
}

/// A server that stopped and is still to be backed up for that.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Owed {
    id: String,
    /// It ended in order. Otherwise its world may be half written, which the list
    /// of the backup then says.
    clean: bool,
}

/// The note of the servers to back up. What is on the disk is only read once: if it
/// cannot be written, this is what holds.
#[derive(Default)]
struct Noted {
    owed: Option<Vec<Owed>>,
    is_unwritten: bool,
}

/// The servers a note names, none if there is no note.
fn read_owed(file: &Path) -> Vec<Owed> {
    let noted = std::fs::read_to_string(file).unwrap_or_default();
    let lines = noted.lines().map(str::trim);
    lines
        .filter(|line| !line.is_empty())
        .map(|line| Owed {
            id: line.strip_suffix(UNCLEAN).unwrap_or(line).to_string(),
            clean: !line.ends_with(UNCLEAN),
        })
        .collect()
}

fn note_of(owed: &[Owed]) -> String {
    let line = |one: &Owed| match one.clean {
        true => one.id.clone(),
        false => format!("{}{UNCLEAN}", one.id),
    };
    owed.iter().map(line).collect::<Vec<_>>().join("\n")
}

/// A run that was ended to start its server again.
struct Restarted {
    run: u64,
    /// Too little memory was accepted for it.
    ignore_low_memory: bool,
    /// The start is still to come.
    starts_again: bool,
    /// It has ended and is to be backed up if that start does not come: whether it
    /// ended in order.
    owed: Option<bool>,
    /// The note names the server for this until the next run has begun.
    noted: bool,
}

/// The restores of a server that were asked for since its latest run began.
#[derive(Clone, Copy)]
struct Restores {
    run: u64,
    pending: usize,
    done: bool,
}

/// A restore that was asked for. Dropping it says that it is over.
struct Restoring {
    joined: Arc<Joined>,
    id: String,
    run: Option<u64>,
    done: bool,
}

impl Restoring {
    fn new(joined: &Arc<Joined>, id: &str) -> Restoring {
        let run = joined.state_of(id).borrow().last_run;
        if let Some(run) = run {
            joined.restored.send_modify(|all| {
                let none = Restores {
                    run,
                    pending: 0,
                    done: false,
                };
                let restores = all.entry(id.to_string()).or_insert(none);
                if restores.run != run {
                    *restores = none;
                }
                restores.pending += 1;
            });
        }
        Restoring {
            joined: joined.clone(),
            id: id.to_string(),
            run,
            done: false,
        }
    }

    fn over(mut self, done: bool) {
        self.done = done;
    }
}

impl Drop for Restoring {
    fn drop(&mut self) {
        self.joined.restored.send_modify(|all| {
            let restores = all.get_mut(&self.id);
            if let Some(restores) = restores.filter(|one| Some(one.run) == self.run) {
                restores.pending -= 1;
                restores.done |= self.done;
            }
        });
    }
}

/// A restart that goes on, with the run it noted as ending to be started again.
/// Dropping it ends it, whatever came of it.
struct Restarting<'a>(&'a Joined, &'a str, Option<u64>);

impl Drop for Restarting<'_> {
    fn drop(&mut self) {
        self.0.stays_off(self.1, self.2);
    }
}

/// The servers together with their backups: what the user and the schedules
/// both do to a server goes through here, so that a start waits for a backup, a
/// server that stops is backed up, and nothing begins before the folders are
/// whole.
struct Joined {
    me: Weak<Joined>,
    ctx: CoreCtx,
    supervisor: Arc<Supervisor>,
    backups: Arc<Backups>,
    runtime: Handle,
    /// Tells the starts under way of each server that it is to stop.
    stops: Mutex<HashMap<String, watch::Sender<u64>>>,
    /// Whether every folder in which a backup was being put back when the app
    /// ended was seen to.
    ready: watch::Sender<bool>,
    /// What came of that, until the window was told.
    recovered: Mutex<Vec<(String, Result<Vec<String>>)>>,
    /// The same of the servers that were getting another core.
    core_recovered: Mutex<Vec<(String, Result<Vec<String>>)>>,
    /// What was not changed of the contents of a server before a start of
    /// it, until the window was told.
    content_left: Mutex<Vec<(String, Vec<Left>)>>,
    /// The change of contents that was the last of a server when it was
    /// started, if it was not on since: a run that comes to be on says that
    /// of this one, and of no later one.
    content_last: Mutex<HashMap<String, ChangeId>>,
    /// The latest run of each server that was ended to start it again.
    restarted: Mutex<HashMap<String, Restarted>>,
    /// The restores of each server since its latest run began: once one is done, the
    /// server is not started for the end of that run.
    restored: watch::Sender<HashMap<String, Restores>>,
    /// The servers that were started here, each with the last of its runs whose
    /// end was seen to: it is backed up by then, if it was to be. Whoever sees to
    /// them has the only sender, so that no one waits for one that has ended.
    seen_to: Mutex<HashMap<String, watch::Receiver<Option<u64>>>>,
    /// The servers whose runs have the address looked at.
    looked_at: Mutex<HashSet<String>>,
    /// Windows is ending: no server is started any more, and there is no time
    /// to back up one that stops. Whoever acts on it holds it meanwhile, so
    /// that it is not called off between the look and the deed.
    session: Mutex<bool>,
    /// The app is about to end by itself: no server is started any more.
    closing: Mutex<bool>,
    /// It is looked whom the end of the app cuts off: no game begins meanwhile.
    games_held: Mutex<bool>,
    /// How many starts of each server are under way, from when each was asked for.
    starting: Arc<Mutex<HashMap<String, usize>>>,
    /// Whose turn it is to start each server: one start at a time looks at how
    /// the run before ended and takes the place of the next.
    turns: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// Held by whoever reads and writes the note of the servers to back up.
    noting: Mutex<Noted>,
    /// Those the note names whose backup failed since the app was started: the next
    /// start tries again, or any automatic backup that succeeds makes up for it.
    unmet: Mutex<HashSet<String>>,
    /// How much is done with the backups or was asked for and has not begun.
    in_hand: watch::Sender<usize>,
    /// Looks at the address as servers are started.
    lookout: Arc<Mutex<Arc<Lookout>>>,
    /// Those whose address outside waits to be looked at.
    starts: Arc<Starts>,
    /// What those looks found, for the window.
    address_news: broadcast::Sender<AddressNews>,
    /// What a test says of the state of a server, in place of what runs it.
    #[cfg(test)]
    stand_ins: Mutex<HashMap<String, watch::Receiver<RunSnapshot>>>,
    /// The number of a process that a test says runs a server.
    #[cfg(test)]
    processes: Mutex<HashMap<String, u32>>,
    /// Who a test says is on a server.
    #[cfg(test)]
    players: Mutex<HashMap<String, Players>>,
    /// Servers that are slow to be read, as long as a test holds what is here.
    #[cfg(test)]
    slow: Mutex<HashMap<String, Arc<Mutex<()>>>>,
    /// How often all servers were told to stop.
    #[cfg(test)]
    stops_begun: AtomicU64,
}

/// Removes, in the background, the kept cores that nothing has used for 30
/// days, those that are damaged, and what was left half made. One that is in
/// use stays. Once at the start of the app: otherwise every core stays until
/// the user empties the store.
fn expire_cores(runtime: &Handle, cores: Arc<Cores>) {
    runtime.spawn_blocking(move || cores.expire(SystemTime::now()));
}

/// Returns once a change of the core of this server has the new core and
/// waits for the server, or goes on with it.
async fn past_fetching(backups: &Backups, id: &str) {
    let holds = |job: &BackupJob| {
        job.server_id == id
            && job.work == backup::Work::Core
            && job.stage != backup::Stage::Fetching
            && matches!(job.state, mcsm_core::jobs::JobState::Active)
    };
    let mut jobs = backups.jobs();
    // The sender is of the backups, which whoever asks keeps.
    let _ = jobs.wait_for(|jobs| jobs.iter().any(holds)).await;
}

/// A server that is not to be removed while something is done with its backups,
/// or waits to be: that work would find its folder gone.
fn left_by_backups(backups: &Backups, id: &str) -> Result<()> {
    if backups.busy(id) {
        return Err(Error::Changing(id.to_string()));
    }
    Ok(())
}

impl Joined {
    /// Has `work` call off the start that is owed for a crash of the server,
    /// as putting a backup back does: from when `held` is over the start
    /// waits, and it is given up if the work is done. Work that fails, or
    /// that ends before `held` is over, has done nothing to the server, and
    /// the start goes on as without it.
    async fn calling_off_start<T>(
        self: &Arc<Self>,
        id: &str,
        held: impl Future<Output = ()>,
        work: impl Future<Output = Result<T>>,
    ) -> Result<T> {
        let (mut held, mut work) = (std::pin::pin!(held), std::pin::pin!(work));
        tokio::select! {
            biased;
            done = &mut work => return done,
            () = &mut held => {}
        }
        let restoring = Restoring::new(self, id);
        let done = work.await;
        restoring.over(done.is_ok());
        done
    }

    fn stops(&self) -> MutexGuard<'_, HashMap<String, watch::Sender<u64>>> {
        locked(&self.stops)
    }

    /// Hears of the stops that are asked of a server from now on.
    fn hears_stops(&self, id: &str) -> watch::Receiver<u64> {
        self.stops()
            .entry(id.to_string())
            .or_insert_with(|| watch::Sender::new(0))
            .subscribe()
    }

    /// Tells the starts of a server that have not got going that it is to stop. Those
    /// that were asked for before and are still to come only count it if it is to stay
    /// off.
    fn gives_up_starts(&self, id: &str, stays_off: bool) {
        if let Some(stops) = self.stops().get(id) {
            stops.send_modify(|count| *count += u64::from(stays_off));
        }
    }

    /// [`Supervisor::players_told`], or those that a test stands in.
    fn players_told(&self, id: &str) -> Option<Players> {
        #[cfg(test)]
        if let Some(players) = locked(&self.players).get(id) {
            return Some(players.clone());
        }
        self.supervisor.players_told(id)
    }

    /// The state of a server, as whoever runs it tells it.
    fn state_of(&self, id: &str) -> watch::Receiver<RunSnapshot> {
        #[cfg(test)]
        if let Some(states) = locked(&self.stand_ins).get(id) {
            return states.clone();
        }
        self.supervisor.state(id)
    }

    #[cfg(test)]
    fn stand_in(&self, id: &str, states: watch::Receiver<RunSnapshot>) {
        locked(&self.stand_ins).insert(id.to_string(), states);
    }

    /// [`Supervisor::process_of_server`], or the process that a test stands in.
    fn process_of(&self, id: &str, run: Option<u64>) -> Option<ProcessId> {
        #[cfg(test)]
        {
            let slow = locked(&self.slow).get(id).cloned();
            drop(slow.as_ref().map(|slow| slow.lock()));
        }
        #[cfg(test)]
        if let Some(&pid) = locked(&self.processes).get(id) {
            return ProcessId::of(pid);
        }
        self.supervisor.process_of_server(id, run)
    }

    async fn until_ready(&self) {
        let mut ready = self.ready.subscribe();
        // The sender is ours, so it does not end.
        let _ = ready.wait_for(|ready| *ready).await;
    }

    /// Gives whether all folders were looked at.
    async fn recover(&self) -> bool {
        let backups = self.backups.clone();
        let recovered = recovered_by(move || backups.recover_telling()).await;
        let whole = !recovered.iter().any(|(id, _, _)| id.is_empty());
        // A folder that is not whole is refused by the start itself too.
        let (cores, backups): (Vec<_>, Vec<_>) = recovered
            .into_iter()
            .partition(|(_, what, _)| *what == TakenBack::CoreChange);
        let told = |all: Vec<(String, TakenBack, Result<Vec<String>>)>| {
            all.into_iter().map(|(id, _, done)| (id, done)).collect()
        };
        *locked(&self.recovered) = told(backups);
        *locked(&self.core_recovered) = told(cores);
        whole
    }

    /// `Err` once the app or Windows ends: nothing is started then, by the user, a
    /// schedule or after a crash.
    fn takes_starts(&self) -> Result<()> {
        match *locked(&self.closing) || *locked(&self.session) {
            true => Err(Error::Cancelled),
            false => Ok(()),
        }
    }

    /// Returns once the end of the run a server had last is seen to, if it is
    /// off: it is backed up by then, if it is owed that.
    async fn until_end_seen_to(&self, id: &str) {
        let now = self.state_of(id).borrow().clone();
        if let (true, Some(run)) = (now.state.is_off(), now.last_run) {
            self.until_seen_to(id, run).await;
        }
    }

    /// What is in the way of a start at this moment: `Err` while a run of ours
    /// goes on, whose end could come unseen right before the start, and the
    /// run whose end is not seen to yet. `None`: the next run can begin.
    fn before_start(&self, id: &str) -> Result<Option<u64>> {
        let now = self.state_of(id).borrow().clone();
        if now.state.is_ours() {
            return Err(Error::AlreadyRunning(id.to_string()));
        }
        let run = now.last_run.filter(|_| now.state.is_off());
        let seen = locked(&self.seen_to).get(id).map(|seen| *seen.borrow());
        Ok(run.filter(|run| seen.is_some_and(|seen| seen < Some(*run))))
    }

    fn turn_of(&self, id: &str) -> Arc<tokio::sync::Mutex<()>> {
        locked(&self.turns)
            .entry(id.to_string())
            .or_default()
            .clone()
    }

    /// The same for all servers that were started here.
    async fn until_all_seen_to(&self) {
        let followed: Vec<String> = locked(&self.seen_to).keys().cloned().collect();
        for id in followed {
            self.until_end_seen_to(&id).await;
        }
    }

    /// Starts a server once nothing is done with its backups: one that is off
    /// cannot be started while it is copied or a backup is put back into it. One
    /// that has just stopped is owed its backup from that moment, before it is
    /// on any list, and is waited for too.
    async fn start_when_free(&self, id: &str, ignore_low_memory: bool) -> Result<(), StartError> {
        self.start_for(id, ignore_low_memory, None).await
    }

    /// `start_when_free`, which is given up if it is for the end of the run
    /// `crashed` and a backup was put back into the server since.
    async fn start_for(
        &self,
        id: &str,
        ignore_low_memory: bool,
        crashed: Option<u64>,
    ) -> Result<(), StartError> {
        let _starting = StartingOne::of(self, id);
        self.until_ready().await;
        // One start of a server at a time: no other run begins between the
        // look at the one before and the start.
        let turn = self.turn_of(id);
        let _turn = turn.lock().await;
        let mut again = Again::new();
        loop {
            self.follow(id);
            self.backups.until_free(id).await;
            // Whatever was waited for until now: nothing is waited for between
            // this look and the start.
            if let Some(run) = self.before_start(id)? {
                self.until_seen_to(id, run).await;
                continue;
            }
            // The app does not end between this look and the start.
            let _in_hand = InHand::of(self);
            self.takes_starts()?;
            if let Some(run) = crashed {
                let of_run = |all: &HashMap<String, Restores>| {
                    all.get(id).copied().filter(|one| one.run == run)
                };
                let restores = of_run(&self.restored.borrow());
                if restores.is_some_and(|one| one.done) {
                    return Err(Error::Cancelled.into());
                }
                // One that fails is none.
                if restores.is_some_and(|one| one.pending > 0) {
                    let mut restored = self.restored.subscribe();
                    // The sender is ours, so it does not end.
                    let over = |all: &_| of_run(all).is_none_or(|one| one.done || one.pending == 0);
                    let _ = restored.wait_for(over).await;
                    continue;
                }
            }
            // What waits to become of its mods and plugins is done first, on
            // every way to a start. Nothing but a look for one file if
            // nothing waits, and never the internet.
            match self.ctx.contents.apply(&self.backups, id).await {
                Ok(applied) => {
                    let did = applied.changed > 0 || !applied.left.is_empty();
                    if !applied.left.is_empty() {
                        locked(&self.content_left).push((id.to_string(), applied.left));
                    }
                    // That took a while: all is looked at once more.
                    if did {
                        continue;
                    }
                }
                // A backup took the folder in between.
                Err(Error::Changing(_)) if again.after_changing(self.backups.busy(id)) => {
                    continue;
                }
                // It is not started as half of what it is to be.
                Err(error) => return Err(error.into()),
            }
            // The change that this run is a trial of.
            let contents = self.ctx.contents.clone();
            let of = id.to_string();
            let last = self
                .runtime
                .spawn_blocking(move || contents.failed_after(&of));
            let last = last.await.ok().flatten();
            {
                let mut tried = locked(&self.content_last);
                match last {
                    Some(change) => tried.insert(id.to_string(), change),
                    None => tried.remove(id),
                };
            }
            match self.supervisor.start(id, ignore_low_memory).await {
                // A backup took the folder in between.
                Err(StartError::Other(Error::Changing(_)))
                    if again.after_changing(self.backups.busy(id)) => {}
                started => return started,
            }
        }
    }

    /// Stops the run `run` of a server and starts it. No backup is made in
    /// between, and too little memory that was accepted is accepted again.
    async fn restart(&self, id: &str, run: Option<u64>) -> Result<(), StartError> {
        self.until_ready().await;
        self.takes_starts()?;
        // Where what is done on the way takes rights, the server runs on.
        self.ctx
            .contents
            .ask_before_start(&self.backups, id)
            .await?;
        // Only once the stop is taken up: a restart that is not has noted
        // nothing, and leaves what another one noted.
        let mut _restarting = None;
        let stopping = |accepted| {
            self.ended_to_start_again(id, run, accepted);
            _restarting = Some(Restarting(self, id, run));
        };
        let stopped = self.supervisor.stop_to_restart(id, run, stopping);
        let Some(ignore_low_memory) = stopped.await else {
            return Err(Error::Cancelled.into());
        };
        match self.start_when_free(id, ignore_low_memory).await {
            // Another run came up meanwhile: it is left alone.
            Err(StartError::Other(Error::AlreadyRunning(_))) => Err(Error::Cancelled.into()),
            started => started,
        }
    }

    /// Notes that the run a server has ends to be started again. Gives whether
    /// too little memory was accepted for it.
    fn ends_to_start_again(&self, id: &str) -> bool {
        let ignore_low_memory = self.supervisor.ignores_low_memory(id);
        let run = self.state_of(id).borrow().run;
        self.ended_to_start_again(id, run, ignore_low_memory);
        ignore_low_memory
    }

    fn ended_to_start_again(&self, id: &str, run: Option<u64>, ignore_low_memory: bool) {
        if let Some(run) = run {
            let mut restarted = locked(&self.restarted);
            let ended = Restarted {
                run,
                ignore_low_memory,
                starts_again: true,
                owed: None,
                // What the restart before put there may not be taken off yet.
                noted: restarted.get(id).is_some_and(|before| before.noted),
            };
            restarted.insert(id.to_string(), ended);
        }
    }

    /// The restart of a server is over. If it was not started since, it is owed the
    /// backup at its stop. `noted`: nothing but the note of this run is seen to.
    fn stays_off(&self, id: &str, noted: Option<u64>) {
        let last = self.state_of(id).borrow().last_run;
        let owed = {
            let mut restarted = locked(&self.restarted);
            let ended = restarted
                .get_mut(id)
                .filter(|one| Some(one.run) == last && noted.is_none_or(|noted| one.run == noted));
            let Some(ended) = ended else {
                return;
            };
            // If it has not ended yet, whoever sees to its end does the rest.
            ended.starts_again = false;
            ended.owed.take()
        };
        if let (Some(clean), Some(joined)) = (owed, self.me.upgrade()) {
            let (in_hand, id) = (InHand::of(self), id.to_string());
            self.runtime.spawn(async move {
                joined.back_up_for_stop(&id, clean).await;
                drop(in_hand);
            });
        }
    }

    /// Whether too little memory was accepted for the last run of a server, which
    /// was ended to start it again.
    fn accepted_before(&self, id: &str) -> bool {
        let last = self.state_of(id).borrow().last_run;
        locked(&self.restarted)
            .get(id)
            .is_some_and(|ended| Some(ended.run) == last && ended.ignore_low_memory)
    }

    /// Starts a server for whoever is not there to see it. Returns once players can
    /// join, or it is over. `crashed`: as for `start_for`. Given up if the server was
    /// told to stay off since `asked` was how often it had been.
    async fn start_unseen(
        &self,
        id: &str,
        ignore_low_memory: bool,
        crashed: Option<u64>,
        asked: u64,
    ) -> Result<(), StartError> {
        let stops = self.hears_stops(id);
        if *stops.borrow() != asked {
            return Err(Error::Cancelled.into());
        }
        let before = self.state_of(id).borrow().last_run;
        let start = self.start_for(id, ignore_low_memory, crashed);
        unless_stopped(stops, start, self.supervisor.stop(id)).await?;
        // Until players can join, or it is over.
        let mut state = self.state_of(id);
        let settled = state
            .wait_for(|now| {
                now.last_run > before && !matches!(now.state, RunState::Starting { .. })
            })
            .await;
        match settled.map(|now| (now.state.clone(), now.asked)) {
            Ok((RunState::Running { .. }, _)) => Ok(()),
            Ok((RunState::Crashed { .. }, false)) => Err(Error::NotRunning(id.to_string()).into()),
            // Someone told it to stop.
            _ => Err(Error::Cancelled.into()),
        }
    }

    /// Stops a server to leave it off. Returns once it has ended and, if it is
    /// backed up when it stops, that is done too: whoever ends the app after
    /// this does not cut the backup off.
    async fn stop_for_good(&self, id: &str) -> Result<()> {
        let run = self.state_of(id).borrow().run;
        self.supervisor.stop(id).await?;
        if let Some(run) = run {
            self.until_seen_to(id, run).await;
        }
        Ok(())
    }

    async fn until_seen_to(&self, id: &str, run: u64) {
        let seen = locked(&self.seen_to).get(id).cloned();
        let Some(mut seen) = seen else {
            return;
        };
        let mut state = self.state_of(id);
        tokio::select! {
            // Also when whoever sees to the ends has ended itself, as by a
            // panic: nothing more comes of it.
            _ = seen.wait_for(|seen| seen.is_some_and(|seen| seen >= run)) => {}
            // Its end may never be looked at once the server runs again.
            _ = state.wait_for(|now| now.last_run.is_some_and(|last| last > run)) => {}
        }
    }

    /// Looks from now on at how the runs of a server end. Every run begins after
    /// this was asked for its server.
    fn follow(&self, id: &str) {
        let states = self.state_of(id);
        if let Some(seen) = self.followed_by(id) {
            // Read here, so that a run that begins right after is one to look at.
            let last = states.borrow().last_run;
            let looked = states.clone();
            // It does not end with the one beside it, so one is started once.
            if locked(&self.looked_at).insert(id.to_string()) {
                self.runtime
                    .spawn(look_at_runs(self.me.clone(), id.to_string(), looked, last));
            }
            self.runtime
                .spawn(see_to_ends(self.me.clone(), id.to_string(), states, seen));
        }
    }

    /// Looks once at the address for the run `run` of a server, which has just
    /// begun. The start does not wait for it.
    async fn look_at_address(&self, id: &str, run: u64) {
        let (supervisor, store) = (self.supervisor.clone(), self.ctx.store.clone());
        let of = id.to_string();
        let found = tokio::task::spawn_blocking(move || {
            let (port, ip) = supervisor.listening(&of).ok()?;
            // With port 0 Windows picks one at each start, so no address can be
            // given; nor of a server that only this PC can reach.
            let given = port > 0 && !keeps_to_this_pc(&store, &of, ip);
            given.then(|| (port, lan_ip()))
        });
        let Ok(Some((port, lan))) = found.await else {
            return;
        };
        let lookout = locked(&self.lookout).clone();
        let (news, server) = (self.address_news.clone(), id.to_string());
        let tell = |found| {
            // Nobody listens once the window's side is gone.
            let _ = news.send(AddressNews {
                server: server.clone(),
                news: found,
            });
        };
        let (reach, store) = (&self.ctx.reach, &self.ctx.store);
        let started = Started { id, port, lan };
        let waits = lookout.begins(reach, store, &started, tell).await;
        // That took a while where the drive is slow.
        if waits && self.state_of(id).borrow().run == Some(run) {
            self.starts.add(id, run);
        }
    }

    /// Notes that someone looks at how the runs of a server end from now on, who
    /// says with this which of them it has seen to, beginning where the one
    /// before left off. Dropping it lets go of whoever waits. `None` if someone
    /// does already: looking for one and taking its place is one step, so that
    /// a server has one.
    fn followed_by(&self, id: &str) -> Option<watch::Sender<Option<u64>>> {
        let mut followed = locked(&self.seen_to);
        // One that has ended, as by a panic, is replaced.
        if followed
            .get(id)
            .is_some_and(|seen| seen.has_changed().is_ok())
        {
            return None;
        }
        let before = followed.get(id).and_then(|seen| *seen.borrow());
        let seen = watch::Sender::new(before);
        followed.insert(id.to_string(), seen.subscribe());
        Some(seen)
    }

    /// A run of a server has ended as it was told to. It is backed up if that is
    /// what the user wants of a server that stops: not one that is started again
    /// at once, or that was stopped for work that has backed it up itself.
    ///
    /// `clean`: it ended with 0.
    async fn after_stop(&self, id: &str, run: u64, clean: bool) {
        if self.backups.is_own_stop(id, run) {
            if self.backs_up_on_stop(id).await == Some(false) {
                return;
            }
            // The app may end before that work has made its backup.
            self.note(id, Some(clean)).await;
            if *locked(&self.session) {
                return;
            }
            if self.backups.own_stop_over(id, run).await {
                self.note(id, None).await;
                return;
            }
        }
        // One that is started again is noted until then: the start may not come,
        // and the app may end before that is known.
        if self.starts_again(id, run, None) {
            if self.backs_up_on_stop(id).await != Some(false) {
                self.note_restart(id, run, clean).await;
            }
            if self.starts_again(id, run, Some(clean)) {
                return;
            }
        }
        self.back_up_for_stop(id, clean).await;
    }

    /// Whether the start after this run is still to come. Then `owed` is what it is
    /// owed if that does not come.
    fn starts_again(&self, id: &str, run: u64, owed: Option<bool>) -> bool {
        let mut restarted = locked(&self.restarted);
        let ended = restarted.get_mut(id);
        let ended = ended.filter(|one| one.run == run && one.starts_again);
        ended.map(|ended| ended.owed = owed).is_some()
    }

    /// Notes a server that is off for a restart. What the note says of it already is
    /// owed for an earlier stop, and stays when the next run has begun.
    async fn note_restart(&self, id: &str, run: u64, clean: bool) {
        self.with_note(id, move |joined, id, noted| {
            if let Some(owed) = noted.iter_mut().find(|one| one.id == id) {
                owed.clean &= clean;
                return;
            }
            noted.push(Owed {
                id: id.to_string(),
                clean,
            });
            if let Some(ended) = locked(&joined.restarted).get_mut(id)
                && ended.run == run
            {
                ended.noted = true;
            }
        })
        .await;
    }

    /// Takes off the note what was only for a restart, once a later run than
    /// that which ended for it has begun.
    async fn has_begun(&self, id: &str, last_run: Option<u64>) {
        let is_noted = |restarted: &HashMap<String, Restarted>| {
            let ended = restarted.get(id);
            ended.is_some_and(|one| one.noted && Some(one.run) < last_run)
        };
        if !is_noted(&locked(&self.restarted)) {
            return;
        }
        self.with_note(id, |joined, id, noted| {
            // Someone else may have noted it for the run of now.
            let mut restarted = locked(&joined.restarted);
            let ended = restarted.get_mut(id);
            if ended.is_some_and(|one| std::mem::take(&mut one.noted)) {
                noted.retain(|one| one.id != id);
            }
        })
        .await;
    }

    /// Backs up a server that has stopped, if the user wants that, or notes it if
    /// Windows ends.
    async fn back_up_for_stop(&self, id: &str, clean: bool) {
        if self.backs_up_on_stop(id).await == Some(false) {
            return;
        }
        tracing::info!(server = %id, "a server that stopped is backed up");
        // Written down until it is done: if the app does not get that far, as
        // when Windows ends, its next start makes up for it.
        self.note(id, Some(clean)).await;
        if *locked(&self.session) {
            // Windows ends, which leaves no time for more than the note.
            return;
        }
        self.back_up_stopped(id, clean).await;
    }

    /// Backs up a server that the note names, and takes it off the note. If that
    /// fails it stays, but not if the user stopped it.
    async fn back_up_stopped(&self, id: &str, clean: bool) {
        let made = match clean {
            true => self.backups.auto(id, Cause::OnStop).await,
            false => self.backups.auto_unclean(id, Cause::OnStop).await,
        };
        match made {
            Ok(_) | Err(Error::Cancelled) => self.note(id, None).await,
            // How it fails is on the list of what is done with the backups.
            Err(error) => {
                tracing::warn!(server = %id, kind = error.kind(), "not backed up after its stop");
                locked(&self.unmet).insert(id.to_string());
            }
        }
    }

    /// Makes an automatic backup, which also makes up for one that is noted and
    /// failed.
    async fn auto(&self, id: &str, cause: Cause) -> Result<Auto> {
        let made = self.backups.auto(id, cause).await?;
        if matches!(made, Auto::Made(_)) && locked(&self.unmet).contains(id) {
            self.note(id, None).await;
        }
        Ok(made)
    }

    /// Notes that a server is still to be backed up for its stop, which was `clean`
    /// or not, or that it is not any more.
    async fn note(&self, id: &str, clean: Option<bool>) {
        self.with_note(id, move |joined, id, noted| {
            joined.is_noted_anew(id);
            noted.retain(|other| other.id != id);
            noted.extend(clean.map(|clean| Owed {
                id: id.to_string(),
                clean,
            }));
        })
        .await;
    }

    /// What the note says of a server is for no failed backup and no restart any
    /// more.
    fn is_noted_anew(&self, id: &str) {
        locked(&self.unmet).remove(id);
        if let Some(ended) = locked(&self.restarted).get_mut(id) {
            ended.noted = false;
        }
    }

    /// `change_note` for one server, off the threads that wait for others.
    async fn with_note(
        &self,
        id: &str,
        change: impl FnOnce(&Joined, &str, &mut Vec<Owed>) + Send + 'static,
    ) {
        let (Some(joined), id) = (self.me.upgrade(), id.to_string()) else {
            return;
        };
        let changing = move || joined.change_note(|noted| change(&joined, &id, noted));
        let _ = tokio::task::spawn_blocking(changing).await;
    }

    /// Changes which servers the note names. Without any there is no note.
    fn change_note<T>(&self, change: impl FnOnce(&mut Vec<Owed>) -> T) -> T {
        let noting = &mut *locked(&self.noting);
        let file = self.ctx.paths.state.join(NOTE_FILE);
        let noted = noting.owed.get_or_insert_with(|| read_owed(&file));
        let before = noted.clone();
        let changed = change(noted);
        if *noted == before && !noting.is_unwritten {
            return changed;
        }
        let written = if noted.is_empty() {
            match std::fs::remove_file(&file) {
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
                removed => removed.map_err(of_windows),
            }
        } else {
            write_atomic(&file, note_of(noted).as_bytes())
        };
        noting.is_unwritten = written.is_err();
        if written.is_err() {
            tracing::warn!("cannot note which servers are still to be backed up");
        }
        changed
    }

    /// Returns once the note is on the disk as it is to be, however often that takes.
    async fn until_noted(&self) {
        while let Some(joined) = self.me.upgrade() {
            let writing = move || {
                joined.change_note(|_| ());
                !locked(&joined.noting).is_unwritten
            };
            if tokio::task::spawn_blocking(writing).await.unwrap_or(true) {
                return;
            }
            tokio::time::sleep(NOTE_AGAIN).await;
        }
    }

    /// Notes the servers whose last run ended with no app to see it and that no note
    /// names: Windows ended, and there was no time or no way to write it.
    async fn note_unseen(&self) {
        let Some(joined) = self.me.upgrade() else {
            return;
        };
        let noting = move || {
            let unseen = joined.supervisor.ended_unseen();
            joined.change_note(|noted| {
                for id in &unseen {
                    if !noted.iter().any(|one| one.id == *id) {
                        noted.push(Owed {
                            id: id.clone(),
                            clean: false,
                        });
                    }
                }
            });
            for id in &unseen {
                joined.supervisor.end_is_known(id);
            }
        };
        let _ = tokio::task::spawn_blocking(noting).await;
    }

    /// Whether a server is listed and to be backed up when it stops. `None` if that
    /// cannot be read: the backup is asked for all the same, fails for the same
    /// reason, and is told as any that fails.
    async fn backs_up_on_stop(&self, id: &str) -> Option<bool> {
        let (ctx, of) = (self.ctx.clone(), id.to_string());
        let read = tokio::task::spawn_blocking(move || {
            if !ctx.store.ids().contains(&of) {
                return Ok(false);
            }
            ctx.plans.get(&of).map(|plans| plans.backup.on_stop)
        });
        match read.await {
            Ok(Ok(on_stop)) => Some(on_stop),
            Ok(Err(error)) => {
                let kind = error.kind();
                tracing::warn!(server = %id, kind, "cannot read how a server is backed up");
                None
            }
            Err(_) => Some(false),
        }
    }

    /// Writes down which of these servers are backed up when they stop, for the
    /// next start of the app: Windows ends, and there is no time for it now. How those
    /// end that still run is not known yet.
    fn leave_note(&self, running: Vec<String>) {
        let plans = &self.ctx.plans;
        // If that cannot be read now, the next start looks again.
        let on_stop = |id: &String| plans.get(id).map_or(true, |plans| plans.backup.on_stop);
        let ids: Vec<String> = running.into_iter().filter(on_stop).collect();
        self.change_note(|noted| {
            // Windows went on: whoever sees one end sees to its backup again.
            if !*locked(&self.session) {
                return;
            }
            for id in ids {
                let now = self.state_of(&id).borrow().clone();
                let has_ended = now.state.is_off() && now.last_run.is_some();
                let clean = has_ended && now.state == RunState::Stopped;
                // As in `see_to_ends`.
                if has_ended && (now.killed || !clean && !now.asked) {
                    continue;
                }
                self.is_noted_anew(&id);
                noted.retain(|one| one.id != id);
                noted.push(Owed { id, clean });
            }
        });
    }

    /// Backs up, once each, the servers that the note names and that were not tried
    /// since the app was started.
    async fn back_up_noted(&self) {
        let Some(joined) = self.me.upgrade() else {
            return;
        };
        let noted = tokio::task::spawn_blocking(move || joined.change_note(|noted| noted.clone()));
        for Owed { id, clean } in noted.await.unwrap_or_default() {
            if locked(&self.unmet).contains(&id) {
                continue;
            }
            // One that is not listed or not backed up like this any more.
            if self.backs_up_on_stop(&id).await == Some(false) {
                self.note(&id, None).await;
                continue;
            }
            tracing::info!(server = %id, "a server that stopped earlier is backed up");
            self.back_up_stopped(&id, clean).await;
        }
    }
}

/// Has the address looked at for every run of a server that begins after the
/// run `last`: by hand, by a schedule, by a restart or after a crash. Ends with
/// the backend.
async fn look_at_runs(
    joined: Weak<Joined>,
    id: String,
    mut states: watch::Receiver<RunSnapshot>,
    mut last: Option<u64>,
) {
    loop {
        let begun = {
            let now = states.borrow_and_update();
            now.run.filter(|_| now.state.is_ours())
        };
        if let Some(run) = begun
            && last != Some(run)
        {
            last = Some(run);
            let Some(joined) = joined.upgrade() else {
                return;
            };
            let id = id.clone();
            tokio::spawn(async move { joined.look_at_address(&id, run).await });
        }
        if states.changed().await.is_err() {
            return;
        }
    }
}

/// Sees to the end of each run of a server, and tells which was the last.
async fn see_to_ends(
    joined: Weak<Joined>,
    id: String,
    mut states: watch::Receiver<RunSnapshot>,
    seen: watch::Sender<Option<u64>>,
) {
    let mut last_seen = *seen.borrow();
    let mut was_on = false;
    loop {
        let now = states.borrow_and_update().clone();
        if let Some(joined) = joined.upgrade() {
            joined.has_begun(&id, now.last_run).await;
            // The last change of its contents did not keep it from starting.
            let is_on = matches!(now.state, RunState::Running { .. });
            if is_on && !was_on {
                let tried = locked(&joined.content_last).remove(&id);
                if let Some(change) = tried {
                    let (contents, id) = (joined.ctx.contents.clone(), id.clone());
                    joined
                        .runtime
                        .spawn_blocking(move || contents.ran(&id, &change));
                }
            }
            was_on = is_on;
        }
        if now.state.is_off()
            && now.last_run > last_seen
            && let Some(run) = now.last_run
        {
            let Some(joined) = joined.upgrade() else {
                return;
            };
            // Not after a crash, and not if the user ended it by force: the
            // world may be half written. Some servers end with 1 each time they
            // are told to stop.
            let clean = now.state == RunState::Stopped;
            if (clean || now.asked) && !now.killed {
                let in_hand = InHand::of(&joined);
                joined.after_stop(&id, run, clean).await;
                drop(in_hand);
            }
            last_seen = Some(run);
            seen.send_replace(last_seen);
        }
        // It ends with the servers themselves.
        if states.changed().await.is_err() {
            return;
        }
    }
}

#[async_trait]
impl Hands for Joined {
    fn servers(&self) -> Vec<String> {
        self.ctx.store.ids()
    }

    fn state(&self, id: &str) -> watch::Receiver<RunSnapshot> {
        self.state_of(id)
    }

    fn send(&self, id: &str, run: u64, line: &str) -> Result<()> {
        self.supervisor.send_to(id, run, line)
    }

    fn stops(&self, id: &str) -> u64 {
        *self.hears_stops(id).borrow()
    }

    async fn start(&self, id: &str, stops: u64) -> Result<(), StartError> {
        self.start_unseen(id, self.accepted_before(id), None, stops)
            .await
    }

    async fn start_after_crash(
        &self,
        id: &str,
        crashed: u64,
        stops: u64,
    ) -> Result<(), StartError> {
        let accepted = self.supervisor.ignored_low_memory(id, crashed);
        self.start_unseen(id, accepted, Some(crashed), stops).await
    }

    async fn stop(&self, id: &str, starts_again: bool) -> Result<()> {
        self.gives_up_starts(id, false);
        if starts_again {
            self.ends_to_start_again(id);
            return self.supervisor.stop(id).await;
        }
        self.stop_for_good(id).await
    }

    fn restart_over(&self, id: &str) {
        self.stays_off(id, None);
    }

    async fn ask_before_stop(&self, id: &str, cause: Cause) -> Result<()> {
        let _in_hand = InHand::of(self);
        self.until_ready().await;
        self.backups.check_before_stop(id, cause).await
    }

    async fn backup(&self, id: &str, cause: Cause) -> Result<Auto> {
        let _in_hand = InHand::of(self);
        self.until_ready().await;
        self.auto(id, cause).await
    }
}

/// Where new versions of the app come from.
fn feed() -> Feed {
    // Never in what is shipped: it lets the environment say whom to believe.
    #[cfg(feature = "update-rehearsal")]
    if let (Ok(releases), Ok(key)) = (
        std::env::var("MCSM_UPDATE_FEED"),
        std::env::var("MCSM_UPDATE_KEY"),
    ) && let Ok(key) = std::fs::read(key).unwrap_or_default().try_into()
    {
        return Feed::new(&releases, key);
    }
    Feed::official()
}

fn own_places() -> Result<Places> {
    Ok(Places::of(&own_exe()?))
}

fn own_exe() -> Result<PathBuf> {
    std::env::current_exe().map_err(of_windows)
}

/// What Windows refused, which is of no file of a server.
fn of_windows(source: std::io::Error) -> Error {
    Error::Io {
        path: PathBuf::new(),
        source,
    }
}

/// What the files were opened for. A server can be listed anew in another
/// folder under the same id, and what is locked in it goes by the rest.
#[derive(PartialEq)]
struct OpenedFor {
    /// How often [`open_anew`] had been asked.
    anew: u64,
    dir: PathBuf,
    launch: LaunchSpec,
    running: bool,
    world: Option<String>,
}

type Opened = (OpenedFor, Arc<ServerFiles>);

#[derive(Clone)]
struct CoreFiles {
    id: String,
    store: Arc<Store>,
    supervisor: Arc<Supervisor>,
    runtime: Handle,
    anew: Arc<AtomicU64>,
    open: Arc<Mutex<Option<Opened>>>,
    /// Held by the change that is under way.
    turn: Arc<Mutex<()>>,
}

impl CoreFiles {
    /// Runs `work` on the server's files, opened anew when what is locked in them
    /// has changed. For what only reads or adds.
    fn with<T: Send + 'static>(
        &self,
        work: impl FnOnce(&ServerFiles) -> Result<T> + Send + 'static,
    ) -> Fut<Result<T>> {
        let this = self.clone();
        result(&self.runtime, move || this.look(work))
    }

    /// `with` for what changes or takes something that is there: the server is
    /// neither started nor removed meanwhile, and one change comes after the other.
    fn change<T: Send + 'static>(
        &self,
        work: impl FnOnce(&ServerFiles) -> Result<T> + Send + 'static,
    ) -> Fut<Result<T>> {
        let this = self.clone();
        result(&self.runtime, move || this.change_now(None, work))
    }

    fn look<T>(&self, work: impl FnOnce(&ServerFiles) -> Result<T>) -> Result<T> {
        self.look_to(false, work)
    }

    /// `look`, which for what `adds` something to the folder is not run on a
    /// server that a backup is being put back into, or was when the app ended.
    fn look_to<T>(&self, adds: bool, work: impl FnOnce(&ServerFiles) -> Result<T>) -> Result<T> {
        // Before the list is looked at, so that a change after this counts
        // the next time.
        let anew = self.anew.load(Ordering::SeqCst);
        let work =
            |server: &Server| work(&self.opened(anew, server, self.supervisor.in_use(server)));
        match adds {
            true => self.store.with_server_to_write(&self.id, work),
            false => self.store.with_server(&self.id, work),
        }
    }

    fn change_now<T>(
        &self,
        seen: Option<(bool, Option<u64>)>,
        work: impl FnOnce(&ServerFiles) -> Result<T>,
    ) -> Result<T> {
        let _turn = self.turn.lock().unwrap_or_else(PoisonError::into_inner);
        let anew = self.anew.load(Ordering::SeqCst);
        self.supervisor
            .change_files(&self.id, seen, |server, running| {
                work(&self.opened(anew, server, running))
            })
    }

    fn opened(&self, anew: u64, server: &Server, running: bool) -> Arc<ServerFiles> {
        let now = OpenedFor {
            anew,
            dir: server.dir.clone(),
            launch: server.config.launch.clone(),
            running,
            world: self.supervisor.world(&self.id),
        };
        let mut open = self.open.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((before, files)) = &*open
            && *before == now
        {
            return files.clone();
        }
        let mut files = self.store.files(server, now.running);
        if let Some(world) = &now.world {
            files = files.with_world(world);
        }
        let files = Arc::new(files);
        *open = Some((now, files.clone()));
        files
    }
}

impl FilesApi for CoreFiles {
    fn list(&self, dir: RelPath) -> Fut<Result<Vec<FileEntry>>> {
        self.with(move |files| files.list(&dir))
    }

    fn search(&self, query: String, limit: usize) -> Fut<Result<Vec<(RelPath, FileEntry)>>> {
        self.with(move |files| Ok(files.search(&query, limit)))
    }

    fn create_dir(&self, at: RelPath) -> Fut<Result<()>> {
        let this = self.clone();
        result(&self.runtime, move || {
            this.look_to(true, |files| files.create_dir(&at))
        })
    }

    fn rename(&self, from: RelPath, name: String) -> Fut<Result<()>> {
        self.change(move |files| files.rename(&from, &name))
    }

    fn trash(&self, paths: Vec<RelPath>, confirmed: bool) -> Fut<Result<Removed>> {
        self.change(move |files| files.trash(&paths, confirmed).map(Removed::Core))
    }

    fn delete_for_good(&self, paths: Vec<RelPath>, confirmed: bool) -> Fut<Result<()>> {
        self.change(move |files| files.delete_for_good(&paths, confirmed))
    }

    fn undo(&self, removed: Removed) -> Fut<Result<()>> {
        self.change(move |files| match removed {
            Removed::Core(undo) => files.undo(undo),
            // Only the demo makes these.
            Removed::Demo(_) => Err(Error::OtherFolder),
        })
    }

    fn import(
        &self,
        sources: Vec<PathBuf>,
        into: RelPath,
        on_conflict: OnConflict,
        confirmed: Confirmed,
    ) -> Fut<Result<Imported>> {
        let this = self.clone();
        result(&self.runtime, move || {
            // The copying can take long, and the server may be used meanwhile.
            let shown = confirmed.entries.as_deref();
            let copied = this.look_to(true, |files| {
                files.copy_in(&sources, &into, on_conflict, shown)
            })?;
            let import = match copied {
                CopiedIn::Conflicts(names) => return Ok(Imported::Conflicts(names)),
                CopiedIn::Ready(import) => import,
            };
            let seen = (confirmed.off, confirmed.last_run);
            this.change_now(Some(seen), |files| files.publish(*import))
        })
    }

    fn read_text(&self, path: RelPath) -> Fut<Result<TextFile>> {
        self.with(move |files| files.read_text(&path))
    }

    fn write_text(&self, path: RelPath, original: TextFile, text: String) -> Fut<Result<TextFile>> {
        self.change(move |files| files.write_text(&path, &original, &text))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mcsm_core::reach::{Answer, Checked, Holder, Proto};
    use mcsm_core::{
        backup::Work,
        jobs::JobState,
        run::{Problem, RunState},
        store::{CloseBehavior, Pace},
    };
    use std::{sync::mpsc, time::Instant};
    use wiremock::{Mock, MockServer, Request, ResponseTemplate, matchers::method};

    fn core() -> (tempfile::TempDir, tokio::runtime::Runtime, CoreBackend) {
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths::with_roots(&temp.path().join("home"), &temp.path().join("local"));
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        let backend = CoreBackend::open(&paths, runtime.handle().clone()).unwrap();
        (temp, runtime, backend)
    }

    /// It may be all there is that works: the one before goes only once the new
    /// one has come up, which its start alone does not say.
    #[test]
    fn the_start_alone_does_not_clean_the_version_before_away() {
        let (_temp, _runtime, backend) = core();
        let mut before = std::env::current_exe().unwrap().into_os_string();
        before.push(".update-old");
        let before = PathBuf::from(before);
        std::fs::write(&before, "before").unwrap();

        gpui_kit::block_on(backend.clean_leftovers());

        // What was begun beside it has had its turn.
        std::thread::sleep(Duration::from_secs(1));
        let left = before.exists();
        std::fs::remove_file(&before).ok();
        assert!(left);
    }

    /// Somebody else can have written what `server.json` names, and whoever has
    /// a computer it names would be told who asks.
    #[test]
    fn a_java_off_the_drives_of_this_pc_is_not_looked_at() {
        let (temp, _runtime, backend) = core();
        // A path of the space of devices stands for one of the network here: it
        // is on no drive of this PC either, and there is something at it.
        let by_no_drive = |path: &Path| PathBuf::from(format!(r"\\.\{}", path.display()));
        let dir = temp.path().join("server");
        std::fs::create_dir_all(dir.join("jre")).unwrap();
        std::fs::write(dir.join("jre/java.exe"), "").unwrap();
        let elsewhere = temp.path().join("java.exe");
        std::fs::write(&elsewhere, "").unwrap();
        let java = |dir: &Path, path: &Path| {
            let mut config: ServerConfig = serde_json::from_value(serde_json::json!({
                "schema": 1, "id": "a", "name": "a", "kind": "paper", "loader": null,
                "game": "26.4.1", "build": "1", "java": "auto", "java_major": 25,
                "memory_mb": 1024, "jvm_args": "", "launch": { "jar": { "file": "s.jar" } },
                "color": 0
            }))
            .unwrap();
            config.java = JavaChoice::Custom {
                path: path.to_path_buf(),
            };
            let server = Server {
                dir: dir.to_path_buf(),
                config,
            };
            java_of_a_start(&backend.ctx, &server)
        };

        assert_eq!(java(&dir, &elsewhere), Some(elsewhere.clone()));
        let named = by_no_drive(&elsewhere);
        assert!(named.is_file(), "it would be found, if it were asked");
        assert_eq!(java(&dir, &named), None);
        // A server that is kept on a share goes on with a Java in its folder.
        let shared = by_no_drive(&dir);
        let own = shared.join("jre/java.exe");
        assert_eq!(java(&shared, &own), Some(own.clone()));
    }

    #[test]
    fn a_server_whose_drive_hangs_keeps_no_other_from_the_list() {
        let (temp, runtime, backend) = core();
        let servers = temp.path().join("home").join("MinecraftServers");
        for id in ["a", "b", "c"] {
            add(&backend, &servers.join(id), id);
        }
        let began = Instant::now();
        let (answers, hangs) = std::sync::mpsc::channel::<()>();
        let hangs = Mutex::new(hangs);
        let round = backend.reads.read(
            vec!["b".to_string()],
            move |_| {
                let _ = locked(&hangs).recv();
                None
            },
            || {},
        );
        runtime.block_on(round);

        let listed = gpui_kit::block_on(backend.servers());

        assert!(backend.list_is_late());
        let took = began.elapsed();
        assert!(took < Duration::from_secs(10), "{took:?}");
        assert!(
            matches!(
                &listed[..],
                [
                    ServerEntry::Ok { .. },
                    ServerEntry::Broken {
                        why: BrokenWhy::Hangs,
                        ..
                    },
                    ServerEntry::Ok { .. }
                ]
            ),
            "{listed:?}"
        );
        drop(answers);
        let end = Instant::now() + PATIENCE;
        while backend.reads.hangs("b") && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(5));
        }
        let listed = gpui_kit::block_on(backend.servers());
        assert!(!backend.list_is_late());
        let is_read = |one: &ServerEntry| matches!(one, ServerEntry::Ok { .. });
        assert!(
            listed.len() == 3 && listed.iter().all(is_read),
            "{listed:?}"
        );
    }

    #[test]
    fn a_server_folder_that_is_gone_is_listed_as_broken() {
        let (temp, _runtime, backend) = core();
        let dir = temp.path().join("home").join("MinecraftServers").join("a");
        let config: ServerConfig = serde_json::from_value(serde_json::json!({
            "schema": 1, "id": "a", "name": "a", "kind": "paper", "loader": null,
            "game": "26.4.1", "build": "1", "java": "auto", "java_major": 25,
            "memory_mb": 1024, "jvm_args": "", "launch": { "jar": { "file": "s.jar" } },
            "color": 0
        }))
        .unwrap();
        backend.ctx.store.add(&dir, &config).unwrap();

        let listed = gpui_kit::block_on(backend.servers());
        assert!(
            matches!(&listed[..], [ServerEntry::Ok { server, icon: None }] if server.config == config),
            "{listed:?}"
        );

        std::fs::write(dir.join("server.json"), "no").unwrap();
        let listed = gpui_kit::block_on(backend.servers());
        assert!(
            matches!(
                &listed[..],
                [ServerEntry::Broken {
                    why: BrokenWhy::Unreadable,
                    ..
                }]
            ),
            "{listed:?}"
        );

        std::fs::remove_dir_all(&dir).unwrap();
        let listed = gpui_kit::block_on(backend.servers());
        assert!(
            matches!(
                &listed[..],
                [ServerEntry::Broken {
                    why: BrokenWhy::Missing,
                    ..
                }]
            ),
            "{listed:?}"
        );
    }

    #[test]
    fn a_broken_server_stays_in_the_layout() {
        let (temp, _runtime, backend) = core();
        let dir_a = temp.path().join("home").join("MinecraftServers").join("a");
        let dir_b = temp.path().join("home").join("MinecraftServers").join("b");
        add(&backend, &dir_a, "a");
        add(&backend, &dir_b, "b");

        let moved = gpui_kit::block_on(backend.change_layout(LayoutChange::Move {
            id: "b".to_string(),
            to: mcsm_core::layout::Spot::First,
        }))
        .unwrap();
        assert_eq!(moved.servers(), vec!["b", "a"]);

        // Removing a's folder makes it unreadable, but it stays listed and in the layout.
        std::fs::remove_dir_all(&dir_a).unwrap();
        assert_eq!(
            gpui_kit::block_on(backend.layout()).servers(),
            vec!["b", "a"]
        );
    }

    #[test]
    fn an_icon_that_claims_to_be_huge_is_not_shown() {
        let dir = tempfile::tempdir().unwrap();
        // The start of a PNG, as far as the end of its size.
        let png = |width: u32, height: u32| {
            let mut bytes = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
            bytes.extend(width.to_be_bytes());
            bytes.extend(height.to_be_bytes());
            bytes
        };
        let shown = |bytes: &[u8]| {
            std::fs::write(dir.path().join("server-icon.png"), bytes).unwrap();
            icon_of(dir.path()).is_some()
        };
        for (width, height) in [(64, 64), (1, 1), (1024, 1024)] {
            assert!(shown(&png(width, height)), "{width} x {height}");
        }
        for (width, height) in [(0, 64), (64, 0), (1025, 64), (64, 1025), (1 << 31, 1 << 31)] {
            assert!(!shown(&png(width, height)), "{width} x {height}");
        }
        let whole = png(64, 64);
        for length in 0..whole.len() {
            assert!(!shown(&whole[..length]), "cut at {length}");
        }
        // The size is only there if this part comes first.
        let mut other = whole;
        other[12..16].copy_from_slice(b"tEXt");
        assert!(!shown(&other));
    }

    #[test]
    fn a_folder_for_new_servers_is_looked_at_and_left_as_it_was() {
        let temp = tempfile::tempdir().unwrap();
        let count = |dir: &Path| std::fs::read_dir(dir).unwrap().count();
        let at = look_at_parent(temp.path(), &[]);
        assert_eq!((at.writable, at.one_drive), (true, false));
        // One that is not there yet, and stays so.
        let later = temp.path().join("later").join("servers");
        assert!(look_at_parent(&later, &[]).writable);
        assert_eq!(count(temp.path()), 0);

        let file = temp.path().join("file");
        std::fs::write(&file, "").unwrap();
        assert!(!look_at_parent(&file, &[]).writable);
        assert!(!look_at_parent(&file.join("below"), &[]).writable);
        assert!(!look_at_parent(Path::new("servers"), &[]).writable);

        for named in ["OneDrive", "OneDrive - 회사"] {
            assert!(look_at_parent(&temp.path().join(named).join("a"), &[]).one_drive);
        }
        let root = temp.path().join("Cloud");
        let inside = temp.path().join("cloud").join("a");
        assert!(look_at_parent(&inside, std::slice::from_ref(&root)).one_drive);
        assert!(!look_at_parent(&temp.path().join("cloudy"), &[root]).one_drive);
    }

    #[test]
    fn a_junction_does_not_hide_one_drive() {
        let temp = tempfile::tempdir().unwrap();
        for (real, roots) in [
            ("OneDrive", vec![]),
            ("Cloud", vec![temp.path().join("Cloud")]),
        ] {
            let real = temp.path().join(real);
            std::fs::create_dir_all(&real).unwrap();
            let alias = temp.path().join("alias");
            let made = std::process::Command::new("cmd")
                .args(["/c", "mklink", "/J"])
                .args([&alias, &real])
                .stdout(std::process::Stdio::null())
                .status()
                .unwrap();
            assert!(made.success());
            let at = look_at_parent(&alias.join("servers"), &roots);
            std::fs::remove_dir(&alias).unwrap();
            assert!(at.one_drive, "{real:?}");
        }
    }

    #[test]
    fn an_agreed_start_writes_the_eula_and_then_looks_at_the_rest() {
        let (temp, _runtime, backend) = core();
        let dir = temp.path().join("home").join("MinecraftServers").join("a");
        let config: ServerConfig = serde_json::from_value(serde_json::json!({
            "schema": 1, "id": "a", "name": "a", "kind": "paper", "loader": null,
            "game": "26.4.1", "build": "1", "java": "auto", "java_major": 25,
            "memory_mb": 1024, "jvm_args": "", "launch": { "jar": { "file": "s.jar" } },
            "color": 0
        }))
        .unwrap();
        backend.ctx.store.add(&dir, &config).unwrap();

        // There is no jar, so nothing is run and no Java is asked for.
        let started = gpui_kit::block_on(backend.start_agreeing("a", false));
        let Err(StartError::Problems(problems)) = started else {
            panic!("{started:?}");
        };
        assert!(
            !problems.contains(&Problem::EulaNotAccepted),
            "{problems:?}"
        );
        assert_eq!(
            std::fs::read_to_string(dir.join("eula.txt")).unwrap(),
            "eula=true\n"
        );
    }

    #[test]
    fn settings_are_kept() {
        let (_temp, _runtime, backend) = core();
        let mut settings = gpui_kit::block_on(backend.settings());
        settings.close = CloseBehavior::StopServers;
        settings.nav_folded = true;
        gpui_kit::block_on(backend.save_settings(settings.clone())).unwrap();
        assert_eq!(gpui_kit::block_on(backend.settings()), settings);
    }

    #[test]
    fn the_pace_that_is_written_is_the_one_the_servers_are_read_at() {
        let (temp, _runtime, backend) = core();
        let mut settings = gpui_kit::block_on(backend.settings());
        assert_eq!(backend.supervisor.pace(), Pace::Second);
        settings.look_pace = Pace::HalfSecond;
        gpui_kit::block_on(backend.save_settings(settings.clone())).unwrap();
        assert_eq!(backend.supervisor.pace(), Pace::HalfSecond);

        // A write that fails changes nothing: a folder is where the file goes.
        let file = find(temp.path(), "settings.json").unwrap();
        std::fs::remove_file(&file).unwrap();
        std::fs::create_dir(&file).unwrap();
        settings.look_pace = Pace::TwoSeconds;
        assert!(gpui_kit::block_on(backend.save_settings(settings)).is_err());
        assert_eq!(backend.supervisor.pace(), Pace::HalfSecond);
    }

    #[test]
    fn jobs_start_and_retry_from_a_thread_outside_tokio() {
        let (_temp, _runtime, backend) = core();
        // No runtime is entered here, which `start_install` and `retry` need.
        backend.retry_job(7);
        let id = backend.install(InstallRequest {
            name: "a".into(),
            kind: ServerKind::Paper,
            loader: None,
            game: "26.4.1".into(),
            build: None,
            memory_mb: 1024,
            java: JavaChoice::Auto,
            parent_dir: None,
            // Refused before anything is asked of anyone.
            eula_accepted: false,
        });
        let mut jobs = backend.jobs();
        gpui_kit::block_on(async {
            jobs.wait_for(|jobs| {
                jobs.iter().any(|job| {
                    job.id == id && !matches!(job.state, mcsm_core::jobs::JobState::Active)
                })
            })
            .await
            .unwrap();
        });
        backend.retry_job(id);
        assert_eq!(backend.jobs().borrow().len(), 2);
    }

    /// Lists a server that cannot start: nothing of it is there.
    /// A server that is off, with an operator of level 2.
    fn with_an_operator(backend: &CoreBackend, dir: &Path) -> Account {
        add(backend, dir, "a");
        let who = Account {
            name: "jeb_".to_string(),
            uuid: mcsm_core::people::offline_uuid("jeb_"),
        };
        std::fs::write(dir.join("server.properties"), "online-mode=false\n").unwrap();
        let ops = format!(
            r#"[{{"uuid":"{}","name":"jeb_","level":2,"bypassesPlayerLimit":false}}]"#,
            who.uuid
        );
        std::fs::write(dir.join("ops.json"), ops).unwrap();
        who
    }

    fn level_of(backend: &CoreBackend, name: &str) -> Option<u8> {
        let people = gpui_kit::block_on(backend.people("a")).unwrap();
        let person = people.persons.iter().find(|person| person.name == name);
        person.and_then(|person| person.op)
    }

    #[test]
    fn the_players_of_a_server_that_is_off_are_read_and_changed_in_its_files() {
        let (temp, _runtime, backend) = core();
        let dir = temp.path().join("home").join("MinecraftServers").join("a");
        let who = with_an_operator(&backend, &dir);
        assert_eq!(level_of(&backend, "jeb_"), Some(2));

        let done = gpui_kit::block_on(backend.edit_people("a", lists::Edit::Deop(who.clone())));
        let Ok(Changed::Done(Some(way))) = done else {
            panic!("{done:?}");
        };
        assert_eq!(level_of(&backend, "jeb_"), None);
        // A command of a running server could not bring the level back.
        let undone = gpui_kit::block_on(backend.undo_people("a", way));
        assert_eq!(undone.unwrap(), Changed::Done(None));
        assert_eq!(level_of(&backend, "jeb_"), Some(2));

        let found = gpui_kit::block_on(backend.find_player("a", "jeb_".to_string()));
        assert_eq!(found.unwrap(), Found::Account(who));
        let kicked = gpui_kit::block_on(backend.kick("a", "jeb_".to_string(), None));
        assert!(matches!(kicked, Err(Error::NotRunning(_))), "{kicked:?}");
    }

    #[test]
    fn a_running_server_offers_no_way_back_that_its_commands_cannot_go() {
        let (temp, _runtime, backend) = core();
        let dir = temp.path().join("home").join("MinecraftServers").join("a");
        let who = with_an_operator(&backend, &dir);
        let back = lists::edit(&dir, &lists::Edit::Deop(who.clone()), SystemTime::now());
        let back = back.unwrap().unwrap();
        // `op` gives the level of the server, not the 2 that was there.
        assert_eq!(way_back(Some(back.clone()), true), None);
        assert_eq!(
            way_back(Some(back.clone()), false),
            Some(WayBack::Lists(back))
        );

        let allowed = lists::edit(&dir, &lists::Edit::Allow(who), SystemTime::now());
        let allowed = allowed.unwrap().unwrap();
        assert_eq!(
            way_back(Some(allowed.clone()), true),
            Some(WayBack::Lists(allowed))
        );
    }

    fn add(backend: &CoreBackend, dir: &Path, id: &str) {
        let config: ServerConfig = serde_json::from_value(serde_json::json!({
            "schema": 1, "id": id, "name": id, "kind": "paper", "loader": null,
            "game": "26.4.1", "build": "1", "java": "auto", "java_major": 25,
            "memory_mb": 1024, "jvm_args": "", "launch": { "jar": { "file": "s.jar" } },
            "color": 0
        }))
        .unwrap();
        backend.ctx.store.add(dir, &config).unwrap();
    }

    #[test]
    fn nothing_is_written_for_the_user_into_a_server_whose_restore_is_unfinished() {
        let (temp, _runtime, backend) = core();
        let dir = temp.path().join("a");
        add(&backend, &dir, "a");
        // The start of the app looks for such a record too, and would see to it.
        started(&backend);
        std::fs::write(dir.join("server.properties"), "motd=then\n").unwrap();
        let outside = temp.path().join("new.txt");
        std::fs::write(&outside, "new").unwrap();
        // A backup was being put back into its folder when the app ended, or is
        // being put back now.
        let record = backend.ctx.paths.state.join("restoring").join("a.json");
        std::fs::create_dir_all(record.parent().unwrap()).unwrap();
        let unfinished = r#"{"schema":1,"id":"8e5a4b0e-3f0b-4c57-9d0c-6a1f5a1f0c11","done":false,"units":[],"files":[]}"#;
        std::fs::write(&record, unfinished).unwrap();

        let settings = gpui_kit::block_on(backend.config_files("a"));
        let is_settings = |file: &ConfigFile| file.path == "server.properties";
        let settings = settings.into_iter().find(is_settings).unwrap();
        let files = backend.files("a");
        let written = || {
            let (then, now) = ("motd=then\n".to_string(), "motd=now\n".to_string());
            let confirmed = Confirmed {
                off: true,
                last_run: None,
                entries: None,
            };
            let saved = backend.save_config("a", &settings, Vec::new());
            let saved_raw = backend.save_config_raw("a", &settings, then, now);
            let made = files.create_dir(RelPath::parse("new").unwrap());
            let put_in = files.import(
                vec![outside.clone()],
                RelPath::root(),
                OnConflict::Ask,
                confirmed,
            );
            [
                ("save", gpui_kit::block_on(saved).map(drop)),
                ("save as text", gpui_kit::block_on(saved_raw).map(drop)),
                ("new folder", gpui_kit::block_on(made)),
                ("put in", gpui_kit::block_on(put_in).map(drop)),
            ]
        };
        for (what, written) in written() {
            assert!(
                matches!(written, Err(Error::RestoreUnfinished(_))),
                "{what}: {written:?}"
            );
        }
        // Nothing of it is there, not even a copy that waits beside.
        let mut names: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        assert_eq!(names, ["server.json", "server.properties"]);
        let settings_now = std::fs::read_to_string(dir.join("server.properties"));
        assert_eq!(settings_now.unwrap(), "motd=then\n");

        std::fs::remove_file(&record).unwrap();
        for (what, written) in written() {
            assert!(written.is_ok(), "{what}: {written:?}");
        }
        assert!(dir.join("new").is_dir() && dir.join("new.txt").is_file());
    }

    #[test]
    fn a_stop_after_a_start_wins_whatever_runs_first() {
        let (temp, _runtime, backend) = core();
        add(&backend, &temp.path().join("a"), "a");
        for how in ["start", "restart"] {
            for asked in ["stop", "stop_all"] {
                // The start is slow to get going: the stop is done first.
                let gate = backend.hold_starts();
                let starting = match how {
                    "start" => backend.start("a", false),
                    _ => backend.restart("a", None),
                };
                match asked {
                    "stop" => gpui_kit::block_on(backend.stop("a")).unwrap(),
                    _ => gpui_kit::block_on(backend.stop_all(Duration::from_secs(5))),
                }
                gate.send_replace(false);
                let result = gpui_kit::block_on(starting);
                assert!(
                    matches!(result, Err(StartError::Other(Error::Cancelled))),
                    "{how}, {asked}: {result:?}"
                );
                assert_eq!(backend.state("a").borrow().state, RunState::Stopped);
                // Windows goes on after all.
                backend.session_goes_on();
            }
        }
        // A start that is asked for after a stop goes on, and finds that there
        // is nothing to start.
        gpui_kit::block_on(backend.stop("a")).unwrap();
        backend.hold_starts().send_replace(false);
        let result = gpui_kit::block_on(backend.start("a", false));
        assert!(matches!(result, Err(StartError::Problems(_))), "{result:?}");
    }

    #[test]
    fn a_stop_that_comes_while_a_start_launches_stops_what_was_launched() {
        let asked = Arc::new(watch::Sender::new(0));
        let kept = asked.clone();
        let stopped_again = Arc::new(Mutex::new(false));
        let (stops, again) = (asked.subscribe(), stopped_again.clone());
        let result = gpui_kit::block_on(unless_stopped(
            stops,
            async move {
                asked.send_replace(1);
                Ok(())
            },
            async move {
                *again.lock().unwrap() = true;
                Ok(())
            },
        ));
        assert!(result.is_ok());
        assert!(*stopped_again.lock().unwrap());
        drop(kept);
    }

    #[test]
    fn files_are_opened_anew_for_a_server_that_is_listed_elsewhere() {
        let (temp, _runtime, backend) = core();
        let (first, second) = (temp.path().join("first"), temp.path().join("second"));
        add(&backend, &first, "a");
        std::fs::write(first.join("one.txt"), "").unwrap();
        let files = backend.files("a");
        let names = || {
            let listed = gpui_kit::block_on(files.list(RelPath::root())).unwrap();
            listed
                .into_iter()
                .map(|entry| entry.name)
                .collect::<Vec<_>>()
        };
        assert!(names().contains(&"one.txt".to_string()));

        backend.ctx.store.forget("a").unwrap();
        add(&backend, &second, "a");
        std::fs::write(second.join("two.txt"), "").unwrap();
        let now = names();
        assert!(now.contains(&"two.txt".to_string()), "{now:?}");
        assert!(!now.contains(&"one.txt".to_string()), "{now:?}");
    }

    #[test]
    fn what_is_noted_of_the_contents_stays_off_the_list_and_goes_to_the_bin() {
        let (temp, _runtime, backend) = core();
        let dir = temp.path().join("a");
        add(&backend, &dir, "a");
        let content = backend.ctx.paths.state.join("content");
        std::fs::create_dir_all(&content).unwrap();
        let record = content.join("a.json");
        std::fs::write(&record, "{}").unwrap();
        gpui_kit::block_on(backend.forget("a")).unwrap();
        assert!(record.is_file());

        // A folder that is gone is only unlisted: nothing goes to the Recycle
        // Bin of this PC.
        std::fs::remove_file(dir.join("server.json")).unwrap();
        add(&backend, &dir, "a");
        std::fs::remove_dir_all(&dir).unwrap();
        gpui_kit::block_on(backend.trash("a")).unwrap();
        assert!(!record.exists());
    }

    #[test]
    fn a_server_that_is_removed_takes_its_history_with_it() {
        for how in ["forget", "trash"] {
            let (temp, _runtime, backend) = core();
            let dir = temp.path().join("a");
            add_with_world(&backend, &dir, "a", true);
            gpui_kit::block_on(backend.back_up("a", String::new())).unwrap();
            let marks = || backend.supervisor.overview("a").borrow().marks.len();
            assert_eq!(marks(), 1);
            if how == "forget" {
                gpui_kit::block_on(backend.forget("a")).unwrap();
            } else {
                // Nothing goes to the Recycle Bin of this PC.
                std::fs::remove_dir_all(&dir).unwrap();
                gpui_kit::block_on(backend.trash("a")).unwrap();
            }
            assert_eq!(marks(), 0, "{how}");
        }
    }

    #[test]
    fn files_are_opened_anew_once_a_server_was_listed_or_unlisted() {
        for how in ["forget", "trash", "relist"] {
            let (temp, _runtime, backend) = core();
            let dir = temp.path().join("a");
            add(&backend, &dir, "a");
            std::fs::write(dir.join("one.txt"), "").unwrap();
            let files = backend.files("a");
            let names = || {
                let listed = gpui_kit::block_on(files.list(RelPath::root()));
                listed.map(|listed| listed.into_iter().map(|e| e.name).collect::<Vec<_>>())
            };
            assert!(names().unwrap().contains(&"one.txt".to_string()));

            // Another folder in its place, with the same path, id and launch
            // file.
            let config = std::fs::read(dir.join("server.json")).unwrap();
            let replace = || {
                if dir.exists() {
                    std::fs::remove_dir_all(&dir).unwrap();
                }
                std::fs::create_dir(&dir).unwrap();
                std::fs::write(dir.join("two.txt"), "").unwrap();
            };
            match how {
                "forget" => {
                    gpui_kit::block_on(backend.forget("a")).unwrap();
                    replace();
                    add(&backend, &dir, "a");
                }
                "trash" => {
                    // A folder that is gone is only unlisted: nothing goes to
                    // the Recycle Bin.
                    std::fs::remove_dir_all(&dir).unwrap();
                    gpui_kit::block_on(backend.trash("a")).unwrap();
                    replace();
                    add(&backend, &dir, "a");
                }
                _ => {
                    backend.ctx.store.forget("a").unwrap();
                    replace();
                    std::fs::write(dir.join("server.json"), &config).unwrap();
                    gpui_kit::block_on(backend.relist(dir.clone(), Seen::of(&dir).unwrap()))
                        .unwrap();
                }
            }
            let now = names();
            assert!(
                now.as_ref()
                    .is_ok_and(|now| now.contains(&"two.txt".to_string())),
                "{how}: {now:?}"
            );
        }
    }

    #[test]
    fn a_server_keeps_its_files_where_nothing_was_listed_or_unlisted() {
        for how in ["import", "forget", "trash"] {
            let (temp, _runtime, backend) = core();
            let dir = temp.path().join("a");
            add(&backend, &dir, "a");
            let files = backend.files("a");
            let list = || gpui_kit::block_on(files.list(RelPath::root()));
            list().unwrap();

            // Another folder takes its place without the list knowing. Files
            // that were kept still notice; files opened anew would not.
            let config = std::fs::read(dir.join("server.json")).unwrap();
            std::fs::remove_dir_all(&dir).unwrap();
            if how != "import" {
                // The list cannot be written, so it fails to be unlisted. The
                // folder is gone, so nothing goes to the Recycle Bin.
                let saved = temp.path().join("local");
                let list_file = find(&saved, "servers.json").unwrap();
                std::fs::remove_file(&list_file).unwrap();
                std::fs::create_dir(&list_file).unwrap();
                let done = match how {
                    "forget" => gpui_kit::block_on(backend.forget("a")),
                    _ => gpui_kit::block_on(backend.trash("a")),
                };
                assert!(done.is_err(), "{how}: {done:?}");
            }
            std::fs::create_dir(&dir).unwrap();
            std::fs::write(dir.join("server.json"), &config).unwrap();
            let kept = |when: &str| {
                let listed = list();
                assert!(
                    matches!(listed, Err(Error::RootChanged(_))),
                    "{how}, {when}: {listed:?}"
                );
            };
            if how == "import" {
                // One of a folder that is not there, which fails.
                let id = backend.import(ImportRequest {
                    seen: Seen::of(&dir).unwrap(),
                    dir: temp.path().join("none"),
                    name: "b".into(),
                    kind: ServerKind::Paper,
                    loader: None,
                    game: "26.4.1".into(),
                    build: None,
                    memory_mb: 1024,
                    java: JavaChoice::Auto,
                    launch: LaunchSpec::Jar {
                        file: "s.jar".into(),
                    },
                    eula_accepted: false,
                });
                kept("while it runs");
                let mut jobs = backend.jobs();
                gpui_kit::block_on(jobs.wait_for(|jobs| {
                    jobs.iter().any(|job| {
                        job.id == id && matches!(job.state, mcsm_core::jobs::JobState::Failed(_))
                    })
                }))
                .unwrap();
            }
            kept("after it failed");
        }
    }

    /// The file of this name somewhere under `dir`.
    fn find(dir: &Path, name: &str) -> Option<PathBuf> {
        for entry in std::fs::read_dir(dir).ok()?.flatten() {
            let path = entry.path();
            if path.is_dir() {
                if let Some(found) = find(&path, name) {
                    return Some(found);
                }
            } else if entry.file_name() == name {
                return Some(path);
            }
        }
        None
    }

    #[test]
    fn a_server_that_does_not_run_is_not_killed_and_takes_no_command() {
        let (_temp, _runtime, backend) = core();
        // There is no such stop, which is no error.
        gpui_kit::block_on(backend.kill_stopping("x", SystemTime::now())).unwrap();
        assert!(matches!(
            gpui_kit::block_on(backend.send("x", Some(1), "say hi")),
            Err(Error::NotRunning(_))
        ));
        gpui_kit::block_on(backend.stop_all(Duration::from_secs(1)));
    }

    const PATIENCE: Duration = Duration::from_secs(20);

    fn runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap()
    }

    fn paths_in(temp: &tempfile::TempDir) -> Paths {
        Paths::with_roots(&temp.path().join("home"), &temp.path().join("local"))
    }

    /// Lists a server that is off and has a world, but nothing to start it with.
    fn add_with_world(backend: &CoreBackend, dir: &Path, id: &str, on_stop: bool) {
        add(backend, dir, id);
        std::fs::create_dir(dir.join("world")).unwrap();
        std::fs::write(dir.join("world").join("level.dat"), [7; 3000]).unwrap();
        let plans = &backend.ctx.plans;
        let set = plans.change(id, |plans| {
            plans.backup.on_stop = on_stop;
            Ok(())
        });
        set.unwrap();
    }

    fn read_note(file: &Path) -> Vec<String> {
        read_owed(file).into_iter().map(|owed| owed.id).collect()
    }

    /// Has Windows begin to end while these run, as far as the note goes.
    fn windows_ends(backend: &CoreBackend, running: &[&str]) {
        let before = std::mem::replace(&mut *locked(&backend.joined.session), true);
        let running = running.iter().map(|id| id.to_string()).collect();
        backend.joined.leave_note(running);
        *locked(&backend.joined.session) = before;
    }

    fn automatic(backend: &CoreBackend, id: &str) -> Vec<backup::BackupInfo> {
        gpui_kit::block_on(backend.backups(id))
            .unwrap()
            .auto
            .backups
    }

    /// Waits until `is_so`, which it has to be before long.
    fn until(what: &str, is_so: impl Fn() -> bool) {
        let end = std::time::Instant::now() + PATIENCE;
        while !is_so() {
            assert!(std::time::Instant::now() < end, "never: {what}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Waits until the start of the app has made up for what was noted: it would
    /// read a note that is written meanwhile, and make that backup too.
    fn started(backend: &CoreBackend) {
        gpui_kit::block_on(backend.servers());
        let work = backend.backup_work();
        until("nothing is in hand", || *work.borrow() == 0);
    }

    /// Waits until it has looked at the backups it made. Until then it has their folder
    /// for itself, also once it is gone: to be called before the app is opened anew.
    fn looked_at(backend: &CoreBackend, runtime: &tokio::runtime::Runtime) {
        let looked = backend.joined.backups.all_looked_at();
        let looked = runtime.block_on(async { tokio::time::timeout(PATIENCE, looked).await });
        looked.expect("the backups are still looked at");
    }

    /// Opening one that is there would bring up Explorer, so only those that are
    /// not opened are asked for.
    #[test]
    fn the_folder_of_the_backups_is_not_opened_when_it_is_away_or_a_link() {
        let temp = tempfile::tempdir().unwrap();
        let runtime = runtime();
        let backend = CoreBackend::open(&paths_in(&temp), runtime.handle().clone()).unwrap();
        add_with_world(&backend, &temp.path().join("a"), "a", false);
        let open = || gpui_kit::block_on(backend.open_backup_folder("a"));
        assert_eq!(open(), Err(OpenError::Gone), "there is none yet");

        gpui_kit::block_on(backend.back_up("a", String::new())).unwrap();
        let dir = backend.ctx.plans.get("a").unwrap().backup.dir.unwrap();
        let away = temp.path().join("away");
        std::fs::rename(&dir, &away).unwrap();
        assert_eq!(open(), Err(OpenError::Gone), "it was moved");

        let made = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .args([&dir, &away])
            .stdout(std::process::Stdio::null())
            .status()
            .unwrap();
        assert!(made.success());
        let opened = open();
        std::fs::remove_dir(&dir).unwrap();
        assert_eq!(opened, Err(OpenError::Link));
    }

    #[test]
    fn only_a_listed_backup_is_shown() {
        let temp = tempfile::tempdir().unwrap();
        let runtime = runtime();
        let backend = CoreBackend::open(&paths_in(&temp), runtime.handle().clone()).unwrap();
        add_with_world(&backend, &temp.path().join("a"), "a", false);
        // Nothing was backed up yet, and then something was.
        for made in [false, true] {
            if made {
                gpui_kit::block_on(backend.back_up("a", String::new())).unwrap();
            }
            for name in ["other.zip", "..", "../backup.json"] {
                let shown = gpui_kit::block_on(backend.show_backup("a", name));
                assert_eq!(shown, Err(OpenError::Gone), "{name}, {made}");
            }
        }
    }

    /// A folder in which nothing can be made, until dropped. It lies deeper than
    /// a drive, so it is never given and no prompt of Windows can come of it.
    struct Unwritable(PathBuf);

    impl Unwritable {
        fn new(folder: &Path) -> Unwritable {
            std::fs::create_dir_all(folder).unwrap();
            icacls(folder, &["/deny", "*S-1-1-0:(OI)(CI)(WD,AD)"]);
            Unwritable(folder.to_path_buf())
        }
    }

    impl Drop for Unwritable {
        fn drop(&mut self) {
            icacls(&self.0, &["/remove:d", "*S-1-1-0", "/T"]);
        }
    }

    fn icacls(folder: &Path, told: &[&str]) {
        let done = std::process::Command::new("icacls")
            .arg(folder)
            .args(told)
            .arg("/Q")
            .output()
            .unwrap();
        assert!(done.status.success(), "{done:?}");
    }

    #[test]
    fn a_folder_without_rights_is_told_to_the_screens_before_a_work() {
        let (temp, _runtime, backend) = core();
        let locked = temp.path().join("locked");
        let _lock = Unwritable::new(&locked);
        let open = temp.path().join("open");
        let never = |told: &Result<()>| matches!(told, Err(Error::NoRights(_)));

        let check = |folder: &Path| {
            gpui_kit::block_on(backend.check_folder_rights(folder.to_path_buf(), Use::Servers))
        };
        assert!(never(&check(&locked)), "{:?}", check(&locked));
        check(&open).unwrap();
        // What needs nothing is not asked of Windows.
        gpui_kit::block_on(backend.allow_folder(open.clone(), Use::Servers, None)).unwrap();

        let parent = |folder: &Path| gpui_kit::block_on(backend.check_parent(folder.to_path_buf()));
        let is = parent(&locked.join("new"));
        assert!(!is.writable);
        assert!(matches!(is.rights, Need::Never(_)), "{:?}", is.rights);
        assert_eq!(parent(&open).rights, Need::Nothing);
    }

    #[test]
    fn an_automatic_backup_that_failed_is_made_anew_for_what_it_was_made() {
        let (temp, _runtime, backend) = core();
        add_with_world(&backend, &temp.path().join("a"), "a", false);
        let locked = temp.path().join("locked");
        let lock = Unwritable::new(&locked);
        let mut settings = backend.ctx.store.settings();
        settings.servers_dir = locked.clone();
        backend.ctx.store.save_settings(&settings).unwrap();
        let told = gpui_kit::block_on(backend.check_backup_folder("a"));
        assert!(matches!(told, Err(Error::NoRights(_))), "{told:?}");
        let cause = Cause::Every { minutes: 180 };
        assert!(gpui_kit::block_on(backend.back_up_auto("a", cause.clone())).is_err());
        let failed = backend.take_failed_backups();
        let [job] = failed.as_slice() else {
            panic!("{failed:?}");
        };

        drop(lock);
        gpui_kit::block_on(backend.check_backup_folder("a")).unwrap();
        let taken = backend.take_backup_cause(job.id).unwrap();
        assert_eq!(backend.take_backup_cause(job.id), None);
        let made = gpui_kit::block_on(backend.back_up_auto("a", taken)).unwrap();

        assert!(
            matches!(&made, Auto::Made(info) if info.cause == cause),
            "{made:?}"
        );
    }

    #[test]
    fn a_stop_for_a_restart_makes_no_backup() {
        let temp = tempfile::tempdir().unwrap();
        let runtime = runtime();
        let backend = CoreBackend::open(&paths_in(&temp), runtime.handle().clone()).unwrap();
        add_with_world(&backend, &temp.path().join("a"), "a", true);
        started(&backend);
        // What the server does, as whoever runs it would tell.
        let states = watch::Sender::new(RunSnapshot::STOPPED);
        let seen = watch::Sender::new(None);
        let joined = backend.joined.clone();
        runtime.spawn(see_to_ends(
            Arc::downgrade(&joined),
            "a".to_string(),
            states.subscribe(),
            seen.clone(),
        ));
        let run_ending = |number: u64, end: RunState, killed: bool| {
            states.send_replace(RunSnapshot {
                state: RunState::Running {
                    since: SystemTime::now(),
                },
                run: Some(number),
                last_run: Some(number),
                killed: false,
                asked: false,
            });
            states.send_replace(RunSnapshot {
                state: end,
                run: None,
                last_run: Some(number),
                killed,
                asked: false,
            });
            until("its end is seen to", || *seen.borrow() == Some(number));
        };
        let run = |number: u64, end: RunState| run_ending(number, end, false);
        let crashed = RunState::Crashed {
            code: Some(1),
            report: None,
        };

        run(1, RunState::Stopped);
        let made = automatic(&backend, "a");
        assert_eq!(made.len(), 1, "an ordinary stop");
        assert_eq!(made[0].cause, Cause::OnStop);
        let note = backend.ctx.paths.state.join(NOTE_FILE);
        assert!(!note.exists(), "nothing is left to make up for");

        joined.ended_to_start_again("a", Some(2), false);
        run(2, RunState::Stopped);
        assert_eq!(automatic(&backend, "a").len(), 1, "a stop for a restart");
        run(3, crashed);
        assert_eq!(automatic(&backend, "a").len(), 1, "a crash");
        // Windows ends: there is no time for it.
        *locked(&joined.session) = true;
        run(4, RunState::Stopped);
        *locked(&joined.session) = false;
        assert_eq!(automatic(&backend, "a").len(), 1, "the end of Windows");
        assert_eq!(read_note(&note), ["a"], "the next start makes up for it");
        let plans = &backend.ctx.plans;
        let switch = |on: bool| {
            let set = plans.change("a", |plans| {
                plans.backup.on_stop = on;
                Ok(())
            });
            set.unwrap();
        };
        switch(false);
        run(5, RunState::Stopped);
        assert_eq!(automatic(&backend, "a").len(), 1, "the user wants none");

        switch(true);
        run(6, RunState::Stopped);
        assert_eq!(automatic(&backend, "a").len(), 2, "the next ordinary stop");
        // The user ended it by force: its world may be half written.
        run_ending(7, RunState::Stopped, true);
        assert_eq!(automatic(&backend, "a").len(), 2, "ended by force");
        run(8, RunState::Stopped);
        assert_eq!(automatic(&backend, "a").len(), 3);
        // A stop is over for whoever asked for it only once its backup is.
        runtime.block_on(async {
            let seen_to = joined.until_seen_to("a", 8);
            tokio::time::timeout(PATIENCE, seen_to).await.unwrap();
        });
    }

    #[test]
    fn the_end_of_windows_leaves_a_note_and_the_next_start_backs_up_once() {
        let temp = tempfile::tempdir().unwrap();
        let paths = paths_in(&temp);
        let note = paths.state.join(NOTE_FILE);
        {
            let runtime = runtime();
            let backend = CoreBackend::open(&paths, runtime.handle().clone()).unwrap();
            add_with_world(&backend, &temp.path().join("a"), "a", true);
            add_with_world(&backend, &temp.path().join("b"), "b", false);
            started(&backend);
            // Windows ends while both run.
            windows_ends(&backend, &["a", "b"]);
            assert_eq!(read_note(&note), ["a"], "only the one that is backed up");
            gpui_kit::block_on(backend.stop_all(Duration::from_secs(5)));
            assert!(*locked(&backend.joined.session));
            assert_eq!(read_note(&note), ["a"]);
            assert!(
                automatic(&backend, "a").is_empty(),
                "there is no time for it"
            );
        }
        {
            let runtime = runtime();
            let backend = CoreBackend::open(&paths, runtime.handle().clone()).unwrap();
            until("it is made up for", || automatic(&backend, "a").len() == 1);
            assert_eq!(automatic(&backend, "a")[0].cause, Cause::OnStop);
            // It is taken off only after the backup is there to be seen.
            until("the note is taken off", || !note.exists());
            assert!(automatic(&backend, "b").is_empty());
            looked_at(&backend, &runtime);
        }
        let runtime = runtime();
        let backend = CoreBackend::open(&paths, runtime.handle().clone()).unwrap();
        started(&backend);
        assert_eq!(automatic(&backend, "a").len(), 1, "once");

        // Windows goes on after all: what was left out is done now.
        *locked(&backend.joined.session) = true;
        windows_ends(&backend, &["a"]);
        backend.session_goes_on();
        until("it is made up for", || automatic(&backend, "a").len() == 2);
        assert!(!*locked(&backend.joined.session));
        until("the note is taken off", || !note.exists());
    }

    /// What a Java that was stopped has left goes behind, and what is not the app's stays.
    #[test]
    fn what_is_left_of_a_java_goes_after_the_start() {
        let temp = tempfile::tempdir().unwrap();
        let runtime = runtime();
        let java = paths_in(&temp).java;
        let left = java.join(format!("mojang-21-jre.mcsm-stage-{}", "0".repeat(32)));
        std::fs::create_dir_all(&left).unwrap();
        std::fs::write(left.join("held"), b"").unwrap();
        std::fs::write(left.join("a.zip"), b"packed").unwrap();
        std::fs::create_dir_all(java.join("mojang-21-jre")).unwrap();
        let _backend = CoreBackend::open(&paths_in(&temp), runtime.handle().clone()).unwrap();
        until("it is swept", || !left.exists());
        assert!(java.join("mojang-21-jre").exists());
    }

    type Reached = std::sync::mpsc::Receiver<()>;
    type GoOn = std::sync::mpsc::Sender<()>;

    /// A backend whose backups are held when they come to copying, with the
    /// server "a", which is off.
    fn holding_copies(
        temp: &tempfile::TempDir,
        runtime: &tokio::runtime::Runtime,
    ) -> (CoreBackend, Reached, GoOn) {
        let (reached, is_reached) = std::sync::mpsc::channel();
        let (go_on, may_go_on) = std::sync::mpsc::channel::<()>();
        let (reached, may_go_on) = (Mutex::new(reached), Mutex::new(may_go_on));
        let options = backup::service::Options {
            on_step: Arc::new(move |step| {
                if step == backup::service::Step::Copying {
                    reached.lock().unwrap().send(()).unwrap();
                    may_go_on.lock().unwrap().recv().unwrap();
                }
            }),
            ..Default::default()
        };
        let ctx = ctx_of(&paths_in(temp)).unwrap();
        let backend = CoreBackend::with(ctx, runtime.handle().clone(), options, true);
        add_with_world(&backend, &temp.path().join("a"), "a", false);
        (backend, is_reached, go_on)
    }

    #[test]
    fn an_agreed_start_waits_for_a_backup_too() {
        let temp = tempfile::tempdir().unwrap();
        let runtime = runtime();
        let (backend, is_reached, go_on) = holding_copies(&temp, &runtime);

        let backing_up = backend.back_up("a", String::new());
        is_reached.recv_timeout(PATIENCE).unwrap();
        let starting = runtime.spawn(backend.start_agreeing("a", false));
        std::thread::sleep(Duration::from_millis(300));
        assert!(!starting.is_finished(), "it waits for the backup");

        go_on.send(()).unwrap();
        gpui_kit::block_on(backing_up).unwrap();
        let started = runtime.block_on(starting).unwrap();
        assert!(
            matches!(started, Err(StartError::Problems(_))),
            "{started:?}"
        );
        let eula = temp.path().join("a").join("eula.txt");
        assert_eq!(std::fs::read_to_string(eula).unwrap(), "eula=true\n");
    }

    #[test]
    fn a_start_refused_for_a_change_that_has_just_ended_is_tried_once_more() {
        let mut again = Again::new();
        assert!(again.after_changing(false), "it ended in that moment");
        assert!(!again.after_changing(false), "and no more often");
        assert!(again.after_changing(true), "one that goes on is waited for");
    }

    fn off_after(run: u64) -> RunSnapshot {
        RunSnapshot {
            state: RunState::Stopped,
            run: None,
            last_run: Some(run),
            killed: false,
            asked: false,
        }
    }

    #[test]
    fn nothing_is_started_once_windows_ends() {
        let (temp, runtime, backend) = core();
        let dir = temp.path().join("a");
        add(&backend, &dir, "a");
        gpui_kit::block_on(backend.stop_all(Duration::from_secs(1)));
        let refused = |started: Result<(), StartError>| {
            assert!(
                matches!(started, Err(StartError::Other(Error::Cancelled))),
                "{started:?}"
            );
        };
        refused(gpui_kit::block_on(backend.start("a", false)));
        refused(gpui_kit::block_on(backend.restart("a", None)));
        refused(gpui_kit::block_on(backend.start_agreeing("a", false)));
        assert!(!dir.join("eula.txt").exists());
        // By a schedule, or after a crash.
        let stops = Hands::stops(&*backend.joined, "a");
        refused(runtime.block_on(Hands::start(&*backend.joined, "a", stops)));

        // Windows goes on after all.
        backend.session_goes_on();
        let started = gpui_kit::block_on(backend.start("a", false));
        assert!(
            matches!(started, Err(StartError::Problems(_))),
            "{started:?}"
        );
    }

    #[test]
    fn every_way_to_start_applies_what_waits() {
        let (temp, runtime, backend) = core();
        let dir = temp.path().join("a");
        add(&backend, &dir, "a");
        started(&backend);
        let (on, off) = (
            dir.join("world/datapacks/pack"),
            dir.join("world/datapacks-disabled/pack"),
        );
        let waits = backend.ctx.paths.state.join("content/a.next.json");
        // A data pack that is a folder waits to be turned off: that takes no
        // internet and no Recycle Bin.
        let wait = || {
            std::fs::create_dir_all(&on).unwrap();
            std::fs::write(on.join("pack.mcmeta"), "{}").unwrap();
            // Which folder it is: one of that name is not enough.
            let id = mcsm_core::content::folder_id(&on).unwrap();
            let next = serde_json::json!({
                "schema": 1, "change": "c", "steps": [{
                    "kind": "datapack", "title": "pack",
                    "was": { "path": "world/datapacks/pack", "sha512": null, "id": id },
                    "then": {
                        "path": "world/datapacks-disabled/pack", "sha512": null, "id": id,
                    },
                }],
            });
            std::fs::create_dir_all(waits.parent().unwrap()).unwrap();
            std::fs::write(&waits, next.to_string()).unwrap();
        };
        let hands: &dyn Hands = &*backend.joined;
        // By the user, by a restart, by a schedule and after a crash.
        for way in 0..4 {
            wait();
            let started = match way {
                0 => gpui_kit::block_on(backend.start("a", false)),
                1 => gpui_kit::block_on(backend.restart("a", None)),
                2 => runtime.block_on(hands.start("a", hands.stops("a"))),
                _ => runtime.block_on(hands.start_after_crash("a", 1, hands.stops("a"))),
            };
            // It has nothing to be started with, which is found after that.
            assert!(
                matches!(started, Err(StartError::Problems(_))),
                "{way}: {started:?}"
            );
            assert!(off.join("pack.mcmeta").exists(), "{way}");
            assert!(!on.exists() && !waits.exists(), "{way}");
            assert!(!dir.join(".mcsm-restore").exists(), "{way}");
            std::fs::remove_dir_all(&off).unwrap();
        }
        assert_eq!(backend.take_content_left(), Vec::new());

        // What cannot be done for what the user did meanwhile is told, and
        // keeps the server from nothing.
        wait();
        std::fs::remove_dir_all(&on).unwrap();
        let started = gpui_kit::block_on(backend.start("a", false));
        assert!(
            matches!(started, Err(StartError::Problems(_))),
            "{started:?}"
        );
        let pack = Left {
            title: "pack".to_string(),
            why: mcsm_core::content::Why::Changed,
        };
        let left = vec![("a".to_string(), vec![pack])];
        assert_eq!(backend.take_content_left(), left);
        assert_eq!(backend.take_content_left(), Vec::new());
    }

    #[test]
    fn a_start_of_a_schedule_is_given_up_for_a_stop_since_it_was_asked_for() {
        let (temp, runtime, backend) = core();
        add(&backend, &temp.path().join("a"), "a");
        let hands: &dyn Hands = &*backend.joined;
        let given_up = |started: Result<(), StartError>| {
            assert!(
                matches!(started, Err(StartError::Other(Error::Cancelled))),
                "{started:?}"
            );
        };
        let goes_on = |started: Result<(), StartError>| {
            assert!(
                matches!(started, Err(StartError::Problems(_))),
                "{started:?}"
            );
        };
        let asked = hands.stops("a");
        // Its own stop, and what the user does with another server.
        runtime.block_on(hands.stop("a", true)).unwrap();
        gpui_kit::block_on(backend.stop("b")).unwrap();
        goes_on(runtime.block_on(hands.start("a", asked)));
        gpui_kit::block_on(backend.stop("a")).unwrap();
        given_up(runtime.block_on(hands.start("a", asked)));
        given_up(runtime.block_on(hands.start_after_crash("a", 1, asked)));
        // What is asked for after it.
        goes_on(gpui_kit::block_on(backend.start("a", false)));
        let asked = hands.stops("a");
        goes_on(runtime.block_on(hands.start("a", asked)));
        // Windows began to end, and goes on.
        gpui_kit::block_on(backend.stop_all(Duration::from_secs(1)));
        backend.session_goes_on();
        given_up(runtime.block_on(hands.start("a", asked)));
    }

    #[test]
    fn no_start_is_let_in_once_the_app_is_about_to_end() {
        let temp = tempfile::tempdir().unwrap();
        let runtime = runtime();
        let (backend, is_reached, go_on) = holding_copies(&temp, &runtime);
        started(&backend);
        let given_up = |started: Result<(), StartError>| {
            assert!(
                matches!(started, Err(StartError::Other(Error::Cancelled))),
                "{started:?}"
            );
        };
        // One that waits for a backup.
        let backing_up = backend.back_up("a", String::new());
        is_reached.recv_timeout(PATIENCE).unwrap();
        let joined = backend.joined.clone();
        let waiting = runtime.spawn(async move { Hands::start(&*joined, "a", 0).await });
        std::thread::sleep(Duration::from_millis(300));
        assert!(!waiting.is_finished());
        backend.take_starts(false);
        until("it is given up", || waiting.is_finished());
        given_up(runtime.block_on(waiting).unwrap());
        go_on.send(()).unwrap();
        gpui_kit::block_on(backing_up).unwrap();

        given_up(gpui_kit::block_on(backend.start("a", false)));
        given_up(gpui_kit::block_on(backend.restart("a", None)));
        given_up(runtime.block_on(Hands::start(&*backend.joined, "a", 0)));
        // It stays after all.
        backend.take_starts(true);
        let started = gpui_kit::block_on(backend.start("a", false));
        assert!(
            matches!(started, Err(StartError::Problems(_))),
            "{started:?}"
        );
    }

    /// As when a new version of the app is about to take its place, and then
    /// something is in the way after all.
    #[test]
    fn an_end_of_the_app_that_is_not_taken_gives_up_no_start() {
        let temp = tempfile::tempdir().unwrap();
        let runtime = runtime();
        let (backend, is_reached, go_on) = holding_copies(&temp, &runtime);
        started(&backend);
        // One that waits for a backup.
        let backing_up = backend.back_up("a", String::new());
        is_reached.recv_timeout(PATIENCE).unwrap();
        let joined = backend.joined.clone();
        let waiting = runtime.spawn(async move { Hands::start(&*joined, "a", 0).await });
        std::thread::sleep(Duration::from_millis(300));
        assert!(!waiting.is_finished());

        assert!(!backend.end_starts_unless(&mut || true));
        std::thread::sleep(Duration::from_millis(300));
        assert!(!waiting.is_finished(), "it still waits for the backup");
        go_on.send(()).unwrap();
        gpui_kit::block_on(backing_up).unwrap();
        // It gets as far as any start of this server: it is not given up.
        let started = runtime.block_on(waiting).unwrap();
        assert!(
            matches!(started, Err(StartError::Problems(_))),
            "{started:?}"
        );

        // With nothing in the way it is as when the app ends.
        assert!(backend.end_starts_unless(&mut || false));
        let started = gpui_kit::block_on(backend.start("a", false));
        assert!(
            matches!(started, Err(StartError::Other(Error::Cancelled))),
            "{started:?}"
        );
    }

    #[test]
    fn a_start_right_after_a_stop_waits_for_the_backup_that_is_owed() {
        let temp = tempfile::tempdir().unwrap();
        let runtime = runtime();
        let backend = CoreBackend::open(&paths_in(&temp), runtime.handle().clone()).unwrap();
        add_with_world(&backend, &temp.path().join("a"), "a", true);
        started(&backend);
        let states = watch::Sender::new(RunSnapshot::STOPPED);
        backend.joined.stand_in("a", states.subscribe());
        backend.joined.follow("a");

        // The server is off, and its backup has not even begun: it is not on
        // the list of what is done with the backups.
        let noting = backend.joined.noting.lock().unwrap();
        states.send_replace(off_after(1));
        let starting = runtime.spawn(backend.start("a", false));
        std::thread::sleep(Duration::from_millis(300));
        assert!(!starting.is_finished(), "the backup is owed first");
        assert!(automatic(&backend, "a").is_empty());

        drop(noting);
        let started = runtime.block_on(starting).unwrap();
        assert!(
            matches!(started, Err(StartError::Problems(_))),
            "{started:?}"
        );
        assert_eq!(automatic(&backend, "a").len(), 1);
    }

    #[test]
    fn a_server_has_one_watcher() {
        let (_temp, _runtime, backend) = core();
        let first = backend.joined.followed_by("a");
        assert!(first.is_some());
        // Whoever looks for one and finds none puts its own in, in one step.
        assert!(backend.joined.followed_by("a").is_none(), "one is there");
        drop(first);
        assert!(backend.joined.followed_by("a").is_some(), "it has ended");
    }

    #[test]
    fn nothing_is_stopped_once_windows_goes_on() {
        let temp = tempfile::tempdir().unwrap();
        // Nothing of it runs before this runtime is told to.
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let backend = CoreBackend::open(&paths_in(&temp), runtime.handle().clone()).unwrap();
        // Nobody was told to stop when Windows calls the end off.
        let stopping = backend.stop_all(Duration::from_secs(5));
        backend.session_goes_on();
        runtime.block_on(stopping);
        let begun = backend.joined.stops_begun.load(Ordering::SeqCst);
        assert_eq!(begun, 0, "a server started since would be stopped");

        // An end that stays one stops them.
        runtime.block_on(backend.stop_all(Duration::from_secs(5)));
        assert_eq!(backend.joined.stops_begun.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn a_disk_that_hangs_holds_up_neither_the_stop_nor_the_end() {
        let (_temp, runtime, backend) = core();
        started(&backend);
        let noting = backend.joined.noting.lock().unwrap();
        let stopping = runtime.spawn(backend.stop_all(Duration::from_secs(1)));
        until("they are told to stop", || {
            backend.joined.stops_begun.load(Ordering::SeqCst) == 1
        });
        until("the end goes on", || stopping.is_finished());
        drop(noting);
    }

    #[test]
    fn a_note_that_could_not_be_written_is_tried_again() {
        let temp = tempfile::tempdir().unwrap();
        let runtime = runtime();
        let backend = CoreBackend::open(&paths_in(&temp), runtime.handle().clone()).unwrap();
        add_with_world(&backend, &temp.path().join("a"), "a", true);
        started(&backend);
        let states = watch::Sender::new(RunSnapshot::STOPPED);
        backend.joined.stand_in("a", states.subscribe());
        backend.joined.follow("a");
        let note = backend.ctx.paths.state.join(NOTE_FILE);
        std::fs::create_dir(&note).unwrap();
        *locked(&backend.joined.session) = true;
        ends(&backend, &states, 1, 0, (true, false));
        let stopping = runtime.spawn(backend.stop_all(Duration::from_secs(20)));
        std::thread::sleep(Duration::from_millis(300));
        assert!(!stopping.is_finished(), "there is time left");
        std::fs::remove_dir(&note).unwrap();
        runtime.block_on(stopping).unwrap();
        assert_eq!(read_note(&note), ["a"]);

        // Without a note it is made up for all the same if Windows goes on.
        std::fs::remove_file(&note).unwrap();
        backend.session_goes_on();
        until("it is backed up", || automatic(&backend, "a").len() == 1);
    }

    #[test]
    fn a_server_whose_end_no_one_saw_is_backed_up_at_the_next_start() {
        let temp = tempfile::tempdir().unwrap();
        let paths = paths_in(&temp);
        let runtime = runtime();
        let backend = CoreBackend::open(&paths, runtime.handle().clone()).unwrap();
        for (id, on_stop) in [("a", true), ("b", false), ("c", true)] {
            add_with_world(&backend, &temp.path().join(id), id, on_stop);
        }
        started(&backend);
        drop(backend);
        // Windows ended with no note of it.
        let ends = r#"{"a":"unseen","b":"unseen","c":"bad"}"#;
        std::fs::write(paths.state.join("not-ended.json"), ends).unwrap();
        for _ in 0..2 {
            let backend = CoreBackend::open(&paths, runtime.handle().clone()).unwrap();
            started(&backend);
            let made = ["a", "b", "c"].map(|id| automatic(&backend, id).len());
            assert_eq!(made, [1, 0, 0], "once, and not after a crash");
            looked_at(&backend, &runtime);
        }
    }

    #[test]
    fn the_work_of_the_start_is_in_hand_from_the_first_moment() {
        let temp = tempfile::tempdir().unwrap();
        // Nothing of it runs before this runtime is told to.
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let backend = CoreBackend::open(&paths_in(&temp), runtime.handle().clone()).unwrap();
        let mut work = backend.backup_work();
        assert_eq!(*work.borrow(), 1, "before any of it has begun");
        runtime.block_on(async {
            let over = work.wait_for(|work| *work == 0);
            tokio::time::timeout(PATIENCE, over).await.unwrap().unwrap();
        });

        // One that breaks off leaves nothing in hand.
        let other = tempfile::tempdir().unwrap();
        let backend = CoreBackend::open(&paths_in(&other), runtime.handle().clone()).unwrap();
        let work = backend.backup_work();
        drop(backend);
        runtime.block_on(async {
            for _ in 0..10 {
                tokio::task::yield_now().await;
            }
        });
        assert_eq!(*work.borrow(), 0);
    }

    fn snapshot(state: RunState, run: u64) -> RunSnapshot {
        RunSnapshot {
            run: state.is_ours().then_some(run),
            state,
            last_run: Some(run),
            killed: false,
            asked: false,
        }
    }

    /// Lists a server whose "Java" is a tool of Windows that fails at once, and that
    /// needs more memory than any PC has.
    fn add_that_crashes(backend: &CoreBackend, dir: &Path, id: &str) {
        let windows = PathBuf::from(std::env::var_os("SystemRoot").unwrap());
        let tool = windows.join("System32").join("where.exe");
        let config: ServerConfig = serde_json::from_value(serde_json::json!({
            "schema": 1, "id": id, "name": id, "kind": "paper", "loader": null,
            "game": "26.4.1", "build": "1", "java": { "custom": { "path": tool } },
            "java_major": 25, "memory_mb": 1_000_000_000, "jvm_args": "",
            "launch": { "jar": { "file": "s.jar" } }, "color": 0
        }))
        .unwrap();
        backend.ctx.store.add(dir, &config).unwrap();
        std::fs::write(dir.join("s.jar"), "").unwrap();
        std::fs::write(dir.join("eula.txt"), "eula=true\n").unwrap();
        let settings = "server-ip=127.0.0.1\nserver-port=0\n";
        std::fs::write(dir.join("server.properties"), settings).unwrap();
    }

    #[test]
    fn low_memory_is_accepted_again_only_for_the_start_after_that_crash() {
        let temp = tempfile::tempdir().unwrap();
        let runtime = runtime();
        let backend = CoreBackend::open(&paths_in(&temp), runtime.handle().clone()).unwrap();
        add_that_crashes(&backend, &temp.path().join("a"), "a");
        let too_little = |started: Result<(), StartError>| {
            assert!(
                matches!(&started, Err(StartError::Problems(problems))
                    if matches!(problems[..], [Problem::LowMemory { .. }])),
                "{started:?}"
            );
        };
        let state = backend.state("a");
        let has_crashed = |run: u64| {
            until("it has crashed", || {
                let now = state.borrow();
                now.last_run == Some(run) && matches!(now.state, RunState::Crashed { .. })
            });
        };
        let hands: &dyn Hands = &*backend.joined;

        gpui_kit::block_on(backend.start("a", true)).unwrap();
        let first = state.borrow().last_run.unwrap();
        has_crashed(first);
        // A schedule asks anew, and so does the user.
        too_little(runtime.block_on(hands.start("a", 0)));
        too_little(gpui_kit::block_on(backend.start("a", false)));
        let started = runtime.block_on(hands.start_after_crash("a", first, 0));
        assert!(
            matches!(started, Err(StartError::Other(Error::NotRunning(_)))),
            "it was started, and crashed again: {started:?}"
        );
        has_crashed(first + 1);
        too_little(runtime.block_on(hands.start_after_crash("a", first, 0)));
    }

    #[test]
    fn no_start_passes_over_the_end_of_the_run_before() {
        let temp = tempfile::tempdir().unwrap();
        let runtime = runtime();
        let (backend, is_reached, go_on) = holding_copies(&temp, &runtime);
        started(&backend);
        let since = SystemTime::now();
        let states = watch::Sender::new(snapshot(RunState::Running { since }, 1));
        backend.joined.stand_in("a", states.subscribe());
        // Whoever sees to the ends of its runs is held up: it sees nothing
        // until it is said here.
        let seen = backend.joined.followed_by("a").unwrap();
        let problems = |started: Result<(), StartError>| {
            assert!(
                matches!(started, Err(StartError::Problems(_))),
                "{started:?}"
            );
        };

        // A start that comes while the server stops is not taken: its end
        // could come, unseen, the moment before the start.
        let overdue = false;
        states.send_replace(snapshot(RunState::Stopping { since, overdue }, 1));
        let started = gpui_kit::block_on(backend.start("a", false));
        assert!(
            matches!(started, Err(StartError::Other(Error::AlreadyRunning(_)))),
            "{started:?}"
        );

        // One that waits for a backup while the server ends.
        states.send_replace(snapshot(RunState::Running { since }, 1));
        let backing_up = backend.back_up("a", String::new());
        is_reached.recv_timeout(PATIENCE).unwrap();
        let asked = runtime.spawn(backend.start("a", false));
        states.send_replace(snapshot(RunState::Stopped, 1));
        go_on.send(()).unwrap();
        gpui_kit::block_on(backing_up).unwrap();
        // It waits for the one that sees to the ends, and for nothing else.
        until("the start waits or is over", || {
            seen.receiver_count() > 1 || asked.is_finished()
        });
        assert!(!asked.is_finished(), "the end of run 1 is not seen to");
        seen.send_replace(Some(1));
        problems(runtime.block_on(asked).unwrap());
    }

    #[test]
    fn a_start_after_a_crash_is_given_up_for_a_restore() {
        let temp = tempfile::tempdir().unwrap();
        let runtime = runtime();
        let (backend, is_reached, go_on) = holding_copies(&temp, &runtime);
        started(&backend);
        let crashed = |run| {
            let (code, report) = (Some(1), None);
            snapshot(RunState::Crashed { code, report }, run)
        };
        go_on.send(()).unwrap();
        let cause = Cause::Every { minutes: 180 };
        let made = gpui_kit::block_on(backend.back_up_auto("a", cause)).unwrap();
        is_reached.recv_timeout(PATIENCE).unwrap();
        let Auto::Made(made) = made else {
            panic!("{made:?}");
        };
        let states = watch::Sender::new(crashed(1));
        backend.joined.stand_in("a", states.subscribe());
        // Whoever sees to the ends of its runs has seen to all of them.
        let seen = backend.joined.followed_by("a").unwrap();
        seen.send_replace(Some(9));
        let restore =
            |id: &str| backend.restore_backup("a", Tab::Auto, id.into(), What::World, true.into());
        let start = |run| {
            let joined = backend.joined.clone();
            runtime.spawn(async move { joined.start_after_crash("a", run, 0).await })
        };
        let given_up = |started: Result<(), StartError>| {
            assert!(
                matches!(started, Err(StartError::Other(Error::Cancelled))),
                "{started:?}"
            );
        };
        let goes_on = |started: Result<(), StartError>| {
            assert!(
                matches!(started, Err(StartError::Problems(_))),
                "{started:?}"
            );
        };

        // While the start waits, and before it is asked for.
        let restoring = restore(&made.id);
        is_reached.recv_timeout(PATIENCE).unwrap();
        let waiting = start(1);
        std::thread::sleep(Duration::from_millis(300));
        assert!(!waiting.is_finished(), "it waits for the restore");
        go_on.send(()).unwrap();
        gpui_kit::block_on(restoring).unwrap();
        given_up(runtime.block_on(waiting).unwrap());
        given_up(runtime.block_on(start(1)).unwrap());

        // One that fails, or that the user stops, has done nothing: the server is
        // started as without it.
        states.send_replace(crashed(4));
        let restoring = restore(&made.id);
        is_reached.recv_timeout(PATIENCE).unwrap();
        let waiting = start(4);
        std::thread::sleep(Duration::from_millis(300));
        assert!(!waiting.is_finished(), "it waits for the restore");
        let jobs = backend.backup_jobs().borrow().clone();
        let job = jobs
            .iter()
            .find(|job| matches!(job.state, JobState::Active));
        backend.cancel_backup(job.unwrap().id);
        go_on.send(()).unwrap();
        gpui_kit::block_on(restoring).unwrap_err();
        goes_on(runtime.block_on(waiting).unwrap());
        gpui_kit::block_on(restore("none")).unwrap_err();
        goes_on(runtime.block_on(start(4)).unwrap());

        // That was for this crash, and no later one.
        states.send_replace(crashed(2));
        goes_on(runtime.block_on(start(2)).unwrap());
        // Nor if the server was on, and stayed so because nothing came of it.
        let since = SystemTime::now();
        states.send_replace(snapshot(RunState::Running { since }, 3));
        gpui_kit::block_on(restore("none")).unwrap_err();
        states.send_replace(crashed(3));
        goes_on(runtime.block_on(start(3)).unwrap());
    }

    #[test]
    fn the_kept_cores_are_looked_through_at_the_start() {
        let temp = tempfile::tempdir().unwrap();
        let runtime = runtime();
        let backend = CoreBackend::open(&paths_in(&temp), runtime.handle().clone()).unwrap();
        let cores = backend.ctx.cores.clone();
        // One that is good and was kept just now, and what an app that ended
        // left half made beside it.
        let from = temp.path().join("from");
        std::fs::create_dir(&from).unwrap();
        std::fs::write(from.join("server.jar"), "a jar").unwrap();
        let key = mcsm_core::cores::CoreKey {
            kind: ServerKind::Paper,
            loader: None,
            game: "26.4.1".to_string(),
            build: "7".to_string(),
        };
        let launch = mcsm_core::model::LaunchSpec::Jar {
            file: "server.jar".to_string(),
        };
        cores.keep(&from, &key, &launch, 25, None).unwrap();
        let left = backend.ctx.paths.cores().join("tmp-left");
        std::fs::create_dir(&left).unwrap();
        std::fs::write(left.join("server.jar"), "half").unwrap();

        expire_cores(runtime.handle(), cores.clone());
        until("what was left over is gone", || !left.exists());
        assert_eq!(cores.totals().0, 1, "the one that is used stays");
    }

    #[test]
    fn a_start_after_a_crash_is_given_up_for_a_change_of_the_core() {
        let temp = tempfile::tempdir().unwrap();
        let runtime = runtime();
        let backend = CoreBackend::open(&paths_in(&temp), runtime.handle().clone()).unwrap();
        add_with_world(&backend, &temp.path().join("a"), "a", false);
        started(&backend);
        let crashed = |run| {
            let (code, report) = (Some(1), None);
            snapshot(RunState::Crashed { code, report }, run)
        };
        let states = watch::Sender::new(crashed(1));
        backend.joined.stand_in("a", states.subscribe());
        let seen = backend.joined.followed_by("a").unwrap();
        seen.send_replace(Some(9));
        let start = |run| {
            let joined = backend.joined.clone();
            runtime.spawn(async move { joined.start_after_crash("a", run, 0).await })
        };
        let given_up = |started: Result<(), StartError>| {
            assert!(
                matches!(started, Err(StartError::Other(Error::Cancelled))),
                "{started:?}"
            );
        };
        let goes_on = |started: Result<(), StartError>| {
            assert!(
                matches!(started, Err(StartError::Problems(_))),
                "{started:?}"
            );
        };
        // Work on the core of "a" that gets its core until it is told to go
        // on, and then ends as it is told.
        type Told<T> = tokio::sync::oneshot::Sender<T>;
        let work = || {
            let (fetched, is_fetched) = tokio::sync::oneshot::channel::<()>();
            let (end, ended) = tokio::sync::oneshot::channel::<Result<()>>();
            let joined = backend.joined.clone();
            let working = runtime.spawn(async move {
                let held = async { is_fetched.await.unwrap() };
                let work = async { ended.await.unwrap() };
                joined.calling_off_start("a", held, work).await
            });
            let told: (Told<()>, Told<Result<()>>) = (fetched, end);
            (told, working)
        };

        // While the new core is got, a start that is owed goes on.
        let ((fetched, end), working) = work();
        goes_on(runtime.block_on(start(1)).unwrap());
        // From then on it waits, and is given up once the core is changed.
        fetched.send(()).unwrap();
        until("the work holds the start", || {
            let noted = backend.joined.restored.borrow().get("a").copied();
            noted.is_some_and(|one| one.pending > 0)
        });
        let waiting = start(1);
        std::thread::sleep(Duration::from_millis(300));
        assert!(!waiting.is_finished(), "it waits for the change");
        end.send(Ok(())).unwrap();
        runtime.block_on(working).unwrap().unwrap();
        given_up(runtime.block_on(waiting).unwrap());
        given_up(runtime.block_on(start(1)).unwrap());

        // A change that fails has done nothing: the server is started as
        // without it, also if it failed before it had its core.
        states.send_replace(crashed(4));
        let ((fetched, end), working) = work();
        fetched.send(()).unwrap();
        until("the work holds the start", || {
            let noted = backend.joined.restored.borrow().get("a").copied();
            noted.is_some_and(|one| one.run == 4 && one.pending > 0)
        });
        let waiting = start(4);
        std::thread::sleep(Duration::from_millis(300));
        assert!(!waiting.is_finished(), "it waits for the change");
        end.send(Err(Error::AlreadyRunning("a".into()))).unwrap();
        runtime.block_on(working).unwrap().unwrap_err();
        goes_on(runtime.block_on(waiting).unwrap());
        let ((_fetched, end), working) = work();
        end.send(Err(Error::Cancelled)).unwrap();
        runtime.block_on(working).unwrap().unwrap_err();
        goes_on(runtime.block_on(start(4)).unwrap());
    }

    /// Has the server "a" run and end like this, as whoever runs it would tell, and
    /// waits until that is seen to.
    fn ends(
        backend: &CoreBackend,
        states: &watch::Sender<RunSnapshot>,
        run: u64,
        code: i32,
        (asked, killed): (bool, bool),
    ) {
        let since = SystemTime::now();
        states.send_replace(snapshot(RunState::Running { since }, run));
        let state = match code {
            0 => RunState::Stopped,
            code => RunState::Crashed {
                code: Some(code),
                report: None,
            },
        };
        states.send_replace(RunSnapshot {
            asked,
            killed,
            ..snapshot(state, run)
        });
        until("its end is seen to", || {
            *locked(&backend.joined.seen_to)["a"].borrow() == Some(run)
        });
    }

    #[test]
    fn a_stop_that_was_asked_for_is_backed_up_whatever_the_code() {
        let temp = tempfile::tempdir().unwrap();
        let runtime = runtime();
        let options = backup::service::Options {
            gigabyte: 1,
            ..Default::default()
        };
        let ctx = ctx_of(&paths_in(&temp)).unwrap();
        let backend = CoreBackend::with(ctx, runtime.handle().clone(), options, true);
        add_with_world(&backend, &temp.path().join("a"), "a", true);
        started(&backend);
        // No more than the last one has room.
        let set = backend.ctx.plans.change("a", |plans| {
            plans.backup.limit_gb = Some(1);
            Ok(())
        });
        set.unwrap();
        let states = watch::Sender::new(RunSnapshot::STOPPED);
        backend.joined.stand_in("a", states.subscribe());
        backend.joined.follow("a");
        let count = || {
            // What may go for it goes behind it.
            runtime.block_on(backend.joined.backups.all_looked_at());
            automatic(&backend, "a").len()
        };
        let end = |run, code, how| ends(&backend, &states, run, code, how);

        end(1, 0, (true, false));
        assert_eq!(count(), 1);
        end(2, 1, (true, false));
        assert_eq!(count(), 2, "and the good one before is not pushed out");
        end(6, 1, (true, false));
        assert_eq!(count(), 3, "nor by a second one");
        end(7, 1, (false, false));
        assert_eq!(count(), 3, "it crashed");
        end(8, 1, (true, true));
        assert_eq!(count(), 3, "it was ended by force");
        end(9, 0, (true, false));
        assert_eq!(count(), 1, "tidied as ever");
    }

    #[test]
    fn a_stop_with_plans_that_cannot_be_read_is_told_as_a_failed_backup() {
        let temp = tempfile::tempdir().unwrap();
        let runtime = runtime();
        let backend = CoreBackend::open(&paths_in(&temp), runtime.handle().clone()).unwrap();
        add_with_world(&backend, &temp.path().join("a"), "a", true);
        started(&backend);
        let plans = backend.ctx.paths.state.join("plans").join("a.json");
        std::fs::write(&plans, "{").unwrap();
        let states = watch::Sender::new(RunSnapshot::STOPPED);
        backend.joined.stand_in("a", states.subscribe());
        backend.joined.follow("a");
        ends(&backend, &states, 1, 0, (true, false));
        let jobs = backend.backup_jobs().borrow().clone();
        assert!(
            matches!(&jobs[..], [job] if job.work == Work::Auto
                && matches!(&job.state, JobState::Failed(error)
                    if matches!(**error, Error::Json { .. }))),
            "{jobs:?}"
        );
        // Windows ends: whether it is wanted is looked at by the next start.
        windows_ends(&backend, &["a"]);
        assert_eq!(read_note(&backend.ctx.paths.state.join(NOTE_FILE)), ["a"]);
    }

    #[test]
    fn a_noted_backup_that_fails_stays_noted_until_one_succeeds() {
        let temp = tempfile::tempdir().unwrap();
        let paths = paths_in(&temp);
        let note = paths.state.join(NOTE_FILE);
        let away = temp.path().join("away");
        let failed = |backend: &CoreBackend| {
            let jobs = backend.backup_jobs().borrow().clone();
            let failed = jobs
                .iter()
                .filter(|job| matches!(job.state, JobState::Failed(_)));
            failed.map(|job| job.id).collect::<Vec<_>>()
        };
        let dir = {
            let runtime = runtime();
            let backend = CoreBackend::open(&paths, runtime.handle().clone()).unwrap();
            add_with_world(&backend, &temp.path().join("a"), "a", true);
            started(&backend);
            let states = watch::Sender::new(RunSnapshot::STOPPED);
            backend.joined.stand_in("a", states.subscribe());
            backend.joined.follow("a");
            ends(&backend, &states, 1, 0, (true, false));
            assert!(!note.exists());
            // The drive with the backups is not there.
            let dir = backend.ctx.plans.get("a").unwrap().backup.dir.unwrap();
            runtime.block_on(backend.joined.backups.all_looked_at());
            std::fs::rename(&dir, &away).unwrap();
            ends(&backend, &states, 2, 1, (true, false));
            assert_eq!(failed(&backend).len(), 1);
            assert_eq!(std::fs::read_to_string(&note).unwrap(), "a\tunclean");
            dir
        };
        let runtime = runtime();
        let backend = CoreBackend::open(&paths, runtime.handle().clone()).unwrap();
        started(&backend);
        let told = failed(&backend);
        assert_eq!(told.len(), 1, "the next start tries it again");
        // Windows began to end, and goes on.
        *locked(&backend.joined.session) = true;
        backend.session_goes_on();
        let work = backend.backup_work();
        until("nothing is in hand", || *work.borrow() == 0);
        assert_eq!(failed(&backend), told, "and that once");
        assert_eq!(read_note(&note), ["a"]);

        std::fs::rename(&away, &dir).unwrap();
        let cause = Cause::Every { minutes: 180 };
        let hands: &dyn Hands = &*backend.joined;
        let made = runtime.block_on(hands.backup("a", cause)).unwrap();
        assert!(matches!(made, Auto::Made(_)), "{made:?}");
        assert!(!note.exists(), "the next one that succeeds makes up for it");
    }

    #[test]
    fn a_backup_that_is_not_seen_to_yet_stays_noted_whatever_else_is_made() {
        let temp = tempfile::tempdir().unwrap();
        let runtime = runtime();
        let backend = CoreBackend::open(&paths_in(&temp), runtime.handle().clone()).unwrap();
        add_with_world(&backend, &temp.path().join("a"), "a", true);
        started(&backend);
        // One of the running server is made while Windows begins to end.
        windows_ends(&backend, &["a"]);
        let cause = Cause::Every { minutes: 180 };
        let hands: &dyn Hands = &*backend.joined;
        runtime.block_on(hands.backup("a", cause)).unwrap();
        let note = backend.ctx.paths.state.join(NOTE_FILE);
        assert_eq!(read_note(&note), ["a"], "how it is after its stop");
    }

    #[test]
    fn a_stop_beside_a_restore_that_has_not_begun_is_backed_up() {
        let temp = tempfile::tempdir().unwrap();
        let runtime = runtime();
        let (backend, is_reached, go_on) = holding_copies(&temp, &runtime);
        started(&backend);
        add_with_world(&backend, &temp.path().join("b"), "b", true);
        go_on.send(()).unwrap();
        let made = gpui_kit::block_on(backend.back_up_auto("b", Cause::Manual)).unwrap();
        is_reached.recv_timeout(PATIENCE).unwrap();
        let Auto::Made(made) = made else {
            panic!("{made:?}");
        };
        let since = SystemTime::now();
        let states = watch::Sender::new(snapshot(RunState::Running { since }, 1));
        backend.joined.stand_in("b", states.subscribe());
        backend.joined.follow("b");

        // The copying is held by another server.
        let other = backend.back_up("a", String::new());
        is_reached.recv_timeout(PATIENCE).unwrap();
        let restoring =
            backend.restore_backup("b", Tab::Auto, (&made).into(), What::World, true.into());
        let restore = || {
            let jobs = backend.backup_jobs().borrow().clone();
            let of = |job: &&BackupJob| job.server_id == "b" && job.work == Work::Restore;
            jobs.iter().find(of).map(|job| job.id)
        };
        until("the restore waits", || restore().is_some());
        states.send_replace(RunSnapshot {
            asked: true,
            ..snapshot(RunState::Stopped, 1)
        });
        let note = backend.ctx.paths.state.join(NOTE_FILE);
        until("it is noted", || read_note(&note) == ["b"]);
        backend.cancel_backup(restore().unwrap());
        gpui_kit::block_on(restoring).unwrap_err();
        for _ in 0..2 {
            go_on.send(()).unwrap();
        }
        gpui_kit::block_on(other).unwrap();
        until("it is backed up", || automatic(&backend, "b").len() == 2);
        until("the note is taken off", || !note.exists());
    }

    #[test]
    fn a_stop_for_other_work_is_backed_up_only_if_that_did_not() {
        let temp = tempfile::tempdir().unwrap();
        let runtime = runtime();
        let backend = CoreBackend::open(&paths_in(&temp), runtime.handle().clone()).unwrap();
        add_with_world(&backend, &temp.path().join("a"), "a", true);
        started(&backend);
        let states = watch::Sender::new(RunSnapshot::STOPPED);
        backend.joined.stand_in("a", states.subscribe());
        backend.joined.follow("a");
        let since = SystemTime::now();
        let note = backend.ctx.paths.state.join(NOTE_FILE);
        for (run, has_backup, made) in [(1, true, 0), (2, false, 1)] {
            states.send_replace(snapshot(RunState::Running { since }, run));
            let work = backend.joined.backups.stops_for_itself("a", run);
            states.send_replace(RunSnapshot {
                asked: true,
                ..snapshot(RunState::Stopped, run)
            });
            until("it is noted", || read_note(&note) == ["a"]);
            assert_eq!(automatic(&backend, "a").len(), 0, "the work goes on");
            if has_backup {
                work.has_backup();
            }
            drop(work);
            until("its end is seen to", || {
                *locked(&backend.joined.seen_to)["a"].borrow() == Some(run)
            });
            assert_eq!(automatic(&backend, "a").len(), made);
            assert!(!note.exists());
        }
    }

    #[test]
    fn a_noted_backup_that_the_user_stops_is_not_owed_any_more() {
        let temp = tempfile::tempdir().unwrap();
        let runtime = runtime();
        let (backend, is_reached, go_on) = holding_copies(&temp, &runtime);
        started(&backend);
        let set = backend.ctx.plans.change("a", |plans| {
            plans.backup.on_stop = true;
            Ok(())
        });
        set.unwrap();
        let joined = backend.joined.clone();
        let stopping = runtime.spawn(async move { joined.after_stop("a", 1, true).await });
        is_reached.recv_timeout(PATIENCE).unwrap();
        let note = backend.ctx.paths.state.join(NOTE_FILE);
        assert_eq!(read_note(&note), ["a"]);
        let job = backend.backup_jobs().borrow()[0].id;
        backend.cancel_backup(job);
        go_on.send(()).unwrap();
        runtime.block_on(stopping).unwrap();
        assert!(automatic(&backend, "a").is_empty());
        assert!(!note.exists());
    }

    #[test]
    fn a_restart_that_does_not_come_to_the_start_is_followed_by_the_backup() {
        let temp = tempfile::tempdir().unwrap();
        let runtime = runtime();
        let backend = CoreBackend::open(&paths_in(&temp), runtime.handle().clone()).unwrap();
        add_with_world(&backend, &temp.path().join("a"), "a", true);
        started(&backend);
        let states = watch::Sender::new(RunSnapshot::STOPPED);
        backend.joined.stand_in("a", states.subscribe());
        backend.joined.follow("a");
        let note = backend.ctx.paths.state.join(NOTE_FILE);
        let work = backend.backup_work();
        let count = || {
            until("nothing is in hand", || *work.borrow() == 0);
            automatic(&backend, "a").len()
        };
        let ends_for_restart = |run, how| {
            let joined = &backend.joined;
            joined.ended_to_start_again("a", Some(run), false);
            ends(&backend, &states, run, 0, how);
        };

        // By a schedule, which gives up after the stop. Until then it is noted,
        // whatever becomes of the app.
        ends_for_restart(1, (true, false));
        assert_eq!(count(), 0);
        assert_eq!(read_note(&note), ["a"]);
        backend.joined.restart_over("a");
        assert_eq!(count(), 1);
        backend.joined.restart_over("a");
        assert_eq!(count(), 1, "once");
        assert!(!note.exists());

        // One that was started again is owed nothing for the run before.
        ends_for_restart(2, (true, false));
        let since = SystemTime::now();
        assert_eq!(read_note(&note), ["a"]);
        states.send_replace(snapshot(RunState::Running { since }, 3));
        until("the note is taken off", || !note.exists());
        backend.joined.restart_over("a");
        assert_eq!(count(), 1);

        // Given up while the server still stops.
        let (overdue, joined) = (false, &backend.joined);
        joined.ended_to_start_again("a", Some(3), false);
        states.send_replace(snapshot(RunState::Stopping { since, overdue }, 3));
        joined.restart_over("a");
        states.send_replace(snapshot(RunState::Stopped, 3));
        until("its backup is made", || automatic(&backend, "a").len() == 2);

        // Ended by force: the world may be half written.
        ends_for_restart(4, (true, true));
        backend.joined.restart_over("a");
        assert_eq!(count(), 2);

        // By the user: there is nothing to start it with.
        states.send_replace(snapshot(RunState::Running { since }, 5));
        let restarting = runtime.spawn(backend.restart("a", Some(5)));
        gpui_kit::block_on(async {
            // It finds the server still on, and that is the end of it.
            let started = restarting.await.unwrap();
            assert!(started.is_err(), "{started:?}");
        });
        states.send_replace(snapshot(RunState::Stopped, 5));
        until("its backup is made", || automatic(&backend, "a").len() == 3);

        // Windows ends between the stop and the start.
        ends_for_restart(6, (true, false));
        assert_eq!(count(), 3);
        gpui_kit::block_on(backend.stop_all(Duration::from_secs(5)));
        assert_eq!(read_note(&note), ["a"]);
        assert_eq!(count(), 3, "there is no time for it");
    }

    #[test]
    fn a_restart_that_is_not_taken_up_leaves_another_restart_alone() {
        let temp = tempfile::tempdir().unwrap();
        let runtime = runtime();
        let backend = CoreBackend::open(&paths_in(&temp), runtime.handle().clone()).unwrap();
        add_with_world(&backend, &temp.path().join("a"), "a", true);
        started(&backend);
        let states = watch::Sender::new(RunSnapshot::STOPPED);
        backend.joined.stand_in("a", states.subscribe());
        backend.joined.follow("a");
        let work = backend.backup_work();
        let count = || {
            until("nothing is in hand", || *work.borrow() == 0);
            automatic(&backend, "a").len()
        };

        // A schedule restarts the run 2, which has ended and is to be started.
        backend.joined.ended_to_start_again("a", Some(2), false);
        ends(&backend, &states, 2, 0, (true, false));
        assert_eq!(count(), 0);

        // A restart that was pressed for the run 1 comes late.
        let started = runtime.block_on(backend.restart("a", Some(1)));

        assert!(
            matches!(started, Err(StartError::Other(Error::Cancelled))),
            "{started:?}"
        );
        assert_eq!(count(), 0, "the schedule's start is still to come");
        backend.joined.restart_over("a");
        assert_eq!(count(), 1);
    }

    #[test]
    fn a_restart_takes_off_the_note_only_what_it_put_there() {
        let temp = tempfile::tempdir().unwrap();
        let runtime = runtime();
        let backend = CoreBackend::open(&paths_in(&temp), runtime.handle().clone()).unwrap();
        add_with_world(&backend, &temp.path().join("a"), "a", true);
        started(&backend);
        let states = watch::Sender::new(RunSnapshot::STOPPED);
        backend.joined.stand_in("a", states.subscribe());
        backend.joined.follow("a");
        let joined = &backend.joined;
        let note = backend.ctx.paths.state.join(NOTE_FILE);
        let since = SystemTime::now();

        // The backup of an earlier stop failed, and is still owed.
        runtime.block_on(joined.note("a", Some(true)));
        locked(&joined.unmet).insert("a".to_string());
        joined.ended_to_start_again("a", Some(1), false);
        ends(&backend, &states, 1, 1, (true, false));
        assert_eq!(std::fs::read_to_string(&note).unwrap(), "a\tunclean");
        states.send_replace(snapshot(RunState::Running { since }, 2));
        joined.ended_to_start_again("a", Some(2), false);
        ends(&backend, &states, 2, 0, (true, false));
        assert_eq!(read_note(&note), ["a"]);
        assert!(locked(&joined.unmet).contains("a"));

        // Windows begins to end once the next run has begun: that note is another.
        runtime.block_on(joined.note("a", None));
        joined.ended_to_start_again("a", Some(3), false);
        ends(&backend, &states, 3, 0, (true, false));
        windows_ends(&backend, &["a"]);
        states.send_replace(snapshot(RunState::Running { since }, 4));
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(read_note(&note), ["a"]);

        // None is written if the user wants no such backup.
        runtime.block_on(joined.note("a", None));
        let set = backend.ctx.plans.change("a", |plans| {
            plans.backup.on_stop = false;
            Ok(())
        });
        set.unwrap();
        joined.ended_to_start_again("a", Some(4), false);
        ends(&backend, &states, 4, 0, (true, false));
        assert!(!note.exists());
    }

    #[test]
    fn a_note_tells_whether_the_server_ended_in_order() {
        let (_temp, runtime, backend) = core();
        let note = backend.ctx.paths.state.join(NOTE_FILE);
        let owed = || std::fs::read_to_string(&note).unwrap_or_default();
        started(&backend);
        // Not known when Windows begins to end.
        add(&backend, &_temp.path().join("a"), "a");
        let set = backend.ctx.plans.change("a", |plans| {
            plans.backup.on_stop = true;
            Ok(())
        });
        set.unwrap();
        *locked(&backend.joined.session) = true;
        windows_ends(&backend, &["a"]);
        assert_eq!(owed(), "a\tunclean");
        runtime.block_on(backend.joined.after_stop("a", 1, true));
        assert_eq!(owed(), "a");
        runtime.block_on(backend.joined.after_stop("a", 2, false));
        assert_eq!(owed(), "a\tunclean");
        assert_eq!(read_note(&note), ["a"]);
    }

    #[test]
    fn whoever_waits_for_a_watcher_that_has_ended_is_let_go() {
        let (_temp, runtime, backend) = core();
        let states = watch::Sender::new(off_after(1));
        backend.joined.stand_in("a", states.subscribe());
        // It ended before it saw to that run, as by a panic.
        drop(backend.joined.followed_by("a"));
        runtime.block_on(async {
            let seen_to = backend.joined.until_seen_to("a", 1);
            let let_go = tokio::time::timeout(Duration::from_secs(2), seen_to).await;
            let_go.expect("no one waits for what never comes");
        });
    }

    #[test]
    fn folders_that_could_not_be_looked_at_are_not_taken_for_whole() {
        let (_temp, runtime, _backend) = core();
        let found = runtime.block_on(recovered_by(|| panic!("it broke off")));
        assert!(
            matches!(found.as_slice(), [(_, _, Err(_))]),
            "it is told: {found:?}"
        );
        let found = runtime.block_on(recovered_by(Vec::new));
        assert!(found.is_empty());
    }

    #[test]
    fn a_backup_that_was_asked_for_counts_before_it_begins() {
        let (temp, _runtime, backend) = core();
        add_with_world(&backend, &temp.path().join("a"), "a", false);
        gpui_kit::block_on(backend.servers());
        let work = backend.backup_work();
        until("nothing is in hand", || *work.borrow() == 0);

        // Nothing begins for now.
        backend.joined.ready.send_replace(false);
        let asked = backend.back_up("a", String::new());
        assert_eq!(*work.borrow(), 1, "from the moment it is asked for");
        assert!(backend.backup_jobs().borrow().is_empty());
        backend.joined.ready.send_replace(true);
        gpui_kit::block_on(asked).unwrap();
        until("it is over", || *work.borrow() == 0);
    }

    #[test]
    fn starting_during_a_backup_waits_and_then_starts() {
        let temp = tempfile::tempdir().unwrap();
        let runtime = runtime();
        let (backend, is_reached, go_on) = holding_copies(&temp, &runtime);

        let backing_up = backend.back_up("a", String::new());
        is_reached.recv_timeout(PATIENCE).unwrap();
        let starting = runtime.spawn(backend.start("a", false));
        std::thread::sleep(Duration::from_millis(300));
        assert!(!starting.is_finished(), "it waits for the backup");
        assert!(backend.joined.backups.busy("a"));

        go_on.send(()).unwrap();
        gpui_kit::block_on(backing_up).unwrap();
        // Only then is it looked at, and found to have nothing to start with.
        let started = runtime.block_on(starting).unwrap();
        assert!(
            matches!(started, Err(StartError::Problems(_))),
            "{started:?}"
        );
    }

    #[test]
    fn a_server_whose_backups_are_in_hand_is_not_removed() {
        let temp = tempfile::tempdir().unwrap();
        let runtime = runtime();
        let (backend, is_reached, go_on) = holding_copies(&temp, &runtime);
        let dir = temp.path().join("b");
        add_with_world(&backend, &dir, "b", false);
        gpui_kit::block_on(backend.servers());
        let first = backend.back_up("a", String::new());
        is_reached.recv_timeout(PATIENCE).unwrap();
        // One at a time is copied: that of "b" waits, and holds nothing yet.
        let second = runtime.spawn(backend.back_up("b", String::new()));
        until("it waits for its turn", || backend.joined.backups.busy("b"));
        // So that the bin is not reached even if the job were not seen.
        std::fs::write(dir.join("server.json"), "not json").unwrap();

        for refused in [backend.trash("b"), backend.forget("b")] {
            let refused = runtime.block_on(refused);
            assert!(matches!(refused, Err(Error::Changing(_))), "{refused:?}");
        }
        assert_eq!(gpui_kit::block_on(backend.servers()).len(), 2);
        go_on.send(()).unwrap();
        go_on.send(()).unwrap();
        let _ = gpui_kit::block_on(first);
        let _ = runtime.block_on(second);
    }

    #[test]
    fn nothing_is_looked_at_each_second_while_nothing_happens() {
        let (temp, _runtime, backend) = core();
        add(&backend, &temp.path().join("a"), "a");
        gpui_kit::block_on(backend.servers());
        std::thread::sleep(Duration::from_millis(300));
        let looks = || backend.outlook.looks.load(Ordering::SeqCst);
        let before = looks();
        std::thread::sleep(Duration::from_secs(4));
        // The schedules look at the clock every ten seconds.
        assert!(looks() - before <= 1, "{} looks", looks() - before);
    }

    /// What the schedules tell right after the folders are whole is heard, not only what
    /// they tell ten seconds later.
    #[test]
    fn the_first_word_of_the_schedules_is_heard() {
        let (_temp, _runtime, backend) = core();
        let looks = || backend.outlook.looks.load(Ordering::SeqCst);
        // One is of the start.
        let end = std::time::Instant::now() + Duration::from_secs(5);
        while looks() < 2 {
            assert!(std::time::Instant::now() < end, "{} looks", looks());
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Many can ask while it is still looked, by a clock that was set anew too.
    #[test]
    fn those_who_ask_at_the_same_time_share_one_look() {
        struct Tomorrow;
        impl mcsm_core::schedule::Clock for Tomorrow {
            fn now(&self) -> SystemTime {
                SystemTime::now() + Duration::from_secs(24 * 3600)
            }

            fn local(&self, at: SystemTime) -> mcsm_core::schedule::Local {
                WindowsClock.local(at)
            }
        }
        let (_temp, _runtime, backend) = core();
        std::thread::sleep(Duration::from_millis(500));
        let looks = || backend.outlook.looks.load(Ordering::SeqCst);
        let store = backend.ctx.store.clone();
        let other = Schedules::new(
            backend.ctx.plans.clone(),
            backend.joined.clone(),
            Arc::new(Tomorrow),
            Arc::new(move || store.settings()),
        );
        *locked(&backend.outlook.known) = Some(other.ahead());

        let before = looks();
        let held = locked(&backend.outlook.looking);
        for _ in 0..20 {
            assert!(backend.schedule_due(Duration::ZERO), "by another clock");
        }
        drop(held);
        until("it is looked", || !backend.schedule_due(Duration::ZERO));
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(looks() - before, 1);

        let before = looks();
        let held = locked(&backend.outlook.looking);
        let asked: Vec<_> = (0..20)
            .map(|_| backend.schedule_due_now(Duration::ZERO))
            .collect();
        std::thread::sleep(Duration::from_millis(300));
        drop(held);
        for one in asked {
            assert!(!gpui_kit::block_on(one));
        }
        assert_eq!(looks() - before, 1);
    }

    /// Who comes while it is looked takes what is found, unless something was changed since
    /// that look began: then one more is for all of them.
    #[test]
    fn a_look_that_is_under_way_is_for_those_who_come_meanwhile() {
        /// Stands still once each time it is told to.
        struct Gate(Mutex<mpsc::Receiver<()>>, AtomicBool);
        impl mcsm_core::schedule::Clock for Gate {
            fn now(&self) -> SystemTime {
                if self.1.swap(false, Ordering::SeqCst) {
                    let _ = locked(&self.0).recv_timeout(PATIENCE);
                }
                SystemTime::now()
            }

            fn local(&self, at: SystemTime) -> mcsm_core::schedule::Local {
                WindowsClock.local(at)
            }
        }
        let (_temp, _runtime, backend) = core();
        let (go_on, waits) = mpsc::channel();
        let clock = Arc::new(Gate(Mutex::new(waits), AtomicBool::new(false)));
        let store = backend.ctx.store.clone();
        let schedules = Schedules::new(
            backend.ctx.plans.clone(),
            backend.joined.clone(),
            clock.clone(),
            Arc::new(move || store.settings()),
        );
        for (is_changed, looks) in [(false, 1), (true, 2)] {
            let outlook = Outlook::default();
            clock.1.store(true, Ordering::SeqCst);
            std::thread::scope(|scope| {
                scope.spawn(|| look_ahead_now(&schedules, &outlook, Some(0)));
                until("it is looked", || !clock.1.load(Ordering::SeqCst));
                if is_changed {
                    outlook.changes.fetch_add(1, Ordering::SeqCst);
                }
                for _ in 0..5 {
                    let since = outlook.looks.load(Ordering::SeqCst);
                    let (schedules, outlook) = (&schedules, &outlook);
                    scope.spawn(move || look_ahead_now(schedules, outlook, Some(since)));
                }
                go_on.send(()).unwrap();
            });
            assert_eq!(outlook.looks.load(Ordering::SeqCst), looks);
        }
    }

    /// Whether the app stays is asked when the window is closed: the server can have
    /// come on or gone off just before.
    #[test]
    fn a_schedule_for_a_server_that_is_on_keeps_the_app_from_that_moment() {
        let (temp, _runtime, backend) = core();
        add(&backend, &temp.path().join("a"), "a");
        let state = watch::Sender::new(RunSnapshot {
            state: RunState::Stopped,
            run: None,
            last_run: None,
            killed: false,
            asked: false,
        });
        backend.stand_in("a", state.subscribe());
        gpui_kit::block_on(backend.servers());
        let add = ScheduleChange::Add(Template::DailyRestart);
        let mut plan = gpui_kit::block_on(backend.change_schedules("a", add)).unwrap();
        let mut one = plan.schedules.remove(0);
        one.only_running = true;
        one.steps = vec![mcsm_core::plans::Step::Backup];
        let change = ScheduleChange::Save(one);
        gpui_kit::block_on(backend.change_schedules("a", change)).unwrap();
        assert!(!backend.schedules_keep_app(), "it is off");
        let since = SystemTime::now();
        state.send_modify(|now| now.state = RunState::Running { since });
        assert!(backend.schedules_keep_app());
        state.send_modify(|now| now.state = RunState::Stopped);
        assert!(!backend.schedules_keep_app());
    }

    #[test]
    fn the_schedules_of_the_backend_are_those_that_run() {
        let (temp, _runtime, backend) = core();
        add(&backend, &temp.path().join("a"), "a");
        gpui_kit::block_on(backend.servers());
        let day = Duration::from_secs(25 * 3600);
        assert!(backend.schedule_next("a").is_empty());
        assert!(!backend.schedule_due(day) && !backend.schedules_keep_app());

        let change = ScheduleChange::Add(Template::DailyRestart);
        let added = gpui_kit::block_on(backend.change_schedules("a", change)).unwrap();
        let id = added.schedules[0].id.clone();
        // Known at once, without waiting for the next look.
        let next = backend.schedule_next("a");
        assert!(next[&id] > SystemTime::now(), "{next:?}");
        assert!(backend.schedule_due(day));
        assert!(backend.schedules_keep_app(), "it may start the server");

        // The server is off, and the schedule is for one that is on.
        gpui_kit::block_on(backend.run_schedule("a", &id)).unwrap();
        let last = || {
            let plans = gpui_kit::block_on(backend.plans("a")).unwrap();
            plans.schedules[0].last.clone().map(|last| last.result)
        };
        until("the run is noted", || last().is_some());
        assert_eq!(last(), Some(mcsm_core::plans::RunResult::SkippedOff));
        // It is noted a moment before it is over.
        until("the run is over", || {
            backend.running_schedules().borrow().is_empty()
        });
        backend.stop_schedule("a", &id);
        assert!(gpui_kit::block_on(backend.recovered()).is_empty());
        // No run of the server has ended, so there is nothing to wait for.
        gpui_kit::block_on(backend.settled("a"));
    }

    #[test]
    fn a_new_schedule_gets_an_id_that_was_never_used() {
        let mut plans = Plans::default();
        plans.set_auto_backup(Some(When::Every { minutes: 180 }));
        let add = |plans: &mut Plans| {
            apply_schedule_change(plans, ScheduleChange::Add(Template::Empty)).unwrap();
            plans.schedules.last().unwrap().id.clone()
        };
        let first = add(&mut plans);
        apply_schedule_change(&mut plans, ScheduleChange::Delete(first.clone())).unwrap();
        // A run of the one that was deleted may still go on under its id.
        assert_ne!(add(&mut plans), first);
        assert_eq!(plans.schedules[0].id, mcsm_core::plans::AUTO_BACKUP);
    }

    #[test]
    fn saving_a_schedule_through_core_backend_keeps_the_stored_last() {
        use mcsm_core::plans::{LastRun, RunResult};
        let (_temp, _runtime, backend) = core();
        assert_eq!(
            gpui_kit::block_on(backend.plans("a")).unwrap(),
            Plans::default()
        );

        let added = gpui_kit::block_on(
            backend.change_schedules("a", ScheduleChange::Add(Template::DailyRestart)),
        )
        .unwrap();
        assert_eq!(added.schedules.len(), 1);
        let id = added.schedules[0].id.clone();

        // Simulate the schedule engine writing `last` to the store.
        let recorded = LastRun {
            at: SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000),
            result: RunResult::Done,
        };
        backend
            .ctx
            .plans
            .change("a", |plans| {
                plans.schedules[0].last = Some(recorded.clone());
                Ok(())
            })
            .unwrap();

        // Saving a stale copy with `last: None` preserves the stored `last`.
        let mut edited = added.schedules[0].clone();
        edited.on = false;
        edited.last = None;
        let saved = gpui_kit::block_on(backend.change_schedules("a", ScheduleChange::Save(edited)))
            .unwrap();
        assert!(!saved.schedules[0].on);
        assert_eq!(saved.schedules[0].last, Some(recorded));

        // Deleting removes it.
        let after =
            gpui_kit::block_on(backend.change_schedules("a", ScheduleChange::Delete(id))).unwrap();
        assert!(after.schedules.is_empty());

        // Switching on an empty schedule is refused.
        let empty =
            gpui_kit::block_on(backend.change_schedules("a", ScheduleChange::Add(Template::Empty)))
                .unwrap();
        let mut turned_on = empty.schedules[0].clone();
        turned_on.on = true;
        assert!(
            gpui_kit::block_on(backend.change_schedules("a", ScheduleChange::Save(turned_on)))
                .is_err()
        );
    }

    #[test]
    fn a_server_is_weighed_and_a_copy_without_the_yes_makes_none() {
        let (temp, _runtime, backend) = core();
        let dir = temp.path().join("a");
        add(&backend, &dir, "a");
        std::fs::create_dir_all(dir.join("world")).unwrap();
        std::fs::write(dir.join("world/level.dat"), "0123456789").unwrap();
        std::fs::write(dir.join("notes.txt"), "12345").unwrap();

        let sizes = gpui_kit::block_on(backend.copy_sizes("a")).unwrap();
        assert_eq!(sizes.world, 10);
        assert!(sizes.all >= 15, "{}", sizes.all);

        let job = backend.copy_server(CopyRequest {
            from: "a".into(),
            name: "a (2)".into(),
            pick: Default::default(),
            eula_accepted: false,
            parent_dir: None,
        });
        let mut jobs = backend.jobs();
        let ended = |jobs: &Vec<JobView>| {
            jobs.iter()
                .any(|view| view.id == job && !matches!(view.state, JobState::Active))
        };
        let now = gpui_kit::block_on(jobs.wait_for(ended)).unwrap().clone();
        let state = now.into_iter().find(|view| view.id == job).unwrap().state;
        assert!(
            matches!(&state, JobState::Failed(error)
                if matches!(**error, Error::EulaNotAccepted)),
            "{state:?}"
        );
        assert_eq!(backend.ctx.store.servers().len(), 1);
    }

    #[test]
    fn a_file_is_gone_only_where_there_is_none() {
        let folder = tempfile::tempdir().unwrap();
        let there = folder.path().join("there.jar");
        std::fs::write(&there, "four").unwrap();
        let away = folder.path().join("away.jar");
        assert_eq!(gone_of(vec![there, away.clone()]), [away]);
    }

    #[test]
    fn a_watched_folder_tells_what_comes_until_nobody_listens() {
        let folder = tempfile::tempdir().unwrap();
        let downloads = folder.path().to_path_buf();
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let patience = Duration::from_secs(30);
            let (tell, mut told) = watch::channel(Vec::new());
            let watching = tokio::spawn(watch_folder(move || Some(downloads), tell));
            // Time enough to have begun: what is there by then has not come.
            tokio::time::sleep(web_files::LOOK).await;
            std::fs::write(folder.path().join("new.jar"), "four").unwrap();
            let came = tokio::time::timeout(patience, told.changed()).await;
            came.expect("nothing is told").unwrap();
            assert_eq!(told.borrow()[0].name, "new.jar");

            drop(told);
            tokio::time::timeout(patience, watching)
                .await
                .expect("it goes on looking")
                .unwrap();

            // A folder that cannot be read is closed at once.
            let gone = folder.path().join("no-such-folder");
            let (tell, mut told) = watch::channel(Vec::new());
            tokio::spawn(watch_folder(move || Some(gone), tell));
            let closed = tokio::time::timeout(patience, told.changed()).await;
            assert!(closed.expect("it is not told").is_err());
        });
    }

    /// What a check of the server `port` found, outside at a made-up home.
    fn found(java: Answer, port: u16) -> FoundOutside {
        FoundOutside {
            at_home: Some(Ipv4Addr::new(93, 184, 216, 34)),
            port,
            checked: Checked {
                at: SystemTime::now(),
                java,
                bedrock: None,
                again_in: None,
            },
            astray: None,
            domain: None,
            shut_here: false,
            repeat: false,
        }
    }

    fn server_with(backend: &CoreBackend, dir: &Path, properties: &str) {
        add(backend, dir, "a");
        std::fs::write(dir.join("server.properties"), properties).unwrap();
    }

    #[test]
    fn what_is_shown_of_a_connection_is_read_from_the_folder_and_what_is_kept() {
        let (temp, _runtime, backend) = core();
        let dir = temp.path().join("a");
        server_with(&backend, &dir, "server-port=25570\nenable-status=false\n");
        let own = OwnPort {
            name: "지도".to_string(),
            number: 8100,
            proto: Proto::Tcp,
        };
        let add = ConnectionChange::AddPort(own.clone());
        gpui_kit::block_on(backend.change_connection("a", add)).unwrap();

        let shown = gpui_kit::block_on(backend.connection("a")).unwrap();
        let ports: Vec<_> = shown.ports.iter().map(|p| (p.number, p.open)).collect();
        assert_eq!(ports, [(25570, true), (8100, true)]);
        assert_eq!(shown.kept.extra, [own]);
        assert!(!shown.says.answers);
        assert_eq!(shown.taken, [None, None]);
        // Nothing is known of it outside, so the firewall is not looked at.
        assert_eq!((shown.wall, shown.asked), (None, None));
    }

    #[test]
    fn the_address_above_is_the_one_outside_once_a_check_found_it_open() {
        let (temp, _runtime, backend) = core();
        server_with(&backend, &temp.path().join("a"), "server-port=25570\n");
        let address = || gpui_kit::block_on(backend.address("a"));
        let outside = "93.184.216.34:25570";
        let note = |java| gpui_kit::block_on(backend.note_check("a", found(java, 25570)));

        assert_ne!(address(), Ok(outside.to_string()));
        note(Answer::Closed).unwrap();
        assert_ne!(address(), Ok(outside.to_string()));
        note(Answer::Open).unwrap();
        assert_eq!(address(), Ok(outside.to_string()));
        // Of another port it was not found.
        std::fs::write(
            temp.path().join("a").join("server.properties"),
            "server-port=25571\n",
        )
        .unwrap();
        assert_ne!(address(), Ok("93.184.216.34:25571".to_string()));
    }

    #[test]
    fn a_pc_that_moved_at_home_gives_the_address_it_has_there() {
        let (temp, _runtime, backend) = core();
        server_with(&backend, &temp.path().join("a"), "server-port=25570\n");
        gpui_kit::block_on(backend.note_check("a", found(Answer::Open, 25570))).unwrap();
        // What this PC had when friends could connect: one it cannot have now.
        let (store, reach) = (&backend.ctx.store, &backend.ctx.reach);
        let before = Ipv4Addr::new(192, 0, 2, 1);
        reach
            .change(store, "a", |kept| kept.inside = Some(before))
            .unwrap();
        let address = gpui_kit::block_on(backend.address("a"));
        // Without a network there is nothing to compare it with.
        if lan_ip().is_some() {
            assert_ne!(address, Ok("93.184.216.34:25570".to_string()));
        }
    }

    #[test]
    fn a_check_of_a_server_for_this_pc_only_is_asked_as_shut_here() {
        let (temp, _runtime, backend) = core();
        let dir = temp.path().join("a");
        add(&backend, &dir, "a");
        for (properties, shut) in [("server-ip=127.0.0.1\n", true), ("", false)] {
            std::fs::write(dir.join("server.properties"), properties).unwrap();
            let asks = asks_of(&backend.ctx, &backend.supervisor, "a").unwrap();
            assert_eq!(asks.shut_here, shut, "{properties:?}");
        }
    }

    #[test]
    fn a_server_that_listens_to_this_pc_only_has_no_address_to_give() {
        let (temp, _runtime, backend) = core();
        let dir = temp.path().join("a");
        server_with(&backend, &dir, "server-ip=127.0.0.1\n");
        gpui_kit::block_on(backend.note_check("a", found(Answer::Open, 25565))).unwrap();
        let address = gpui_kit::block_on(backend.address("a"));
        assert_eq!(address, Err(NoAddress::OnlyThisPc));
    }

    #[test]
    fn nothing_is_kept_of_a_server_that_is_not_listed_and_no_rules_are_put_in() {
        let (temp, _runtime, backend) = core();
        let kept = gpui_kit::block_on(backend.note_check("x", found(Answer::Open, 25565)));
        assert!(matches!(kept, Err(Error::UnknownServer(_))), "{kept:?}");
        // Without a Java there is nothing the firewall can be told of, and
        // Windows is not asked for anything.
        server_with(&backend, &temp.path().join("a"), "");
        let none = Asked::of(Path::new(""), &[]);
        let allowed = gpui_kit::block_on(backend.allow_in_firewall("a", none, false, None));
        assert!(is_changed(&allowed), "{allowed:?}");
    }

    fn is_changed(told: &Result<()>) -> bool {
        matches!(told, Err(Error::Firewall(NotAllowed::Changed)))
    }

    /// Gives the server a Java of its own, which is none: no rule is about it.
    fn with_java(backend: &CoreBackend, id: &str, java: &Path) {
        std::fs::create_dir_all(java.parent().unwrap()).unwrap();
        if !java.exists() {
            std::fs::write(java, "").unwrap();
        }
        let store = &backend.ctx.store;
        let path = java.to_path_buf();
        let custom = |config: &mut ServerConfig| {
            config.java = JavaChoice::Custom { path: path.clone() };
        };
        store.change(id, custom).unwrap();
    }

    const fn tcp(number: u16) -> PortKey {
        PortKey {
            number,
            proto: Proto::Tcp,
        }
    }

    /// No question of Windows can come in a test: nobody has noted the file of the
    /// app, see `elevated::note_app`.
    #[test]
    fn what_changed_since_the_question_is_not_let_through_the_firewall() {
        let (temp, _runtime, backend) = core();
        let dir = temp.path().join("a");
        server_with(&backend, &dir, "server-port=25570\n");
        let java = temp.path().join("one").join("java.exe");
        with_java(&backend, "a", &java);
        let seen = || {
            let shown = gpui_kit::block_on(backend.connection("a")).unwrap();
            shown.asked.unwrap()
        };
        let allow = |asked| gpui_kit::block_on(backend.allow_in_firewall("a", asked, true, None));
        let before = seen();
        assert_eq!(before.ports(), [tcp(25570)]);

        // Another port, written by whoever can write to the folder.
        std::fs::write(dir.join("server.properties"), "server-port=25571\n").unwrap();
        assert!(is_changed(&allow(before)));
        // Asked again, it is about what is there now.
        let before = seen();
        assert_eq!(before.ports(), [tcp(25571)]);

        // One more port.
        let own = OwnPort {
            name: "지도".to_string(),
            number: 8100,
            proto: Proto::Tcp,
        };
        let add = ConnectionChange::AddPort(own);
        gpui_kit::block_on(backend.change_connection("a", add)).unwrap();
        assert!(is_changed(&allow(before)));

        // Another file at the same place, and another Java.
        let before = seen();
        std::fs::rename(&java, java.with_file_name("before.exe")).unwrap();
        std::fs::write(&java, "").unwrap();
        assert!(is_changed(&allow(before)));
        let before = seen();
        with_java(&backend, "a", &temp.path().join("two").join("java.exe"));
        assert!(is_changed(&allow(before)));
    }

    #[test]
    fn only_a_rule_that_no_server_with_this_java_needs_is_needless() {
        let (temp, _runtime, backend) = core();
        let java = temp.path().join("one").join("java.exe");
        for (id, properties) in [("a", "server-port=25570\n"), ("b", "server-port=25571\n")] {
            let dir = temp.path().join(id);
            add(&backend, &dir, id);
            std::fs::write(dir.join("server.properties"), properties).unwrap();
            with_java(&backend, id, &java);
        }
        let ctx = &backend.ctx;
        let asked = || {
            let shown = gpui_kit::block_on(backend.connection("a")).unwrap();
            shown.asked.unwrap()
        };
        let ours = [tcp(25570), tcp(25571), tcp(8100)];
        let left = || needless(ctx, &backend.supervisor, &asked(), &ours);
        assert_eq!(left(), [tcp(8100)]);

        // The other one has a port of its own there, until it is not to be open.
        let own = OwnPort {
            name: "지도".to_string(),
            number: 8100,
            proto: Proto::Tcp,
        };
        let change = |change| gpui_kit::block_on(backend.change_connection("b", change)).unwrap();
        change(ConnectionChange::AddPort(own));
        assert_eq!(left(), []);
        let close = || {
            let close = backend.close_in_firewall("a", asked(), tcp(8100), None);
            gpui_kit::block_on(close)
        };
        assert!(is_changed(&close()));
        change(ConnectionChange::OpenPort(tcp(8100), false));
        assert_eq!(left(), [tcp(8100)]);
        // There is no such rule for this file, so nothing is left to do.
        close().unwrap();

        // With another Java it needs none of these.
        with_java(&backend, "b", &temp.path().join("two").join("java.exe"));
        assert_eq!(left(), [tcp(25571), tcp(8100)]);
        // What cannot be read may need any of them.
        let record = ctx.paths.state.join("connection").join("b.json");
        std::fs::remove_file(&record).unwrap();
        std::fs::create_dir(&record).unwrap();
        assert_eq!(left(), []);
    }

    /// A start takes another vendor's Java where its own has none of the
    /// version or cannot be asked.
    #[test]
    fn a_rule_stays_for_a_server_that_could_fall_back_to_this_java() {
        let (temp, _runtime, backend) = core();
        for (id, vendor, port) in [
            ("a", JavaVendor::Adoptium, 25570),
            ("b", JavaVendor::Mojang, 25571),
        ] {
            let dir = temp.path().join(id);
            add(&backend, &dir, id);
            let properties = format!("server-port={port}\n");
            std::fs::write(dir.join("server.properties"), properties).unwrap();
            let choose = |config: &mut ServerConfig| config.java = JavaChoice::Vendor(vendor);
            backend.ctx.store.change(id, choose).unwrap();
        }
        let ctx = &backend.ctx;
        let install = |name: &str| {
            let bin = ctx.paths.java.join(name).join("bin");
            std::fs::create_dir_all(&bin).unwrap();
            std::fs::write(bin.join("java.exe"), name).unwrap();
        };
        install("adoptium-25-jre");
        let shown = gpui_kit::block_on(backend.connection("a")).unwrap();
        let asked = shown.asked.unwrap();
        let ours = [tcp(25570), tcp(25571)];
        let left = || needless(ctx, &backend.supervisor, &asked, &ours);
        assert_eq!(left(), []);
        // With its own vendor's installed, a start takes no other.
        install("mojang-25-jre");
        assert_eq!(left(), [tcp(25571)]);
    }

    /// What the firewall is told of is what runs, or else what a start would
    /// take.
    #[test]
    fn the_java_of_a_server_is_that_of_its_run_or_of_its_next_start() {
        let temp = tempfile::tempdir().unwrap();
        let runtime = runtime();
        let paths = paths_in(&temp);
        let chosen = temp.path().join("chosen").join("java.exe");
        let fallback = paths.java.join("adoptium-25-jre").join("bin/java.exe");
        let backend = CoreBackend::open(&paths, runtime.handle().clone()).unwrap();
        for (id, port) in [("a", 25570), ("b", 25571)] {
            let dir = temp.path().join(id);
            add(&backend, &dir, id);
            let properties = format!("server-port={port}\n");
            std::fs::write(dir.join("server.properties"), properties).unwrap();
        }
        let mojang = |config: &mut ServerConfig| {
            config.java = JavaChoice::Vendor(JavaVendor::Mojang);
        };
        backend.ctx.store.change("a", mojang).unwrap();
        with_java(&backend, "b", &chosen);
        std::fs::create_dir_all(fallback.parent().unwrap()).unwrap();
        std::fs::write(&fallback, "").unwrap();
        drop(backend);
        // The server "b" was left running by an earlier run: it is this process.
        let record = serde_json::json!([{
            "server_id": "b", "pid": std::process::id(), "started": own_start(),
        }]);
        std::fs::write(paths.state.join("run.json"), record.to_string()).unwrap();
        let backend = CoreBackend::open(&paths, runtime.handle().clone()).unwrap();
        let ctx = &backend.ctx;

        let asked = |id| {
            let shown = gpui_kit::block_on(backend.connection(id)).unwrap();
            shown.asked.unwrap()
        };
        assert!(asked("a").is_program(&fallback));
        let runs = std::env::current_exe().unwrap();
        assert!(asked("b").is_program(&runs));
        // Its rule stays for the Java it runs with and for that of its next start.
        for java in [&runs, &chosen] {
            let asked = Asked::of(java, &[]);
            let left = needless(ctx, &backend.supervisor, &asked, &[tcp(25571)]);
            assert_eq!(left, [], "{java:?}");
        }
    }

    /// When this process was started, as Windows counts.
    fn own_start() -> u64 {
        use windows_sys::Win32::Foundation::FILETIME;
        use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
        let mut times = [FILETIME::default(); 4];
        let [started, ended, kernel, user] = &mut times;
        // SAFETY: the handle of this process needs no closing, and the times outlive
        // the call.
        let done = unsafe { GetProcessTimes(GetCurrentProcess(), started, ended, kernel, user) };
        assert_ne!(done, 0);
        u64::from(times[0].dwHighDateTime) << 32 | u64::from(times[0].dwLowDateTime)
    }

    #[test]
    fn old_rules_stay_while_a_server_with_this_java_runs() {
        let temp = tempfile::tempdir().unwrap();
        let runtime = runtime();
        let paths = paths_in(&temp);
        let (one, two) = (temp.path().join("one"), temp.path().join("two"));
        let (one, two) = (one.join("java.exe"), two.join("java.exe"));
        let backend = CoreBackend::open(&paths, runtime.handle().clone()).unwrap();
        for id in ["a", "b"] {
            add(&backend, &temp.path().join(id), id);
            with_java(&backend, id, &one);
        }
        drop(backend);
        // The server "b" was left running by an earlier run: it is this process.
        let record = serde_json::json!([{
            "server_id": "b", "pid": std::process::id(), "started": own_start(),
        }]);
        std::fs::write(paths.state.join("run.json"), record.to_string()).unwrap();
        let backend = CoreBackend::open(&paths, runtime.handle().clone()).unwrap();
        let ctx = &backend.ctx;
        let left = |java: &Path| {
            let asked = Asked::of(java, &[]);
            needless_at_rest(ctx, &backend.supervisor, &asked, &[tcp(8100)])
        };
        assert!(!backend.supervisor.state("b").borrow().state.is_off());
        // It is the Java of its run that counts, whatever its settings say.
        let runs = std::env::current_exe().unwrap();
        for settings in [&one, &two] {
            with_java(&backend, "b", settings);
            assert_eq!(left(&runs), []);
            assert_eq!(left(&one), [tcp(8100)]);
        }
    }

    #[test]
    fn a_port_that_a_server_with_this_java_listens_at_is_not_closed() {
        let (temp, _runtime, backend) = core();
        server_with(&backend, &temp.path().join("a"), "server-port=25570\n");
        // This process stands for the server that runs, whatever its files say.
        let java = std::env::current_exe().unwrap();
        with_java(&backend, "a", &java);
        let asked = Asked::of(&java, &[]);
        let listens = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = tcp(listens.local_addr().unwrap().port());
        let udp = PortKey {
            proto: Proto::Udp,
            ..port
        };
        assert!(asked.listens_at(port) && !asked.listens_at(udp));
        let other = temp.path().join("java.exe");
        std::fs::write(&other, "").unwrap();
        assert!(!Asked::of(&other, &[]).listens_at(port));

        let ctx = &backend.ctx;
        let at_rest = || needless_at_rest(ctx, &backend.supervisor, &asked, &[port]);
        assert_eq!(at_rest(), []);
        let close = || {
            let close = backend.close_in_firewall("a", asked.clone(), port, None);
            gpui_kit::block_on(close)
        };
        assert!(is_changed(&close()));
        drop(listens);
        assert_eq!(at_rest(), [port]);
        // It gets as far as the rules now, which this file can have none of.
        assert!(!is_changed(&close()));
    }

    // The look at the address when a server starts, and the ports before it

    const OLD_HOME: Ipv4Addr = Ipv4Addr::new(93, 184, 216, 35);

    /// The server "a" at port 25570, checked when the home had `OLD_HOME`, and
    /// an ipify on this computer that answers another address after `delay`.
    fn checked_before(
        temp: &tempfile::TempDir,
        runtime: &tokio::runtime::Runtime,
        backend: &CoreBackend,
        delay: Duration,
    ) -> MockServer {
        server_with(backend, &temp.path().join("a"), "server-port=25570\n");
        home_was_old(backend);
        let server = runtime.block_on(MockServer::start());
        let answer = ResponseTemplate::new(200)
            .set_body_string("93.184.216.34")
            .set_delay(delay);
        runtime.block_on(
            Mock::given(method("GET"))
                .respond_with(answer)
                .mount(&server),
        );
        let http = backend.ctx.http.clone();
        backend.looks_with(Outside::new(http).with_sources(&server.uri(), &server.uri()));
        server
    }

    fn home_was_old(backend: &CoreBackend) {
        let (store, reach) = (&backend.ctx.store, &backend.ctx.reach);
        reach
            .change(store, "a", |kept| kept.outside = Some(OLD_HOME))
            .unwrap();
    }

    fn requests(runtime: &tokio::runtime::Runtime, server: &MockServer) -> usize {
        let asked = runtime.block_on(server.received_requests());
        asked.unwrap_or_default().len()
    }

    #[test]
    fn a_run_that_begins_looks_at_the_address_and_tells_what_is_new() {
        let (temp, runtime, backend) = core();
        let ipify = checked_before(&temp, &runtime, &backend, Duration::ZERO);
        let states = watch::Sender::new(snapshot(RunState::Stopped, 0));
        backend.joined.stand_in("a", states.subscribe());
        backend.joined.follow("a");
        let mut news = backend.address_news();
        let mut next = || {
            let next = async { tokio::time::timeout(PATIENCE, news.recv()).await };
            runtime.block_on(next).unwrap().unwrap()
        };
        let told = |again| AddressNews {
            server: "a".to_string(),
            news: News::Moved {
                home: Ipv4Addr::new(93, 184, 216, 34),
                address: "93.184.216.34:25570".to_string(),
                astray: None,
                again,
            },
        };
        let since = SystemTime::now();
        states.send_replace(snapshot(RunState::Starting { since }, 1));
        assert_eq!(next(), told(false));
        assert_eq!(requests(&runtime, &ipify), 1);

        // Another state of the same run is no start.
        home_was_old(&backend);
        states.send_replace(snapshot(RunState::Running { since }, 1));
        std::thread::sleep(Duration::from_millis(300));
        let kept = backend.ctx.reach.get("a");
        assert_eq!(kept.outside, Some(OLD_HOME), "not looked at again");
        states.send_replace(snapshot(RunState::Stopped, 1));
        states.send_replace(snapshot(RunState::Starting { since }, 2));
        assert_eq!(next(), told(true));
    }

    /// Both services on this computer. They find the home at a new address, and the
    /// server at `port` open.
    fn finds_open(runtime: &tokio::runtime::Runtime, port: u16) -> MockServer {
        outside_that(runtime, port, [None, None])
    }

    /// The same, but the answer to one of the two questions, for the address or how it is
    /// with the server, is held back until it is let go.
    fn finds_open_late(
        runtime: &tokio::runtime::Runtime,
        port: u16,
        question: usize,
    ) -> (MockServer, Late) {
        let (is_asked, asked) = mpsc::channel();
        let (go_on, waits) = mpsc::channel();
        let mut held = [None, None];
        held[question] = Some((is_asked, Mutex::new(waits)));
        let server = outside_that(runtime, port, held);
        let late = Late {
            asked,
            _go_on: go_on,
        };
        (server, late)
    }

    /// One who does not answer yet. Dropping it lets the answer go, also where a test fails.
    struct Late {
        asked: mpsc::Receiver<()>,
        _go_on: mpsc::Sender<()>,
    }

    impl Late {
        /// Nobody is ever waited for this long: only against hanging.
        const HANGS: Duration = Duration::from_secs(120);

        /// Does this between the question and the answer.
        fn meanwhile(self, happens: impl FnOnce()) {
            let asked = self.asked.recv_timeout(Late::HANGS);
            asked.expect("it is never asked");
            happens();
        }
    }

    type Holds = Option<(mpsc::Sender<()>, Mutex<mpsc::Receiver<()>>)>;

    fn outside_that(
        runtime: &tokio::runtime::Runtime,
        port: u16,
        [address, status]: [Holds; 2],
    ) -> MockServer {
        let answer = |what: ResponseTemplate, holds: Holds| {
            move |_: &Request| {
                if let Some((is_asked, waits)) = &holds {
                    let _ = is_asked.send(());
                    let _ = locked(waits).recv_timeout(Late::HANGS);
                }
                what.clone()
            }
        };
        let server = runtime.block_on(MockServer::start());
        let open = serde_json::json!({
            "online": true, "port": port, "retrieved_at": 1, "expires_at": 60001,
        });
        let open = ResponseTemplate::new(200)
            .insert_header("x-cache-hit", "false")
            .set_body_json(open);
        let about = wiremock::matchers::path_regex("^/v2/status/java/");
        let status = Mock::given(about)
            .respond_with(answer(open, status))
            .with_priority(1);
        runtime.block_on(status.mount(&server));
        let home = ResponseTemplate::new(200).set_body_string("93.184.216.34");
        let address = Mock::given(method("GET")).respond_with(answer(home, address));
        runtime.block_on(address.mount(&server));
        server
    }

    /// The looks that the app makes by itself, which ask there. `moves` is how often this
    /// PC came from another address.
    fn looks_at(
        backend: &CoreBackend,
        server: &MockServer,
        moves: &Arc<AtomicU64>,
    ) -> (Looks, Arc<Starts>) {
        let (http, joined) = (backend.ctx.http.clone(), backend.joined.clone());
        let outside = Outside::new(http).with_sources(&server.uri(), &server.uri());
        let outside = outside.with_names(names);
        let (moves, starts) = (moves.clone(), Arc::<Starts>::default());
        let looks = Looks::new(Needs {
            ctx: backend.ctx.clone(),
            supervisor: backend.supervisor.clone(),
            states: Arc::new(move |id: &str| joined.state_of(id)),
            moves: Arc::new(move || moves.load(Ordering::SeqCst)),
            lookout: Arc::new(Mutex::new(Arc::new(Lookout::new(outside)))),
            starts: starts.clone(),
            news: backend.joined.address_news.clone(),
        });
        (looks, starts)
    }

    fn set(backend: &CoreBackend, change: impl FnOnce(&mut AppSettings)) {
        let mut settings = backend.ctx.store.settings();
        change(&mut settings);
        backend.ctx.store.save_settings(&settings).unwrap();
    }

    #[test]
    fn the_app_looks_by_itself_once_the_user_has_agreed_and_only_at_what_runs() {
        let (temp, runtime, backend) = core();
        let since = SystemTime::now();
        let mut states = Vec::new();
        for id in ["a", "b", "off"] {
            let dir = temp.path().join(id);
            add(&backend, &dir, id);
            std::fs::write(dir.join("server.properties"), "server-port=25570\n").unwrap();
            let state = match id {
                "off" => RunState::Stopped,
                _ => RunState::Running { since },
            };
            let state = watch::Sender::new(snapshot(state, 1));
            backend.joined.stand_in(id, state.subscribe());
            states.push(state);
        }
        let outside = finds_open(&runtime, 25570);
        let (mut looks, _) = looks_at(&backend, &outside, &Arc::default());
        // Nor is it enough to have agreed to the button, as before there was this.
        for (button, itself) in [(false, false), (true, false)] {
            set(&backend, |settings| {
                settings.asked_outside = button;
                settings.looks_itself = itself;
            });
            runtime.block_on(looks.pass());
            assert_eq!(requests(&runtime, &outside), 0, "{button} {itself:?}");
        }

        set(&backend, |settings| settings.looks_itself = true);
        let began = Instant::now();
        runtime.block_on(looks.pass());
        let took = began.elapsed();
        assert!(took >= Duration::from_millis(600), "one by one: {took:?}");
        // The address of the home once for both.
        assert_eq!(requests(&runtime, &outside), 3);
        for id in ["a", "b"] {
            let kept = backend.ctx.reach.get(id);
            let shown = kept.newest();
            assert!(shown.confirmed(25570, lan_ip()).is_some());
            assert_eq!(kept.confirmed_by_hand(25570, lan_ip()), None);
        }
        assert!(backend.ctx.reach.get("off").itself.is_none());
        // Not again so soon, whatever happens.
        states[0].send_replace(snapshot(RunState::Running { since }, 2));
        runtime.block_on(looks.pass());
        assert_eq!(requests(&runtime, &outside), 3);
    }

    /// Whatever it is that changes while the first is asked, the second is not asked at all,
    /// and nothing is written down of what either says.
    #[test]
    fn a_look_by_itself_ends_where_something_changed_meanwhile() {
        let (temp, runtime, backend) = core();
        let dir = temp.path().join("a");
        server_with(&backend, &dir, "server-port=25570\n");
        let since = SystemTime::now();
        let state = watch::Sender::new(snapshot(RunState::Running { since }, 1));
        backend.joined.stand_in("a", state.subscribe());
        let moves = Arc::<AtomicU64>::default();
        let change = |change: &dyn Fn(&mut Kept)| {
            let (reach, store) = (&backend.ctx.reach, &backend.ctx.store);
            reach.change(store, "a", |kept| change(kept)).unwrap();
        };
        let port = |port: u16| {
            let text = format!("server-port={port}\n");
            std::fs::write(dir.join("server.properties"), text).unwrap();
        };
        let runs = |run| state.send_replace(snapshot(RunState::Running { since }, run));
        let changes: [(&str, &dyn Fn()); 8] = [
            ("another run", &|| drop(runs(2))),
            ("it stops", &|| {
                state.send_replace(snapshot(RunState::Stopped, 1));
            }),
            ("no consent", &|| {
                set(&backend, |settings| settings.looks_itself = false);
            }),
            ("the switch", &|| {
                set(&backend, |settings| settings.look_at_address = false);
            }),
            ("another port", &|| port(25571)),
            ("a domain", &|| {
                let domain = Some(("mc.example.com".to_string(), None));
                change(&|kept| kept.set_domain(domain.clone()));
            }),
            ("another net", &|| {
                moves.fetch_add(1, Ordering::SeqCst);
            }),
            ("a check by hand", &|| {
                let checked = Checked {
                    at: SystemTime::now(),
                    java: Answer::Closed,
                    bedrock: None,
                    again_in: None,
                };
                change(&|kept| kept.last = Some(checked.clone()));
            }),
        ];
        for asked in [1, 2] {
            for (what, happens) in &changes {
                runs(1);
                port(25570);
                change(&|kept| *kept = Kept::default());
                set(&backend, |settings| {
                    settings.look_at_address = true;
                    settings.looks_itself = true;
                });
                let (outside, late) = finds_open_late(&runtime, 25570, asked - 1);
                let (mut looks, _) = looks_at(&backend, &outside, &moves);
                std::thread::scope(|scope| {
                    scope.spawn(|| runtime.block_on(looks.pass()));
                    late.meanwhile(happens);
                });
                assert_eq!(requests(&runtime, &outside), asked, "{what}");
                let kept = backend.ctx.reach.get("a");
                assert!(kept.itself.is_none(), "{what} {asked}");
            }
        }
    }

    static LOOKED_UP: AtomicU64 = AtomicU64::new(0);

    /// The names of these tests lead to the new address of the home.
    fn names(domain: &str) -> Option<Vec<Ipv4Addr>> {
        if domain == "counted.example.com" {
            LOOKED_UP.fetch_add(1, Ordering::SeqCst);
        }
        Some(vec![Ipv4Addr::new(93, 184, 216, 34)])
    }

    /// Who looks up a name is somebody outside, too.
    #[test]
    fn no_name_is_looked_up_once_the_looks_are_turned_off() {
        let (temp, runtime, backend) = core();
        server_with(&backend, &temp.path().join("a"), "server-port=25570\n");
        let since = SystemTime::now();
        let states = watch::Sender::new(snapshot(RunState::Running { since }, 1));
        backend.joined.stand_in("a", states.subscribe());
        let domain = Some(("counted.example.com".to_string(), None));
        let (reach, store) = (&backend.ctx.reach, &backend.ctx.store);
        let changed = reach.change(store, "a", |kept| {
            kept.set_domain(domain);
            kept.outside = Some(OLD_HOME);
        });
        changed.unwrap();
        for start in [false, true] {
            set(&backend, |settings| {
                settings.look_at_address = true;
                settings.looks_itself = !start;
            });
            let (outside, late) = finds_open_late(&runtime, 25570, 0);
            let (mut looks, starts) = looks_at(&backend, &outside, &Arc::default());
            if start {
                starts.add("a", 1);
            }
            std::thread::scope(|scope| {
                scope.spawn(|| runtime.block_on(looks.pass()));
                late.meanwhile(|| set(&backend, |settings| settings.look_at_address = false));
            });
            assert_eq!(requests(&runtime, &outside), 1);
            assert_eq!(LOOKED_UP.load(Ordering::SeqCst), 0, "{start}");
        }
    }

    /// The looks at a start wait in the same row, and keep to its limits.
    #[test]
    fn the_looks_at_starts_ask_no_more_often_than_the_others() {
        let (temp, runtime, backend) = core();
        let since = SystemTime::now();
        let mut states = Vec::new();
        for id in ["a", "b"] {
            let dir = temp.path().join(id);
            add(&backend, &dir, id);
            std::fs::write(dir.join("server.properties"), "server-port=25570\n").unwrap();
            let state = watch::Sender::new(snapshot(RunState::Starting { since }, 1));
            backend.joined.stand_in(id, state.subscribe());
            states.push(state);
        }
        let was_old = |id: &str| {
            let (store, reach) = (&backend.ctx.store, &backend.ctx.reach);
            let old = |kept: &mut Kept| kept.outside = Some(OLD_HOME);
            reach.change(store, id, old).unwrap();
        };
        let outside = finds_open(&runtime, 25570);
        let moves = Arc::<AtomicU64>::default();
        let (mut looks, starts) = looks_at(&backend, &outside, &moves);
        let mut news = backend.address_news();
        let mut told = || {
            let mut told = Vec::new();
            while let Ok(one) = news.try_recv() {
                told.push(one.server);
            }
            told.sort();
            told
        };
        for id in ["a", "b"] {
            was_old(id);
            starts.add(id, 1);
        }
        // Without the consent to looks by itself: it is as it was before there were any.
        runtime.block_on(looks.pass());
        assert_eq!(told(), ["a", "b"]);
        assert_eq!(requests(&runtime, &outside), 1, "once for both");

        // Started again at another net: one of them was asked for not long ago.
        moves.fetch_add(1, Ordering::SeqCst);
        for (id, state) in ["a", "b"].iter().zip(&states) {
            was_old(id);
            state.send_replace(snapshot(RunState::Starting { since }, 2));
            starts.add(id, 2);
        }
        runtime.block_on(looks.pass());
        assert_eq!(requests(&runtime, &outside), 2);
        assert_eq!(told(), ["a", "b"]);
        moves.fetch_add(1, Ordering::SeqCst);
        was_old("a");
        states[0].send_replace(snapshot(RunState::Starting { since }, 3));
        starts.add("a", 3);
        runtime.block_on(looks.pass());
        assert_eq!(requests(&runtime, &outside), 2, "both had their turn");
        assert!(told().is_empty());
    }

    #[test]
    fn what_is_found_for_a_run_that_is_over_is_dropped() {
        let (temp, runtime, backend) = core();
        let delay = Duration::from_millis(600);
        let ipify = checked_before(&temp, &runtime, &backend, delay);
        let states = watch::Sender::new(snapshot(RunState::Stopped, 0));
        backend.joined.stand_in("a", states.subscribe());
        backend.joined.follow("a");
        let mut news = backend.address_news();
        let since = SystemTime::now();
        states.send_replace(snapshot(RunState::Starting { since }, 1));
        until("ipify is asked", || requests(&runtime, &ipify) == 1);
        states.send_replace(snapshot(RunState::Stopped, 1));
        std::thread::sleep(delay + Duration::from_millis(500));
        assert!(news.try_recv().is_err());
        assert_eq!(backend.ctx.reach.get("a").outside, Some(OLD_HOME));
    }

    #[test]
    fn a_server_that_nobody_can_be_given_an_address_of_is_not_looked_at() {
        for line in [
            "server-ip=127.0.0.1",
            "server-ip=localhost",
            "server-ip=::1",
            "server-port=0",
        ] {
            let (temp, runtime, backend) = core();
            let ipify = checked_before(&temp, &runtime, &backend, Duration::ZERO);
            let file = temp.path().join("a").join("server.properties");
            std::fs::write(file, format!("{line}\n")).unwrap();
            let states = watch::Sender::new(snapshot(RunState::Stopped, 0));
            backend.joined.stand_in("a", states.subscribe());
            backend.joined.follow("a");
            let mut news = backend.address_news();
            let since = SystemTime::now();
            states.send_replace(snapshot(RunState::Starting { since }, 1));
            std::thread::sleep(Duration::from_millis(300));
            assert_eq!(requests(&runtime, &ipify), 0, "{line}");
            assert!(news.try_recv().is_err(), "{line}");
            assert_eq!(backend.ctx.reach.get("a").outside, Some(OLD_HOME), "{line}");
        }
    }

    #[test]
    fn a_follower_that_is_replaced_leaves_one_that_looks() {
        let (_temp, _runtime, backend) = core();
        let states = watch::Sender::new(snapshot(RunState::Stopped, 0));
        backend.joined.stand_in("a", states.subscribe());
        let before = states.receiver_count();
        backend.joined.follow("a");
        // One that sees to the ends of the runs and one that looks.
        assert_eq!(states.receiver_count(), before + 2);
        // As if the first of the two had ended.
        locked(&backend.joined.seen_to).clear();
        backend.joined.follow("a");
        assert_eq!(states.receiver_count(), before + 3);
    }

    #[test]
    fn a_start_that_is_refused_looks_at_nothing() {
        let (temp, runtime, backend) = core();
        let ipify = checked_before(&temp, &runtime, &backend, Duration::ZERO);
        // No one agreed to the EULA, and there is nothing to start.
        let started = gpui_kit::block_on(backend.start("a", false));
        assert!(started.is_err(), "{started:?}");
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(requests(&runtime, &ipify), 0);
    }

    #[test]
    fn the_ports_another_program_has_are_told_before_a_start() {
        let (temp, _runtime, backend) = core();
        let dir = temp.path().join("a");
        // This test is the program that has them, on this computer only.
        let game = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let voice = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let game = game.local_addr().unwrap().port();
        let number = voice.local_addr().unwrap().port();
        server_with(&backend, &dir, &format!("server-port={game}\n"));
        let settings = dir.join("plugins/voicechat/voicechat-server.properties");
        std::fs::create_dir_all(settings.parent().unwrap()).unwrap();
        std::fs::write(&settings, format!("port={number}\n")).unwrap();

        let found = gpui_kit::block_on(backend.ports_held("a"));
        let mine = std::env::current_exe().unwrap();
        let mine = mine.file_name().unwrap().to_string_lossy().into_owned();
        // The port of the game is what the start itself refuses.
        let expected = Held {
            number,
            proto: Proto::Udp,
            by: Holder::Program(Some(mine)),
        };
        assert_eq!(found, [expected]);
        assert_eq!(gpui_kit::block_on(backend.ports_held("x")), []);
    }

    /// Only a move that was made holds them, and only the next app takes that up.
    #[test]
    fn schedules_are_held_from_a_move_until_the_app_is_started_again() {
        let (temp, runtime, backend) = core();
        let note = backend.ctx.paths.state.join(HELD_FILE);
        let into = |name: &str| temp.path().join(name);
        std::fs::write(into("file"), "").unwrap();
        let moved = gpui_kit::block_on(backend.move_place(Kind::Cache, into("file")));
        assert!(moved.is_err(), "it is no folder");
        assert!(!note.exists());

        std::fs::create_dir(into("folder")).unwrap();
        gpui_kit::block_on(backend.move_place(Kind::Cache, into("folder"))).unwrap();
        assert!(note.exists());
        let paths = backend.ctx.paths.clone();
        drop(backend);
        let _next = CoreBackend::open(&paths, runtime.handle().clone()).unwrap();
        let until = std::time::Instant::now() + Duration::from_secs(30);
        while note.exists() {
            assert!(std::time::Instant::now() < until, "it is taken up");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}
