//! What the app knows and does, apart from how it looks: the listed servers
//! with their states, the downloads, the questions for the user, and what
//! closing the window or quitting leads to.
//!
//! The model only listens to the channels of the core and asks the
//! [`Backend`]; files and the network are not its business. It never ends a
//! server: [`AppModel::answer`] does, when the user says so.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    rc::Rc,
    sync::Arc,
    time::{Duration, SystemTime},
};

use gpui_kit::{
    AnyWindowHandle, App, AppContext as _, AsyncApp, Bounds, Context, Entity, Image, ImageFormat,
    Task, WeakEntity, Window, size,
};
use mcsm_core::{
    APP_NAME, Error,
    jobs::{JobState, JobView},
    metrics::Overview,
    model::ServerConfig,
    run::{ConsoleLine, Orphan, Problem, RunState, StartError},
    store::{AppSettings, CloseBehavior},
};
use mcsm_ui::{Dot, tokens::size as sizes, window_options};
use tokio::sync::broadcast::error::RecvError;

use crate::{
    backend::{Backend, ServerEntry},
    messages::{Notice, explain, explain_broken, explain_start, kind_of},
    pages::add_server::{AddForm, Listed as FolderListed},
    shell::Shell,
};

/// How long the user's "keep waiting" lasts before the question comes again.
const ASK_AGAIN: Duration = Duration::from_secs(60);
/// How long the end of the app waits for the last settings to be written.
const FLUSH_LIMIT: Duration = Duration::from_secs(2);
/// As many lines of a console as the core keeps.
const CONSOLE_LINES: usize = 5000;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Page {
    #[default]
    Overview,
    Performance,
    Files,
    Settings,
    AddServer,
    AppSettings,
}

impl Page {
    /// Whether the page is about the chosen server.
    pub fn of_a_server(self) -> bool {
        !matches!(self, Page::AddServer | Page::AppSettings)
    }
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
/// that closing leaves the servers running.
pub fn on_close(
    behavior: CloseBehavior,
    running: usize,
    active_jobs: usize,
    notice_shown: bool,
) -> CloseAction {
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
}

/// What the model needs of Windows.
pub trait Desktop: 'static {
    fn quit(&self, cx: &mut App);
    fn notify(&self, notice: Notification);
    /// How many servers run or are about to, for when Windows shuts down.
    fn set_live(&self, servers: usize);
    /// Whether there is an icon in the notification area to come back with.
    fn has_tray(&self) -> bool;
    fn minimize(&self, window: &mut Window);
}

/// A server that could be read.
pub struct ServerView {
    pub config: ServerConfig,
    pub state: RunState,
    pub overview: Overview,
    pub console: VecDeque<ConsoleLine>,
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
    /// Servers of an earlier run that still run. Yes ends them.
    Orphans(Vec<Orphan>),
    /// The window was made small instead of closed, because there is no icon
    /// to come back with. There is nothing to say yes to.
    Minimized,
    /// Something that did not work. There is nothing to say yes to.
    Failed { title: String, notices: Vec<Notice> },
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
    servers: Vec<ServerItem>,
    /// Whether the list has been read.
    loaded: bool,
    /// How many times the list was asked for: only the latest answer counts.
    lists_asked: u64,
    selected: Option<String>,
    page: Page,
    /// `None` until they are read.
    settings: Option<AppSettings>,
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
    /// Overdue stops the user chose to wait for, by when they began.
    waiting: HashMap<String, SystemTime>,
    /// What waits for an answer, each with the number it is answered by.
    questions: VecDeque<(u64, Question)>,
    /// The number of the latest question.
    numbered: u64,
    intent: Intent,
    /// Windows shuts down or the user signs out, beside whatever the user
    /// intends, which is still meant if Windows calls it off.
    session: bool,
    /// The downloads that the close of the window waits for.
    awaited: Vec<u64>,
    /// Whether it was said that the window was only made small.
    said_minimized: bool,
    /// How many saves of the settings are not done.
    unsaved: usize,
    /// Whether the end of the app is decided.
    quit_asked: bool,
    /// The wait for the last settings, and whether it was given up.
    flush: Option<Task<()>>,
    flush_over: bool,
    /// Whether Windows was told to end the app.
    left: bool,
    window: Option<AnyWindowHandle>,
    /// Watches what the chosen server uses, while a window shows it.
    overview: Option<(String, Task<()>)>,
    saving: Option<Task<()>>,
    /// What was chosen on the page for adding a server.
    add: Entity<AddForm>,
    /// The job that page shows instead of its form.
    watching: Option<u64>,
    /// The finished jobs whose server a list read since has, or never will.
    arrived: HashSet<u64>,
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
            let mut model = AppModel {
                backend,
                desktop,
                servers: Vec::new(),
                loaded: false,
                lists_asked: 0,
                selected: None,
                page: Page::default(),
                settings: None,
                changes: Vec::new(),
                folded: None,
                jobs: Vec::new(),
                seen: HashSet::new(),
                retried: HashSet::new(),
                starting: HashMap::new(),
                waiting: HashMap::new(),
                questions: VecDeque::new(),
                numbered: 0,
                intent: Intent::Run,
                session: false,
                awaited: Vec::new(),
                said_minimized: false,
                unsaved: 0,
                quit_asked: false,
                flush: None,
                flush_over: false,
                left: false,
                window: None,
                overview: None,
                saving: None,
                add,
                watching: None,
                arrived: HashSet::new(),
            };
            model.start_up(cx);
            model
        })
    }

    fn start_up(&mut self, cx: &mut Context<Self>) {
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

    /// The chosen server, if it could be read.
    pub fn current(&self) -> Option<&ServerView> {
        self.selected()?.view()
    }

    pub fn settings(&self) -> Option<&AppSettings> {
        self.settings.as_ref()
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
            Intent::Run | Intent::Quit => self.active_jobs() > 0,
        }
    }

    /// A state as the screens show it: a server that is being prepared counts
    /// as starting.
    pub fn status(&self, item: &ServerItem) -> Option<RunState> {
        let state = &item.view()?.state;
        let idle = matches!(state, RunState::Stopped | RunState::Crashed { .. });
        Some(if idle && self.starting.contains_key(&item.id) {
            RunState::Starting {
                since: SystemTime::now(),
            }
        } else {
            state.clone()
        })
    }

    pub fn busy_starting(&self, id: &str) -> bool {
        self.starting.contains_key(id)
    }

    /// The servers that have a process or are about to get one.
    pub fn live(&self) -> Vec<String> {
        self.servers
            .iter()
            .filter(|item| self.runs(item))
            .map(|item| item.id.clone())
            .collect()
    }

    fn runs(&self, item: &ServerItem) -> bool {
        self.status(item)
            .is_some_and(|state| !matches!(state, RunState::Stopped | RunState::Crashed { .. }))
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

    fn active_jobs(&self) -> usize {
        self.jobs
            .iter()
            .filter(|job| matches!(job.state, JobState::Active))
            .count()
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

    // What the user does

    pub fn select(&mut self, id: &str, cx: &mut Context<Self>) {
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
        cx.notify();
    }

    pub fn open(&mut self, page: Page, cx: &mut Context<Self>) {
        self.page = page;
        self.watching = None;
        cx.notify();
    }

    /// Shows how a server that is being made is getting on.
    pub fn watch_job(&mut self, id: u64, cx: &mut Context<Self>) {
        self.page = Page::AddServer;
        self.watching = Some(id);
        cx.notify();
    }

    /// A folder was listed again. It is shown if the user is still there.
    fn folder_listed(&mut self, id: &str, show: bool, cx: &mut Context<Self>) {
        self.reload(cx);
        if show && self.page == Page::AddServer && self.watching.is_none() {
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
                change(settings);
                let settings = settings.clone();
                self.save_settings(settings, cx);
            }
            None => self.changes.push(Box::new(change)),
        }
    }

    pub fn start(&mut self, id: &str, ignore_low_memory: bool, cx: &mut Context<Self>) {
        if self.quitting() {
            return;
        }
        tracing::info!(server = %id, ignore_low_memory, "start asked");
        let started = self.backend.start(id, ignore_low_memory);
        self.follow_start(id, ignore_low_memory, started, cx);
    }

    pub fn restart(&mut self, id: &str, cx: &mut Context<Self>) {
        if self.quitting() {
            return;
        }
        tracing::info!(server = %id, "restart asked");
        let started = self.backend.restart(id);
        self.follow_start(id, false, started, cx);
    }

    pub fn stop(&mut self, id: &str, cx: &mut Context<Self>) {
        tracing::info!(server = %id, "stop asked");
        let stopped = self.backend.stop(id);
        self.report(stopped, "서버를 끄지 못했습니다", cx);
    }

    pub fn cancel_job(&mut self, id: u64, _: &mut Context<Self>) {
        self.backend.cancel_job(id);
    }

    pub fn retry_job(&mut self, id: u64, cx: &mut Context<Self>) {
        // Once: the failed job stays retryable in the core.
        if self.quitting() || self.retried.contains(&id) {
            return;
        }
        let Some(again) = self.backend.retry_job(id) else {
            return;
        };
        self.retried.insert(id);
        self.add.update(cx, |form, _| form.retried(id, again));
        if self.watching == Some(id) {
            self.watching = Some(again);
        }
        cx.notify();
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
            Question::Minimized | Question::Failed { .. } => {}
        }
        cx.notify();
    }

    // Closing and quitting

    /// The close button of the window, or Alt+F4.
    pub fn close_requested(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.quitting() {
            return;
        }
        let settings = self.settings.as_ref();
        let behavior = settings.map(|s| s.close).unwrap_or_default();
        let told = settings.is_some_and(|s| s.tray_notice_shown);
        let running = self.live().len();
        match on_close(behavior, running, self.active_jobs(), told) {
            CloseAction::HideToTray { notify } => {
                self.intent = if running == 0 {
                    self.awaited = self
                        .jobs
                        .iter()
                        .filter(|job| matches!(job.state, JobState::Active))
                        .map(|job| job.id)
                        .collect();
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
                    self.overview = None;
                    if notify {
                        self.desktop.notify(Notification::StillRunning);
                        self.change_settings(|s| s.tray_notice_shown = true, cx);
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

    /// "완전히 끝내기" of the notification area.
    pub fn quit_from_tray(&mut self, cx: &mut Context<Self>) {
        if self.quitting() {
            self.show_window(cx);
        } else if self.active_jobs() > 0 {
            self.show_window(cx);
            self.ask(Question::CancelDownloads, cx);
        } else if self.live().is_empty() {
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
                self.flush = None;
                self.flush_over = false;
            }
            self.check_quit(cx);
            cx.notify();
        }
    }

    /// The window is in front of the user again, so it is no longer closed.
    pub fn window_returned(&mut self, _: &mut Context<Self>) {
        if self.intent == Intent::QuitAfterDownloads && !self.quit_asked {
            self.intent = Intent::Run;
        }
    }

    /// Opens the window, or brings it forward.
    pub fn show_window(&mut self, cx: &mut Context<Self>) {
        if self.intent == Intent::QuitAfterDownloads && !self.quit_asked {
            self.intent = Intent::Run;
        }
        let reopen = self.window.is_none();
        if reopen {
            // A folder can have been moved back, or one added elsewhere.
            self.reload(cx);
        }
        let model = cx.entity();
        cx.defer(move |cx| open_main_window(&model, cx));
    }

    fn begin_quit(&mut self, cancel_jobs: bool, cx: &mut Context<Self>) {
        self.intent = Intent::Quit;
        self.keep_overdue_only();
        if cancel_jobs {
            let active = self
                .jobs
                .iter()
                .filter(|job| matches!(job.state, JobState::Active));
            for job in active {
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

    fn written(&self) -> bool {
        self.unsaved == 0 && self.changes.is_empty()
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
        !self.live().is_empty() || self.held_by_downloads()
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
                if self.awaits_downloads() || !self.live().is_empty() {
                    return;
                }
                // One that failed before the window was closed is not news.
                let mut failed: Vec<Notice> = Vec::new();
                for job in self.downloads() {
                    if let JobState::Failed(error) = &job.state
                        && self.awaited.contains(&job.id)
                    {
                        let notice = explain(error);
                        if !failed.contains(&notice) {
                            failed.push(notice);
                        }
                    }
                }
                if failed.is_empty() {
                    self.quit(cx);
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
                if self.live().is_empty() && self.active_jobs() == 0 {
                    self.quit(cx);
                }
            }
        }
    }

    // What comes from the core

    fn apply_settings(&mut self, mut settings: AppSettings, cx: &mut Context<Self>) {
        if !self.changes.is_empty() {
            for change in self.changes.drain(..) {
                change(&mut settings);
            }
            self.save_settings(settings.clone(), cx);
        }
        self.folded = None;
        self.settings = Some(settings);
        // The end of the app may have waited for this.
        if self.quit_asked && self.written() {
            self.leave(cx);
        }
        cx.notify();
    }

    fn save_settings(&mut self, settings: AppSettings, cx: &mut Context<Self>) {
        let before = self.saving.take();
        let backend = self.backend.clone();
        self.unsaved += 1;
        self.saving = Some(cx.spawn(async move |this, cx| {
            // One after the other, so that the last one stays.
            if let Some(before) = before {
                before.await;
            }
            let saved = backend.save_settings(settings).await;
            let _ = this.update(cx, |model, cx| {
                model.unsaved -= 1;
                if let Err(error) = saved {
                    tracing::warn!(kind = kind_of(&error), "cannot save the settings");
                    model.fail("설정을 저장하지 못했습니다", vec![explain(&error)], cx);
                }
                if model.quit_asked && model.written() {
                    model.leave(cx);
                }
            });
        }));
    }

    /// Reads the list of servers again.
    pub fn reload(&mut self, cx: &mut Context<Self>) {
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
        .detach();
    }

    fn apply_servers(&mut self, entries: Vec<ServerEntry>, cx: &mut Context<Self>) {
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
                            item.icon = icon;
                            item.unread = None;
                            if let Some(view) = item.view_mut() {
                                view.config = server.config;
                            }
                            item
                        }
                        _ => self.follow(id, name, server.config, icon, cx),
                    }
                }
                ServerEntry::Broken { id, dir, missing } => {
                    let name = dir
                        .file_name()
                        .map_or_else(|| "서버".to_string(), |n| n.to_string_lossy().into());
                    let why = explain_broken(missing);
                    match before.remove(&id) {
                        // A server that runs is not let go of: it has to be
                        // stopped before the app ends.
                        Some(mut item) if self.runs(&item) => {
                            item.unread = Some(Unread { name, why });
                            item
                        }
                        _ => ServerItem {
                            name,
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
            if self.runs(&item) {
                self.servers.push(item);
            }
        }
        self.loaded = true;
        self.arrive(cx);
        // This list is the newest, so what it does not have is not there.
        if self.selected().is_none() {
            self.selected = self.servers.first().map(|item| item.id.clone());
        }
        self.watch_overview(cx);
        self.update_live(cx);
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
        let Some(job) = self.watching() else {
            return;
        };
        let listed = job
            .server_id
            .clone()
            .filter(|server| self.servers.iter().any(|item| item.id == *server));
        if let (JobState::Done, true, Some(server)) = (&job.state, job.warnings.is_empty(), listed)
        {
            self.select(&server, cx);
            self.page = Page::Overview;
        }
    }

    /// Takes a server into the list and listens to it.
    fn follow(
        &mut self,
        id: String,
        name: String,
        config: ServerConfig,
        icon: Option<Arc<Image>>,
        cx: &mut Context<Self>,
    ) -> ServerItem {
        let mut states = self.backend.state(&id);
        let state = states.borrow_and_update().clone();
        let (lines, mut new_lines) = self.backend.console(&id);

        let of = id.clone();
        let state_watch = cx.spawn(async move |this, cx| {
            while states.changed().await.is_ok() {
                let state = states.borrow_and_update().clone();
                if this
                    .update(cx, |model, cx| model.apply_state(&of, state, cx))
                    .is_err()
                {
                    break;
                }
            }
        });

        let (of, backend) = (id.clone(), self.backend.clone());
        let console_watch = cx.spawn(async move |this, cx| {
            loop {
                let (replace, lines) = match new_lines.recv().await {
                    Ok(line) => {
                        let mut lines = vec![line];
                        while let Ok(line) = new_lines.try_recv() {
                            lines.push(line);
                        }
                        (false, lines)
                    }
                    Err(RecvError::Lagged(_)) => {
                        let (lines, receiver) = backend.console(&of);
                        new_lines = receiver;
                        (true, lines)
                    }
                    Err(RecvError::Closed) => break,
                };
                if this
                    .update(cx, |model, cx| model.add_lines(&of, lines, replace, cx))
                    .is_err()
                {
                    break;
                }
            }
        });

        let item = ServerItem {
            id: id.clone(),
            name,
            content: Content::Server(Box::new(ServerView {
                config,
                state: state.clone(),
                overview: Overview::default(),
                console: lines.into(),
            })),
            icon,
            unread: None,
            _watches: vec![state_watch, console_watch],
        };
        // Once it is in the list, what its state asks for is done.
        if matches!(state, RunState::Stopping { overdue: true, .. }) {
            let model = cx.entity();
            cx.defer(move |cx| {
                model.update(cx, |model, cx| model.apply_state(&id, state, cx));
            });
        }
        item
    }

    fn watch_overview(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self
            .selected()
            .filter(|item| item.view().is_some())
            .map(|item| item.id.clone())
        else {
            self.overview = None;
            return;
        };
        if self.overview.as_ref().is_some_and(|(of, _)| *of == id) {
            return;
        }
        let overview = self.backend.overview(&id);
        let of = id.clone();
        let watch = cx.spawn(async move |this: WeakEntity<AppModel>, cx: &mut AsyncApp| {
            let mut overview = overview.await;
            loop {
                let now = overview.borrow_and_update().clone();
                let applied = this.update(cx, |model, cx| {
                    if let Some(view) = model.view_of(&of) {
                        view.overview = now;
                        cx.notify();
                    }
                });
                if applied.is_err() || overview.changed().await.is_err() {
                    break;
                }
            }
        });
        self.overview = Some((id, watch));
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

    fn apply_state(&mut self, id: &str, state: RunState, cx: &mut Context<Self>) {
        let Some(view) = self.view_of(id) else {
            return;
        };
        view.state = state.clone();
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
        self.update_live(cx);
        cx.notify();
    }

    fn apply_jobs(&mut self, jobs: Vec<JobView>, cx: &mut Context<Self>) {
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
        for gone in &self.jobs {
            if !jobs.iter().any(|job| job.id == gone.id) {
                self.add.update(cx, |form, _| form.forget(gone.id));
                self.seen.remove(&gone.id);
                self.retried.remove(&gone.id);
                self.arrived.remove(&gone.id);
            }
        }
        self.jobs = jobs;
        for job in &self.jobs {
            if !matches!(job.state, JobState::Active) {
                self.add.update(cx, |form, _| form.ended(job.id));
            }
        }
        for job in &made {
            self.add.update(cx, |form, cx| form.made(*job, cx));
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
            .filter(|&at| self.servers[at].unread.is_some() && !self.runs(&self.servers[at]))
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
        self.check_quit(cx);
    }

    // Starting

    /// Writes the user's yes to the EULA for this server and starts it.
    fn start_agreeing(&mut self, id: &str, ignore_low_memory: bool, cx: &mut Context<Self>) {
        if self.quitting() {
            return;
        }
        tracing::info!(server = %id, "the user accepts the EULA and starts");
        let started = self.backend.start_agreeing(id, ignore_low_memory);
        self.follow_start(id, ignore_low_memory, started, cx);
    }

    fn follow_start(
        &mut self,
        id: &str,
        ignore_low_memory: bool,
        started: crate::backend::Fut<Result<(), StartError>>,
        cx: &mut Context<Self>,
    ) {
        let id = id.to_string();
        *self.starting.entry(id.clone()).or_default() += 1;
        self.update_live(cx);
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = started.await;
            let _ = this.update(cx, |model, cx| {
                model.started(&id, ignore_low_memory, result, cx);
            });
        })
        .detach();
    }

    fn started(
        &mut self,
        id: &str,
        ignore_low_memory: bool,
        result: Result<(), StartError>,
        cx: &mut Context<Self>,
    ) {
        if let Some(count) = self.starting.get_mut(id) {
            *count -= 1;
            if *count == 0 {
                self.starting.remove(id);
            }
        }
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
                    let title = format!("{} 서버를 켜지 않았습니다", self.name_of(id));
                    self.fail(&title, explain_start(&error), cx);
                }
            }
        }
        self.update_live(cx);
        cx.notify();
    }

    /// The name of a listed server, or what stands for an unlisted one.
    pub fn name_of(&self, id: &str) -> String {
        self.servers
            .iter()
            .find(|item| item.id == id)
            .map_or_else(|| "알 수 없는".to_string(), |item| item.name.clone())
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

    fn fail(&mut self, title: &str, notices: Vec<Notice>, cx: &mut Context<Self>) {
        self.ask(
            Question::Failed {
                title: title.to_string(),
                notices,
            },
            cx,
        );
    }

    /// A number no question has had.
    fn number(&mut self) -> u64 {
        self.numbered += 1;
        self.numbered
    }

    fn ask(&mut self, question: Question, cx: &mut Context<Self>) {
        if !self.questions.iter().any(|(_, asked)| *asked == question) {
            let number = self.number();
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
    if let Some(window) = model.read(cx).window {
        let _ = window.update(cx, |_, window, _| window.activate_window());
        cx.activate(true);
        return;
    }
    let bounds = Bounds::centered(None, size(sizes::WINDOW.0, sizes::WINDOW.1), cx);
    let min = size(sizes::WINDOW_MIN.0, sizes::WINDOW_MIN.1);
    let mut options = window_options(bounds, Some(min));
    if let Some(titlebar) = &mut options.titlebar {
        titlebar.title = Some(APP_NAME.into());
    }
    let model = model.clone();
    gpui_kit::open_window(options, cx, move |window, cx| {
        let handle = window.window_handle();
        model.update(cx, |model, cx| {
            model.window = Some(handle);
            model.watch_overview(cx);
        });
        let closing = model.clone();
        window.on_window_should_close(cx, move |window, cx| {
            closing.update(cx, |model, cx| model.close_requested(window, cx));
            // The model has done what closing means.
            false
        });
        cx.new(|cx| Shell::new(model.clone(), window, cx))
    })
    .detach();
    cx.activate(true);
}
