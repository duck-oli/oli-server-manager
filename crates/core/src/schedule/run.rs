//! One run of a schedule: its steps, one after the other, and the turns that the
//! runs of a server take.

use std::collections::BTreeSet;
use std::fmt::Debug;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use super::{Clock, Hands, LATE, Schedules, Told};
use crate::Error;
use crate::backup::{Auto, Cause};
use crate::plans::{AUTO_BACKUP, LastRun, Power, RunResult, Schedule, Step, When};
use crate::run::{RunSnapshot, RunState, StartError};

/// How long a time is waited for at a stretch: the clock can be set and the PC can
/// sleep meanwhile.
const LONGEST_NAP: Duration = Duration::from_secs(10);
const SHORTEST_NAP: Duration = Duration::from_millis(10);
/// How often, and how long apart, plans that cannot be read are tried before a
/// step is given up. Another program may hold the file for a moment.
const READ_TRIES: u32 = 5;
const READ_POLL: Duration = Duration::from_millis(200);

pub(super) fn nap(left: Duration) -> Duration {
    left.clamp(SHORTEST_NAP, LONGEST_NAP)
}

/// What a step does to the server. Of those that are due at the same time the
/// first here goes first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Kind {
    Backup,
    /// Also a wait, which does nothing.
    Message,
    Command,
    Stop,
    Start,
}

impl Kind {
    pub(super) fn of(step: &Step) -> Kind {
        match step {
            Step::Backup => Kind::Backup,
            Step::Say { .. } | Step::Wait { .. } => Kind::Message,
            Step::Command { .. } => Kind::Command,
            Step::Power {
                action: Power::Stop | Power::Restart,
            } => Kind::Stop,
            Step::Power {
                action: Power::Start,
            } => Kind::Start,
        }
    }
}

/// When it was asked for, what it is, and a number of its own.
type Key = (u64, Kind, u64);

#[derive(Default)]
struct Line {
    waiting: BTreeSet<Key>,
    inside: Vec<Key>,
    /// The one inside that does nothing to the server for now.
    resting: Option<Key>,
}

impl Line {
    /// Backups, commands and power go one at a time. A message only waits until
    /// the server is not being switched, or it would find it off.
    fn may_enter(&self, key: &Key) -> bool {
        let switches = |inside: &Key| inside.1 >= Kind::Stop && self.resting != Some(*inside);
        match key.1 {
            Kind::Message => !self.inside.iter().any(switches),
            _ => self.inside.is_empty() && self.waiting.first() == Some(key),
        }
    }
}

/// Where the runs of one server wait for their turn.
#[derive(Default)]
pub(super) struct Lane {
    line: watch::Sender<Line>,
    asked: AtomicU64,
}

impl Lane {
    /// A place in the line, among those that ask at the same time `at` by what it
    /// is.
    pub(super) fn place(self: &Arc<Self>, at: u64, kind: Kind) -> Place {
        let key = (at, kind, self.asked.fetch_add(1, Ordering::Relaxed));
        self.line.send_modify(|line| {
            line.waiting.insert(key);
        });
        Place {
            lane: self.clone(),
            key,
        }
    }
}

/// A place in the line or, once `turn` is over, the turn itself. Dropping it lets
/// the next one go.
pub(super) struct Place {
    lane: Arc<Lane>,
    key: Key,
}

impl Place {
    pub(super) async fn turn(self) -> Place {
        let mut line = self.lane.line.subscribe();
        loop {
            let entered = self.lane.line.send_if_modified(|line| {
                let may = line.may_enter(&self.key);
                if may {
                    line.waiting.remove(&self.key);
                    line.inside.push(self.key);
                }
                may
            });
            // The sender is ours, so it does not end.
            if entered || line.changed().await.is_err() {
                return self;
            }
        }
    }
}

impl Place {
    /// Waits for `work`, which does nothing to the server, with the turn in hand.
    /// Messages are let by meanwhile, and are over when this returns.
    pub(super) async fn resting<T>(&self, work: impl Future<Output = T>) -> T {
        let rest = Rest(self);
        self.lane
            .line
            .send_modify(|line| line.resting = Some(self.key));
        let done = work.await;
        drop(rest);
        let mut line = self.lane.line.subscribe();
        let is_alone = |line: &Line| line.inside.iter().all(|key| *key == self.key);
        // The sender is ours, so it does not end.
        let _ = line.wait_for(is_alone).await;
        done
    }
}

/// Ends the rest of a place, also if no one waits for it any more.
struct Rest<'a>(&'a Place);

impl Drop for Rest<'_> {
    fn drop(&mut self) {
        self.0.lane.line.send_modify(|line| line.resting = None);
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        self.lane.line.send_modify(|line| {
            line.waiting.remove(&self.key);
            line.inside.retain(|key| *key != self.key);
        });
    }
}

/// A run that has begun. What is edited meanwhile counts from the next one on.
pub(super) struct Run {
    pub(super) number: u64,
    pub(super) server: String,
    pub(super) schedule: Schedule,
    pub(super) began: SystemTime,
    /// Cancelled when the user stops it, or switches the schedule off or deletes
    /// it.
    pub(super) stopped: CancellationToken,
    pub(super) lane: Arc<Lane>,
    /// Its place for the first step.
    pub(super) first: Option<Place>,
    /// How often the PC had slept when it began.
    pub(super) sleeps: u64,
}

/// What a run has seen so far, by which a step is found to be still due.
#[derive(Clone, Copy)]
struct Seen {
    /// How often the PC had slept when the step before was over.
    sleeps: u64,
    /// The run of the server that a step of ours ended.
    ended: Option<u64>,
    /// How often the user had told the server to stop when the run began. Once it is
    /// more, the run neither ends nor starts the server: whatever that is by then is
    /// the later word of the user.
    stops: u64,
}

/// `Err` ends the run before its last step.
type Going<T = ()> = Result<T, RunResult>;

impl Run {
    /// Lets go of what is waited for once the run is stopped, and does not even
    /// begin with it then.
    async fn unless_stopped<T>(&self, work: impl Future<Output = T>) -> Going<T> {
        tokio::select! {
            biased;
            () = self.stopped.cancelled() => Err(RunResult::Stopped),
            done = work => Ok(done),
        }
    }

    fn is_auto_backup(&self) -> bool {
        self.schedule.id == AUTO_BACKUP
    }

    fn cause(&self) -> Cause {
        match self.schedule.when {
            When::Every { minutes } if self.is_auto_backup() => Cause::Every { minutes },
            _ => Cause::Schedule {
                name: self.schedule.name.clone(),
            },
        }
    }
}

/// Says that a restart is over, also if the run is ended in the middle of it.
struct Restarting<'a>(&'a dyn Hands, &'a str);

impl Drop for Restarting<'_> {
    fn drop(&mut self) {
        self.0.restart_over(self.1);
    }
}

/// Takes a run off the list of those that go on, also if it panics: it would
/// never be started again.
struct Listed<'a>(&'a Schedules, u64);

impl Drop for Listed<'_> {
    fn drop(&mut self) {
        self.0.unlist(self.1);
    }
}

impl Schedules {
    pub(super) async fn go(self: Arc<Self>, mut run: Run) {
        let listed = Listed(&self, run.number);
        let result = match self.steps(&mut run).await {
            Ok(result) | Err(result) => result,
        };
        tracing::info!(server = %run.server, schedule = %run.schedule.id, ?result, "schedule ended");
        let has_failed = matches!(result, RunResult::Failed { .. });
        let last = LastRun {
            at: run.began,
            result,
        };
        self.note(&run.server, &run.schedule.id, last);
        drop(listed);
        if has_failed {
            self.tell(Told::Failed {
                server_id: run.server,
                schedule_id: run.schedule.id,
            });
        }
    }

    async fn steps(&self, run: &mut Run) -> Going<RunResult> {
        let mut first = run.first.take();
        let run = &*run;
        let mut seen = Seen {
            sleeps: run.sleeps,
            ended: None,
            stops: self.hands.stops(&run.server),
        };
        let mut state = self.hands.state(&run.server);
        let mut result = RunResult::Done;
        for (index, step) in run.schedule.steps.iter().enumerate() {
            self.show(run.number, index, step, None);
            let place = first
                .take()
                .unwrap_or_else(|| run.lane.place(self.number(), Kind::of(step)));
            let turn = run.unless_stopped(place.turn()).await?;
            // This is so for a moment only, when the app starts.
            run.unless_stopped(until(&mut state, |now| *now != RunState::Unknown))
                .await?;
            let now = self.look(run, index, &state, seen).await?;
            // A backup that takes rights would end the run before the server
            // is started again, so it is asked about while it is still on.
            if stops(step)
                && !now.state.is_off()
                && backs_up_before_a_start(&run.schedule.steps[index + 1..])
            {
                let asked = self.hands.ask_before_stop(&run.server, run.cause());
                if let Err(error) = run.unless_stopped(asked).await? {
                    return Err(ended_by(index, &error));
                }
            }
            match step {
                Step::Say { text } => self.send(run, index, &now, &format!("say {text}"))?,
                Step::Command { text } => {
                    let ends = stops(step);
                    if ends {
                        self.is_last_word(run, seen)?;
                    }
                    self.send(run, index, &now, text)?;
                    if ends {
                        seen.ended = now.run.or(seen.ended);
                    }
                }
                Step::Wait { seconds } => {
                    drop(turn);
                    let length = Duration::from_secs((*seconds).into());
                    let show = |until| self.show(run.number, index, step, Some(until));
                    let late = run.unless_stopped(self.pass(length, show)).await?;
                    if late > LATE {
                        return Err(RunResult::Missed);
                    }
                    seen.sleeps = self.sleeps();
                }
                Step::Power { action } => {
                    if *action == Power::Stop {
                        seen.ended = now.run.or(seen.ended);
                    }
                    self.switch(run, index, *action, &mut state, &turn, seen)
                        .await?;
                }
                Step::Backup => {
                    let (hands, server) = (self.hands.clone(), run.server.clone());
                    let cause = run.cause();
                    // It keeps its turn until it is over, even if the run is
                    // stopped: one that is let go of halfway could leave a server
                    // that does not save.
                    let backup = tokio::spawn(async move {
                        let _turn = turn;
                        hands.backup(&server, cause).await
                    });
                    match run.unless_stopped(backup).await? {
                        Ok(Ok(Auto::Made(_))) => {}
                        Ok(Ok(Auto::Nobody)) if run.schedule.steps.len() == 1 => {
                            result = RunResult::SkippedNobody;
                        }
                        Ok(Ok(Auto::Nobody)) => {}
                        Ok(Err(error)) => return Err(ended_by(index, &error)),
                        Err(_) => return Err(failed(index, "Panicked".to_string())),
                    }
                }
            }
        }
        Ok(result)
    }

    /// What the server does, if the step is still to be done: the user wants it,
    /// its time is not long over, and the server is on if it has to be.
    async fn look(
        &self,
        run: &Run,
        index: usize,
        state: &watch::Receiver<RunSnapshot>,
        seen: Seen,
    ) -> Going<RunSnapshot> {
        self.is_wanted(run, index).await?;
        // The time for this step is long over if the PC slept before it.
        if self.sleeps() != seen.sleeps && !run.is_auto_backup() {
            return Err(RunResult::Missed);
        }
        let now = state.borrow().clone();
        let ended_by_us = seen.ended.is_some() && now.last_run == seen.ended;
        if run.schedule.only_running && !is_on(&now.state) && !ended_by_us {
            return Err(match index {
                0 => RunResult::SkippedOff,
                _ => RunResult::Stopped,
            });
        }
        Ok(now)
    }

    /// Whether the user still wants it, by what is written at this moment.
    async fn is_wanted(&self, run: &Run, index: usize) -> Going {
        let mut tries = 0;
        loop {
            let unread = self.unread(&run.server);
            if run.stopped.is_cancelled() {
                return Err(RunResult::Stopped);
            }
            let Some(kind) = unread else {
                return Ok(());
            };
            tries += 1;
            if tries == READ_TRIES {
                return Err(failed(index, kind));
            }
            run.unless_stopped(tokio::time::sleep(READ_POLL)).await?;
        }
    }

    /// To the run of the server that `now` is about, and to no later one.
    fn send(&self, run: &Run, index: usize, now: &RunSnapshot, line: &str) -> Going {
        let to = match (&now.state, now.run) {
            (RunState::Starting { .. } | RunState::Running { .. }, Some(to)) => to,
            _ => return Err(RunResult::Stopped),
        };
        match self.hands.send(&run.server, to, line) {
            Ok(()) => Ok(()),
            Err(Error::NotRunning(_)) => Err(RunResult::Stopped),
            Err(error) => Err(ended_by(index, &error)),
        }
    }

    async fn switch(
        &self,
        run: &Run,
        index: usize,
        action: Power,
        state: &mut watch::Receiver<RunSnapshot>,
        turn: &Place,
        seen: Seen,
    ) -> Going {
        let id = &run.server;
        let now = state.borrow().state.clone();
        match action {
            // No one can tell it to stop.
            Power::Stop | Power::Restart if matches!(now, RunState::Left { .. }) => {
                Err(ended_by(index, &Error::RunsElsewhere(id.clone())))
            }
            Power::Stop if now.is_off() => Ok(()),
            Power::Stop => {
                if is_on(&now) {
                    self.is_last_word(run, seen)?;
                }
                self.turn_off(run, index, false).await
            }
            Power::Restart | Power::Start => {
                if action == Power::Start {
                    self.settle(run, state).await?;
                    // Nothing to do, so nothing to wait for.
                    if is_on(&state.borrow().state) {
                        return self.is_wanted(run, index).await;
                    }
                }
                // Messages to the server go on while it waits, and a restart
                // leaves it on until then.
                let before = state.borrow().last_run;
                let starts = turn.resting(self.start_turn());
                let waited = async {
                    // However short it was on.
                    let ran = state.wait_for(|now| is_on(&now.state) || now.last_run != before);
                    tokio::select! {
                        biased;
                        _ = ran, if action == Power::Start => None,
                        starts = starts => Some(starts),
                    }
                };
                let Some(starts) = run.unless_stopped(waited).await? else {
                    return self.started_by_others(run, index, state).await;
                };
                let lease = self.lease(starts, id);
                // Until the end of this step, however it comes.
                let mut _restarting = None;
                // Much can have been changed while it waited.
                let now = self.look(run, index, state, seen).await?;
                let _lease = match action {
                    Power::Restart if matches!(now.state, RunState::Left { .. }) => {
                        return Err(ended_by(index, &Error::RunsElsewhere(id.clone())));
                    }
                    Power::Restart if !now.state.is_off() => {
                        self.is_last_word(run, seen)?;
                        _restarting = Some(Restarting(&*self.hands, id));
                        self.turn_off(run, index, true).await?;
                        if !lease.is_over() {
                            lease
                        } else {
                            // It stopped for so long that others start by now.
                            // The server is off meanwhile, and as with a start
                            // someone else can be faster.
                            let ran_since = |later: &RunSnapshot| later.last_run != now.last_run;
                            let waited = async {
                                tokio::select! {
                                    biased;
                                    _ = state.wait_for(ran_since) => None,
                                    starts = self.start_turn() => Some(starts),
                                }
                            };
                            // A turn that came too late goes on here, before
                            // anything else is waited for.
                            let starts = run.unless_stopped(waited).await?;
                            let starts = starts.filter(|_| !ran_since(&state.borrow()));
                            let Some(starts) = starts else {
                                return self.started_by_others(run, index, state).await;
                            };
                            self.lease(starts, id)
                        }
                    }
                    Power::Start if now.last_run != before => {
                        drop(lease);
                        return self.started_by_others(run, index, state).await;
                    }
                    _ => lease,
                };
                self.turn_on(run, index, state, seen.stops).await
            }
        }
    }

    /// `Err` if the user has told the server to stop since the run began. One that is on
    /// all the same was started after that, or is about to be stopped.
    fn is_last_word(&self, run: &Run, seen: Seen) -> Going {
        match self.hands.stops(&run.server) == seen.stops {
            true => Ok(()),
            false => Err(RunResult::Stopped),
        }
    }

    /// Ends a start that waited while someone else started the server: it is
    /// done, unless that one ends it again and so does not want it to run.
    async fn started_by_others(
        &self,
        run: &Run,
        index: usize,
        state: &mut watch::Receiver<RunSnapshot>,
    ) -> Going {
        if !is_on(&state.borrow().state) {
            return Err(RunResult::Stopped);
        }
        self.settle(run, state).await?;
        if !is_on(&state.borrow().state) {
            return Err(RunResult::Stopped);
        }
        self.is_wanted(run, index).await
    }

    /// Waits for a server that someone else is switching, before it is started.
    async fn settle(&self, run: &Run, state: &mut watch::Receiver<RunSnapshot>) -> Going {
        loop {
            let RunSnapshot {
                state: now,
                last_run,
                ..
            } = state.borrow().clone();
            match now {
                RunState::Starting { .. } => {
                    let settled = |now: &RunState| !matches!(now, RunState::Starting { .. });
                    run.unless_stopped(until(state, settled)).await?;
                    // Whoever ended it did not want it to run.
                    return match is_on(&state.borrow().state) {
                        true => Ok(()),
                        false => Err(RunResult::Stopped),
                    };
                }
                RunState::Stopping { .. } => {
                    // It can be started again before anyone sees it off: then
                    // it is looked at what becomes of that run.
                    let ended =
                        state.wait_for(|now| now.state.is_off() || now.last_run != last_run);
                    let _ = run.unless_stopped(ended).await?;
                    if state.borrow().state.is_off() {
                        return Ok(());
                    }
                }
                _ => return Ok(()),
            }
        }
    }

    async fn turn_off(&self, run: &Run, index: usize, starts_again: bool) -> Going {
        run.unless_stopped(self.hands.stop(&run.server, starts_again))
            .await?
            .map_err(|error| ended_by(index, &error))
    }

    /// Starts the server if the user still wants it: much can have been changed
    /// while it stopped.
    async fn turn_on(
        &self,
        run: &Run,
        index: usize,
        state: &watch::Receiver<RunSnapshot>,
        stops: u64,
    ) -> Going {
        self.is_wanted(run, index).await?;
        if is_on(&state.borrow().state) {
            return Ok(());
        }
        match run
            .unless_stopped(self.hands.start(&run.server, stops))
            .await?
        {
            // Someone else was faster.
            Ok(()) | Err(StartError::Other(Error::AlreadyRunning(_))) => Ok(()),
            Err(error) => Err(not_started(index, error)),
        }
    }

    pub(super) async fn pass(&self, length: Duration, show: impl Fn(SystemTime)) -> Duration {
        pass(&*self.clock, length, show).await
    }
}

/// Lets this much time go by on the clock and tells how much more it was. A
/// clock that is set back makes it no longer. `show` is told when it is over.
pub(super) async fn pass(
    clock: &dyn Clock,
    length: Duration,
    show: impl Fn(SystemTime),
) -> Duration {
    let mut last = clock.now();
    let mut until = last + length;
    show(until);
    loop {
        let now = clock.now();
        if let Ok(back) = last.duration_since(now)
            && !back.is_zero()
        {
            until -= back;
            show(until);
        }
        last = now;
        match until.duration_since(now) {
            Ok(left) if !left.is_zero() => tokio::time::sleep(nap(left)).await,
            _ => return now.duration_since(until).unwrap_or_default(),
        }
    }
}

/// Whether the server is on and is to stay so.
pub(super) fn is_on(state: &RunState) -> bool {
    matches!(
        state,
        RunState::Starting { .. } | RunState::Running { .. } | RunState::Left { .. }
    )
}

async fn until(state: &mut watch::Receiver<RunSnapshot>, is_so: impl Fn(&RunState) -> bool) {
    // Without a sender it stays as it is.
    let _ = state.wait_for(|now| is_so(&now.state)).await;
}

/// The name of a kind of error. All else that is said of it can hold a path.
pub(super) fn kind_of(error: &impl Debug) -> String {
    format!("{error:?}")
        .chars()
        .take_while(char::is_ascii_alphanumeric)
        .collect()
}

/// Whether the step tells the server to stop.
fn stops(step: &Step) -> bool {
    match step {
        Step::Power { action } => *action == Power::Stop,
        Step::Command { text } => matches!(text.trim(), "stop" | "/stop"),
        _ => false,
    }
}

/// Whether these steps back the server up and only then start it again.
fn backs_up_before_a_start(rest: &[Step]) -> bool {
    let starts = |step: &Step| {
        matches!(
            step,
            Step::Power {
                action: Power::Start | Power::Restart
            }
        )
    };
    let mut next = rest
        .iter()
        .skip_while(|step| !starts(step) && !matches!(step, Step::Backup));
    matches!(next.next(), Some(Step::Backup)) && next.any(starts)
}

pub(super) fn start_kind(error: &StartError) -> String {
    match error {
        StartError::Other(error) => kind_of(error),
        // The others are there again once the first is out of the way.
        StartError::Problems(problems) => match problems.first() {
            Some(problem) => kind_of(problem),
            None => "Problems".to_string(),
        },
    }
}

fn failed(index: usize, kind: String) -> RunResult {
    RunResult::Failed {
        step: index as u32,
        kind,
    }
}

fn ended_by(index: usize, error: &Error) -> RunResult {
    match error {
        // By the user, somewhere else in the app.
        Error::Cancelled => RunResult::Stopped,
        _ => failed(index, kind_of(error)),
    }
}

fn not_started(index: usize, error: StartError) -> RunResult {
    match error {
        StartError::Other(error) => ended_by(index, &error),
        StartError::Problems(_) => failed(index, start_kind(&error)),
    }
}
