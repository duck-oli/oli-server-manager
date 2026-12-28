//! Everything the app downloads for the user, as a list the screen can watch.

use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

use tokio::sync::{mpsc, watch};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use crate::backup::Backups;
use crate::config::InitLimits;
use crate::copy::{CopyRequest, copy_from};
use crate::import::{ImportRequest, import_from};
use crate::install::{InstallRequest, InstallWarning, Progress, Step, Tools, install_from};
use crate::metrics::drive_free;
use crate::model::{ArclightLoader, Server, ServerKind};
use crate::packs::{PackRequest, PackTools, make_from};
use crate::provider::{Provider, provider};
use crate::run::FreeDisk;
use crate::{CoreCtx, Error, Result};

#[derive(Debug, Clone)]
pub enum JobState {
    Active,
    Done,
    Failed(Arc<Error>),
    Cancelled,
}

/// How a job stands.
#[derive(Debug, Clone)]
pub struct JobView {
    pub id: u64,
    pub title: String,
    pub step: Step,
    pub done: u64,
    /// `None` while no one can tell how much there is to do.
    pub total: Option<u64>,
    pub state: JobState,
    /// The server that was made, once the job is done.
    pub server_id: Option<String>,
    /// In the order they came, each kind once.
    pub warnings: Vec<InstallWarning>,
}

/// How many of the last lines of a tool are kept for the screen.
const OUTPUT_LINES: usize = 200;
/// Shortest time between two wakings of the watchers for new lines.
const OUTPUT_WAKE: Duration = Duration::from_millis(250);

type Lines = Arc<Mutex<VecDeque<String>>>;
type Views = watch::Sender<Vec<JobView>>;
pub(crate) type Providers =
    Arc<dyn Fn(ServerKind, Option<ArclightLoader>) -> Box<dyn Provider> + Send + Sync>;

/// The jobs under way and those that ended, which stay until `clear_finished`.
/// Dropping this stops the ones under way.
pub struct Jobs {
    views: Arc<Views>,
    kept: Mutex<Kept>,
    stop: CancellationToken,
    providers: Providers,
    init_limits: InitLimits,
    /// What a drive has left, for a job that asks before it begins.
    free_disk: Arc<FreeDisk>,
}

#[derive(Default)]
struct Kept {
    last_id: u64,
    jobs: HashMap<u64, Job>,
}

/// What a job does.
#[derive(Clone)]
enum Request {
    Install(InstallRequest),
    Import(ImportRequest),
    /// With the backups, which tell a running server not to save meanwhile. Not
    /// held: they hold the `Jobs` this is in, see `Job`.
    Copy(CopyRequest, Weak<Backups>),
    Pack(PackRequest, PackTools),
}

impl Request {
    /// The name of the server, which is what the job is shown as.
    fn name(&self) -> &str {
        match self {
            Request::Install(req) => &req.name,
            Request::Import(req) => &req.name,
            Request::Copy(req, _) => &req.name,
            Request::Pack(req, _) => &req.name,
        }
    }
}

/// What starting a job again takes. It has no `CoreCtx`, which would hold the
/// `Jobs` this is in and so keep them from ever being dropped.
struct Job {
    tools: Tools,
    req: Request,
    cancel: CancellationToken,
    output: Lines,
}

impl Default for Jobs {
    fn default() -> Jobs {
        Jobs::new()
    }
}

impl Jobs {
    pub fn new() -> Jobs {
        Jobs {
            views: Arc::new(watch::Sender::new(Vec::new())),
            kept: Mutex::default(),
            stop: CancellationToken::new(),
            providers: Arc::new(provider),
            init_limits: InitLimits::default(),
            free_disk: Arc::new(drive_free),
        }
    }

    /// Replaces where servers come from, so that tests need no network.
    pub fn with_providers(
        mut self,
        providers: impl Fn(ServerKind, Option<ArclightLoader>) -> Box<dyn Provider>
        + Send
        + Sync
        + 'static,
    ) -> Jobs {
        self.providers = Arc::new(providers);
        self
    }

    /// Replaces how long listing a server's settings may take, so that tests
    /// need not wait.
    pub fn with_init_limits(mut self, limits: InitLimits) -> Jobs {
        self.init_limits = limits;
        self
    }

    /// Replaces what tells how much room a drive has, so that tests need no
    /// full one.
    pub fn with_free_disk(
        mut self,
        free: impl Fn(&Path) -> Option<u64> + Send + Sync + 'static,
    ) -> Jobs {
        self.free_disk = Arc::new(free);
        self
    }

    pub(crate) fn providers(&self) -> Providers {
        self.providers.clone()
    }

    pub(crate) fn init_limits(&self) -> InitLimits {
        self.init_limits
    }

    /// Starts installing and returns the job's id.
    ///
    /// # Panics
    ///
    /// Outside of a tokio runtime, as does `retry`.
    pub fn start_install(self: &Arc<Self>, ctx: CoreCtx, req: InstallRequest) -> u64 {
        self.start(self.tools(&ctx), Request::Install(req))
    }

    /// Starts adding a server folder, shown and stopped as an install is, and
    /// returns the job's id.
    ///
    /// # Panics
    ///
    /// Outside of a tokio runtime.
    pub fn start_import(self: &Arc<Self>, ctx: CoreCtx, req: ImportRequest) -> u64 {
        self.start(self.tools(&ctx), Request::Import(req))
    }

    /// Starts copying a server into a new one, shown and stopped as an install
    /// is, and returns the job's id.
    ///
    /// # Panics
    ///
    /// Outside of a tokio runtime.
    pub fn start_copy(
        self: &Arc<Self>,
        ctx: CoreCtx,
        backups: Arc<Backups>,
        req: CopyRequest,
    ) -> u64 {
        let request = Request::Copy(req, Arc::downgrade(&backups));
        self.start(self.tools(&ctx), request)
    }

    /// Starts making a server of a modpack, shown and stopped as an install
    /// is, and returns the job's id.
    ///
    /// # Panics
    ///
    /// Outside of a tokio runtime.
    pub fn start_pack(self: &Arc<Self>, ctx: CoreCtx, req: PackRequest) -> u64 {
        let with = PackTools {
            contents: ctx.contents.clone(),
            free_disk: self.free_disk.clone(),
        };
        self.start(self.tools(&ctx), Request::Pack(req, with))
    }

    fn tools(&self, ctx: &CoreCtx) -> Tools {
        let mut tools = Tools::from(ctx);
        tools.providers = self.providers();
        tools.init_limits = self.init_limits();
        tools
    }

    fn start(&self, tools: Tools, req: Request) -> u64 {
        let cancel = self.stop.child_token();
        let output = Lines::default();
        let id = {
            let mut kept = self.lock();
            kept.last_id += 1;
            let id = kept.last_id;
            let job = Job {
                tools: tools.clone(),
                req: req.clone(),
                cancel: cancel.clone(),
                output: output.clone(),
            };
            kept.jobs.insert(id, job);
            // In here too, so that the list is in the order of the ids.
            self.views.send_modify(|views| {
                views.push(JobView {
                    id,
                    title: req.name().to_string(),
                    step: Step::Java,
                    done: 0,
                    total: None,
                    state: JobState::Active,
                    server_id: None,
                    warnings: Vec::new(),
                });
            });
            id
        };
        let entry = Entry {
            views: self.views.clone(),
            id,
            output,
            woken: None,
            unseen: false,
            settled: false,
        };
        tokio::spawn(run(entry, tools, req, cancel));
        id
    }

    /// The list of jobs, oldest first, and every change to it. New lines of
    /// `output` are a change too, but are told of only every now and then.
    pub fn watch(&self) -> watch::Receiver<Vec<JobView>> {
        self.views.subscribe()
    }

    /// The last lines the tool of a job printed. Empty for an id that is not in
    /// the list. For the screen only: they can hold the user's name.
    pub fn output(&self, id: u64) -> Vec<String> {
        let kept = self.lock();
        let Some(job) = kept.jobs.get(&id) else {
            return Vec::new();
        };
        let lines = job.output.lock().unwrap_or_else(PoisonError::into_inner);
        lines.iter().cloned().collect()
    }

    /// Asks a job to stop. It counts as active until it has cleaned up.
    pub fn cancel(&self, id: u64) {
        if let Some(job) = self.lock().jobs.get(&id) {
            job.cancel.cancel();
        }
    }

    /// Starts a job that failed or was cancelled once more, as a new job. `None`
    /// if there is no such job.
    pub fn retry(&self, id: u64) -> Option<u64> {
        let ended = self.views.borrow().iter().any(|job| {
            job.id == id && matches!(job.state, JobState::Failed(_) | JobState::Cancelled)
        });
        if !ended {
            return None;
        }
        let (tools, req) = {
            let kept = self.lock();
            let job = kept.jobs.get(&id)?;
            (job.tools.clone(), job.req.clone())
        };
        Some(self.start(tools, req))
    }

    /// Takes the jobs that ended, however they did, off the list.
    pub fn clear_finished(&self) {
        let mut kept = self.lock();
        self.views.send_modify(|views| views.retain(is_active));
        let views = self.views.borrow();
        kept.jobs
            .retain(|id, _| views.iter().any(|job| job.id == *id));
    }

    pub fn active(&self) -> usize {
        self.views
            .borrow()
            .iter()
            .filter(|job| is_active(job))
            .count()
    }

    fn lock(&self) -> MutexGuard<'_, Kept> {
        // Whole at any time, whatever a panic interrupts.
        self.kept.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Drop for Jobs {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

fn is_active(job: &JobView) -> bool {
    matches!(job.state, JobState::Active)
}

async fn run(mut entry: Entry, tools: Tools, req: Request, cancel: CancellationToken) {
    let (tx, mut rx) = mpsc::unbounded_channel();
    let result = {
        let mut work = std::pin::pin!(async {
            match req {
                Request::Install(req) => {
                    let provider = (tools.providers)(req.kind, req.loader);
                    install_from(&tools, provider.as_ref(), req, tx, cancel).await
                }
                Request::Import(req) => import_from(&tools, req, tx, cancel).await,
                Request::Copy(req, backups) => match backups.upgrade() {
                    Some(backups) => copy_from(&tools, &backups, req, tx, cancel).await,
                    // The app is ending.
                    None => Err(Error::Cancelled),
                },
                Request::Pack(req, with) => make_from(&tools, &with, req, tx, cancel).await,
            }
        });
        loop {
            // Progress first, so that what an installer prints does not pile up.
            tokio::select! {
                biased;
                Some(progress) = rx.recv() => entry.progress(progress),
                () = tokio::time::sleep_until(entry.wake_at()), if entry.unseen => entry.wake(),
                result = &mut work => break result,
            }
        }
    };
    while let Ok(progress) = rx.try_recv() {
        entry.progress(progress);
    }
    entry.end(result);
}

/// A running job's place in the list.
struct Entry {
    views: Arc<Views>,
    id: u64,
    output: Lines,
    /// When the watchers were last woken for lines.
    woken: Option<Instant>,
    /// Whether there are lines they were not woken for yet.
    unseen: bool,
    settled: bool,
}

impl Entry {
    fn progress(&mut self, progress: Progress) {
        match progress {
            Progress::Step(step) => self.update(|job| job.step = step),
            Progress::Bytes { done, total } => self.update(|job| {
                job.done = done;
                job.total = total;
            }),
            Progress::Warning(warning) => {
                tracing::warn!(
                    job = self.id,
                    ?warning,
                    "a server is installed with a warning"
                );
                let kind = std::mem::discriminant(&warning);
                self.update(|job| {
                    if !job
                        .warnings
                        .iter()
                        .any(|w| std::mem::discriminant(w) == kind)
                    {
                        job.warnings.push(warning);
                    }
                });
            }
            Progress::Log(line) => {
                self.keep(line);
                self.unseen = true;
                if self.wake_at() <= Instant::now() {
                    self.wake();
                }
            }
        }
    }

    fn keep(&self, line: String) {
        let mut lines = self.output.lock().unwrap_or_else(PoisonError::into_inner);
        if lines.len() == OUTPUT_LINES {
            lines.pop_front();
        }
        lines.push_back(line);
    }

    /// When the watchers may be woken for lines again.
    fn wake_at(&self) -> Instant {
        self.woken
            .map_or_else(Instant::now, |woken| woken + OUTPUT_WAKE)
    }

    fn wake(&mut self) {
        self.woken = Some(Instant::now());
        self.unseen = false;
        self.update(|_| {});
    }

    fn end(&mut self, result: Result<Server>) {
        self.settled = true;
        self.update(|job| {
            job.state = match result {
                Ok(server) => {
                    job.server_id = Some(server.config.id);
                    JobState::Done
                }
                Err(Error::Cancelled) => JobState::Cancelled,
                Err(error) => JobState::Failed(Arc::new(error)),
            };
        });
    }

    fn update(&self, change: impl FnOnce(&mut JobView)) {
        self.views.send_if_modified(|views| {
            let job = views.iter_mut().find(|job| job.id == self.id);
            let found = job.is_some();
            if let Some(job) = job {
                change(job);
            }
            found
        });
    }
}

impl Drop for Entry {
    fn drop(&mut self) {
        // The task broke off. The job must not count as active for good.
        if !self.settled {
            self.end(Err(if std::thread::panicking() {
                Error::Io {
                    path: Default::default(),
                    source: std::io::Error::other("the install broke off"),
                }
            } else {
                Error::Cancelled
            }));
        }
    }
}

/// What the ring around the download icon shows.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Ring {
    Idle,
    /// From 0 to 1.
    Fraction(f32),
    /// Something goes on, but no one can tell how far it is.
    Unknown,
}

/// The progress of all active jobs together.
pub fn overall(jobs: &[JobView]) -> Ring {
    let mut active = jobs.iter().filter(|job| is_active(job)).peekable();
    if active.peek().is_none() {
        return Ring::Idle;
    }
    let sums = active.try_fold((0u64, 0u64), |(done, total), job| {
        Some((done + job.done, total + job.total?))
    });
    match sums {
        Some((done, total @ 1..)) => Ring::Fraction((done as f64 / total as f64).min(1.0) as f32),
        _ => Ring::Unknown,
    }
}
