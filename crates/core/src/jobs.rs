//! Everything the app downloads for the user, as a list the screen can watch.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use tokio::sync::{mpsc, watch};
use tokio_util::sync::CancellationToken;

use crate::install::{InstallRequest, Progress, Step, Tools, install_from};
use crate::model::{ArclightLoader, Server, ServerKind};
use crate::provider::{Provider, provider};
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
}

type Views = watch::Sender<Vec<JobView>>;
type Providers = Arc<dyn Fn(ServerKind, Option<ArclightLoader>) -> Box<dyn Provider> + Send + Sync>;

/// The jobs under way and those that ended, which stay until `clear_finished`.
/// Dropping this stops the ones under way.
pub struct Jobs {
    views: Arc<Views>,
    kept: Mutex<Kept>,
    stop: CancellationToken,
    providers: Providers,
}

#[derive(Default)]
struct Kept {
    last_id: u64,
    jobs: HashMap<u64, Job>,
}

/// What starting a job again takes. It has no `CoreCtx`, which would hold the
/// `Jobs` this is in and so keep them from ever being dropped.
struct Job {
    tools: Tools,
    req: InstallRequest,
    cancel: CancellationToken,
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

    /// Starts installing and returns the job's id.
    ///
    /// # Panics
    ///
    /// Outside of a tokio runtime, as does `retry`.
    pub fn start_install(self: &Arc<Self>, ctx: CoreCtx, req: InstallRequest) -> u64 {
        self.start(Tools::from(&ctx), req)
    }

    fn start(&self, tools: Tools, req: InstallRequest) -> u64 {
        let cancel = self.stop.child_token();
        let id = {
            let mut kept = self.lock();
            kept.last_id += 1;
            let id = kept.last_id;
            let job = Job {
                tools: tools.clone(),
                req: req.clone(),
                cancel: cancel.clone(),
            };
            kept.jobs.insert(id, job);
            // In here too, so that the list is in the order of the ids.
            self.views.send_modify(|views| {
                views.push(JobView {
                    id,
                    title: req.name.clone(),
                    step: Step::Java,
                    done: 0,
                    total: None,
                    state: JobState::Active,
                    server_id: None,
                });
            });
            id
        };
        let entry = Entry {
            views: self.views.clone(),
            id,
            settled: false,
        };
        let provider = (self.providers)(req.kind, req.loader);
        tokio::spawn(run(entry, tools, provider, req, cancel));
        id
    }

    /// The list of jobs, oldest first, and every change to it.
    pub fn watch(&self) -> watch::Receiver<Vec<JobView>> {
        self.views.subscribe()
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

async fn run(
    mut entry: Entry,
    tools: Tools,
    provider: Box<dyn Provider>,
    req: InstallRequest,
    cancel: CancellationToken,
) {
    let (tx, mut rx) = mpsc::unbounded_channel();
    let result = {
        let mut work = std::pin::pin!(install_from(&tools, provider.as_ref(), req, tx, cancel));
        loop {
            // Progress first, so that what an installer prints does not pile up.
            tokio::select! {
                biased;
                Some(progress) = rx.recv() => entry.progress(progress),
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
    settled: bool,
}

impl Entry {
    fn progress(&self, progress: Progress) {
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
            }
            Progress::Log(_) => {}
        }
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
