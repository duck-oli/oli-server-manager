//! The schedules of the servers: when each is due, and the steps that are then
//! done one after the other.
//!
//! It works while no one watches. So before each step it looks at what is written
//! at that moment, and a run that the user ended does nothing more: rather a run
//! too few than a server that starts against the user's will.

mod revive;
mod run;
mod when;

use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime};

use async_trait::async_trait;
use tokio::sync::{Notify, OwnedMutexGuard, broadcast, oneshot, watch};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

use crate::backup::{Auto, Cause};
use crate::plans::{
    AUTO_BACKUP, BadSchedule, LastRun, PlanStore, Plans, Power, RunResult, Schedule, Step,
};
use crate::run::{RunSnapshot, RunState, StartError};
use crate::store::{AppSettings, read_json, write_json};
use crate::{Error, Result};

use run::{Kind, Lane, Run, is_on, kind_of, nap, pass};
pub use when::{Clock, Local, WindowsClock, next};

/// What is later than this is not done any more.
const LATE: Duration = Duration::from_secs(5 * 60);
/// A clock that is set back by no more than this repeats nothing. One that is set
/// back further was wrong before, and all is counted anew.
const SET_BACK: Duration = Duration::from_secs(60 * 60);
/// How long a schedule, or the restart after a crash, keeps the others from
/// starting their servers: a PC at home does not stand many that start at once.
pub const START_TURN: Duration = Duration::from_secs(3 * 60);
/// How many messages wait for someone who does not listen.
const TOLD: usize = 64;

/// What the schedules do to the servers and know of them.
///
/// A run that the user ends lets go of `start` and `stop` at once, and nothing may
/// be begun after that. `backup` is never let go of. What ends because the user
/// ended it elsewhere is `Error::Cancelled`, which is no failure.
#[async_trait]
pub trait Hands: Send + Sync {
    /// The ids of all listed servers. Asked for often, and like `state` without
    /// calling back.
    fn servers(&self) -> Vec<String>;
    fn state(&self, id: &str) -> watch::Receiver<RunSnapshot>;
    /// Types a line to this run of the server and to no other.
    fn send(&self, id: &str, run: u64, line: &str) -> Result<()>;
    /// How often a server was told to stay off, by the user or because the app or
    /// Windows ends: not by a schedule. Like `state` in how it is asked for.
    fn stops(&self, id: &str) -> u64;
    /// Returns once players can join. `Cancelled` if the server was told to stay off
    /// since `stops` was what the function of that name gave.
    async fn start(&self, id: &str, stops: u64) -> Result<(), StartError>;
    /// `start` of a server whose run `crashed` has just ended by itself. Too little
    /// memory that was accepted for that run is accepted again.
    async fn start_after_crash(&self, id: &str, crashed: u64, stops: u64)
    -> Result<(), StartError>;
    /// Returns once it is off. If it `starts_again`, `start` follows unless the
    /// user ends the run meanwhile: no backup is made in between, and too little
    /// memory that was accepted is accepted again.
    async fn stop(&self, id: &str, starts_again: bool) -> Result<()>;
    /// What follows a `stop` that `starts_again` is over, whatever came of it. A
    /// server that was not started since stays off.
    fn restart_over(&self, id: &str);
    async fn backup(&self, id: &str, cause: Cause) -> Result<Auto>;
    /// Before a server is stopped that the run backs up while it is off and
    /// then starts again: fails if that backup could not be made for lack of
    /// rights. Nothing is stopped then, and it is told like a backup that
    /// failed.
    async fn ask_before_stop(&self, id: &str, cause: Cause) -> Result<()>;
}

/// A run that goes on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Running {
    pub server_id: String,
    pub schedule_id: String,
    /// Counted from 0, like that of `RunResult::Failed`.
    pub step: usize,
    /// That step, as the run has it: what is edited meanwhile is not in it.
    pub doing: Step,
    /// When the wait that this step is will be over.
    pub until: Option<SystemTime>,
}

/// What the app has to stay for although nobody has it open.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Keepers {
    /// A schedule may do something whether its server is on or not.
    always: bool,
    /// The servers whose schedules do something only while they are on.
    while_on: Vec<String>,
}

impl Keepers {
    /// Whether it is so with the servers as they are now.
    pub fn keep_app(&self, state: impl Fn(&str) -> watch::Receiver<RunSnapshot>) -> bool {
        let mut servers = self.while_on.iter();
        self.always || servers.any(|id| is_on(&state(id).borrow().state))
    }
}

/// What the schedules come to, as one look has found it.
#[derive(Debug, Clone)]
pub struct Ahead {
    /// When each schedule that is on is due next, by server and by schedule.
    pub due: HashMap<String, HashMap<String, SystemTime>>,
    pub keepers: Keepers,
    /// By which clock that was counted: when it was, and what the clock on the wall
    /// shows at each of these times.
    seen: SystemTime,
    walls: Vec<(SystemTime, Local)>,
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
    /// It crashed, and could not be started again.
    NotRevived {
        server_id: String,
        /// Like that of `RunResult::Failed`.
        kind: String,
    },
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
    /// Whose turn it is to start a server, among all servers. It is waited for in
    /// the order of asking, and only by one who has the turn of its own server:
    /// who has this one never waits for that.
    starts: Arc<tokio::sync::Mutex<()>>,
    running: watch::Sender<Vec<Running>>,
    /// Another number each time `work` has seen to what is due.
    looked: watch::Sender<u64>,
    /// How many starts after a crash are still to come or under way.
    reviving: AtomicUsize,
    told: broadcast::Sender<Told>,
}

struct Inner {
    /// Since when none is begun, see [`Schedules::hold`].
    held: Option<SystemTime>,
    /// Since when what became due is still to begin, however late that is, of the
    /// servers that are not known yet: from the app before this one.
    owed: Owed,
    /// Where that is on the disk, and as it stands there.
    note: Option<(PathBuf, Owed)>,
    servers: BTreeMap<String, Known>,
    /// Which state of the store the plans are from.
    read: u64,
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

/// By server, since when what became due there has not begun as none was to begin.
type Owed = BTreeMap<String, SystemTime>;

/// What is known of a listed server.
#[derive(Default)]
struct Known {
    /// As they could be read last.
    schedules: Vec<Planned>,
    /// The kind of error if they cannot be read now. Nothing is begun then.
    unread: Option<String>,
    /// They were read once.
    is_read: bool,
    /// What became due since then begins once they can be read, however late.
    owes: Option<SystemTime>,
    lane: Arc<Lane>,
    /// Cancelled when it is no longer listed.
    gone: CancellationToken,
    is_looked_after: bool,
}

struct Planned {
    schedule: Schedule,
    /// `None` for one that is off.
    due: Option<SystemTime>,
    /// What the clock on the wall showed for `due` when that was counted. It shows
    /// something else once the time zone is another one.
    wall: Option<Local>,
    /// The same for the last time that it was done.
    done: Option<Local>,
}

impl Planned {
    fn new(schedule: Schedule, now: SystemTime, clock: &dyn Clock) -> Planned {
        let mut planned = Planned {
            schedule,
            due: None,
            wall: None,
            done: None,
        };
        if planned.schedule.on {
            planned.count(now, clock);
        }
        planned
    }

    /// Finds out when it is due after `now`, but not for what was done already.
    fn count(&mut self, now: SystemTime, clock: &dyn Clock) {
        let mut due = next(&self.schedule.when, now, clock);
        if self.done == Some(clock.local(due)) {
            due = next(&self.schedule.when, due, clock);
        }
        self.due = Some(due);
        self.wall = Some(clock.local(due));
    }
}

type StartTurn = OwnedMutexGuard<()>;

/// The turn of the one who starts a server. Dropped, it lets the next server go
/// once this one is not starting any more.
struct Lease(oneshot::Sender<()>);

impl Lease {
    /// Whether the others wait no more: what is started now is started with
    /// theirs.
    fn is_over(&self) -> bool {
        self.0.is_closed()
    }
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
                held: None,
                owed: Owed::new(),
                note: None,
                servers: BTreeMap::new(),
                read: *plans.changed().borrow(),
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
            starts: Arc::default(),
            running: watch::Sender::new(Vec::new()),
            looked: watch::Sender::new(0),
            reviving: AtomicUsize::new(0),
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
            self.looked.send_modify(|times| *times += 1);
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

    /// When each schedule that is on is due next, by server and by schedule.
    pub fn due(&self) -> HashMap<String, HashMap<String, SystemTime>> {
        self.refreshed().due()
    }

    /// Does a schedule once now, also one that is off. Nothing happens if it goes
    /// on already or was deleted meanwhile.
    pub fn run_now(&self, id: &str, schedule: &str) -> Result<()> {
        let mut inner = self.refreshed();
        // It would wait, and be gone with the app that is started again.
        if inner.held.is_some() {
            return Err(Error::SchedulesHeld);
        }
        let now = inner.seen;
        let Inner {
            servers, active, ..
        } = &mut *inner;
        let known = servers
            .get_mut(id)
            .ok_or_else(|| Error::UnknownServer(id.to_string()))?;
        if known.unread.is_some() {
            // For the error itself, but they may be readable by now.
            let since = known.owes.filter(|_| !known.is_read).unwrap_or(now);
            known.adopt(self.plans.get(id)?, active, id, since, &*self.clock);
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

    /// Told each time [`Schedules::work`] has seen to what is due, after which
    /// [`Schedules::ahead`] may say something else.
    pub fn looked(&self) -> watch::Receiver<u64> {
        self.looked.subscribe()
    }

    pub fn told(&self) -> broadcast::Receiver<Told> {
        self.told.subscribe()
    }

    /// Has none begin until [`Self::go_on`], or until the app is started again: that
    /// they are held is in `file` before they are, and nothing is done if it cannot be
    /// written. `false`, with nothing done, while one goes on or is about to begin, or a
    /// server that crashed is to be started.
    pub fn hold(&self, file: &Path) -> Result<bool> {
        let mut inner = self.refreshed();
        let now = inner.seen;
        let is_due = |one: &Planned| one.due.is_some_and(|due| due <= now);
        if !inner.active.is_empty() || inner.planned().any(is_due) || self.is_reviving() {
            return Ok(false);
        }
        let servers = inner.servers.iter();
        // One that could not be read owes from before.
        let owed: Owed = servers
            .map(|(id, known)| (id.clone(), known.owes.unwrap_or(now)))
            .collect();
        write_json(file, &owed)?;
        inner.note = Some((file.to_path_buf(), owed));
        inner.held.get_or_insert(now);
        Ok(true)
    }

    /// What became due since [`Self::hold`] begins now, once. What a server owed from
    /// before that stays written down.
    pub fn go_on(&self) {
        let mut inner = self.lock();
        if let Some(held) = inner.held.take() {
            self.settle_note(&mut inner);
            for known in inner.servers.values_mut() {
                known.owes.get_or_insert(held);
            }
        }
        drop(inner);
        self.woken.notify_one();
    }

    /// To be called before [`Self::work`]: what became due since they were held by the
    /// app before this one begins, once and however long that was. It stays in `file`
    /// for each server until then, as its plans may not be readable now.
    pub fn take_up(&self, file: &Path) {
        let owed = match read_json::<Owed>(file) {
            Ok(None) => return,
            Ok(Some(owed)) => owed,
            Err(error) => {
                tracing::warn!(kind = error.kind(), "cannot read what is still due");
                return;
            }
        };
        let mut inner = self.lock();
        inner.owed.clone_from(&owed);
        inner.note = Some((file.to_path_buf(), owed));
    }

    /// Writes down what is still owed, if that is less than it was.
    fn settle_note(&self, inner: &mut Inner) {
        let servers = inner.servers.iter();
        let owed: Owed = servers
            .filter_map(|(id, known)| Some((id.clone(), known.owes?)))
            .collect();
        let Some((file, noted)) = &mut inner.note else {
            return;
        };
        if owed.is_empty() {
            remove_note(file);
            inner.note = None;
            return;
        }
        if *noted == owed {
            return;
        }
        match write_json(file, &owed) {
            Ok(()) => *noted = owed,
            Err(error) => tracing::warn!(kind = error.kind(), "cannot note what is still due"),
        }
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
        let (goes_on, keepers) = {
            let inner = self.refreshed();
            (!inner.active.is_empty(), inner.keepers())
        };
        goes_on || keepers.keep_app(|id| self.hands.state(id))
    }

    /// What is due and whose schedules the app has to stay for, beside a run that goes
    /// on: both as they are at one moment.
    pub fn ahead(&self) -> Ahead {
        let inner = self.refreshed();
        let walls = inner
            .planned()
            .filter_map(|one| Some((one.due?, one.wall?)));
        Ahead {
            due: inner.due(),
            keepers: inner.keepers(),
            seen: inner.seen,
            walls: walls.collect(),
        }
    }

    /// Whether the clock and the time zone are still those by which this was counted.
    /// Never waits.
    pub fn is_by_this_clock(&self, ahead: &Ahead) -> bool {
        let now = self.clock.now();
        let is_set_back = now + SET_BACK < ahead.seen;
        // What was due before the time zone changed stays so.
        let to_come = |due: SystemTime| due > now;
        let mut walls = ahead.walls.iter().filter(|(due, _)| to_come(*due));
        !is_set_back && walls.all(|(due, wall)| self.clock.local(*due) == *wall)
    }

    /// The runs that are to begin now, each with its place in the line, so that
    /// those of the same time go in their order.
    fn begin_due(&self) -> Vec<Run> {
        let mut inner = self.refreshed();
        if inner.held.is_some() {
            return Vec::new();
        }
        let now = inner.seen;
        let late = now - LATE;
        let mut due = Vec::new();
        let mut missed = Vec::new();
        for (id, known) in &mut inner.servers {
            if known.unread.is_some() {
                continue;
            }
            // Of a clock that was wrong nothing is taken.
            let from = known.owes.take().map_or(late, |owes| owes.min(late));
            for planned in &mut known.schedules {
                let Some(first) = planned.due.filter(|at| *at <= now) else {
                    continue;
                };
                let schedule = &planned.schedule;
                let in_time = self.in_time(schedule, first, from, now);
                if in_time.is_some() || schedule.id == AUTO_BACKUP {
                    due.push((id.clone(), schedule.clone()));
                    planned.done = Some(self.clock.local(in_time.unwrap_or(first)));
                } else {
                    missed.push((id.clone(), schedule.id.clone(), first));
                }
                planned.count(now, &*self.clock);
            }
        }
        let mut runs = std::mem::take(&mut inner.ready);
        let asked = self.number();
        for (id, schedule) in due {
            runs.extend(self.begin(&mut inner, &id, schedule, asked));
        }
        self.settle_note(&mut inner);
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

    /// When it was due since `from`, at `first` or once more after it.
    fn in_time(
        &self,
        schedule: &Schedule,
        first: SystemTime,
        from: SystemTime,
        now: SystemTime,
    ) -> Option<SystemTime> {
        // `next` is later than what it is given, and all that is due is so at a
        // full second.
        let second = Duration::from_secs(1);
        let since = (from - second).max(first - second);
        let mut at = next(&schedule.when, since, &*self.clock);
        if at < from {
            at = next(&schedule.when, at, &*self.clock);
        }
        (at <= now).then_some(at)
    }

    /// `None` if it goes on already.
    fn begin(&self, inner: &mut Inner, id: &str, schedule: Schedule, asked: u64) -> Option<Run> {
        if inner.active.iter().any(|one| one.is(id, &schedule.id)) {
            return None;
        }
        let lane = inner.servers.get(id)?.lane.clone();
        let doing = schedule.steps.first()?.clone();
        let first = Kind::of(&doing);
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
                doing,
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
        if inner.held.is_some() {
            return nap(Duration::MAX);
        }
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
        let written = *self.plans.changed().borrow();
        let is_changed = std::mem::replace(&mut inner.read, written) != written;
        let owed = std::mem::take(&mut inner.owed);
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
                Entry::Vacant(place) => {
                    // From before the clock was set back it is nothing to go by.
                    let owes = owed.get(&id).copied().filter(|since| *since <= now);
                    let known = Known {
                        owes,
                        ..Known::default()
                    };
                    (place.insert(known), true)
                }
                Entry::Occupied(place) => (place.into_mut(), false),
            };
            if !(is_new || is_changed || known.unread.is_some()) {
                continue;
            }
            match self.plans.get(&id) {
                Ok(plans) => {
                    let owes = known.owes.filter(|_| !known.is_read);
                    let since = owes.unwrap_or(now);
                    known.adopt(plans, active, &id, since, &*self.clock);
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
        let is_set_back = now + SET_BACK < inner.latest;
        inner.latest = match is_set_back {
            true => now,
            false => inner.latest.max(now),
        };
        // What was due before the time zone changed stays so.
        let is_ahead = |one: &Planned| one.due.is_some_and(|due| due > now);
        let is_moved = inner
            .planned()
            .any(|one| is_ahead(one) && one.due.map(|due| self.clock.local(due)) != one.wall);
        if !(is_set_back || is_moved) {
            return;
        }
        let known = inner.servers.values_mut();
        for planned in known.flat_map(|known| &mut known.schedules) {
            if is_set_back {
                planned.done = None;
            }
            if is_ahead(planned) {
                planned.count(now, &*self.clock);
            }
        }
    }

    /// The turn to start a server. Dropping it lets the next server go.
    async fn start_turn(&self) -> StartTurn {
        self.starts.clone().lock_owned().await
    }

    /// Gives the turn to the one who starts this server now, for `START_TURN`
    /// at most: a server that is not ready by then goes on starting, and only
    /// the others wait no more.
    fn lease(&self, turn: StartTurn, id: &str) -> Lease {
        let (lease, dropped) = oneshot::channel::<()>();
        let clock = self.clock.clone();
        let mut state = self.hands.state(id);
        let before = state.borrow().last_run;
        // Not with the one who starts: a server that it launched and then let
        // go of is still starting, or stopping already.
        tokio::spawn(async move {
            let _turn = turn;
            let settled = async {
                let _ = dropped.await;
                // If nothing was launched, there is nothing to wait for,
                // whatever others do to the server.
                let is_settled = |now: &RunSnapshot| {
                    now.last_run == before
                        || matches!(now.state, RunState::Running { .. })
                        || now.state.is_off()
                };
                // Without a sender it stays as it is.
                let _ = state.wait_for(is_settled).await;
            };
            tokio::select! {
                () = settled => {}
                _ = pass(&*clock, START_TURN, |_| {}) => {}
            }
        });
        Lease(lease)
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

    fn show(&self, number: u64, step: usize, doing: &Step, until: Option<SystemTime>) {
        let mut inner = self.lock();
        let mut active = inner.active.iter_mut();
        if let Some(one) = active.find(|one| one.number == number) {
            one.shown.step = step;
            one.shown.doing.clone_from(doing);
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

    fn due(&self) -> HashMap<String, HashMap<String, SystemTime>> {
        let of = |known: &Known| {
            let on = known.schedules.iter();
            on.filter_map(|one| Some((one.schedule.id.clone(), one.due?)))
                .collect()
        };
        let servers = self.servers.iter();
        servers.map(|(id, known)| (id.clone(), of(known))).collect()
    }

    fn keepers(&self) -> Keepers {
        let mut keepers = Keepers::default();
        for (id, known) in &self.servers {
            let mut on = known.schedules.iter().filter(|one| one.due.is_some());
            if on
                .clone()
                .any(|one| !one.schedule.only_running || one.schedule.steps.iter().any(may_start))
            {
                keepers.always = true;
            } else if on.next().is_some() {
                keepers.while_on.push(id.clone());
            }
        }
        keepers
    }
}

impl Known {
    fn find(&self, schedule: &str) -> Option<&Planned> {
        self.schedules
            .iter()
            .find(|one| one.schedule.id == schedule)
    }

    /// Takes over what could be read. What was changed in when it is due counts
    /// from `now` on, and nothing from before its last run: another version of the app
    /// may have done it meanwhile. Runs of what was deleted or switched off end.
    fn adopt(
        &mut self,
        plans: Plans,
        active: &[Active],
        server: &str,
        now: SystemTime,
        clock: &dyn Clock,
    ) {
        self.unread = None;
        self.is_read = true;
        let schedules: Vec<_> = plans
            .schedules
            .into_iter()
            .map(|schedule| match self.find(&schedule.id) {
                Some(&Planned {
                    schedule: ref old,
                    due,
                    wall,
                    done,
                }) if old.on && schedule.on && old.when == schedule.when => Planned {
                    schedule,
                    due,
                    wall,
                    done,
                },
                _ => {
                    // Of a clock that was wrong nothing is taken.
                    let last = schedule.last.as_ref();
                    let last = last.map_or(now, |last| last.at.min(clock.now()));
                    Planned::new(schedule, now.max(last), clock)
                }
            })
            .collect();
        let before = std::mem::replace(&mut self.schedules, schedules);
        end(active, server, |id| {
            let mut before = before.iter().map(|old| &old.schedule);
            before.any(|old| {
                old.id == id
                    && match self.find(id) {
                        Some(new) => old.on && !new.schedule.on,
                        None => true,
                    }
            })
        });
    }
}

fn remove_note(file: &Path) {
    if let Err(error) = std::fs::remove_file(file)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!(kind = %error.kind(), "cannot remove the note of what is due");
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
