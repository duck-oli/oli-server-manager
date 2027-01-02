//! What the app knows and does, apart from how it looks: the listed servers
//! with their states, the downloads, the questions for the user, and what
//! closing the window or quitting leads to.
//!
//! The model only listens to the channels of the core and asks the
//! [`Backend`]; files and the network are not its business. It never ends a
//! server: [`AppModel::answer`] does, when the user says so.

mod backup;
mod content;
mod copy;
pub(crate) mod friends;
use copy::Waited;
use out::Out;
mod core_change;
mod layout;
mod out;
mod pack_form;
mod packs;
mod people;
mod places;
mod reach;
mod rights;
pub(crate) mod schedule;
mod update;

pub use backup::BackupDemo;
pub(crate) use content::WorldPut;
pub(crate) use content::WorldUse;
pub use content::{ContentDemo, Instead};
pub use core_change::{CoreDemo, CoreDone, CoreOp};
pub use friends::FriendsDemo;
pub use layout::HomeDemo;
pub(crate) use pack_form::{Look, Narrow, PackForm, kinds_for, numbers};
pub(crate) use packs::{AskPack, CanPack, ServerPack};
pub use packs::{PackChange, PackDemo};
pub use people::PeopleDemo;
pub(crate) use people::{
    Act, Doing, Held, Line, NO_SUCH_PLAYER, OTHER_ACCOUNT, Said, no_number_fix,
};
pub use reach::ReachDemo;
pub(crate) use reach::Told;
pub(crate) use rights::{Press, WAITS, Wanted, is_of_rights};
pub use schedule::ScheduleDemo;
pub use update::Update;

use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, HashSet, VecDeque},
    net::Ipv4Addr,
    path::PathBuf,
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant, SystemTime},
};

use gpui_kit::{
    AnyWindowHandle, App, AppContext as _, AsyncApp, Bounds, ClipboardItem, Context, Entity, Image,
    ImageFormat, Task, WeakEntity, Window, size,
};
use mcsm_core::{
    APP_NAME, Error,
    backup::Cause,
    jobs::{JobState, JobView},
    metrics::Overview,
    model::ServerConfig,
    net_agent::NetState,
    ping::Players,
    reach::{Astray, Held as PortHeld},
    rights::Use,
    run::{ConsoleLine, Orphan, Problem, RunSnapshot, RunState, StartError},
    store::{AppSettings, CloseBehavior},
};
use mcsm_ui::{Dot, tokens::size as sizes, window_options};
use tokio::sync::broadcast::{
    self,
    error::{RecvError, TryRecvError},
};
use tokio::sync::watch;

use crate::{
    backend::{Backend, BrokenWhy, NoAddress, ServerChanges, ServerEntry},
    command_line::CommandLine,
    messages::{
        Notice, explain, explain_broken, explain_command, explain_open, explain_start, kind_of,
    },
    open::Place,
    pages::{
        add_server::{AddForm, Listed as FolderListed, Mode},
        home, object,
        settings::SettingsDemo,
    },
    shell::Shell,
};

/// How long the user's "keep waiting" lasts before the question comes again.
const ASK_AGAIN: Duration = Duration::from_secs(60);
/// How soon the list is read again where the drive of a server did not answer.
const LIST_AGAIN: Duration = Duration::from_secs(5);
/// How long after Windows says no to keeping the PC awake it is asked again.
const AWAKE_AGAIN: Duration = Duration::from_secs(60);
/// How long the end of the app waits for the last settings to be written.
const FLUSH_LIMIT: Duration = Duration::from_secs(2);
/// As many lines of a console as the core keeps.
const CONSOLE_LINES: usize = 5000;
/// How often at most the lines that a server prints are taken over: a line is
/// on the screen within this, and a server that prints without end has the
/// window drawn no more often for it.
const CONSOLE_PACE: Duration = Duration::from_millis(100);
/// How long an answer to a command takes before the field says that it waits.
const ANSWER_TAKES_LONG: Duration = Duration::from_millis(500);

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Page {
    Overview,
    Performance,
    /// The players of the server.
    Users,
    Files,
    /// The mods, plugins and data packs of the server.
    Content,
    Settings,
    Backup,
    Schedule,
    /// How friends reach the server.
    Connection,
    /// What the friends of the launcher get. Not opened before the launcher is
    /// out.
    Friends,
    AddServer,
    AppSettings,
    #[default]
    Home,
}

impl Page {
    /// Whether the page is about the chosen server.
    pub fn of_a_server(self) -> bool {
        !matches!(self, Page::AddServer | Page::AppSettings | Page::Home)
    }
}

/// What would take the user away from the page in front, or end the window it
/// is in. It waits while that page holds text that is not saved.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Leave {
    Open(Page),
    Select(String),
    /// The overview of this server.
    Show(String),
    /// How this job is getting on.
    Watch(u64),
    Close,
    Quit,
}

/// What closing the window leads to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseAction {
    /// The window goes and the app stays, with its icon in the notification
    /// area. `notify`: say that the servers run on.
    HideToTray {
        notify: bool,
    },
    StopThenQuit,
    AskCancelDownloads,
    Quit,
}

/// `running` counts the servers that run or are about to, `active_jobs` what
/// is being downloaded, and `notice_shown` says whether the user was told once
/// that closing leaves the servers running. `keeps`: the schedules need the app
/// although no server is on.
pub fn on_close(
    behavior: CloseBehavior,
    running: usize,
    active_jobs: usize,
    notice_shown: bool,
    keeps: bool,
) -> CloseAction {
    // A schedule that starts a server is only done by an app that is there,
    // whatever else goes on.
    if running == 0 && keeps {
        return CloseAction::HideToTray { notify: false };
    }
    if running == 0 && active_jobs == 0 {
        return CloseAction::Quit;
    }
    match behavior {
        CloseBehavior::Background => CloseAction::HideToTray {
            notify: running > 0 && !notice_shown,
        },
        CloseBehavior::StopServers if active_jobs > 0 => CloseAction::AskCancelDownloads,
        CloseBehavior::StopServers => CloseAction::StopThenQuit,
    }
}

/// What the app says while its window is closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Notification {
    /// The window was closed and the servers run on.
    StillRunning,
    /// A download failed, so the app stays for the user to see why.
    DownloadFailed,
    /// The window was closed and the app stays for the schedules.
    StaysForSchedules,
    /// A schedule did not get to its end.
    ScheduleFailed,
    /// A server crashed so often that it is not started again.
    CrashLoop,
    /// A server that crashed could not be started again.
    NotRevived,
    /// A backup failed, or something else about the backups needs the user.
    BackupFailed,
    /// A start left some of the contents as they were.
    ContentLeft,
    /// Something about a world.
    World,
    /// A start found that friends have an old address.
    AddressMoved,
    /// A start found that this PC has another address at home.
    HomeMoved,
}

/// A part of the app's settings, as the list at the left of that page names them.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Part {
    #[default]
    General,
    Server,
    Backup,
    Java,
    About,
}

/// What the model needs of Windows.
pub trait Desktop: 'static {
    fn quit(&self, cx: &mut App);
    fn notify(&self, notice: Notification);
    /// How many servers run or are about to, for when Windows shuts down.
    fn set_live(&self, servers: usize);
    /// Whether the PC is to be kept from going to sleep by itself. Told when
    /// that changes, and again as long as it says no. Gives whether it is as
    /// asked. A desktop with nothing to keep awake leaves it.
    fn keep_awake(&self, _on: bool) -> bool {
        true
    }
    /// Whether there is an icon in the notification area to come back with.
    fn has_tray(&self) -> bool;
    fn minimize(&self, window: &mut Window);
}

/// A server that could be read.
pub struct ServerView {
    pub config: ServerConfig,
    pub state: RunState,
    /// What there is to see of it. The usage, players and network are those of
    /// the run it has now, or else empty.
    pub overview: Overview,
    /// The lines of its console while its overview is in front, see
    /// [`AppModel::holds_console`]: the backend keeps them, and here is no
    /// second copy of what nobody reads.
    pub console: VecDeque<ConsoleLine>,
    /// The number of that run, as the backend gave it with the state.
    run: Option<u64>,
    /// The number of the newest run there was, also once it has ended.
    newest: Option<u64>,
    /// What was last told of it, which can be of another run.
    told: Overview,
}

impl ServerView {
    /// Takes over what was told last, but nothing of another run than its own,
    /// and no curve of a run before the newest one.
    fn show_told(&mut self) {
        self.overview = self.told.clone();
        if self.told.run != self.run {
            forget_run_readings(&mut self.overview);
        }
        // Readings come later than states, and not at all while no page shows
        // the server. What is of a later run than the state knows of stays.
        let is_old = |newest| self.told.history_run < newest;
        if self.newest.is_some_and(is_old) {
            self.overview.history = Arc::default();
            self.overview.marks.clear();
        }
    }
}

/// Gives `onto` the fields that differ between `before` and `after`.
fn carry(onto: &mut AppSettings, before: &AppSettings, after: &AppSettings) {
    // Named one by one, so that a new field is not forgotten here.
    let AppSettings {
        servers_dir,
        java_vendor,
        close,
        nav_folded,
        tray_notice_shown,
        look_pace,
        restart_after_crash,
        backups_limit_gb,
        asked_outside,
        looks_itself,
        look_at_address,
        keep_awake,
    } = after;
    if *servers_dir != before.servers_dir {
        onto.servers_dir.clone_from(servers_dir);
    }
    if *java_vendor != before.java_vendor {
        onto.java_vendor = *java_vendor;
    }
    if *close != before.close {
        onto.close = *close;
    }
    if *nav_folded != before.nav_folded {
        onto.nav_folded = *nav_folded;
    }
    if *tray_notice_shown != before.tray_notice_shown {
        onto.tray_notice_shown = *tray_notice_shown;
    }
    if *look_pace != before.look_pace {
        onto.look_pace = *look_pace;
    }
    if *restart_after_crash != before.restart_after_crash {
        onto.restart_after_crash = *restart_after_crash;
    }
    if *backups_limit_gb != before.backups_limit_gb {
        onto.backups_limit_gb = *backups_limit_gb;
    }
    if *asked_outside != before.asked_outside {
        onto.asked_outside = *asked_outside;
    }
    if *looks_itself != before.looks_itself {
        onto.looks_itself = *looks_itself;
    }
    if *look_at_address != before.look_at_address {
        onto.look_at_address = *look_at_address;
    }
    if *keep_awake != before.keep_awake {
        onto.keep_awake = *keep_awake;
    }
}

/// Forgets what was read of a process. The history stays, which is of the last
/// run until the next one is told of.
fn forget_run_readings(overview: &mut Overview) {
    overview.usage = None;
    overview.players = Players::default();
    overview.net = NetState::Waiting;
}

/// Where the model has from what the chosen server uses.
struct Readings {
    id: String,
    /// What the backend gave to read it from, once it has. Kept while no page
    /// shows any of it, so that what there is then is there with the page that
    /// does, before anything is asked for.
    source: Option<watch::Receiver<Overview>>,
    /// Whether what it tells is taken over: a page shows some of it, and the
    /// window is not minimized.
    taken: bool,
    /// Asks the backend, and takes over what it tells from then on.
    watch: Option<Task<()>>,
}

/// The most lines that one turn of the window's thread takes over: as many as
/// the backend lets wait for a listener.
const MOST_LINES_A_TURN: usize = 1024;

/// Adds the lines that wait behind `lines`. `false` if some were lost.
fn take_waiting(lines: &mut Vec<ConsoleLine>, new: &mut broadcast::Receiver<ConsoleLine>) -> bool {
    // A server can print as fast as this takes: what is over stays where it
    // waits, in its order, for the next turn.
    while lines.len() < MOST_LINES_A_TURN {
        match new.try_recv() {
            Ok(line) => lines.push(line),
            Err(TryRecvError::Lagged(_)) => return false,
            Err(TryRecvError::Empty | TryRecvError::Closed) => return true,
        }
    }
    true
}

pub enum Content {
    Server(Box<ServerView>),
    /// Listed, but it cannot be read.
    Broken(Notice),
}

/// One entry of the server rail.
pub struct ServerItem {
    pub id: String,
    pub name: String,
    /// Where the server is, as the user chose it.
    pub dir: PathBuf,
    pub content: Content,
    /// The `server-icon.png` of its folder.
    pub icon: Option<Arc<Image>>,
    /// For one that runs and can no longer be read.
    unread: Option<Unread>,
    _watches: Vec<Task<()>>,
}

/// What a running server becomes once it has stopped, if it cannot be read.
struct Unread {
    /// The name of its folder, which is all that is known of it then.
    name: String,
    why: Notice,
}

impl ServerItem {
    /// Why a server that still runs can no longer be read.
    pub fn unread(&self) -> Option<&Notice> {
        self.unread.as_ref().map(|unread| &unread.why)
    }

    pub fn view(&self) -> Option<&ServerView> {
        match &self.content {
            Content::Server(view) => Some(view),
            Content::Broken(_) => None,
        }
    }

    fn view_mut(&mut self) -> Option<&mut ServerView> {
        match &mut self.content {
            Content::Server(view) => Some(view),
            Content::Broken(_) => None,
        }
    }
}

/// A server that takes too long to stop, and the stop it is about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stuck {
    pub id: String,
    /// When that stop began, which tells it from any later one.
    pub since: SystemTime,
    /// What went wrong when it was tried to end it.
    pub failed: Option<Notice>,
}

/// A server of which it is told that the address of the home changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MovedServer {
    pub id: String,
    /// What to give friends now.
    pub address: String,
    /// Of a server with a domain: why it does not lead there.
    pub astray: Option<Astray>,
}

/// The address to give, if it is the same for all of them.
pub(crate) fn one_address(servers: &[MovedServer]) -> Option<&str> {
    let first = &servers.first()?.address;
    let same = servers.iter().all(|server| server.address == *first);
    same.then_some(first.as_str())
}

/// A question about the end of the app, and what it was about.
struct EndAsked {
    /// The servers that were on.
    on: HashSet<String>,
    /// It was asked again as others were on by then, and says so.
    more: bool,
    /// Servers are to run on when the window is closed, and none was on: this end is
    /// to stop none.
    runs_on: bool,
}

/// What comes of a yes to a question about the end of the app.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EndAnswer {
    /// It ends: from the look on nobody gets into a game, and no server starts.
    Ends,
    /// It would cut off or stop others than it was asked about: it is asked anew.
    AskedAgain,
    /// A server is on by now and is to run on: the question is gone, and the window
    /// is closed as ever while a server is on.
    RunsOn,
}

/// What stands before an end of the app.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Before {
    /// Nothing: no start is taken and no game begins any more.
    Nothing,
    /// Friends play, and it is asked about them.
    Friends,
    /// A server is on by now, which is to run on.
    Server,
}

/// Something the user has to answer, one at a time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Question {
    /// These servers take too long to stop. Yes ends them.
    Overdue(Vec<Stuck>),
    /// Yes starts the server in spite of too little memory.
    LowMemory { id: String, notices: Vec<Notice> },
    /// Yes agrees to the Minecraft EULA for this server and starts it. Only
    /// the user can say it.
    Eula {
        id: String,
        /// Too little memory was accepted for this start.
        ignore_low_memory: bool,
    },
    /// Yes cancels the downloads and quits.
    CancelDownloads,
    /// So many friends play, whom the end of the app cuts off. Yes ends it.
    Friends(usize),
    /// A new invite link cuts off who came by the one before. Yes makes it.
    NewLink,
    /// Servers of an earlier run that still run. Yes ends them.
    Orphans(Vec<Orphan>),
    /// The window was made small instead of closed, because there is no icon
    /// to come back with. There is nothing to say yes to.
    Minimized,
    /// Something that did not work. There is nothing to say yes to.
    Failed { title: String, notices: Vec<Notice> },
    /// An automatic backup, to be made for `cause`, takes rights for a folder.
    /// Yes asks Windows for them and makes it.
    BackupNeedsRights {
        id: String,
        cause: Cause,
        title: String,
        notices: Vec<Notice>,
    },
    /// Others have ports that the server opens. Yes starts it all the same.
    PortsHeld { id: String, held: Vec<PortHeld> },
    /// A start found that friends have an address that is not `home`, the one
    /// of the home now: one window for all servers this concerns. Yes copies
    /// the address to give them, where it is the same for all of them.
    AddressMoved {
        home: Ipv4Addr,
        servers: Vec<MovedServer>,
    },
    /// A server did not start after its contents were to change. Yes does what
    /// `way` says.
    NotStarted {
        id: String,
        title: String,
        notices: Vec<Notice>,
        way: Instead,
    },
    /// Changes of the contents of a server wait, and its files are about to be
    /// exchanged, as `label` says. Yes says that they may go with those. Whoever
    /// asked waits for the answer under `number`.
    ContentGoes {
        number: u64,
        id: String,
        /// How many, or 0 where only the core knows of it.
        count: usize,
        label: &'static str,
    },
}

/// What the app is up to beside running.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Intent {
    Run,
    /// The window was closed with only downloads under way.
    QuitAfterDownloads,
    /// The user asked for the end: waiting for the servers to stop.
    Quit,
}

type SettingsChange = Box<dyn FnOnce(&mut AppSettings)>;

pub struct AppModel {
    backend: Rc<dyn Backend>,
    desktop: Rc<dyn Desktop>,
    /// What the desktop last took of keeping the PC awake.
    awake: bool,
    /// Asks it again after what it did not take.
    awake_again: Option<Task<()>>,
    servers: Vec<ServerItem>,
    /// Whether the list has been read.
    loaded: bool,
    /// How many times the list was asked for: only the latest answer counts.
    lists_asked: u64,
    /// Reads the list again where a drive did not answer.
    lists_again: Option<Task<()>>,
    selected: Option<String>,
    page: Page,
    /// `None` until they are read.
    settings: Option<AppSettings>,
    /// The settings as they were last read or written: what a write is made
    /// onto, and what one that fails leaves shown.
    written_settings: Option<AppSettings>,
    /// How often the settings of a server's Java were asked for.
    run_settings: u64,
    /// What `--demo settings-*` has still to show on the settings page.
    settings_demo: Option<SettingsDemo>,
    /// What was chosen before the settings were read.
    changes: Vec<SettingsChange>,
    folded: Option<bool>,
    jobs: Vec<JobView>,
    /// Finished downloads that were looked at.
    seen: HashSet<u64>,
    /// Failed downloads that have a new try.
    retried: HashSet<u64>,
    /// Starts and restarts under way, by server.
    starting: HashMap<String, usize>,
    /// How often [끄기] was pressed of each server: what waits to be started
    /// goes by it.
    stops_pressed: HashMap<String, Rc<Cell<u64>>>,
    /// Of which servers [끄기] or [다시 시작] is looked up or asked about.
    pub(crate) asking: Rc<RefCell<HashSet<String>>>,
    /// Overdue stops the user chose to wait for, by when they began.
    waiting: HashMap<String, SystemTime>,
    /// What waits for an answer, each with the number it is answered by.
    questions: VecDeque<(u64, Question)>,
    /// The number of the latest question.
    numbered: u64,
    /// The questions about the end of the app, by their numbers.
    ends: HashMap<u64, EndAsked>,
    intent: Intent,
    /// Windows shuts down or the user signs out, beside whatever the user
    /// intends, which is still meant if Windows calls it off.
    session: bool,
    /// The downloads that the close of the window waits for.
    awaited: Vec<u64>,
    /// Whether it was said that the window was only made small.
    said_minimized: bool,
    /// The changes of the settings that are not written yet, oldest first: how
    /// they were before and after each.
    unsaved: VecDeque<(AppSettings, AppSettings)>,
    /// Whether the end of the app is decided.
    quit_asked: bool,
    /// The wait for the last settings, and whether it was given up.
    flush: Option<Task<()>>,
    flush_over: bool,
    /// Whether Windows was told to end the app.
    left: bool,
    window: Option<AnyWindowHandle>,
    /// What the chosen server uses, while a window shows a page of it.
    overview: Option<Readings>,
    /// The server whose console is held, and what follows it while a window
    /// shows it.
    console: Option<(String, Option<Task<()>>)>,
    /// Watches running servers shown on the home page.
    home_overviews: HashMap<String, Task<()>>,
    /// Whether the window was closed to the notification area.
    hidden: bool,
    /// The window is there but no part of it is shown.
    minimized: bool,
    saving: Option<Task<()>>,
    /// What was chosen on the page for adding a server.
    add: Entity<AddForm>,
    /// What was chosen there for a server that is to be made of a modpack.
    pack_form: Entity<PackForm>,
    packs: packs::PackState,
    /// The job that page shows instead of its form.
    watching: Option<u64>,
    /// The finished jobs whose server a list read since has, or never will.
    arrived: HashSet<u64>,
    /// The jobs that copy a server, and which one each reads.
    copies: HashMap<u64, String>,
    /// The list of downloads is to be opened once, for `--demo`.
    downloads_wanted: bool,
    /// How often a part of the app's settings was asked for, and which was the
    /// last.
    part_asked: (u64, Part),
    /// The servers that are being taken off the list or recycled now.
    removing: HashSet<String>,
    /// Where friends join a server, as it was last read.
    address: Option<(String, Result<String, NoAddress>)>,
    /// How many times it was asked for: only the latest answer counts.
    addresses_asked: u64,
    /// The servers whose address is asked for and not answered yet, whatever of it may
    /// still be shown.
    addresses_out: Out<String>,
    /// The list is read for something that may have changed the address or the backups,
    /// and not only again by itself.
    list_doubted: bool,
    /// What is typed into the console of each server. Nowhere but here, so it
    /// goes with the app.
    command_lines: HashMap<String, CommandLine>,
    /// The page in front holds text that is not saved.
    edited: bool,
    /// What waits for that page to have asked the user, by the number of the
    /// question.
    leaving: Option<(u64, Leave)>,
    updates: update::Updates,
    places: places::Places,
    schedules: schedule::ScheduleState,
    backups: backup::BackupState,
    cores: core_change::CoreState,
    layout: layout::LayoutState,
    content: content::ContentState,
    people: people::PeopleState,
    friends: friends::FriendsState,
    reach: reach::ReachState,
    rights: rights::RightsState,
    /// The downloads that failed for lack of rights and were tried again once
    /// those were given: they are on no list.
    mended: HashSet<u64>,
    /// How many servers have ended and may still be backed up for that, as far
    /// as the backend has said.
    settling: usize,
    /// Whether it was said that the app stays for the schedules.
    said_stays: bool,
    /// Whoever changes the files of a server keeps a copy of this meanwhile.
    at_work: Rc<()>,
}

impl AppModel {
    /// Cleans up after an earlier run, looks for servers it left, reads the
    /// lists, and follows the servers and downloads from then on. The window
    /// does not wait for any of it.
    pub fn launch(
        backend: Rc<dyn Backend>,
        desktop: Rc<dyn Desktop>,
        cx: &mut App,
    ) -> Entity<AppModel> {
        cx.new(|cx| {
            let add = cx.new(|cx| AddForm::new(backend.clone(), cx));
            cx.subscribe(
                &add,
                |model: &mut AppModel, _, listed: &FolderListed, cx| {
                    model.folder_listed(&listed.id, listed.show, cx);
                },
            )
            .detach();
            let pack_form = Self::new_pack_form(backend.clone(), cx);
            let mut model = AppModel {
                backend,
                desktop,
                awake: false,
                awake_again: None,
                servers: Vec::new(),
                loaded: false,
                lists_asked: 0,
                lists_again: None,
                selected: None,
                page: Page::default(),
                settings: None,
                written_settings: None,
                run_settings: 0,
                settings_demo: None,
                changes: Vec::new(),
                folded: None,
                jobs: Vec::new(),
                seen: HashSet::new(),
                retried: HashSet::new(),
                starting: HashMap::new(),
                stops_pressed: HashMap::new(),
                asking: Rc::default(),
                waiting: HashMap::new(),
                questions: VecDeque::new(),
                numbered: 0,
                ends: HashMap::new(),
                intent: Intent::Run,
                session: false,
                awaited: Vec::new(),
                said_minimized: false,
                unsaved: VecDeque::new(),
                quit_asked: false,
                flush: None,
                flush_over: false,
                left: false,
                window: None,
                overview: None,
                console: None,
                home_overviews: HashMap::new(),
                hidden: false,
                minimized: false,
                saving: None,
                add,
                pack_form,
                packs: Default::default(),
                watching: None,
                arrived: HashSet::new(),
                copies: HashMap::new(),
                downloads_wanted: false,
                part_asked: (0, Part::default()),
                removing: HashSet::new(),
                address: None,
                addresses_asked: 0,
                addresses_out: Out::default(),
                list_doubted: false,
                command_lines: HashMap::new(),
                edited: false,
                leaving: None,
                updates: update::Updates::default(),
                places: places::Places::default(),
                schedules: schedule::ScheduleState::default(),
                backups: backup::BackupState::default(),
                cores: core_change::CoreState::default(),
                layout: layout::LayoutState::default(),
                content: content::ContentState::default(),
                people: people::PeopleState::default(),
                friends: friends::FriendsState::default(),
                reach: reach::ReachState::default(),
                rights: rights::RightsState::default(),
                mended: HashSet::new(),
                settling: 0,
                said_stays: false,
                at_work: Rc::default(),
            };
            model.start_up(cx);
            model
        })
    }

    fn start_up(&mut self, cx: &mut Context<Self>) {
        self.watch_asked(cx);
        let backend = self.backend.clone();
        cx.spawn(async move |this, cx| {
            backend.clean_leftovers().await;
            let orphans = backend.orphans().await;
            if !orphans.is_empty() {
                let _ = this.update(cx, |model, cx| model.ask(Question::Orphans(orphans), cx));
            }
            backend.refresh_catalog();
        })
        .detach();

        let settings = self.backend.settings();
        cx.spawn(async move |this, cx| {
            let settings = settings.await;
            let _ = this.update(cx, |model, cx| model.apply_settings(settings, cx));
        })
        .detach();

        self.reload(cx);
        self.load_layout(cx);
        self.look_at_places(true, cx);
        self.follow_updates(cx);
        self.follow_schedules(cx);
        self.follow_told(cx);
        self.follow_address_news(cx);
        self.follow_backups(cx);
        self.follow_content(cx);
        self.follow_link(cx);

        let mut jobs = self.backend.jobs();
        let now = jobs.borrow_and_update().clone();
        self.apply_jobs(now, cx);
        cx.spawn(async move |this, cx| {
            while jobs.changed().await.is_ok() {
                let now = jobs.borrow_and_update().clone();
                if this
                    .update(cx, |model, cx| model.apply_jobs(now, cx))
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
    }

    /// Tells why friends cannot come, where a link that was made cannot be read.
    fn follow_link(&mut self, cx: &mut Context<Self>) {
        let trouble = self.backend.link_trouble();
        cx.spawn(async move |this, cx| {
            if let Some(error) = trouble.await {
                let _ = this.update(cx, |model, cx| {
                    model.fail("초대 링크를 읽지 못했습니다", vec![explain(&error)], cx);
                });
            }
        })
        .detach();
    }

    // What the screens read

    pub fn backend(&self) -> &Rc<dyn Backend> {
        &self.backend
    }

    pub fn servers(&self) -> &[ServerItem] {
        &self.servers
    }

    pub fn loaded(&self) -> bool {
        self.loaded
    }

    pub fn page(&self) -> Page {
        self.page
    }

    pub fn selected(&self) -> Option<&ServerItem> {
        let selected = self.selected.as_deref()?;
        self.servers.iter().find(|item| item.id == selected)
    }

    /// The page in front, with the server it is about if it is about one.
    pub(crate) fn page_in_front(&self) -> (Page, Option<String>) {
        let of = self.page.of_a_server().then(|| self.selected.clone());
        (self.page, of.flatten())
    }

    /// The chosen server, if it could be read.
    pub fn current(&self) -> Option<&ServerView> {
        self.selected()?.view()
    }

    pub fn settings(&self) -> Option<&AppSettings> {
        self.settings.as_ref()
    }

    /// How far back the curves reach, by the pace that is chosen.
    pub fn span(&self) -> Duration {
        let pace = self.settings.as_ref().map(|settings| settings.look_pace);
        pace.unwrap_or_default().span()
    }

    pub fn folded(&self) -> bool {
        self.folded
            .unwrap_or_else(|| self.settings.as_ref().is_some_and(|s| s.nav_folded))
    }

    pub fn window(&self) -> Option<AnyWindowHandle> {
        self.window
    }

    /// The question to put on the screen, with the number that
    /// [`AppModel::answer`] takes. No two ever have the same number, also when
    /// they say the same.
    pub fn question(&self) -> Option<(u64, &Question)> {
        let (number, question) = self.questions.front()?;
        // The end of the app is not asked about while a new link is made.
        let at_the_end = matches!(question, Question::Friends(_) | Question::CancelDownloads);
        if at_the_end && self.friends.renewing() {
            return None;
        }
        Some((*number, question))
    }

    /// Whether the end of the app is decided. Nothing more can be ordered then.
    pub fn quitting(&self) -> bool {
        self.quit_asked || self.session || self.intent == Intent::Quit
    }

    /// Whether a download holds up the end of the app.
    pub fn held_by_downloads(&self) -> bool {
        match self.intent {
            // Windows does not wait for downloads; the next start cleans up
            // after them.
            _ if self.session => false,
            Intent::QuitAfterDownloads => self.awaits_downloads(),
            Intent::Run | Intent::Quit => self.active_downloads().next().is_some(),
        }
    }

    /// A state as the screens show it: a server that is being prepared counts
    /// as starting.
    pub fn status(&self, item: &ServerItem) -> Option<RunState> {
        let state = &item.view()?.state;
        // While Windows is asked for a start nothing is being started: the
        // button that was pressed stays where it is, and turns.
        let starts = self.starting.contains_key(&item.id) && !self.asks_start(&item.id);
        Some(if state.is_off() && starts {
            RunState::Starting {
                since: SystemTime::now(),
            }
        } else {
            state.clone()
        })
    }

    /// How many of these servers are on, also outside of this app. `None` while it is
    /// not found out yet whether one of them was left on. One that cannot be read is not.
    pub(crate) fn how_many_on<'a>(
        &self,
        mut servers: impl Iterator<Item = &'a ServerItem>,
    ) -> Option<usize> {
        servers.try_fold(0, |on, item| match self.status(item) {
            Some(RunState::Unknown) => None,
            Some(RunState::Running { .. } | RunState::Left { .. }) => Some(on + 1),
            _ => Some(on),
        })
    }

    pub fn busy_starting(&self, id: &str) -> bool {
        self.starting.contains_key(id)
    }

    /// The servers that this app runs or is about to. The end of the app stops them
    /// and waits for them, unlike one that an earlier run left.
    pub fn live(&self) -> Vec<String> {
        self.servers
            .iter()
            .filter(|item| self.runs(item))
            .map(|item| item.id.clone())
            .collect()
    }

    fn runs(&self, item: &ServerItem) -> bool {
        self.status(item).is_some_and(|state| state.is_ours())
    }

    /// Whether it runs, is about to or may do so, whoever started it.
    fn in_use(&self, item: &ServerItem) -> bool {
        self.status(item).is_some_and(|state| !state.is_off())
    }

    /// A state as the screens show it, by the server's id.
    pub(crate) fn status_of(&self, id: &str) -> Option<RunState> {
        self.status(self.servers.iter().find(|item| item.id == id)?)
    }

    /// Whether the server is being removed. No page of it is shown meanwhile: what
    /// would be typed there would go with it.
    pub fn removing(&self, id: &str) -> bool {
        self.removing.contains(id)
    }

    pub(crate) fn set_removing(&mut self, id: &str, removing: bool, cx: &mut Context<Self>) {
        if removing {
            self.removing.insert(id.to_string());
        } else {
            self.removing.remove(id);
        }
        cx.notify();
    }

    /// The downloads of the list, oldest first.
    pub fn downloads(&self) -> impl Iterator<Item = &JobView> {
        self.jobs
            .iter()
            .filter(|job| !self.retried.contains(&job.id))
    }

    pub fn add_form(&self) -> &Entity<AddForm> {
        &self.add
    }

    /// The job whose progress is the page at hand.
    pub fn watching(&self) -> Option<&JobView> {
        let watched = self.watching.filter(|_| self.page == Page::AddServer)?;
        self.downloads().find(|job| job.id == watched)
    }

    /// The jobs whose server is not in the list yet.
    pub fn making(&self) -> impl Iterator<Item = &JobView> {
        let listed = |server: &String| self.servers.iter().any(|item| item.id == *server);
        self.downloads().filter(move |job| match job.state {
            JobState::Active => true,
            // A list read for another reason may have the server already.
            JobState::Done => {
                job.server_id.as_ref().is_some_and(|server| !listed(server))
                    && !self.arrived.contains(&job.id)
            }
            JobState::Failed(_) | JobState::Cancelled => false,
        })
    }

    /// The server that a finished job made, if there still is one to go to. One that
    /// was made just now may not be listed yet.
    pub fn leads_to(&self, job: &JobView) -> Option<String> {
        job.server_id.clone().filter(|id| self.may_be_there(id))
    }

    /// Whether a server is listed or was made just now.
    fn may_be_there(&self, id: &str) -> bool {
        self.servers.iter().any(|item| item.id == id)
            || self
                .jobs
                .iter()
                .any(|job| job.server_id.as_deref() == Some(id) && !self.arrived.contains(&job.id))
    }

    fn active_jobs(&self) -> usize {
        self.jobs
            .iter()
            .filter(|job| matches!(job.state, JobState::Active))
            .count()
    }

    /// The jobs that the end of the app offers to cancel.
    fn active_downloads(&self) -> impl Iterator<Item = &JobView> {
        self.jobs.iter().filter(|job| {
            matches!(job.state, JobState::Active)
                && self.waited_as(Waited::Download(job.id)).is_none()
        })
    }

    /// The dot on the download button.
    pub fn download_dot(&self) -> Option<Dot> {
        if self
            .downloads()
            .any(|job| matches!(job.state, JobState::Failed(_)))
        {
            Some(Dot::Fail)
        } else {
            self.downloads()
                .any(|job| matches!(job.state, JobState::Done) && !self.seen.contains(&job.id))
                .then_some(Dot::New)
        }
    }

    // What the pages of a server ask for

    /// The address to give to friends for the chosen server. `None` until it
    /// has been read.
    pub fn address(&self) -> Option<&Result<String, NoAddress>> {
        let (of, address) = self.address.as_ref()?;
        (Some(of) == self.selected.as_ref()).then_some(address)
    }

    /// The address, for what was drawn for the server `id`: none once another
    /// server is chosen.
    pub(crate) fn address_of(&self, id: &str) -> Option<&Result<String, NoAddress>> {
        self.address()
            .filter(|_| self.selected.as_deref() == Some(id))
    }

    /// Reads the address of the chosen server again: Windows and the server's
    /// settings are asked, off this thread. Until they have answered it is
    /// unknown, so that no old one is given out. Nothing is asked for a page that
    /// is about no server: going to one that is asks.
    fn read_address(&mut self, cx: &mut Context<Self>) {
        self.forget_address();
        cx.notify();
        if let Some(id) = self.addressed() {
            self.ask_address(id, cx);
        }
    }

    /// Reads it again where nothing says that it is another one: what is known of the
    /// server stays until there is an answer. One whose drive hangs has one question
    /// under way, however often this comes.
    fn read_address_again(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.addressed() else {
            return self.read_address(cx);
        };
        if self.addresses_out.has(&id) {
            return;
        }
        match self.address.as_ref().is_some_and(|(of, _)| *of == id) {
            true => self.ask_address(id, cx),
            false => self.read_address(cx),
        }
    }

    /// What is asked already does not count any more either.
    fn forget_address(&mut self) {
        self.address = None;
        self.addresses_asked += 1;
    }

    /// The server in front, if it can have an address.
    fn addressed(&self) -> Option<String> {
        let item = self.selected().filter(|item| item.view().is_some())?;
        self.page.of_a_server().then(|| item.id.clone())
    }

    fn ask_address(&mut self, id: String, cx: &mut Context<Self>) {
        if !self.addresses_out.begins(id.clone(), true) {
            return;
        }
        self.addresses_asked += 1;
        let asked = self.addresses_asked;
        let address = self.backend.address(&id);
        cx.spawn(async move |this, cx| {
            let address = address.await;
            let _ = this.update(cx, |model, cx| {
                let again = model.addresses_out.is_over(&id);
                if again && model.addressed().as_ref() == Some(&id) {
                    model.ask_address(id, cx);
                } else if asked == model.addresses_asked {
                    model.address = Some((id, address));
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(crate) fn command_line(&self, id: &str) -> Option<&CommandLine> {
        self.command_lines.get(id)
    }

    fn command_line_mut(&mut self, id: &str) -> &mut CommandLine {
        self.command_lines.entry(id.to_string()).or_default()
    }

    pub(crate) fn type_command(&mut self, id: &str, text: String, cx: &mut Context<Self>) {
        self.command_line_mut(id).typed(text);
        cx.notify();
    }

    pub(crate) fn recall_command(&mut self, id: &str, older: bool, cx: &mut Context<Self>) {
        self.command_line_mut(id).recall(older);
        cx.notify();
    }

    /// The field of a server is new.
    pub(crate) fn stop_recall(&mut self, id: &str) {
        self.command_line_mut(id).stop_recall();
    }

    /// Sends what is typed for a server. It stays until the answer is there, and
    /// nothing else is sent to that server meanwhile. Whether it was sent.
    pub(crate) fn send_command(&mut self, id: &str, cx: &mut Context<Self>) -> bool {
        let Some((command, number)) = self.command_line_mut(id).send() else {
            return false;
        };
        // To the run the page shows, which the command was typed for.
        let run = self
            .servers
            .iter()
            .find(|item| item.id == id)
            .and_then(|item| item.view())
            .and_then(|view| view.run);
        let answer = self.backend.send(id, run, &command);
        let of = id.to_string();
        cx.spawn(async move |this, cx| {
            let answer = answer.await;
            // Never the command: a player's password can be in it.
            if let Err(error) = &answer {
                tracing::warn!(server = %of, kind = kind_of(error), "a command was not taken");
            }
            let _ = this.update(cx, |model, cx| {
                let give_back = match &answer {
                    // The process can have exited before its final state is published.
                    Err(Error::NotRunning(_)) => true,
                    // The page may still be showing the run that was just replaced.
                    Err(_) => model.backend.state(&of).borrow().run != run,
                    Ok(()) => false,
                };
                let line = model.command_line_mut(&of);
                match answer {
                    // Why a run that is over refused says nothing of the next one.
                    Err(_) if give_back => line.given_back(),
                    // What was accepted was sent, also if its run is over by now:
                    // left in the field, a `stop` would go to the next one.
                    answer => line.answered(answer.map_err(|error| explain_command(&error))),
                }
                cx.notify();
            });
        })
        .detach();
        let of = id.to_string();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(ANSWER_TAKES_LONG).await;
            let _ = this.update(cx, |model, cx| {
                if model.command_line_mut(&of).still_waits(number) {
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
        true
    }

    /// Opens something of a server's folder, and says so if that does not work.
    pub fn open_place(&mut self, id: &str, place: Place, cx: &mut Context<Self>) {
        let opened = self.backend.open(id, place.clone());
        cx.spawn(async move |this, cx| {
            if let Err(error) = opened.await {
                tracing::warn!(?error, "cannot open a part of a server folder");
                let _ = this.update(cx, |model, cx| {
                    let notice = explain_open(error, &place);
                    model.fail("열지 못했습니다", vec![notice], cx);
                });
            }
        })
        .detach();
    }

    // Text that is not saved

    /// The page in front says whether it holds text that is not saved. While it
    /// does, leaving the page, the window or the app waits for its question.
    /// To be kept as long as files of a server are being changed: the app does not
    /// end by itself meanwhile.
    pub(crate) fn at_work(&self) -> Rc<()> {
        self.at_work.clone()
    }

    pub fn set_edited(&mut self, edited: bool) {
        self.edited = edited;
    }

    /// The number of the question the page in front is to ask.
    pub fn leaving(&self) -> Option<u64> {
        self.leaving.as_ref().map(|(number, _)| *number)
    }

    /// The page has asked. `go`: nothing is lost by leaving it now.
    pub fn answer_leave(
        &mut self,
        asked: u64,
        go: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((_, leave)) = self.leaving.take_if(|(number, _)| *number == asked) else {
            return;
        };
        cx.notify();
        if !go {
            return;
        }
        self.edited = false;
        match leave {
            Leave::Open(page) => self.open(page, cx),
            Leave::Select(id) => self.select(&id, cx),
            // The server can have gone while the user was asked.
            Leave::Show(id) if !self.may_be_there(&id) => {}
            Leave::Show(id) => self.show(&id, cx),
            Leave::Watch(id) => {
                self.watch_job(id, cx);
                // It can have ended while the user was asked.
                self.show_arrived(cx);
            }
            Leave::Close => self.close_requested(window, cx),
            Leave::Quit => self.quit_from_tray(cx),
        }
    }

    /// Whether `leave` has to wait. Of two that wait, the later one counts.
    fn hold_back(&mut self, leave: Leave, cx: &mut Context<Self>) -> bool {
        if !self.edited {
            return false;
        }
        match &mut self.leaving {
            Some((_, held)) => *held = leave,
            None => self.leaving = Some((self.number(), leave)),
        }
        cx.notify();
        true
    }

    // What the user does

    pub fn select(&mut self, id: &str, cx: &mut Context<Self>) {
        let moves = self.selected.as_deref() != Some(id) || !self.page.of_a_server();
        if moves && self.hold_back(Leave::Select(id.to_string()), cx) {
            return;
        }
        if self.selected.as_deref() != Some(id) {
            self.leave_reach();
        }
        self.selected = Some(id.to_string());
        self.watching = None;
        if !self.page.of_a_server() {
            self.page = Page::Overview;
        }
        // One that was just made may not be listed yet. A list read from now
        // on says whether there is such a server.
        if self.selected().is_none() {
            self.reload(cx);
        }
        self.watch_overview(cx);
        self.read_address(cx);
        self.load_selected_schedules(false, cx);
        if self.page == Page::Backup {
            self.load_selected_backups(false, cx);
        }
        self.refresh_asked(cx);
        cx.notify();
    }

    /// Chooses a server and opens its overview, in one step.
    pub fn show(&mut self, id: &str, cx: &mut Context<Self>) {
        let moves = self.selected.as_deref() != Some(id) || self.page != Page::Overview;
        if moves && self.hold_back(Leave::Show(id.to_string()), cx) {
            return;
        }
        self.select(id, cx);
        self.open(Page::Overview, cx);
    }

    /// Opens where the chosen server's Java is set, on the settings page.
    pub fn open_run_settings(&mut self, cx: &mut Context<Self>) {
        self.run_settings += 1;
        self.open(Page::Settings, cx);
    }

    pub fn set_settings_demo(&mut self, demo: SettingsDemo) {
        self.settings_demo = Some(demo);
    }

    pub(crate) fn take_settings_demo(&mut self) -> Option<SettingsDemo> {
        self.settings_demo.take()
    }

    /// How often [`AppModel::open_run_settings`] was asked: the settings page
    /// looks for a number it has not seen.
    pub(crate) fn run_settings_asked(&self) -> u64 {
        self.run_settings
    }

    /// Opens the app's settings as the button of the rail does: where the dot
    /// on it leads, if it has one.
    pub fn press_app_settings(&mut self, cx: &mut Context<Self>) {
        // Pressed on the page itself it is no way in, and moves nothing. Asked
        // for also without a dot: an earlier way in may not have been gone.
        if self.page != Page::AppSettings {
            let part = if self.has_update() {
                Part::About
            } else {
                Part::default()
            };
            self.show_part(part, cx);
        }
        self.open(Page::AppSettings, cx);
    }

    /// Has the app's settings show this part.
    pub fn show_part(&mut self, part: Part, cx: &mut Context<Self>) {
        self.part_asked = (self.part_asked.0 + 1, part);
        cx.notify();
    }

    /// What [`AppModel::show_part`] was asked last, and how often: the page looks
    /// for a number it has not seen.
    pub(crate) fn part_asked(&self) -> (u64, Part) {
        self.part_asked
    }

    pub fn open(&mut self, page: Page, cx: &mut Context<Self>) {
        if page == Page::Friends && !self.launcher_shown() {
            return;
        }
        if page != self.page && self.hold_back(Leave::Open(page), cx) {
            return;
        }
        if page != Page::Connection {
            self.leave_reach();
        }
        // Opened from elsewhere, adding a server begins at a new one. What was
        // typed stays, and a way to another of its tabs chooses that after this.
        if page == Page::AddServer && (self.page != page || self.watching().is_some()) {
            self.add.update(cx, |form, cx| form.set_mode(Mode::New, cx));
            self.pack_form
                .update(cx, |form, cx| form.set_front(false, cx));
        }
        self.page = page;
        self.watching = None;
        self.watch_overview(cx);
        self.read_address(cx);
        if page == Page::Schedule {
            self.load_selected_schedules(false, cx);
        }
        if page == Page::Backup {
            self.load_selected_schedules(false, cx);
            self.load_selected_backups(false, cx);
        }
        if page == Page::Users {
            self.refresh_asked(cx);
        }
        cx.notify();
    }

    /// Shows how a server that is being made is getting on.
    pub fn watch_job(&mut self, id: u64, cx: &mut Context<Self>) {
        if self.page != Page::AddServer && self.hold_back(Leave::Watch(id), cx) {
            return;
        }
        self.page = Page::AddServer;
        self.watching = Some(id);
        self.watch_overview(cx);
        cx.notify();
    }

    /// A folder was listed again. It is shown if the user is still there.
    fn folder_listed(&mut self, id: &str, show: bool, cx: &mut Context<Self>) {
        self.reload(cx);
        // "모드팩" in front leaves the form of the folder as it was.
        let there = self.page == Page::AddServer && !self.pack_form.read(cx).is_front();
        if show && there && self.watching.is_none() {
            self.select(id, cx);
        }
    }

    pub fn toggle_fold(&mut self, cx: &mut Context<Self>) {
        let folded = !self.folded();
        self.folded = Some(folded);
        self.change_settings(move |settings| settings.nav_folded = folded, cx);
        cx.notify();
    }

    /// Changes the app's settings and saves them.
    pub fn change_settings(
        &mut self,
        change: impl FnOnce(&mut AppSettings) + 'static,
        cx: &mut Context<Self>,
    ) {
        match &mut self.settings {
            Some(settings) => {
                let before = settings.clone();
                change(settings);
                let after = settings.clone();
                self.save_settings(before, after, cx);
                self.keep_awake(cx);
                cx.notify();
            }
            None => self.changes.push(Box::new(change)),
        }
    }

    pub fn start(&mut self, id: &str, ignore_low_memory: bool, cx: &mut Context<Self>) {
        if self.quitting() {
            return;
        }
        tracing::info!(server = %id, ignore_low_memory, "start asked");
        let (backend, of) = (self.backend.clone(), id.to_string());
        let start = move || backend.start(&of, ignore_low_memory);
        let wanted = Wanted::Start(id.to_string());
        self.follow_start(id, ignore_low_memory, wanted, start(), start, cx);
    }

    pub fn restart(&mut self, id: &str, cx: &mut Context<Self>) {
        if self.quitting() {
            return;
        }
        tracing::info!(server = %id, "restart asked");
        let (backend, of) = (self.backend.clone(), id.to_string());
        let run = backend.state(id).borrow().run;
        let restart = move || backend.restart(&of, run);
        let wanted = Wanted::Restart(id.to_string());
        self.follow_start(id, false, wanted, restart(), restart, cx);
    }

    pub fn stop(&mut self, id: &str, cx: &mut Context<Self>) {
        tracing::info!(server = %id, "stop asked");
        let stops = self.stops_pressed.entry(id.to_string()).or_default();
        stops.set(stops.get() + 1);
        // Of a start that still looks at the ports there is nothing to stop yet.
        self.end_look(id, cx);
        let stopped = self.backend.stop(id);
        self.report(stopped, "서버를 끄지 못했습니다", cx);
    }

    /// Asks again what is to become of a server that an earlier run of the app left
    /// running. Nothing if it has ended by now.
    pub fn ask_left(&mut self, id: &str, cx: &mut Context<Self>) {
        let (left, id) = (self.backend.orphans(), id.to_string());
        cx.spawn(async move |this, cx| {
            let mut left = left.await;
            left.retain(|orphan| orphan.server_id == id);
            let _ = this.update(cx, |model, cx| {
                if !left.is_empty() && !model.quitting() {
                    model.ask(Question::Orphans(left), cx);
                }
            });
        })
        .detach();
    }

    pub fn cancel_job(&mut self, id: u64, _: &mut Context<Self>) {
        self.backend.cancel_job(id);
    }

    pub fn retry_job(&mut self, id: u64, cx: &mut Context<Self>) {
        // Once: the failed job stays retryable in the core.
        if self.quitting() || self.retried.contains(&id) {
            return;
        }
        match self.rights_of_job(id) {
            Some((folder, what)) => self.retry_for_rights(id, folder, what, cx),
            None => {
                self.try_again(id, cx);
            }
        }
    }

    /// The folder for which a job failed, if it failed for lack of rights.
    fn rights_of_job(&self, id: u64) -> Option<(PathBuf, Use)> {
        let job = self.jobs.iter().find(|job| job.id == id)?;
        match &job.state {
            JobState::Failed(error) => match &**error {
                Error::NeedsRights { folder, what } => Some((folder.clone(), *what)),
                _ => None,
            },
            _ => None,
        }
    }

    /// Asks for the rights a job failed for, and tries it once more. The one
    /// that failed for them goes from the list.
    fn retry_for_rights(&mut self, id: u64, folder: PathBuf, what: Use, cx: &mut Context<Self>) {
        let then = move |model: &mut AppModel, checked, _, cx: &mut Context<AppModel>| match checked
        {
            Ok(()) if model.try_again(id, cx) => {
                model.mended.insert(id);
                model.jobs.retain(|job| job.id != id);
            }
            Ok(()) => {}
            Err(notice) => model.fail("다시 시도하지 못했습니다", vec![notice], cx),
        };
        let still = |_: &AppModel, _: &App| true;
        let pressed = (Wanted::Retry(id), &id as &dyn std::fmt::Debug);
        self.once_writable(pressed, Some(folder), what, still, then, cx);
    }

    /// Whether there is a new try of a failed job now.
    fn try_again(&mut self, id: u64, cx: &mut Context<Self>) -> bool {
        if self.retried.contains(&id) {
            return false;
        }
        let Some(again) = self.backend.retry_job(id) else {
            return false;
        };
        self.retried.insert(id);
        self.copy_tried_again(id, again);
        self.add.update(cx, |form, _| form.retried(id, again));
        self.pack_form.update(cx, |form, _| form.retried(id, again));
        if self.watching == Some(id) {
            self.watching = Some(again);
        }
        cx.notify();
        true
    }

    pub fn clear_finished_jobs(&mut self, _: &mut Context<Self>) {
        self.backend.clear_finished_jobs();
    }

    /// The list of downloads is in front of the user.
    pub fn downloads_opened(&mut self, cx: &mut Context<Self>) {
        let done: Vec<u64> = self
            .jobs
            .iter()
            .filter(|job| matches!(job.state, JobState::Done))
            .map(|job| job.id)
            .collect();
        self.seen.extend(done);
        cx.notify();
    }

    /// The user answered the question of this number: `yes` for its button
    /// that does something. An answer to one that is gone does nothing.
    pub fn answer(&mut self, asked: u64, yes: bool, cx: &mut Context<Self>) {
        let Some(at) = self
            .questions
            .iter()
            .position(|(number, _)| *number == asked)
        else {
            return;
        };
        let Some((_, question)) = self.questions.remove(at) else {
            return;
        };
        self.ends.remove(&asked);
        match question {
            Question::Overdue(stuck) => {
                for Stuck { id, since, .. } in stuck {
                    if yes {
                        tracing::warn!(server = %id, "the user ends a server by force");
                        self.kill(id, since, cx);
                    } else {
                        self.wait_longer(id, cx);
                    }
                }
            }
            Question::LowMemory { id, .. } => {
                if yes {
                    self.start(&id, true, cx);
                }
            }
            Question::Eula {
                id,
                ignore_low_memory,
            } => {
                if yes {
                    self.start_agreeing(&id, ignore_low_memory, cx);
                }
            }
            Question::CancelDownloads => {
                if yes {
                    self.begin_quit(true, cx);
                }
            }
            Question::Orphans(orphans) => {
                if yes {
                    for orphan in &orphans {
                        tracing::warn!(server = %orphan.server_id, "the user ends a left server");
                        let killed = self.backend.kill_orphan(orphan);
                        self.report(killed, "남은 서버를 끄지 못했습니다", cx);
                    }
                }
            }
            Question::Friends(_) => {
                if yes {
                    self.end_as_asked(cx);
                }
            }
            Question::NewLink => {
                if yes {
                    self.renew_link(cx);
                }
            }
            Question::Minimized | Question::Failed { .. } => {}
            Question::BackupNeedsRights {
                id, cause, notices, ..
            } => {
                if yes {
                    self.back_up_allowed(&id, cause, notices, cx);
                }
            }
            Question::ContentGoes { number, .. } => self.answer_goes(number, yes),
            Question::PortsHeld { id, .. } => {
                // A schedule can have started it while this was asked.
                if yes && self.status_of(&id).is_some_and(|state| state.is_off()) {
                    self.start(&id, false, cx);
                }
            }
            Question::AddressMoved { servers, .. } => {
                if let Some(address) = one_address(&servers).filter(|_| yes) {
                    cx.write_to_clipboard(ClipboardItem::new_string(address.to_string()));
                }
            }
            Question::NotStarted { id, way, .. } => {
                if yes {
                    match way {
                        Instead::WithoutChanges => self.start_without_changes(&id, cx),
                        Instead::TakeBack(change) => self.take_back_change(&id, change, cx),
                    }
                }
            }
        }
        cx.notify();
    }

    // Closing and quitting

    /// The close button of the window, or Alt+F4.
    pub fn close_requested(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.quitting() || self.hold_back(Leave::Close, cx) {
            return;
        }
        let settings = self.settings.as_ref();
        let behavior = settings.map(|s| s.close).unwrap_or_default();
        let told = settings.is_some_and(|s| s.tray_notice_shown);
        let mut running = self.live().len();
        let keeps = self.backend.schedules_keep_app();
        let downloads = self.active_downloads().count();
        let mut action = on_close(behavior, running, downloads, told, keeps);
        // A press that is on its way keeps the app as a download does, also one
        // the app waits for anyway: what the close does is done once its result
        // is there.
        if self.presses_on_their_way() {
            let ends = match action {
                CloseAction::Quit | CloseAction::StopThenQuit => true,
                CloseAction::AskCancelDownloads => downloads == 0,
                CloseAction::HideToTray { .. } => false,
            };
            // Also one that ends the app once the downloads are through.
            let hides = matches!(action, CloseAction::HideToTray { .. });
            if ends || hides && running == 0 && !keeps {
                self.forget_pack_looks();
                self.backend.end_waits(true);
            }
            if ends {
                action = CloseAction::HideToTray { notify: false };
            }
            if matches!(action, CloseAction::HideToTray { .. }) {
                self.close_waits();
            }
        }
        if matches!(action, CloseAction::Quit | CloseAction::StopThenQuit) {
            match self.before_end(behavior == CloseBehavior::Background, cx) {
                Before::Nothing => {}
                Before::Friends => {
                    cx.notify();
                    return;
                }
                Before::Server => {
                    running = self.on_now().len();
                    action = CloseAction::HideToTray { notify: !told };
                }
            }
        }
        match action {
            CloseAction::HideToTray { notify } => {
                self.intent = if running == 0 && !keeps {
                    self.awaited = self.active_downloads().map(|job| job.id).collect();
                    Intent::QuitAfterDownloads
                } else {
                    Intent::Run
                };
                if !self.desktop.has_tray() {
                    // A window that is gone could not be brought back.
                    self.desktop.minimize(window);
                    if running > 0 && !self.said_minimized {
                        self.said_minimized = true;
                        self.ask(Question::Minimized, cx);
                    }
                } else {
                    self.questions
                        .retain(|(_, question)| *question != Question::Minimized);
                    window.remove_window();
                    self.window = None;
                    self.forget_pack_refused();
                    self.forget_goes();
                    // The next window begins as a new way in does.
                    self.part_asked = Default::default();
                    self.overview = None;
                    self.home_overviews.clear();
                    self.hidden = true;
                    // The next window is not the minimized one.
                    self.minimized = false;
                    self.tell_what_is_seen();
                    self.watch_console(cx);
                    self.tick_asked(cx);
                    if notify {
                        self.desktop.notify(Notification::StillRunning);
                        self.change_settings(|s| s.tray_notice_shown = true, cx);
                    } else if running == 0 && keeps && !self.said_stays {
                        self.said_stays = true;
                        self.desktop.notify(Notification::StaysForSchedules);
                    }
                }
            }
            CloseAction::StopThenQuit => self.begin_quit(false, cx),
            CloseAction::AskCancelDownloads => self.ask(Question::CancelDownloads, cx),
            CloseAction::Quit => {
                self.intent = Intent::Quit;
                self.quit(cx);
            }
        }
        cx.notify();
    }

    /// What the close of the window does, once the presses that it waited for
    /// are through. `closed_at`: the number among the questions then.
    fn close_again(&mut self, closed_at: u64, cx: &mut Context<Self>) {
        if self.quitting() {
            return;
        }
        // Nothing is decided by what was awaited before the works were through.
        self.intent = Intent::Run;
        self.backend.end_waits(false);
        // A work may have become a job that the screen has not heard of yet.
        let jobs = self.backend.jobs().borrow().clone();
        self.apply_jobs(jobs, cx);
        let settings = self.settings.as_ref();
        let behavior = settings.map(|s| s.close).unwrap_or_default();
        let mut running = self.live().len();
        let keeps = self.backend.schedules_keep_app();
        let awaited: Vec<u64> = self.active_downloads().map(|job| job.id).collect();
        let mut action = on_close(behavior, running, awaited.len(), true, keeps);
        // What came of a press is kept as a notice: the app stays for it to be
        // seen, and nothing is stopped or ended under it.
        let came = self.questions.iter().any(|(number, question)| {
            let told = matches!(
                question,
                Question::Failed { .. } | Question::BackupNeedsRights { .. }
            );
            told && *number > closed_at
        });
        if came && action != CloseAction::AskCancelDownloads {
            // Servers that were to be stopped go on: that is seen at once.
            if !self.desktop.has_tray() || action == CloseAction::StopThenQuit {
                self.show_window(cx);
            }
            cx.notify();
            return;
        }
        if matches!(action, CloseAction::Quit | CloseAction::StopThenQuit) {
            match self.before_end(behavior == CloseBehavior::Background, cx) {
                Before::Nothing => {}
                Before::Friends => {
                    self.show_window(cx);
                    return;
                }
                Before::Server => {
                    running = self.on_now().len();
                    action = CloseAction::HideToTray { notify: false };
                }
            }
        }
        match action {
            CloseAction::Quit => {
                self.intent = Intent::Quit;
                self.quit(cx);
            }
            CloseAction::StopThenQuit => self.begin_quit(false, cx),
            CloseAction::AskCancelDownloads => {
                self.show_window(cx);
                self.ask(Question::CancelDownloads, cx);
            }
            CloseAction::HideToTray { .. } if running == 0 && !keeps => {
                self.awaited = awaited;
                self.intent = Intent::QuitAfterDownloads;
                self.check_quit(cx);
            }
            CloseAction::HideToTray { .. } => self.intent = Intent::Run,
        }
        cx.notify();
    }

    /// "완전히 끝내기" of the notification area.
    pub fn quit_from_tray(&mut self, cx: &mut Context<Self>) {
        if self.quitting() || self.hold_back(Leave::Quit, cx) {
            self.show_window(cx);
        } else if self.active_downloads().next().is_some() {
            self.show_window(cx);
            self.ask(Question::CancelDownloads, cx);
        } else if self.before_end(false, cx) != Before::Nothing {
            self.show_window(cx);
        } else {
            self.end_as_asked(cx);
        }
    }

    /// Asks before the app ends while anyone plays whom that cuts off. If nobody does,
    /// the end is to come at once: no friend gets into a game through the app any more
    /// and no start is taken. A launcher that is only open goes on by itself later.
    /// `runs_on`: the end is one that is to stop no server.
    fn before_end(&mut self, runs_on: bool, cx: &mut Context<Self>) -> Before {
        let mut before = Before::Nothing;
        let mut friends = 0;
        let mut in_the_way = || {
            friends = self.backend.cut_off_by_end().len();
            if runs_on && !self.on_now().is_empty() {
                before = Before::Server;
            } else if friends > 0 {
                before = Before::Friends;
            }
            before != Before::Nothing
        };
        self.backend.end_starts_unless(&mut in_the_way);
        if before == Before::Friends {
            let asked = |(_, question): &&(u64, Question)| matches!(question, Question::Friends(_));
            match self.questions.iter().find(asked) {
                // Who asks for more than before means that.
                Some((number, _)) => {
                    if let Some(end) = self.ends.get_mut(number) {
                        end.runs_on &= runs_on;
                    }
                }
                None => {
                    self.ask(Question::Friends(friends), cx);
                    let asked = self.questions.iter().rev().find(asked);
                    if let Some(end) = asked.and_then(|(number, _)| self.ends.get_mut(number)) {
                        end.runs_on = runs_on;
                    }
                }
            }
        }
        before
    }

    /// Ends the app as the user asked for it, the servers first.
    fn end_as_asked(&mut self, cx: &mut Context<Self>) {
        if self.live().is_empty() && self.active_downloads().next().is_none() {
            self.intent = Intent::Quit;
            self.quit(cx);
        } else {
            self.begin_quit(false, cx);
        }
    }

    /// Windows shuts down or the user signs out. The one stop of all servers
    /// for that has begun; this shows how it goes.
    pub fn session_ending(&mut self, cx: &mut Context<Self>) {
        if self.live().is_empty() {
            return;
        }
        tracing::info!("Windows ends the session: the servers are told to stop");
        self.session = true;
        self.show_window(cx);
        cx.notify();
    }

    /// The shutdown was called off.
    pub fn session_cancelled(&mut self, cx: &mut Context<Self>) {
        if std::mem::take(&mut self.session) {
            // An end that only Windows wanted is off with it.
            if self.intent != Intent::Quit && !self.left {
                self.quit_asked = false;
                self.backend.take_starts(true);
                self.flush = None;
                self.flush_over = false;
            }
            self.check_quit(cx);
            cx.notify();
        }
    }

    /// The window is in front of the user again, so it is no longer closed.
    pub fn window_returned(&mut self, _: &mut Context<Self>) {
        self.close_is_off();
        if self.intent == Intent::QuitAfterDownloads && !self.quit_asked {
            self.intent = Intent::Run;
        }
    }

    /// The window is minimized, or is seen again.
    pub(crate) fn window_minimized(&mut self, minimized: bool, cx: &mut Context<Self>) {
        let other = self.minimized != minimized;
        self.minimized = minimized;
        self.watch_overview(cx);
        // A page that reads something from time to time goes by this.
        if other {
            cx.notify();
        }
    }

    /// Whether a window shows the app: it is neither minimized nor in the
    /// notification area. One behind another window counts as seen.
    pub fn window_seen(&self) -> bool {
        !self.hidden && !self.minimized
    }

    /// The user opens the app again, by its icon or a second start. One whose
    /// window was closed begins at home as a start does, but for what they were
    /// writing and for what is still to be asked or seen through.
    pub fn open_again(&mut self, cx: &mut Context<Self>) {
        let waits = !self.questions.is_empty() || self.quitting();
        if self.window.is_none() && !waits && !self.writes(cx) {
            self.open(Page::Home, cx);
        }
        self.show_window(cx);
    }

    /// Whether the page in front has something begun that the model keeps: a server
    /// that is to be added, or a command.
    fn writes(&self, cx: &App) -> bool {
        match self.page {
            Page::AddServer => {
                let is_form = self.watching.is_none();
                is_form && (self.add.read(cx).is_begun() || self.pack_form.read(cx).is_begun())
            }
            Page::Overview => {
                let line = self.selected.as_ref().and_then(|id| self.command_line(id));
                line.is_some_and(|line| !line.text().is_empty())
            }
            _ => false,
        }
    }

    /// Opens the window, or brings it forward, at the page it is on.
    pub fn show_window(&mut self, cx: &mut Context<Self>) {
        self.close_is_off();
        if self.intent == Intent::QuitAfterDownloads && !self.quit_asked {
            self.intent = Intent::Run;
        }
        if std::mem::take(&mut self.hidden) {
            self.watch_overview(cx);
        }
        let reopen = self.window.is_none();
        if reopen {
            // What was read before the window closed is not to be given out.
            self.forget_address();
            // A folder can have been moved back, or one added elsewhere.
            self.reload(cx);
        }
        let model = cx.entity();
        cx.defer(move |cx| open_main_window(&model, cx));
    }

    /// How many are on a server, if what the model has of it is of the run it
    /// has now and of now: its page takes the readings and the first have come.
    /// `None` is not nobody.
    pub(crate) fn players_known(&self, id: &str) -> Option<u32> {
        let readings = self.overview.as_ref().filter(|of| of.id == id)?;
        let view = self.servers.iter().find(|item| item.id == id)?.view()?;
        let is_now = readings.taken && readings.source.is_some() && view.told.run == view.run;
        is_now.then_some(view.overview.players.online)
    }

    fn begin_quit(&mut self, cancel_jobs: bool, cx: &mut Context<Self>) {
        self.intent = Intent::Quit;
        self.backend.take_starts(false);
        self.keep_overdue_only();
        if cancel_jobs {
            for job in self.active_downloads() {
                self.backend.cancel_job(job.id);
            }
        }
        self.stop_live(cx);
        self.show_window(cx);
        self.check_quit(cx);
        cx.notify();
    }

    /// What could still order something is not asked any more.
    fn keep_overdue_only(&mut self) {
        self.questions
            .retain(|(_, question)| matches!(question, Question::Overdue(_)));
        self.forget_goes();
    }

    fn stop_live(&mut self, cx: &mut Context<Self>) {
        for id in self.live() {
            self.stop(&id, cx);
        }
    }

    /// Decides the end of the app, which comes once nothing is in its way.
    fn quit(&mut self, cx: &mut Context<Self>) {
        if !self.quit_asked {
            self.quit_asked = true;
            self.backend.take_starts(false);
            self.keep_overdue_only();
            // What was chosen last is written first, but the end does not wait
            // for a disk that hangs.
            if !self.written() {
                self.flush = Some(cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(FLUSH_LIMIT).await;
                    let _ = this.update(cx, |model, cx| {
                        model.flush_over = true;
                        model.leave(cx);
                    });
                }));
            }
            cx.notify();
        }
        self.leave(cx);
    }

    /// Whether all that the user changed of the settings, the schedules, the
    /// order of the servers and what friends get is on the disk.
    fn written(&self) -> bool {
        self.unsaved.is_empty()
            && self.changes.is_empty()
            && self.layout.pending.is_empty()
            && !self.schedules_unsaved()
            && self.friends.settled()
    }

    /// Ends the app, once that is decided, unless something has come up since
    /// that has to be waited for.
    fn leave(&mut self, cx: &mut Context<Self>) {
        let writing = !self.written() && !self.flush_over;
        if !self.quit_asked || self.left || writing || self.in_the_way() {
            return;
        }
        self.left = true;
        self.desktop.quit(cx);
    }

    fn in_the_way(&self) -> bool {
        self.any_runs()
            || !self.live().is_empty()
            || self.held_by_downloads()
            || self.held_by_backups()
            || self.held_by_work().is_some()
    }

    /// Whether a server runs by what the backend says at this moment, which the
    /// screen may not have heard yet: it is stopped as soon as it has.
    pub fn any_runs(&self) -> bool {
        let runs = |id: &str| self.backend.state(id).borrow().state.is_ours();
        self.servers.iter().any(|item| runs(&item.id))
    }

    /// Whether a backup holds up the end of the app: one that goes on or was
    /// asked for, or one that a server that was told to stop may still get. The
    /// backend is asked itself: what the screen has of it can be behind.
    pub fn held_by_backups(&self) -> bool {
        // Windows does not wait for it. What is cut off is made up for or taken
        // back at the next start.
        let held = self.settling > 0 || self.backing_up() || self.backups_in_hand();
        !self.session && held
    }

    /// A server has ended. Until the backend has seen to that, which may be by
    /// backing it up, the app does not end.
    fn settle(&mut self, id: &str, cx: &mut Context<Self>) {
        let settled = self.backend.settled(id);
        self.settling += 1;
        cx.spawn(async move |this, cx| {
            settled.await;
            let _ = this.update(cx, |model, cx| {
                model.settling -= 1;
                model.check_quit(cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// Whether there is no window because the app is in the notification area.
    pub fn is_hidden(&self) -> bool {
        self.hidden
    }

    /// The app was started without a window, in the notification area.
    pub fn started_hidden(&mut self, cx: &mut Context<Self>) {
        self.hidden = true;
        self.overview = None;
        self.home_overviews.clear();
        self.watch_console(cx);
    }

    /// Whether a download the close of the window waits for goes on.
    fn awaits_downloads(&self) -> bool {
        self.jobs
            .iter()
            .any(|job| self.awaited.contains(&job.id) && matches!(job.state, JobState::Active))
    }

    /// Ends the app if it waits for nothing any more.
    fn check_quit(&mut self, cx: &mut Context<Self>) {
        if self.quit_asked {
            self.leave(cx);
            return;
        }
        if self.session && self.live().is_empty() {
            self.quit(cx);
            return;
        }
        match self.intent {
            Intent::Run => {}
            Intent::QuitAfterDownloads => {
                let works = self.presses_on_their_way();
                if works || self.awaits_downloads() || !self.live().is_empty() {
                    return;
                }
                // One that failed before the window was closed is not news.
                let mut failed: Vec<Notice> = Vec::new();
                for job in self.downloads() {
                    if let JobState::Failed(error) = &job.state
                        && self.awaited.contains(&job.id)
                    {
                        let notice = self.job_failure(job.id, error);
                        if !failed.contains(&notice) {
                            failed.push(notice);
                        }
                    }
                }
                if failed.is_empty() {
                    match self.before_end(true, cx) {
                        Before::Nothing => self.quit(cx),
                        Before::Friends => {
                            self.intent = Intent::Run;
                            self.show_window(cx);
                        }
                        // The app stays for it, as it does for one that is on.
                        Before::Server => {}
                    }
                    return;
                }
                self.intent = Intent::Run;
                if self.desktop.has_tray() {
                    self.desktop.notify(Notification::DownloadFailed);
                } else {
                    // The window was only made small: it is brought back.
                    self.fail("받지 못한 것이 있습니다", failed, cx);
                    self.show_window(cx);
                }
            }
            Intent::Quit => {
                if self.live().is_empty() && self.active_downloads().next().is_none() {
                    self.quit(cx);
                }
            }
        }
    }

    // What comes from the core

    fn apply_settings(&mut self, mut settings: AppSettings, cx: &mut Context<Self>) {
        self.written_settings = Some(settings.clone());
        if !self.changes.is_empty() {
            let before = settings.clone();
            for change in self.changes.drain(..) {
                change(&mut settings);
            }
            self.save_settings(before, settings.clone(), cx);
        }
        self.folded = None;
        self.settings = Some(settings);
        self.keep_awake(cx);
        // The end of the app may have waited for this.
        if self.quit_asked && self.written() {
            self.leave(cx);
        }
        cx.notify();
    }

    /// Writes what differs between `before` and `after`, onto what was written
    /// last: a change whose write failed is not carried into the next one.
    fn save_settings(&mut self, before: AppSettings, after: AppSettings, cx: &mut Context<Self>) {
        let ahead = self.saving.take();
        let backend = self.backend.clone();
        self.unsaved.push_back((before, after));
        self.saving = Some(cx.spawn(async move |this, cx| {
            // One after the other, so that the last one stays.
            if let Some(ahead) = ahead {
                ahead.await;
            }
            let Ok(Some(settings)) = this.read_with(cx, |model, _| {
                let (before, after) = model.unsaved.front()?;
                let mut settings = model.written_settings.clone()?;
                carry(&mut settings, before, after);
                Some(settings)
            }) else {
                return;
            };
            let saved = backend.save_settings(settings.clone()).await;
            let _ = this.update(cx, |model, cx| {
                model.unsaved.pop_front();
                match saved {
                    Ok(()) => model.written_settings = Some(settings),
                    Err(error) => {
                        tracing::warn!(kind = kind_of(&error), "cannot save the settings");
                        // What the screens show: what is kept, with the changes
                        // that are still to be written.
                        if let Some(written) = &model.written_settings {
                            let mut shown = written.clone();
                            for (before, after) in &model.unsaved {
                                carry(&mut shown, before, after);
                            }
                            model.settings = Some(shown);
                            model.keep_awake(cx);
                        }
                        model.fail("설정을 저장하지 못했습니다", vec![explain(&error)], cx);
                        cx.notify();
                    }
                }
                if model.quit_asked && model.written() {
                    model.leave(cx);
                }
            });
        }));
    }

    /// What was written to the `server.json` of `id`, ahead of the next list.
    pub(crate) fn wrote_server(
        &mut self,
        id: &str,
        changes: &ServerChanges,
        cx: &mut Context<Self>,
    ) {
        let item = self.servers.iter_mut().find(|item| item.id == id);
        if let Some(item) = item
            && let Content::Server(view) = &mut item.content
        {
            changes.apply(&mut view.config);
            item.name.clone_from(&view.config.name);
            cx.notify();
        }
    }

    /// Reads the list of servers again.
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        self.reread(cx).detach();
    }

    /// As [`Self::reload`], for who goes on once the list is read.
    pub(crate) fn reread(&mut self, cx: &mut Context<Self>) -> Task<()> {
        self.list_doubted = true;
        self.read_list(cx)
    }

    fn read_list(&mut self, cx: &mut Context<Self>) -> Task<()> {
        self.lists_asked += 1;
        let asked = self.lists_asked;
        let servers = self.backend.servers();
        cx.spawn(async move |this, cx| {
            let servers = servers.await;
            let _ = this.update(cx, |model, cx| {
                // An older answer can come after a newer one.
                if asked == model.lists_asked {
                    model.apply_servers(servers, cx);
                }
            });
        })
    }

    fn apply_servers(&mut self, entries: Vec<ServerEntry>, cx: &mut Context<Self>) {
        let hangs = |entry: &ServerEntry| {
            let why = BrokenWhy::Hangs;
            matches!(entry, ServerEntry::Broken { why: of, .. } if *of == why)
        };
        // One that was read before is shown as it was then, and asked for again all the same.
        let waits = self.backend.list_is_late() || entries.iter().any(hangs);
        self.lists_again = waits.then(|| {
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(LIST_AGAIN).await;
                let _ = this.update(cx, |model, cx| model.read_list(cx).detach());
            })
        });
        let mut before: HashMap<String, ServerItem> = std::mem::take(&mut self.servers)
            .into_iter()
            .map(|item| (item.id.clone(), item))
            .collect();
        for entry in entries {
            let item = match entry {
                ServerEntry::Ok { server, icon } => {
                    let id = server.config.id.clone();
                    let name = server.config.name.clone();
                    let icon = icon
                        .map(|bytes| Arc::new(Image::from_bytes(ImageFormat::Png, bytes.to_vec())));
                    match before.remove(&id) {
                        Some(mut item) if item.view().is_some() => {
                            item.name = name;
                            item.dir = server.dir;
                            item.icon = icon;
                            item.unread = None;
                            if let Some(view) = item.view_mut() {
                                view.config = server.config;
                            }
                            item
                        }
                        _ => self.follow(id, name, server.dir, server.config, icon, cx),
                    }
                }
                ServerEntry::Broken { id, dir, why } => {
                    let name = dir
                        .file_name()
                        .map_or_else(|| "서버".to_string(), |n| n.to_string_lossy().into());
                    let why = explain_broken(why);
                    match before.remove(&id) {
                        // A server that runs is not let go of: it has to be
                        // stopped before the app ends.
                        Some(mut item) if self.in_use(&item) => {
                            item.dir = dir;
                            item.unread = Some(Unread { name, why });
                            item
                        }
                        _ => ServerItem {
                            name,
                            dir,
                            id,
                            content: Content::Broken(why),
                            icon: None,
                            unread: None,
                            _watches: Vec::new(),
                        },
                    }
                }
            };
            self.servers.push(item);
        }
        // Nor is one that runs and is no longer listed.
        for item in before.into_values() {
            if self.in_use(&item) {
                self.servers.push(item);
            }
        }
        self.loaded = true;
        self.look_for_updates_from_now_on(cx);
        self.sync_layout();
        self.tell_recovered(Vec::new(), cx);
        self.tell_core_recovered(Vec::new(), cx);
        self.arrive(cx);
        // This list is the newest, so what it does not have is not there.
        if self.selected().is_none() {
            self.selected = self.servers.first().map(|item| item.id.clone());
        }
        self.watch_overview(cx);
        let by_itself = !std::mem::take(&mut self.list_doubted);
        match by_itself {
            true => self.read_address_again(cx),
            false => self.read_address(cx),
        }
        if self.page.of_a_server() {
            self.load_selected_schedules(by_itself, cx);
        }
        if self.page == Page::Backup {
            self.load_selected_backups(by_itself, cx);
        }
        self.update_live(cx);
        self.refresh_asked(cx);
        cx.notify();
    }

    /// What was made is listed now. If it was being watched and there is
    /// nothing to say about it, it is shown.
    fn arrive(&mut self, cx: &mut Context<Self>) {
        let done = self
            .jobs
            .iter()
            .filter(|job| matches!(job.state, JobState::Done))
            .map(|job| job.id);
        self.arrived.extend(done);
        self.show_arrived(cx);
    }

    fn show_arrived(&mut self, cx: &mut Context<Self>) {
        // A copy opens no server by itself.
        let Some(job) = self.watching().filter(|job| !self.is_copy(job.id)) else {
            return;
        };
        let listed = job
            .server_id
            .clone()
            .filter(|server| self.servers.iter().any(|item| item.id == *server));
        if let (JobState::Done, true, Some(server)) = (&job.state, job.warnings.is_empty(), listed)
        {
            self.show(&server, cx);
        }
    }

    /// Takes a server into the list and listens to it.
    fn follow(
        &mut self,
        id: String,
        name: String,
        dir: PathBuf,
        config: ServerConfig,
        icon: Option<Arc<Image>>,
        cx: &mut Context<Self>,
    ) -> ServerItem {
        let mut states = self.backend.state(&id);
        let snapshot = states.borrow_and_update().clone();
        // The lines that were held of it were of the entry before this one.
        if self.holds_console(&id) {
            self.console = None;
        }

        let of = id.clone();
        let state_watch = cx.spawn(async move |this, cx| {
            while states.changed().await.is_ok() {
                let snapshot = states.borrow_and_update().clone();
                if this
                    .update(cx, |model, cx| model.apply_state(&of, snapshot, cx))
                    .is_err()
                {
                    break;
                }
            }
        });

        let item = ServerItem {
            id: id.clone(),
            name,
            dir,
            content: Content::Server(Box::new(ServerView {
                config,
                state: snapshot.state.clone(),
                overview: Overview::default(),
                // Read when it is looked at.
                console: VecDeque::new(),
                run: snapshot.run,
                newest: snapshot.last_run,
                told: Overview::default(),
            })),
            icon,
            unread: None,
            _watches: vec![state_watch],
        };
        // Once it is in the list, what its state asks for is done.
        if matches!(snapshot.state, RunState::Stopping { overdue: true, .. }) {
            let model = cx.entity();
            cx.defer(move |cx| {
                model.update(cx, |model, cx| model.apply_state(&id, snapshot, cx));
            });
        }
        item
    }

    /// Tells the backend which server the user sees now: none while the window is
    /// minimized or in the notification area. One behind another window counts as
    /// seen.
    fn tell_what_is_seen(&self) {
        let seen = !self.hidden && !self.minimized && self.page.of_a_server();
        let id = self.selected().filter(|item| seen && item.view().is_some());
        self.backend.sees(id.map(|item| item.id.as_str()));
        // Only the page that shows how large its folder is has it counted.
        let room = id.filter(|_| self.page == Page::Performance);
        self.backend.sees_room(room.map(|item| item.id.as_str()));
    }

    /// Whether the lines of this server's console are held here: it is the
    /// chosen one, and its overview is in front in a window. Of every other one
    /// [`ServerView::console`] is empty, whatever the server has printed.
    pub fn holds_console(&self, id: &str) -> bool {
        self.console.as_ref().is_some_and(|(of, _)| of == id)
    }

    /// Whether they are the lines as they are now and are followed. Not while the
    /// window is minimized: then they are those of when it was last seen.
    pub fn follows_console(&self, id: &str) -> bool {
        let followed = self.console.as_ref();
        followed.is_some_and(|(of, watch)| of == id && watch.is_some())
    }

    /// Holds the console that is in front and follows it while it is seen, and no
    /// other. It is read as a whole when it comes into sight, so that it is there
    /// with the page, and let go of when another page or server is in front or
    /// the window is gone: the backend keeps the lines, and all that goes by
    /// them but the screen listens there. A minimized window keeps the lines it
    /// had, for a frame that is drawn of it, and is told of no new one.
    fn watch_console(&mut self, cx: &mut Context<Self>) {
        let front = !self.hidden && self.page == Page::Overview;
        let id = self
            .selected()
            .filter(|item| front && item.view().is_some());
        let id = id.map(|item| item.id.clone());
        if self.console.as_ref().map(|(of, _)| of) != id.as_ref()
            && let Some((before, _)) = self.console.take()
        {
            if let Some(view) = self.view_of(&before) {
                view.console = VecDeque::new();
            }
            cx.notify();
        }
        let Some(id) = id else {
            return;
        };
        if self.minimized {
            self.console = Some((id, None));
            return;
        }
        if self.follows_console(&id) {
            return;
        }
        let (lines, new_lines) = self.backend.console(&id);
        if let Some(view) = self.view_of(&id) {
            view.console = lines.into();
        }
        let watch = self.spawn_console_watch(id.clone(), new_lines, cx);
        self.console = Some((id, Some(watch)));
        cx.notify();
    }

    fn spawn_console_watch(
        &mut self,
        of: String,
        mut new_lines: broadcast::Receiver<ConsoleLine>,
        cx: &mut Context<Self>,
    ) -> Task<()> {
        let backend = self.backend.clone();
        cx.spawn(async move |this, cx| {
            // When lines were last taken over.
            let mut taken: Option<Instant> = None;
            // Whether the lines were read again because the backend let go of
            // them, and nothing came since.
            let mut let_go = false;
            loop {
                // `None`: lines were lost, so all of them are read again.
                let first = match new_lines.recv().await {
                    Ok(line) => Some(line),
                    Err(RecvError::Lagged(_)) => None,
                    // The server was taken off the list, and may be on it again
                    // by now: it begins with no lines. Asked once, as a backend
                    // that has nothing of it says the same again.
                    Err(RecvError::Closed) if !let_go => {
                        let_go = true;
                        None
                    }
                    Err(RecvError::Closed) => break,
                };
                let_go &= first.is_none();
                // A line alone is shown at once. Those that come close together
                // are shown together: as many as wait by then, which is no more
                // than the backend lets wait.
                let clock = cx.background_executor().clone();
                let since = taken.map(|taken| clock.now().saturating_duration_since(taken));
                if let Some(left) = since.and_then(|since| CONSOLE_PACE.checked_sub(since)) {
                    clock.timer(left).await;
                }
                let came = first.and_then(|line| {
                    let mut lines = vec![line];
                    take_waiting(&mut lines, &mut new_lines).then_some(lines)
                });
                let replace = came.is_none();
                let lines = came.unwrap_or_else(|| {
                    let (lines, receiver) = backend.console(&of);
                    new_lines = receiver;
                    lines
                });
                taken = Some(clock.now());
                if this
                    .update(cx, |model, cx| model.add_lines(&of, lines, replace, cx))
                    .is_err()
                {
                    break;
                }
            }
        })
    }

    fn watch_overview(&mut self, cx: &mut Context<Self>) {
        self.tell_what_is_seen();
        self.tick_asked(cx);
        self.watch_console(cx);
        if self.hidden {
            self.overview = None;
            self.home_overviews.clear();
            return;
        }
        if self.page == Page::Home {
            self.overview = None;
            let running: HashSet<String> = self
                .servers
                .iter()
                .filter(|item| {
                    !self.minimized
                        && item.view().is_some()
                        && matches!(self.status(item), Some(RunState::Running { .. }))
                })
                .map(|item| item.id.clone())
                .collect();
            self.home_overviews.retain(|id, _| running.contains(id));
            for id in running {
                if self.home_overviews.contains_key(&id) {
                    continue;
                }
                let watch = self.spawn_overview_watch(id.clone(), cx);
                self.home_overviews.insert(id, watch);
            }
            return;
        }
        self.home_overviews.clear();
        if !self.page.of_a_server() {
            self.overview = None;
            return;
        }
        let Some(id) = self
            .selected()
            .filter(|item| item.view().is_some())
            .map(|item| item.id.clone())
        else {
            self.overview = None;
            return;
        };
        // The pages that show some of it, see `take_overview`, and the one that
        // counts who is there before it stops a server.
        let shown = matches!(
            self.page,
            Page::Overview | Page::Performance | Page::Users | Page::Settings
        );
        let taken = shown && !self.minimized;
        // A minimized window keeps what the backend gave to read them from, also
        // of a server that is off, to have what there is when it is back.
        if self.overview.as_ref().is_none_or(|of| of.id != id) {
            // What it was told of before is of then, maybe of another run.
            if let Some(view) = self.view_of(&id) {
                forget_run_readings(&mut view.told);
                view.show_told();
            }
            self.overview = Some(Readings {
                id: id.clone(),
                source: None,
                taken: false,
                watch: None,
            });
        }
        let Some(readings) = &mut self.overview else {
            return;
        };
        let begins = taken && !readings.taken;
        readings.taken = taken;
        let (source, asking) = (readings.source.clone(), readings.watch.is_some());
        if !taken {
            // Nothing is taken over, and nobody is woken for it, once the
            // backend has said where it tells it.
            if source.is_some() {
                readings.watch = None;
            } else if !asking {
                let watch = self.spawn_readings_watch(id, None, cx);
                self.set_readings_watch(watch);
            }
            return;
        }
        if !begins {
            return;
        }
        match source {
            Some(mut source) => {
                // What there is by now, before the page is drawn.
                let now = source.borrow_and_update().clone();
                self.take_overview(&id, now, cx);
                let watch = self.spawn_readings_watch(id, Some(source), cx);
                self.set_readings_watch(watch);
            }
            // The one that asks goes on to take them over.
            None if asking => {}
            None => {
                let watch = self.spawn_readings_watch(id, None, cx);
                self.set_readings_watch(watch);
            }
        }
    }

    fn set_readings_watch(&mut self, watch: Task<()>) {
        if let Some(readings) = &mut self.overview {
            readings.watch = Some(watch);
        }
    }

    /// Asks for what the chosen server uses, unless `source` tells it already,
    /// and takes over what it tells as long as that is wanted.
    fn spawn_readings_watch(
        &mut self,
        of: String,
        source: Option<watch::Receiver<Overview>>,
        cx: &mut Context<Self>,
    ) -> Task<()> {
        let asked = source.is_none().then(|| self.backend.overview(&of));
        cx.spawn(async move |this: WeakEntity<AppModel>, cx: &mut AsyncApp| {
            let mut source = match (source, asked) {
                (Some(mut source), _) => {
                    // What it told last is taken over already.
                    if source.changed().await.is_err() {
                        return;
                    }
                    source
                }
                (None, Some(asked)) => asked.await,
                (None, None) => return,
            };
            loop {
                let now = source.borrow_and_update().clone();
                let kept = source.clone();
                let goes_on = this.update(cx, |model, cx| {
                    let readings = model.overview.as_mut().filter(|one| one.id == of);
                    let Some(readings) = readings else {
                        return false;
                    };
                    readings.source = Some(kept);
                    let taken = readings.taken;
                    if taken {
                        model.take_overview(&of, now, cx);
                    }
                    taken
                });
                if !goes_on.unwrap_or(false) || source.changed().await.is_err() {
                    break;
                }
            }
        })
    }

    fn spawn_overview_watch(&mut self, id: String, cx: &mut Context<Self>) -> Task<()> {
        // What it was told of before is of then, maybe of another run.
        if let Some(view) = self.view_of(&id) {
            forget_run_readings(&mut view.told);
            view.show_told();
        }
        let overview = self.backend.overview(&id);
        let of = id;
        cx.spawn(async move |this: WeakEntity<AppModel>, cx: &mut AsyncApp| {
            let mut overview = overview.await;
            loop {
                let now = overview.borrow_and_update().clone();
                let applied = this.update(cx, |model, cx| model.take_overview(&of, now, cx));
                if applied.is_err() || overview.changed().await.is_err() {
                    break;
                }
            }
        })
    }

    /// Takes over what a server uses by now, and tells the pages if the one in
    /// front shows something else for it.
    fn take_overview(&mut self, of: &str, now: Overview, cx: &mut Context<Self>) {
        // Readings come as often as twice a second. What a page does not
        // show, or shows already, is no reason to draw anything anew.
        let page = self.page;
        if let Some(view) = self.view_of(of) {
            let before = view.overview.clone();
            view.told = now;
            view.show_told();
            let now = &view.overview;
            let is_new = match page {
                Page::Overview | Page::Performance => *now != before,
                Page::Users => now.players != before.players,
                // The question before a server is stopped says how many are on.
                Page::Settings => now.players.online != before.players.online,
                Page::Home => home::shown_of(now) != home::shown_of(&before),
                _ => false,
            };
            if is_new {
                cx.notify();
            }
        }
    }

    fn view_of(&mut self, id: &str) -> Option<&mut ServerView> {
        self.servers
            .iter_mut()
            .find(|item| item.id == id)?
            .view_mut()
    }

    fn add_lines(
        &mut self,
        id: &str,
        lines: Vec<ConsoleLine>,
        replace: bool,
        cx: &mut Context<Self>,
    ) {
        // A console that is no longer seen has no lines here.
        if !self.follows_console(id) {
            return;
        }
        let Some(view) = self.view_of(id) else {
            return;
        };
        if replace {
            view.console.clear();
        }
        view.console.extend(lines);
        while view.console.len() > CONSOLE_LINES {
            view.console.pop_front();
        }
        cx.notify();
    }

    fn apply_state(&mut self, id: &str, snapshot: RunSnapshot, cx: &mut Context<Self>) {
        let RunSnapshot {
            state,
            run,
            last_run,
            ..
        } = snapshot;
        let Some(view) = self.view_of(id) else {
            return;
        };
        let other_run = view.run != run;
        view.state = state.clone();
        // A whole run can have gone unseen, which leaves `run` as it was.
        if other_run || view.newest != last_run {
            view.run = run;
            view.newest = last_run;
            view.show_told();
        }
        if other_run {
            self.command_line_mut(id).forget_refusal();
        }
        // A start reads the settings of its server, port included, and after the
        // end they count for the next one. A whole run can have gone unseen.
        let ended = state.is_off();
        if !matches!(state, RunState::Left { .. }) {
            self.forget_left(id);
        }
        if (other_run || ended) && self.selected.as_deref() == Some(id) {
            self.read_address(cx);
        }
        if ended {
            self.settle(id, cx);
        }
        self.contents_after(id, &state, last_run, cx);
        match state {
            RunState::Stopping {
                since,
                overdue: true,
            } => {
                if self.waiting.get(id) != Some(&since) {
                    self.ask_overdue(id, since, None, cx);
                }
            }
            _ => {
                self.waiting.remove(id);
                self.forget_overdue(id);
                // A restart that was under way brings a server back.
                if self.quitting()
                    && matches!(state, RunState::Starting { .. } | RunState::Running { .. })
                {
                    self.stop(id, cx);
                }
            }
        }
        if self.page == Page::Home {
            self.watch_overview(cx);
        }
        self.update_live(cx);
        cx.notify();
    }

    fn apply_jobs(&mut self, mut jobs: Vec<JobView>, cx: &mut Context<Self>) {
        jobs.retain(|job| !self.mended.contains(&job.id));
        let made: Vec<u64> = jobs
            .iter()
            .filter(|job| {
                job.server_id.is_some()
                    && matches!(job.state, JobState::Done)
                    && !self
                        .jobs
                        .iter()
                        .any(|old| old.id == job.id && matches!(old.state, JobState::Done))
            })
            .map(|job| job.id)
            .collect();
        // What was kept about a job goes with it from the list.
        self.add.update(cx, |form, _| form.keep_only(&jobs));
        self.pack_form.update(cx, |form, _| form.keep_only(&jobs));
        for gone in &self.jobs {
            if !jobs.iter().any(|job| job.id == gone.id) {
                self.seen.remove(&gone.id);
                self.retried.remove(&gone.id);
                self.arrived.remove(&gone.id);
                self.copies.remove(&gone.id);
            }
        }
        self.jobs = jobs;
        for job in &self.jobs {
            if !matches!(job.state, JobState::Active) {
                self.add.update(cx, |form, _| form.ended(job.id));
                self.pack_form.update(cx, |form, cx| form.ended(job, cx));
            }
        }
        for job in &made {
            self.add.update(cx, |form, cx| form.made(*job, cx));
            self.pack_form.update(cx, |form, cx| form.made(*job, cx));
        }
        if !made.is_empty() {
            self.reload(cx);
        }
        self.check_quit(cx);
        cx.notify();
    }

    /// Turns those that could not be read and have stopped into broken ones.
    fn settle_unread(&mut self, cx: &mut Context<Self>) {
        let stopped: Vec<usize> = (0..self.servers.len())
            .filter(|&at| self.servers[at].unread.is_some() && !self.in_use(&self.servers[at]))
            .collect();
        if stopped.is_empty() {
            return;
        }
        for at in stopped {
            let item = &mut self.servers[at];
            if let Some(unread) = item.unread.take() {
                item.name = unread.name;
                item.content = Content::Broken(unread.why);
                item.icon = None;
                item._watches = Vec::new();
            }
        }
        self.watch_overview(cx);
    }

    fn update_live(&mut self, cx: &mut Context<Self>) {
        self.settle_unread(cx);
        self.desktop.set_live(self.live().len());
        self.keep_awake(cx);
        self.check_quit(cx);
    }

    /// Keeps the PC awake while a server is in use, unless that is switched off.
    fn keep_awake(&mut self, cx: &mut Context<Self>) {
        let wanted = self.settings.as_ref().is_some_and(|s| s.keep_awake);
        let on = wanted && self.servers.iter().any(|item| self.in_use(item));
        if on != self.awake && self.desktop.keep_awake(on) {
            self.awake = on;
        }
        // Windows may say no: asked at the next change, and after a while.
        self.awake_again = (on != self.awake).then(|| {
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(AWAKE_AGAIN).await;
                let _ = this.update(cx, |model, cx| model.keep_awake(cx));
            })
        });
    }

    // Starting

    /// Writes the user's yes to the EULA for this server and starts it.
    fn start_agreeing(&mut self, id: &str, ignore_low_memory: bool, cx: &mut Context<Self>) {
        if self.quitting() {
            return;
        }
        tracing::info!(server = %id, "the user accepts the EULA and starts");
        let agreed = self.backend.start_agreeing(id, ignore_low_memory);
        // The yes is written by now: what is asked for again is a start.
        let (backend, of) = (self.backend.clone(), id.to_string());
        let again = move || backend.start(&of, ignore_low_memory);
        let wanted = Wanted::Start(id.to_string());
        self.follow_start(id, ignore_low_memory, wanted, agreed, again, cx);
    }

    /// Follows a start that the user pressed, which `first` asks for. One that
    /// takes rights for a folder has Windows asked, and is asked for `again`,
    /// unless [끄기] was pressed since: a start only while the server is off
    /// still, a restart whatever became of its run, which the core sees to.
    fn follow_start(
        &mut self,
        id: &str,
        ignore_low_memory: bool,
        wanted: Wanted,
        first: crate::backend::Fut<Result<(), StartError>>,
        again: impl Fn() -> crate::backend::Fut<Result<(), StartError>> + 'static,
        cx: &mut Context<Self>,
    ) {
        let id = id.to_string();
        // Until Windows is asked the start counts as running, which the close
        // of the window goes by: the press is waited for from then on.
        let seen = self.seen();
        let restarts = matches!(wanted, Wanted::Restart(_));
        let stops = self.stops_pressed.entry(id.clone()).or_default().clone();
        let stops_then = stops.get();
        self.count_start(&id, cx);
        cx.spawn(async move |this, cx| {
            let mut held = None;
            let mut result = first.await;
            if let Err(StartError::Other(Error::NeedsRights { folder, what })) = &result {
                let (folder, what) = (folder.clone(), *what);
                let asked = this.update(cx, |model, cx| {
                    if !model.may_ask(seen) {
                        return Task::ready(Err(Error::Cancelled));
                    }
                    let press = model.press_since(seen, cx);
                    held = Some(press.clone());
                    let (backend, of) = (model.backend.clone(), id.clone());
                    // The other ways a start can fail are not for the common way.
                    let again = move || {
                        let still = stops.get() == stops_then
                            && (restarts || backend.state(&of).borrow().state.is_off());
                        let started = still.then(&again);
                        async move {
                            match started {
                                Some(started) => match started.await {
                                    Err(StartError::Other(error)) => Err(error),
                                    other => Ok(other),
                                },
                                None => Err(Error::Cancelled),
                            }
                        }
                    };
                    model.allowed_then(Some(press), wanted, folder, what, again, cx)
                });
                if let Ok(asked) = asked {
                    result = asked
                        .await
                        .unwrap_or_else(|error| Err(StartError::Other(error)));
                }
            }
            let _ = this.update(cx, |model, cx| {
                model.started(&id, ignore_low_memory, result, cx);
            });
            drop(held);
        })
        .detach();
    }

    /// A start of the server is under way from now on: it counts as running.
    fn count_start(&mut self, id: &str, cx: &mut Context<Self>) {
        *self.starting.entry(id.to_string()).or_default() += 1;
        self.update_live(cx);
        cx.notify();
    }

    fn uncount_start(&mut self, id: &str) {
        if let Some(count) = self.starting.get_mut(id) {
            *count -= 1;
            if *count == 0 {
                self.starting.remove(id);
            }
        }
    }

    fn started(
        &mut self,
        id: &str,
        ignore_low_memory: bool,
        result: Result<(), StartError>,
        cx: &mut Context<Self>,
    ) {
        self.uncount_start(id);
        match result {
            Ok(()) | Err(StartError::Other(Error::Cancelled)) => {}
            Err(error) => {
                if let StartError::Other(cause) = &error {
                    tracing::warn!(server = %id, kind = kind_of(cause), "cannot start");
                }
                let low_memory = matches!(&error, StartError::Problems(problems)
                    if !problems.is_empty()
                        && problems.iter().all(|p| matches!(p, Problem::LowMemory { .. })));
                // Asked about only when nothing else has to be done first.
                let eula = matches!(&error, StartError::Problems(problems)
                if problems.contains(&Problem::EulaNotAccepted)
                    && problems.iter().all(|p| {
                        matches!(p, Problem::EulaNotAccepted | Problem::LowMemory { .. })
                    }));
                if eula {
                    let asked = self.questions.iter().any(|(_, question)| {
                        matches!(question, Question::Eula { id: of, .. } if of == id)
                    });
                    if !asked {
                        self.ask(
                            Question::Eula {
                                id: id.to_string(),
                                ignore_low_memory,
                            },
                            cx,
                        );
                    }
                } else if low_memory {
                    let notices = explain_start(&error);
                    self.ask(
                        Question::LowMemory {
                            id: id.to_string(),
                            notices,
                        },
                        cx,
                    );
                } else {
                    let title = format!("{} 켜지 않았습니다", self.quoted(id));
                    // Nothing about the contents mends a folder that a restore
                    // left half done.
                    if matches!(error, StartError::Other(Error::RestoreUnfinished(_))) {
                        self.fail(&title, explain_start(&error), cx);
                    } else {
                        self.start_failed(id, title, explain_start(&error), cx);
                    }
                }
            }
        }
        self.tell_what_starts_left(cx);
        if self.page == Page::Home {
            self.watch_overview(cx);
        }
        self.update_live(cx);
        cx.notify();
    }

    /// The server in quotes, as what something is done to: "'겨울 서버'를".
    pub fn quoted(&self, id: &str) -> String {
        let name = self.name_of(id);
        format!("'{name}'{}", object(&name))
    }

    /// The name of a listed server, or what stands for an unlisted one.
    pub fn name_of(&self, id: &str) -> String {
        self.servers
            .iter()
            .find(|item| item.id == id)
            .map_or_else(|| "알 수 없는 서버".to_string(), |item| item.name.clone())
    }

    /// Tells the user if a call of the backend does not work.
    fn report(
        &mut self,
        done: crate::backend::Fut<mcsm_core::Result<()>>,
        title: &'static str,
        cx: &mut Context<Self>,
    ) {
        cx.spawn(async move |this, cx| {
            if let Err(error) = done.await {
                tracing::warn!(kind = kind_of(&error), "{title}");
                let _ = this.update(cx, |model, cx| {
                    model.fail(title, vec![explain(&error)], cx);
                });
            }
        })
        .detach();
    }

    // Questions

    /// Ends a server on the user's yes. If Windows cannot, the question comes
    /// back for the same stop, with the reason.
    fn kill(&mut self, id: String, since: SystemTime, cx: &mut Context<Self>) {
        let killed = self.backend.kill_stopping(&id, since);
        cx.spawn(async move |this, cx| {
            let Err(error) = killed.await else {
                return;
            };
            tracing::warn!(server = %id, kind = kind_of(&error), "cannot end a server");
            let _ = this.update(cx, |model, cx| {
                let still = model.view_of(&id).is_some_and(|view| {
                    matches!(view.state, RunState::Stopping { since: now, .. } if now == since)
                });
                if still {
                    model.ask_overdue(&id, since, Some(explain(&error)), cx);
                }
            });
        })
        .detach();
    }

    pub(crate) fn fail(&mut self, title: &str, notices: Vec<Notice>, cx: &mut Context<Self>) {
        self.ask(
            Question::Failed {
                title: title.to_string(),
                notices,
            },
            cx,
        );
    }

    /// Tells of something that went wrong while no one may be looking: in the
    /// window if there is one, and else beside the icon in the notification area.
    /// There it waits for the window to be opened, which this does not do.
    pub(crate) fn tell(
        &mut self,
        notification: Notification,
        title: &str,
        notices: Vec<Notice>,
        cx: &mut Context<Self>,
    ) {
        let question = Question::Failed {
            title: title.to_string(),
            notices,
        };
        self.tell_question(notification, question, cx);
    }

    /// [`AppModel::tell`] with a window of its own kind.
    fn tell_question(
        &mut self,
        notification: Notification,
        question: Question,
        cx: &mut Context<Self>,
    ) {
        if self.window.is_some() || !self.desktop.has_tray() {
            self.ask(question, cx);
            return;
        }
        if !self.questions.iter().any(|(_, asked)| *asked == question) {
            let number = self.number();
            self.questions.push_back((number, question));
        }
        self.desktop.notify(notification);
        cx.notify();
    }

    /// A number no question has had.
    fn number(&mut self) -> u64 {
        self.numbered += 1;
        self.numbered
    }

    /// Asks the same again in its place: what it says has only just changed.
    pub(crate) fn ask_again(&mut self, asked: u64, cx: &mut Context<Self>) {
        let anew = self.number();
        let more = self.end_stops_others(asked) || self.end_stops_more(asked).is_some();
        let question = self.questions.iter_mut().find(|(of, _)| *of == asked);
        if let Some((number, _)) = question {
            *number = anew;
            if let Some(end) = self.ends.remove(&asked) {
                let on = self.on_now();
                self.ends.insert(anew, EndAsked { on, more, ..end });
            }
            cx.notify();
        }
    }

    /// The servers that the end of the app stops, by what the backend says at this
    /// moment: also one whose start was let in and that does not say so yet.
    fn on_now(&self) -> HashSet<String> {
        // First: a start is over only once the server says so.
        let mut on = self.backend.starting();
        let ids = self.servers.iter().map(|item| item.id.clone());
        on.extend(ids.filter(|id| self.backend.state(id).borrow().state.is_ours()));
        on
    }

    /// Whether a yes to this question about the end would stop a server that was off
    /// when it was asked: a schedule can have started one since.
    fn end_stops_others(&self, asked: u64) -> bool {
        let end = self.ends.get(&asked);
        end.is_some_and(|end| !self.on_now().is_subset(&end.on))
    }

    /// A yes to a question about the end. What it was asked about is held against what
    /// is so now, while no start and no game gets past. `others`: whether anybody is
    /// cut off whom it did not show.
    pub(crate) fn end_answered(
        &mut self,
        asked: u64,
        others: impl Fn() -> bool,
        cx: &mut Context<Self>,
    ) -> EndAnswer {
        let mut in_the_way = || self.end_stops_others(asked) || others();
        if self.backend.end_starts_unless(&mut in_the_way) {
            return EndAnswer::Ends;
        }
        let runs_on = self.ends.get(&asked).is_some_and(|end| end.runs_on);
        if runs_on && !self.on_now().is_empty() {
            self.answer(asked, false, cx);
            return EndAnswer::RunsOn;
        }
        self.ask_again(asked, cx);
        EndAnswer::AskedAgain
    }

    /// How many servers it stops, if it is asked again as there are more of them.
    pub(crate) fn end_stops_more(&self, asked: u64) -> Option<usize> {
        let end = self.ends.get(&asked)?;
        (end.more && !end.on.is_empty()).then_some(end.on.len())
    }

    fn ask(&mut self, question: Question, cx: &mut Context<Self>) {
        if !self.questions.iter().any(|(_, asked)| *asked == question) {
            let number = self.number();
            if matches!(question, Question::Friends(_) | Question::CancelDownloads) {
                let end = EndAsked {
                    on: self.on_now(),
                    more: false,
                    runs_on: false,
                };
                self.ends.insert(number, end);
            }
            self.questions.push_back((number, question));
        }
        if self.window.is_none() {
            self.show_window(cx);
        }
        cx.notify();
    }

    fn ask_overdue(
        &mut self,
        id: &str,
        since: SystemTime,
        failed: Option<Notice>,
        cx: &mut Context<Self>,
    ) {
        let at = self
            .questions
            .iter()
            .position(|(_, q)| matches!(q, Question::Overdue(_)));
        let (before, mut servers) = match at.and_then(|at| self.questions.remove(at)) {
            Some((number, Question::Overdue(servers))) => {
                (Some((number, servers.clone())), servers)
            }
            _ => (None, Vec::new()),
        };
        let stuck = Stuck {
            id: id.to_string(),
            since,
            failed,
        };
        match servers.iter_mut().find(|other| other.id == id) {
            Some(other) => *other = stuck,
            None => servers.push(stuck),
        }
        // It keeps its number while it stays as it is on the screen.
        let number = match before {
            Some((number, before)) if before == servers => number,
            _ => self.number(),
        };
        // Before all else: a server waits for it.
        self.questions
            .push_front((number, Question::Overdue(servers)));
        if self.window.is_none() {
            self.show_window(cx);
        }
        cx.notify();
    }

    fn forget_overdue(&mut self, id: &str) {
        let number = self.numbered + 1;
        for (asked, question) in &mut self.questions {
            if let Question::Overdue(servers) = question {
                let before = servers.len();
                servers.retain(|other| other.id != id);
                // Without one of them it is another question.
                if servers.len() != before {
                    *asked = number;
                    self.numbered = number;
                }
            }
        }
        self.questions
            .retain(|(_, q)| !matches!(q, Question::Overdue(servers) if servers.is_empty()));
    }

    /// Nothing is asked any more about a server that was left and has ended.
    fn forget_left(&mut self, id: &str) {
        let number = self.numbered + 1;
        for (asked, question) in &mut self.questions {
            if let Question::Orphans(left) = question {
                let before = left.len();
                left.retain(|orphan| orphan.server_id != id);
                // Without one of them it is another question.
                if left.len() != before {
                    *asked = number;
                    self.numbered = number;
                }
            }
        }
        self.questions
            .retain(|(_, q)| !matches!(q, Question::Orphans(left) if left.is_empty()));
    }

    /// Asks again a minute from now, if the server is still at it.
    fn wait_longer(&mut self, id: String, cx: &mut Context<Self>) {
        let Some(RunState::Stopping { since, .. }) =
            self.view_of(&id).map(|view| view.state.clone())
        else {
            return;
        };
        self.waiting.insert(id.clone(), since);
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(ASK_AGAIN).await;
            let _ = this.update(cx, |model, cx| {
                let now = model.view_of(&id).map(|view| view.state.clone());
                if model.waiting.get(&id) == Some(&since)
                    && matches!(now, Some(RunState::Stopping { overdue: true, .. }))
                {
                    model.waiting.remove(&id);
                    model.ask_overdue(&id, since, None, cx);
                }
            });
        })
        .detach();
    }
}

/// Opens the window of the app, or brings the one there is forward.
pub fn open_main_window(model: &Entity<AppModel>, cx: &mut App) {
    open_main_window_then(model, cx, |_, _| {});
}

/// The same, and then runs `then` with whether there is a window. It opens only once
/// the app gets to it, after what is under way now.
pub fn open_main_window_then(
    model: &Entity<AppModel>,
    cx: &mut App,
    then: impl FnOnce(bool, &mut App) + 'static,
) {
    if let Some(window) = model.read(cx).window {
        let there = window.update(cx, |_, window, _| window.activate_window());
        cx.activate(true);
        then(there.is_ok(), cx);
        return;
    }
    let bounds = Bounds::centered(None, size(sizes::WINDOW.0, sizes::WINDOW.1), cx);
    let min = size(sizes::WINDOW_MIN.0, sizes::WINDOW_MIN.1);
    let mut options = window_options(bounds, Some(min));
    if let Some(titlebar) = &mut options.titlebar {
        titlebar.title = Some(APP_NAME.into());
    }
    let model = model.clone();
    let opening = gpui_kit::open_window(options, cx, move |window, cx| {
        let handle = window.window_handle();
        model.update(cx, |model, cx| {
            model.window = Some(handle);
            // Nor do they wait for anything asked before.
            model.leave_reach();
            // The pages are new, so they hold no text.
            model.edited = false;
            model.leaving = None;
            model.watch_overview(cx);
        });
        let closing = model.clone();
        window.on_window_should_close(cx, move |window, cx| {
            closing.update(cx, |model, cx| model.close_requested(window, cx));
            // The model has done what closing means.
            false
        });
        cx.new(|cx| Shell::new(model.clone(), window, cx))
    });
    cx.spawn(async move |cx| {
        let opened = opening.await;
        if opened.is_err() {
            tracing::error!("the window cannot be opened");
        }
        cx.update(|cx| then(opened.is_ok(), cx));
    })
    .detach();
    cx.activate(true);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// However many wait, one turn takes so many and leaves the rest as they
    /// are for the next.
    #[test]
    fn one_turn_takes_a_bounded_number_of_the_lines_that_wait() {
        let line = |seq| ConsoleLine {
            seq,
            time: SystemTime::now(),
            level: mcsm_core::run::Level::Info,
            text: String::new(),
        };
        let (sender, mut new) = broadcast::channel(4096);
        for seq in 1..=3000 {
            sender.send(line(seq)).unwrap();
        }
        let mut taken = Vec::new();
        for _ in 0..3 {
            let mut lines = vec![new.try_recv().unwrap()];
            assert!(take_waiting(&mut lines, &mut new));
            assert!(lines.len() <= MOST_LINES_A_TURN, "{}", lines.len());
            taken.extend(lines.iter().map(|line| line.seq));
        }
        assert!(taken.iter().copied().eq(1..=3000), "all of them, in order");
    }

    #[test]
    fn lines_lost_while_the_waiting_ones_are_taken_are_noticed() {
        let line = |seq| ConsoleLine {
            seq,
            time: SystemTime::now(),
            level: mcsm_core::run::Level::Info,
            text: String::new(),
        };
        let seqs = |lines: &[ConsoleLine]| lines.iter().map(|line| line.seq).collect::<Vec<_>>();
        let (sender, mut new) = broadcast::channel(2);

        sender.send(line(1)).unwrap();
        let mut lines = vec![new.try_recv().unwrap()];
        sender.send(line(2)).unwrap();
        assert!(take_waiting(&mut lines, &mut new));
        assert_eq!(seqs(&lines), [1, 2]);

        // A good line, and then more come than are kept.
        sender.send(line(3)).unwrap();
        let mut lines = vec![new.try_recv().unwrap()];
        for seq in 4..=6 {
            sender.send(line(seq)).unwrap();
        }
        assert!(!take_waiting(&mut lines, &mut new));
    }
}
