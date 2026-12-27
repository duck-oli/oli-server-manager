//! The schedules of the servers: when each is due, and the steps that are then
//! done one after the other.
//!
//! It works while no one watches. So before each step it looks at what is written
//! at that moment, and a run that the user ended does nothing more: rather a run
//! too few than a server that starts against the user's will.

mod revive;
mod run;
mod when;

use std::collections::BTreeMap;
use std::collections::btree_map::Entry;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime};

use async_trait::async_trait;
use tokio::sync::{Notify, broadcast, watch};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

use crate::backup::{Auto, Cause};
use crate::plans::{
    AUTO_BACKUP, BadSchedule, LastRun, PlanStore, Plans, Power, RunResult, Schedule, Step,
};
use crate::run::{RunSnapshot, StartError};
use crate::store::AppSettings;
use crate::{Error, Result};

use run::{Kind, Lane, Run, is_on, kind_of, nap};
pub use when::{Clock, Local, WindowsClock, next};

/// What is later than this is not done any more.
const LATE: Duration = Duration::from_secs(5 * 60);
/// A clock that is set back by no more than this repeats nothing. One that is set
/// back further was wrong before, and all is counted anew.
const SET_BACK: Duration = Duration::from_secs(60 * 60);
/// How many messages wait for someone who does not listen.
const TOLD: usize = 64;

/// What the schedules do to the servers and know of them.
///
/// A run that the user ends lets go of `start`, `stop` and `restart` at once.
/// Nothing may be begun after that: a `restart` that only waits for the server to
/// stop must not start it then. `backup` is never let go of. What ends because the
/// user ended it elsewhere is `Error::Cancelled`, which is no failure.
#[async_trait]
pub trait Hands: Send + Sync {
    /// The ids of all listed servers. Asked for often, and like `state` without
    /// calling back.
    fn servers(&self) -> Vec<String>;
    fn state(&self, id: &str) -> watch::Receiver<RunSnapshot>;
    /// Types a line to this run of the server and to no other.
    fn send(&self, id: &str, run: u64, line: &str) -> Result<()>;
    /// Returns once players can join.
    async fn start(&self, id: &str) -> Result<(), StartError>;
    /// Returns once it is off.
    async fn stop(&self, id: &str) -> Result<()>;
    /// Starts a server that is off as well. Returns once players can join.
    async fn restart(&self, id: &str) -> Result<(), StartError>;
    async fn backup(&self, id: &str, cause: Cause) -> Result<Auto>;
}

/// A run that goes on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Running {
    pub server_id: String,
    pub schedule_id: String,
    /// Counted from 0, like that of `RunResult::Failed`.
    pub step: usize,
    /// When the wait that this step is will be over.
    pub until: Option<SystemTime>,
}

/// What the user has to hear of.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Told {
    Failed {
        server_id: String,
        schedule_id: String,
    },
    /// The server crashed so often that it is not started again.
    CrashLoop { server_id: String },
}

pub struct Schedules {
    plans: Arc<PlanStore>,
    hands: Arc<dyn Hands>,
    clock: Arc<dyn Clock>,
    settings: Arc<dyn Fn() -> AppSettings + Send + Sync>,
    inner: Mutex<Inner>,
    /// Woken when a run waits in `Inner::ready`.
    woken: Notify,
    numbers: AtomicU64,
    running: watch::Sender<Vec<Running>>,
    told: broadcast::Sender<Told>,
}

struct Inner {
    servers: BTreeMap<String, Known>,
    /// Tells that some plans were written.
    changed: watch::Receiver<u64>,
    active: Vec<Active>,
    /// Runs that `work` is to begin.
    ready: Vec<Run>,
    /// What the clock showed last, and the latest it ever did.
    seen: SystemTime,
    latest: SystemTime,
    /// How often the clock was found further on than it can be while the PC is
    /// awake.
    sleeps: u64,
}

/// What is known of a listed server.
#[derive(Default)]
struct Known {
    /// As they could be read last.
    schedules: Vec<Planned>,
    /// The kind of error if they cannot be read now. Nothing is begun then.
    unread: Option<String>,
    lane: Arc<Lane>,
    /// Cancelled when it is no longer listed.
    gone: CancellationToken,
    is_looked_after: bool,
}

struct Planned {
    schedule: Schedule,
    /// `None` for one that is off.
    due: Option<SystemTime>,
}

struct Active {
    number: u64,
    shown: Running,
    stopped: CancellationToken,
}

impl Active {
    fn is(&self, server: &str, schedule: &str) -> bool {
        self.shown.server_id == server && self.shown.schedule_id == schedule
    }
}

impl Schedules {
    pub fn new(
        plans: Arc<PlanStore>,
        hands: Arc<dyn Hands>,
        clock: Arc<dyn Clock>,
        settings: Arc<dyn Fn() -> AppSettings + Send + Sync>,
    ) -> Arc<Schedules> {
        let now = clock.now();
        Arc::new(Schedules {
            inner: Mutex::new(Inner {
                servers: BTreeMap::new(),
                changed: plans.changed(),
                active: Vec::new(),
                ready: Vec::new(),
                seen: now,
                latest: now,
                sleeps: 0,
            }),
            plans,
            hands,
            clock,
            settings,
            woken: Notify::new(),
            numbers: AtomicU64::new(0),
            running: watch::Sender::new(Vec::new()),
            told: broadcast::Sender::new(TOLD),
        })
    }

    /// Does what is due until it is dropped, and with it the runs that go on, but
    /// for a backup that has begun. Only one may work at a time.
    pub async fn work(self: Arc<Self>) {
        let mut changed = self.plans.changed();
        let mut tasks = JoinSet::new();
        loop {
            for run in self.begin_due() {
                tasks.spawn(self.clone().go(run));
            }
            for (id, lane, gone) in self.take_new_servers() {
                tasks.spawn(self.clone().look_after(id, lane, gone));
            }
            // Without the store of the plans, which is ours, `changed` would end.
            tokio::select! {
                _ = changed.changed() => {}
                () = self.woken.notified() => {}
                () = tokio::time::sleep(self.until_due()) => {}
                Some(_) = tasks.join_next() => {}
            }
        }
    }

    /// When a schedule is due next. `None` if it is off or not there.
    pub fn next_of(&self, id: &str, schedule: &str) -> Option<SystemTime> {
        self.refreshed().servers.get(id)?.find(schedule)?.due
    }

    /// Does a schedule once now, also one that is off. Nothing happens if it goes
    /// on already or was deleted meanwhile.
    pub fn run_now(&self, id: &str, schedule: &str) -> Result<()> {
        let mut inner = self.refreshed();
        let known = inner
            .servers
            .get(id)
            .ok_or_else(|| Error::UnknownServer(id.to_string()))?;
        if known.unread.is_some() {
            // For the error itself. If they can be read by now, all is well.
            self.plans.get(id)?;
        }
        let Some(planned) = known.find(schedule) else {
            return Ok(());
        };
        let schedule = planned.schedule.clone();
        schedule.check()?;
        if schedule.steps.is_empty() {
            return Err(Error::BadSchedule(BadSchedule::NoSteps));
        }
        if let Some(run) = self.begin(&mut inner, id, schedule, self.number()) {
            inner.ready.push(run);
            self.publish(&inner);
            self.woken.notify_one();
        }
        Ok(())
    }

    /// Ends the run of a schedule that goes on. What has begun of stopping or
    /// starting a server, and a backup, goes on.
    pub fn stop(&self, id: &str, schedule: &str) {
        let inner = self.lock();
        for active in inner.active.iter().filter(|one| one.is(id, schedule)) {
            active.stopped.cancel();
        }
    }

    pub fn running(&self) -> watch::Receiver<Vec<Running>> {
        self.running.subscribe()
    }

    pub fn told(&self) -> broadcast::Receiver<Told> {
        self.told.subscribe()
    }

    /// Whether any schedule is due before this much time has gone by.
    pub fn due_within(&self, span: Duration) -> bool {
        let inner = self.refreshed();
        let end = inner.seen + span;
        inner
            .planned()
            .filter_map(|one| one.due)
            .any(|due| due <= end)
    }

    /// Whether the app has to stay although no server is on: something goes on, or
    /// a schedule may do something to a server as it is.
    pub fn keeps_app(&self) -> bool {
        let inner = self.refreshed();
        !inner.active.is_empty()
            || inner.servers.iter().any(|(id, known)| {
                let mut on = known.schedules.iter().filter(|one| one.due.is_some());
                on.any(|one| {
                    !one.schedule.only_running
                        || one.schedule.steps.iter().any(may_start)
                        || is_on(&self.hands.state(id).borrow().state)
                })
            })
    }

    /// The runs that are to begin now, each with its place in the line, so that
    /// those of the same time go in their order.
    fn begin_due(&self) -> Vec<Run> {
        let mut inner = self.refreshed();
        let now = inner.seen;
        let mut due = Vec::new();
        let mut missed = Vec::new();
        for (id, known) in &mut inner.servers {
            if known.unread.is_some() {
                continue;
            }
            for Planned { schedule, due: at } in &mut known.schedules {
                let Some(first) = at.filter(|at| *at <= now) else {
                    continue;
                };
                *at = Some(next(&schedule.when, now, &*self.clock));
                if schedule.id == AUTO_BACKUP || self.is_in_time(schedule, first, now) {
                    due.push((id.clone(), schedule.clone()));
                } else {
                    missed.push((id.clone(), schedule.id.clone(), first));
                }
            }
        }
        let mut runs = std::mem::take(&mut inner.ready);
        let asked = self.number();
        for (id, schedule) in due {
            runs.extend(self.begin(&mut inner, &id, schedule, asked));
        }
        missed.retain(|(id, schedule, _)| !inner.active.iter().any(|one| one.is(id, schedule)));
        self.publish(&inner);
        drop(inner);
        for (id, schedule, at) in missed {
            tracing::info!(server = %id, %schedule, "schedule missed");
            let result = RunResult::Missed;
            self.note(&id, &schedule, LastRun { at, result });
        }
        runs
    }

    /// Whether it was due at most `LATE` ago, at `first` or once more since.
    fn is_in_time(&self, schedule: &Schedule, first: SystemTime, now: SystemTime) -> bool {
        // `next` is later than what it is given, and all that is due is so at a
        // full second.
        let since = (now - LATE - Duration::from_secs(1)).max(first - Duration::from_secs(1));
        let mut at = next(&schedule.when, since, &*self.clock);
        if now.duration_since(at).is_ok_and(|late| late > LATE) {
            at = next(&schedule.when, at, &*self.clock);
        }
        at <= now
    }

    /// `None` if it goes on already.
    fn begin(&self, inner: &mut Inner, id: &str, schedule: Schedule, asked: u64) -> Option<Run> {
        if inner.active.iter().any(|one| one.is(id, &schedule.id)) {
            return None;
        }
        let lane = inner.servers.get(id)?.lane.clone();
        let first = schedule.steps.first().map(Kind::of)?;
        let run = Run {
            number: self.number(),
            server: id.to_string(),
            began: inner.seen,
            stopped: CancellationToken::new(),
            first: Some(lane.place(asked, first)),
            lane,
            sleeps: inner.sleeps,
            schedule,
        };
        inner.active.push(Active {
            number: run.number,
            shown: Running {
                server_id: id.to_string(),
                schedule_id: run.schedule.id.clone(),
                step: 0,
                until: None,
            },
            stopped: run.stopped.clone(),
        });
        Some(run)
    }

    fn take_new_servers(&self) -> Vec<(String, Arc<Lane>, CancellationToken)> {
        let mut inner = self.lock();
        let known = inner.servers.iter_mut();
        known
            .filter_map(|(id, known)| {
                let is_old = std::mem::replace(&mut known.is_looked_after, true);
                (!is_old).then(|| (id.clone(), known.lane.clone(), known.gone.clone()))
            })
            .collect()
    }

    /// How long nothing is due. It is looked again before long all the same: the
    /// clock can be set, the PC can sleep, and servers come and go.
    fn until_due(&self) -> Duration {
        let inner = self.lock();
        let readable = inner.servers.values().filter(|one| one.unread.is_none());
        let due = readable
            .flat_map(|one| &one.schedules)
            .filter_map(|one| one.due)
            .min();
        nap(due.map_or(Duration::MAX, |due| {
            due.duration_since(inner.seen).unwrap_or_default()
        }))
    }

    /// What is known, as it is at this moment.
    fn refreshed(&self) -> MutexGuard<'_, Inner> {
        let mut inner = self.lock();
        self.look_at_clock(&mut inner);
        let now = inner.seen;
        let listed = self.hands.servers();
        // Before the plans are read: what is written after that is read next time.
        let is_changed = inner.changed.has_changed().unwrap_or(false);
        inner.changed.mark_unchanged();
        let Inner {
            servers, active, ..
        } = &mut *inner;
        servers.retain(|id, known| {
            let is_listed = listed.contains(id);
            if !is_listed {
                known.gone.cancel();
                end(active, id, |_| true);
            }
            is_listed
        });
        for id in listed {
            let (known, is_new) = match servers.entry(id.clone()) {
                Entry::Vacant(place) => (place.insert(Known::default()), true),
                Entry::Occupied(place) => (place.into_mut(), false),
            };
            if !(is_new || is_changed || known.unread.is_some()) {
                continue;
            }
            match self.plans.get(&id) {
                Ok(plans) => {
                    known.unread = None;
                    let ended = known.adopt(plans, now, &*self.clock);
                    end(active, &id, |schedule| {
                        ended.iter().any(|one| one == schedule)
                    });
                }
                Err(error) => {
                    let kind = kind_of(&error);
                    if known.unread.is_none() {
                        tracing::warn!(server = %id, kind, "cannot read the plans");
                    }
                    known.unread = Some(kind);
                }
            }
        }
        inner
    }

    /// Notes what the clock shows and what became of it since the last time.
    fn look_at_clock(&self, inner: &mut Inner) {
        let now = self.clock.now();
        if now > inner.seen + LATE {
            inner.sleeps += 1;
        }
        inner.seen = now;
        if now + SET_BACK < inner.latest {
            inner.latest = now;
            let known = inner.servers.values_mut();
            for planned in known.flat_map(|known| &mut known.schedules) {
                if planned.due.is_some() {
                    planned.due = Some(next(&planned.schedule.when, now, &*self.clock));
                }
            }
        }
        inner.latest = inner.latest.max(now);
    }

    fn sleeps(&self) -> u64 {
        let mut inner = self.lock();
        self.look_at_clock(&mut inner);
        inner.sleeps
    }

    /// The kind of error if the plans of the server cannot be read now. Runs that
    /// are not wanted any more are stopped once this returns.
    fn unread(&self, id: &str) -> Option<String> {
        self.refreshed().servers.get(id)?.unread.clone()
    }

    /// Larger than any before.
    fn number(&self) -> u64 {
        self.numbers.fetch_add(1, Ordering::Relaxed)
    }

    fn show(&self, number: u64, step: usize, until: Option<SystemTime>) {
        let mut inner = self.lock();
        let mut active = inner.active.iter_mut();
        if let Some(one) = active.find(|one| one.number == number) {
            one.shown.step = step;
            one.shown.until = until;
        }
        self.publish(&inner);
    }

    fn unlist(&self, number: u64) {
        let mut inner = self.lock();
        inner.active.retain(|one| one.number != number);
        self.publish(&inner);
    }

    fn publish(&self, inner: &Inner) {
        let now: Vec<_> = inner.active.iter().map(|one| one.shown.clone()).collect();
        self.running.send_if_modified(|shown| {
            let is_new = *shown != now;
            *shown = now;
            is_new
        });
    }

    /// Writes down how a run ended, if its schedule is still there.
    fn note(&self, id: &str, schedule: &str, last: LastRun) {
        let written = self.plans.change(id, |plans| {
            let mut all = plans.schedules.iter_mut();
            if let Some(one) = all.find(|one| one.id == schedule) {
                one.last = Some(last);
            }
            Ok(())
        });
        if let Err(error) = written {
            let kind = kind_of(&error);
            tracing::warn!(server = %id, kind, "cannot note how a schedule ended");
        }
    }

    fn tell(&self, told: Told) {
        // No one has to listen.
        let _ = self.told.send(told);
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        // Nothing here is left half done by a panic that would matter: the plans
        // are read again.
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Inner {
    fn planned(&self) -> impl Iterator<Item = &Planned> {
        self.servers.values().flat_map(|known| &known.schedules)
    }
}

impl Known {
    fn find(&self, schedule: &str) -> Option<&Planned> {
        self.schedules
            .iter()
            .find(|one| one.schedule.id == schedule)
    }

    /// Takes over what is written now. What was changed in when it is due counts
    /// from now on. Gives the schedules that were deleted or switched off.
    fn adopt(&mut self, plans: Plans, now: SystemTime, clock: &dyn Clock) -> Vec<String> {
        let schedules: Vec<_> = plans
            .schedules
            .into_iter()
            .map(|schedule| {
                let due = match self.find(&schedule.id) {
                    _ if !schedule.on => None,
                    Some(old) if old.due.is_some() && old.schedule.when == schedule.when => old.due,
                    _ => Some(next(&schedule.when, now, clock)),
                };
                Planned { schedule, due }
            })
            .collect();
        let before = std::mem::replace(&mut self.schedules, schedules);
        before
            .into_iter()
            .filter(|old| match self.find(&old.schedule.id) {
                Some(new) => old.schedule.on && !new.schedule.on,
                None => true,
            })
            .map(|old| old.schedule.id)
            .collect()
    }
}

/// Stops those runs of a server that are of such a schedule.
fn end(active: &[Active], server: &str, is_ended: impl Fn(&str) -> bool) {
    for one in active {
        if one.shown.server_id == server && is_ended(&one.shown.schedule_id) {
            one.stopped.cancel();
        }
    }
}

/// Whether a step can turn on a server that is off.
fn may_start(step: &Step) -> bool {
    matches!(
        step,
        Step::Power {
            action: Power::Start | Power::Restart
        }
    )
}
