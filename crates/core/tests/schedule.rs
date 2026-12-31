//! The schedules: when they are due and what they then do to a server. The clock
//! is moved by hand, and the time of the runtime runs by itself.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use mcsm_core::backup::{Auto, Cause};
use mcsm_core::paths::Paths;
use mcsm_core::plans::{
    AUTO_BACKUP, Days, LastRun, PlanStore, Power, RunResult, Schedule, Step, TimeOfDay, When,
};
use mcsm_core::run::{Problem, RunSnapshot, RunState, StartError};
use mcsm_core::schedule::{
    Ahead, Clock, Hands, Local, Running, Schedules, Told, WindowsClock, next,
};
use mcsm_core::store::{AppSettings, Store};
use mcsm_core::{Error, Result};
use tempfile::TempDir;
use tokio::sync::{broadcast, watch};
use tokio::task::JoinHandle;

const HOUR: u64 = 60 * 60;

/// Hours ahead of UTC. New York has summer time from 2026-03-08 to 2026-11-01.
#[derive(Clone, Copy)]
enum Zone {
    Seoul,
    Taipei,
    NewYork,
}

struct HandClock {
    zone: Mutex<Zone>,
    now: Mutex<SystemTime>,
}

impl HandClock {
    fn new(zone: Zone) -> HandClock {
        HandClock {
            zone: Mutex::new(zone),
            now: Mutex::new(UNIX_EPOCH),
        }
    }

    fn at(&self, date: (i32, u8, u8), time: (u8, u8, u8)) -> SystemTime {
        let local = Local {
            year: date.0,
            month: date.1,
            day: date.2,
            weekday: 0,
            hour: time.0,
            minute: time.1,
            second: time.2,
        };
        self.system(&local).expect("there is such a day")
    }

    fn shown(&self, at: SystemTime) -> String {
        let l = self.local(at);
        format!(
            "{}-{:02}-{:02} {:02}:{:02}:{:02}",
            l.year, l.month, l.day, l.hour, l.minute, l.second
        )
    }
}

impl Clock for HandClock {
    fn now(&self) -> SystemTime {
        *self.now.lock().unwrap()
    }

    fn local(&self, at: SystemTime) -> Local {
        let utc = at.duration_since(UNIX_EPOCH).unwrap().as_secs() as i64;
        let hours = match *self.zone.lock().unwrap() {
            Zone::Seoul => 9,
            Zone::Taipei => 8,
            // 07:00 UTC on 8 March and 06:00 UTC on 1 November.
            Zone::NewYork if (1_772_953_200..1_793_512_800).contains(&utc) => -4,
            Zone::NewYork => -5,
        };
        Local::after_epoch(utc + hours * 3600)
    }
}

fn daily(hour: u8, minute: u8) -> When {
    When::Daily {
        at: TimeOfDay { hour, minute },
    }
}

fn next_shown(clock: &HandClock, when: When, date: (i32, u8, u8), time: (u8, u8, u8)) -> String {
    clock.shown(next(&when, clock.at(date, time), clock))
}

#[test]
fn hours_are_counted_from_midnight() {
    let clock = HandClock::new(Zone::Seoul);
    let every = |minutes, time| next_shown(&clock, When::Every { minutes }, (2026, 12, 27), time);
    assert_eq!(every(180, (18, 7, 0)), "2026-12-27 21:00:00");
    assert_eq!(every(180, (21, 0, 0)), "2026-12-28 00:00:00");
    assert_eq!(every(180, (23, 59, 0)), "2026-12-28 00:00:00");
    assert_eq!(every(15, (18, 7, 0)), "2026-12-27 18:15:00");
    assert_eq!(every(720, (11, 59, 59)), "2026-12-27 12:00:00");
}

#[test]
fn days_weeks_and_months_turn_over() {
    let clock = HandClock::new(Zone::Seoul);
    let at = TimeOfDay { hour: 6, minute: 0 };
    assert_eq!(
        next_shown(&clock, daily(6, 0), (2026, 12, 31), (6, 0, 0)),
        "2027-01-01 06:00:00"
    );
    // 27 December 2026 is a Sunday.
    let weekly = |days, date| {
        next_shown(
            &clock,
            When::Weekly {
                days: Days(days),
                at,
            },
            date,
            (7, 0, 0),
        )
    };
    assert_eq!(weekly(0b000_0001, (2026, 12, 27)), "2026-12-28 06:00:00");
    assert_eq!(weekly(0b100_0000, (2026, 12, 27)), "2027-01-03 06:00:00");
    assert_eq!(weekly(0b001_0100, (2026, 12, 28)), "2026-12-30 06:00:00");

    let monthly = |day, date| next_shown(&clock, When::Monthly { day, at }, date, (7, 0, 0));
    assert_eq!(monthly(31, (2027, 1, 31)), "2027-02-28 06:00:00");
    assert_eq!(monthly(31, (2028, 1, 31)), "2028-02-29 06:00:00");
    assert_eq!(monthly(31, (2027, 2, 28)), "2027-03-31 06:00:00");
    assert_eq!(monthly(1, (2026, 12, 1)), "2027-01-01 06:00:00");
    assert_eq!(monthly(15, (2026, 12, 27)), "2027-01-15 06:00:00");
}

#[test]
fn an_hour_that_does_not_exist_or_comes_twice_runs_once() {
    let clock = HandClock::new(Zone::NewYork);
    let runs = |when: When, from: SystemTime, to: SystemTime| {
        let mut all = Vec::new();
        let mut at = next(&when, from, &clock);
        while at < to {
            all.push(clock.shown(at));
            at = next(&when, at, &clock);
        }
        all
    };
    // 02:00 to 03:00 is left out.
    let (from, to) = (
        clock.at((2026, 3, 7), (12, 0, 0)),
        clock.at((2026, 3, 9), (12, 0, 0)),
    );
    assert_eq!(
        runs(daily(2, 30), from, to),
        ["2026-03-08 03:00:00", "2026-03-09 02:30:00"]
    );
    // 01:00 to 02:00 comes twice, and the first is taken.
    let (from, to) = (
        clock.at((2026, 10, 31), (12, 0, 0)),
        clock.at((2026, 11, 2), (12, 0, 0)),
    );
    assert_eq!(
        runs(daily(1, 30), from, to),
        ["2026-11-01 01:30:00", "2026-11-02 01:30:00"]
    );
    let first = next(&daily(1, 30), from, &clock);
    let second = first + Duration::from_secs(HOUR);
    assert_eq!(clock.local(first), clock.local(second));
}

#[test]
fn the_clock_of_windows_goes_there_and_back() {
    let clock = WindowsClock;
    let now = clock.now().duration_since(UNIX_EPOCH).unwrap().as_secs();
    // Each month of a year, so that both halves of a summer time are in it.
    for month in 0..12 {
        let at = UNIX_EPOCH + Duration::from_secs(now + month * 30 * 24 * HOUR);
        let local = clock.local(at);
        let back = clock.system(&local).unwrap();
        assert_eq!(clock.local(back), local);
        assert!(at == back || at == back + Duration::from_secs(HOUR));
    }
    let no_day = Local {
        month: 2,
        day: 30,
        ..clock.local(clock.now())
    };
    assert_eq!(clock.system(&no_day), None);
}

/// Stands in for the supervisor and the backups.
struct FakeHands {
    clock: Arc<HandClock>,
    servers: Mutex<Vec<String>>,
    states: Mutex<HashMap<String, watch::Sender<RunSnapshot>>>,
    /// What was asked for, and when.
    calls: Mutex<Vec<(SystemTime, String)>>,
    /// What does not come to its end for now, by its name in `calls`.
    held: Mutex<HashSet<String>>,
    failing: Mutex<HashSet<String>>,
    /// How often the user has told each to stop.
    stops: Mutex<HashMap<String, u64>>,
    /// What comes of the next start after a crash, if it fails.
    not_revived: Mutex<Option<StartError>>,
    /// Each restart that was over, and whether the server was off then.
    restarts_over: Mutex<Vec<(String, bool)>>,
    panicking: Mutex<HashSet<String>>,
    /// Starts that show the server as starting before they are over, as the
    /// real one does. It stays so if no one waits for them any more.
    launching: Mutex<HashSet<String>>,
    /// Done once, just before a stop is over or just after.
    before_off: Mutex<Option<Hook>>,
    after_off: Mutex<Option<Hook>>,
    /// The servers whose next backup takes rights.
    no_rights: Mutex<HashSet<String>>,
    /// Those that were asked about before a stop. Not among `calls`: nothing
    /// is done to a server by asking.
    asked: Mutex<Vec<String>>,
}

type Hook = Box<dyn FnOnce() + Send>;

impl FakeHands {
    fn call(&self, call: String) {
        self.calls.lock().unwrap().push((self.clock.now(), call));
    }

    async fn finish(&self, call: &str) -> bool {
        while self.held.lock().unwrap().contains(call) {
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        assert!(!self.panicking.lock().unwrap().contains(call), "{call}");
        !self.failing.lock().unwrap().contains(call)
    }

    fn set(&self, id: &str, state: RunState) {
        let states = self.states.lock().unwrap();
        states[id].send_modify(|now| {
            let run = match state {
                RunState::Starting { .. } => Some(now.last_run.unwrap_or(0) + 1),
                RunState::Stopped | RunState::Crashed { .. } | RunState::Unknown => None,
                _ => now.run,
            };
            *now = RunSnapshot {
                state,
                run,
                last_run: run.or(now.last_run),
                killed: false,
                asked: false,
            };
        });
    }

    /// The user tells it to stop, wherever it is with that.
    fn told_to_stop(&self, id: &str) {
        *self
            .stops
            .lock()
            .unwrap()
            .entry(id.to_string())
            .or_default() += 1;
    }

    fn turn_on(&self, id: &str) {
        let since = self.clock.now();
        self.set(id, RunState::Starting { since });
        self.set(id, RunState::Running { since });
    }

    fn crash(&self, id: &str) {
        self.set(
            id,
            RunState::Crashed {
                code: Some(1),
                report: None,
            },
        );
    }
}

#[async_trait]
impl Hands for FakeHands {
    fn servers(&self) -> Vec<String> {
        // Asked for before each look at the plans.
        if self.states.lock().unwrap()["a"].borrow().state == RunState::Stopped
            && let Some(hook) = self.after_off.lock().unwrap().take()
        {
            hook();
        }
        self.servers.lock().unwrap().clone()
    }

    fn state(&self, id: &str) -> watch::Receiver<RunSnapshot> {
        self.states.lock().unwrap()[id].subscribe()
    }

    fn send(&self, id: &str, run: u64, line: &str) -> Result<()> {
        assert_eq!(self.state(id).borrow().run, Some(run));
        self.call(format!("{id}: {line}"));
        Ok(())
    }

    fn stops(&self, id: &str) -> u64 {
        let stops = self.stops.lock().unwrap();
        stops.get(id).copied().unwrap_or_default()
    }

    async fn start(&self, id: &str, stops: u64) -> Result<(), StartError> {
        if self.stops(id) != stops {
            return Err(Error::Cancelled.into());
        }
        let call = format!("start {id}");
        self.call(call.clone());
        let since = self.clock.now();
        let is_launched = self.launching.lock().unwrap().contains(&call);
        if is_launched {
            self.set(id, RunState::Starting { since });
        }
        if !self.finish(&call).await {
            return Err(StartError::Problems(vec![Problem::EulaNotAccepted]));
        }
        match is_launched {
            true => self.set(id, RunState::Running { since }),
            false => self.turn_on(id),
        }
        Ok(())
    }

    async fn start_after_crash(
        &self,
        id: &str,
        crashed: u64,
        stops: u64,
    ) -> Result<(), StartError> {
        assert_eq!(self.state(id).borrow().last_run, Some(crashed));
        if let Some(error) = self.not_revived.lock().unwrap().take() {
            self.call(format!("start {id}"));
            return Err(error);
        }
        self.start(id, stops).await
    }

    async fn stop(&self, id: &str, starts_again: bool) -> Result<()> {
        let call = format!("stop {id}");
        self.call(match starts_again {
            true => format!("{call} to restart"),
            false => call.clone(),
        });
        let since = self.clock.now();
        self.set(
            id,
            RunState::Stopping {
                since,
                overdue: false,
            },
        );
        self.finish(&call).await;
        if let Some(hook) = self.before_off.lock().unwrap().take() {
            hook();
        }
        self.set(id, RunState::Stopped);
        Ok(())
    }

    fn restart_over(&self, id: &str) {
        let now = self.state(id).borrow().state.clone();
        let mut over = self.restarts_over.lock().unwrap();
        over.push((id.to_string(), now.is_off()));
    }

    async fn ask_before_stop(&self, id: &str, _: Cause) -> Result<()> {
        self.asked.lock().unwrap().push(id.to_string());
        match self.no_rights.lock().unwrap().contains(id) {
            false => Ok(()),
            true => Err(Error::NeedsRights {
                folder: id.into(),
                what: mcsm_core::rights::Use::Backups,
            }),
        }
    }

    async fn backup(&self, id: &str, cause: Cause) -> Result<Auto> {
        let why = match cause {
            Cause::Every { minutes } => format!("every {minutes}"),
            Cause::Schedule { name } => name,
            other => panic!("{other:?}"),
        };
        self.call(format!("backup {id} ({why})"));
        if !self.finish(&format!("backup {id}")).await {
            return Err(Error::DiskFull { need: None });
        }
        self.call(format!("backed up {id}"));
        Ok(Auto::Nobody)
    }
}

struct World {
    _dir: TempDir,
    paths: Paths,
    clock: Arc<HandClock>,
    hands: Arc<FakeHands>,
    plans: Arc<PlanStore>,
    settings: Arc<Mutex<AppSettings>>,
    schedules: Arc<Schedules>,
    told: Mutex<broadcast::Receiver<Told>>,
    work: JoinHandle<()>,
}

impl Drop for World {
    fn drop(&mut self) {
        self.work.abort();
    }
}

impl World {
    /// With the servers `a` and `b`, both off, on Sunday 27 December at 05:58.
    async fn new() -> World {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::with_roots(&dir.path().join("home"), &dir.path().join("local"));
        let clock = Arc::new(HandClock::new(Zone::Seoul));
        *clock.now.lock().unwrap() = clock.at((2026, 12, 27), (5, 58, 0));
        let servers = ["a", "b"].map(String::from);
        let off = || watch::Sender::new(RunSnapshot::STOPPED);
        let hands = Arc::new(FakeHands {
            clock: clock.clone(),
            states: Mutex::new(servers.iter().map(|id| (id.clone(), off())).collect()),
            servers: Mutex::new(servers.to_vec()),
            calls: Mutex::default(),
            held: Mutex::default(),
            failing: Mutex::default(),
            stops: Mutex::default(),
            not_revived: Mutex::default(),
            restarts_over: Mutex::default(),
            panicking: Mutex::default(),
            launching: Mutex::default(),
            before_off: Mutex::default(),
            after_off: Mutex::default(),
            no_rights: Mutex::default(),
            asked: Mutex::default(),
        });
        let plans = Arc::new(PlanStore::open(&paths));
        let settings = Arc::new(Mutex::new(Store::open(&paths).unwrap().settings()));
        let read = settings.clone();
        let schedules = Schedules::new(
            plans.clone(),
            hands.clone(),
            clock.clone(),
            Arc::new(move || read.lock().unwrap().clone()),
        );
        let world = World {
            _dir: dir,
            paths,
            clock,
            hands,
            plans,
            settings,
            told: Mutex::new(schedules.told()),
            work: tokio::spawn(schedules.clone().work()),
            schedules,
        };
        settle().await;
        world
    }

    /// As when the app is started once more, which reads what the one before left.
    fn start_app_anew(&mut self, file: &std::path::Path) {
        self.work.abort();
        let read = self.settings.clone();
        self.schedules = Schedules::new(
            self.plans.clone(),
            self.hands.clone(),
            self.clock.clone(),
            Arc::new(move || read.lock().unwrap().clone()),
        );
        self.schedules.take_up(file);
        self.work = tokio::spawn(self.schedules.clone().work());
    }

    /// Lists more servers, which are off.
    fn add(&self, ids: &[&str]) {
        for id in ids {
            let off = watch::Sender::new(RunSnapshot::STOPPED);
            self.hands
                .states
                .lock()
                .unwrap()
                .insert(id.to_string(), off);
            self.hands.servers.lock().unwrap().push(id.to_string());
        }
    }

    fn is_running(&self, server: &str) -> bool {
        let state = self.hands.state(server).borrow().state.clone();
        matches!(state, RunState::Running { .. })
    }

    fn put(&self, server: &str, one: Schedule) {
        self.plans
            .change(server, |plans| {
                plans.schedules.retain(|old| old.id != one.id);
                plans.schedules.push(one);
                Ok(())
            })
            .unwrap();
    }

    fn edit(&self, server: &str, id: &str, edit: impl FnOnce(&mut Schedule)) {
        self.plans
            .change(server, |plans| {
                edit(plans.schedules.iter_mut().find(|one| one.id == id).unwrap());
                Ok(())
            })
            .unwrap();
    }

    fn delete(&self, server: &str, id: &str) {
        self.plans
            .change(server, |plans| {
                plans.schedules.retain(|one| one.id != id);
                Ok(())
            })
            .unwrap();
    }

    async fn go_to(&self, hour: u8, minute: u8, second: u8) {
        // What was written before is known by then.
        settle().await;
        self.jump_to(hour, minute, second).await;
    }

    /// Like `go_to`, but before anyone could look at what was written.
    async fn jump_to(&self, hour: u8, minute: u8, second: u8) {
        let at = self.clock.at((2026, 12, 27), (hour, minute, second));
        *self.clock.now.lock().unwrap() = at;
        settle().await;
    }

    async fn pass(&self, seconds: u64) {
        *self.clock.now.lock().unwrap() += Duration::from_secs(seconds);
        settle().await;
    }

    fn hold(&self, call: &str) {
        self.hands.held.lock().unwrap().insert(call.to_string());
    }

    async fn let_go(&self, call: &str) {
        self.hands.held.lock().unwrap().remove(call);
        settle().await;
    }

    /// What was asked for since the last time, without when.
    fn calls(&self) -> Vec<String> {
        let calls = std::mem::take(&mut *self.hands.calls.lock().unwrap());
        calls.into_iter().map(|(_, call)| call).collect()
    }

    fn last(&self, server: &str, id: &str) -> Option<LastRun> {
        let plans = self.plans.get(server).unwrap();
        plans.schedules.into_iter().find(|one| one.id == id)?.last
    }

    fn result(&self, server: &str, id: &str) -> Option<RunResult> {
        self.last(server, id).map(|last| last.result)
    }

    fn told(&self) -> Vec<Told> {
        let mut told = self.told.lock().unwrap();
        std::iter::from_fn(|| told.try_recv().ok()).collect()
    }

    fn running(&self) -> Vec<Running> {
        self.schedules.running().borrow().clone()
    }
}

/// Lets all that can happen at this time of the clock happen.
async fn settle() {
    tokio::time::sleep(Duration::from_secs(25)).await;
}

fn say(text: &str) -> Step {
    Step::Say {
        text: text.to_string(),
    }
}

fn command(text: &str) -> Step {
    Step::Command {
        text: text.to_string(),
    }
}

fn power(action: Power) -> Step {
    Step::Power { action }
}

/// At six each day, while the server is on.
fn at_six(id: &str, steps: Vec<Step>) -> Schedule {
    Schedule {
        id: id.to_string(),
        name: format!("이름 {id}"),
        on: true,
        when: daily(6, 0),
        steps,
        only_running: true,
        last: None,
    }
}

fn restart_in_five() -> Schedule {
    at_six(
        "r",
        vec![
            say("곧 다시 시작"),
            Step::Wait { seconds: 300 },
            power(Power::Restart),
        ],
    )
}

#[tokio::test(start_paused = true)]
async fn steps_go_one_after_the_other() {
    let w = World::new().await;
    w.hands.turn_on("a");
    w.put("a", restart_in_five());
    w.go_to(5, 59, 59).await;
    assert_eq!(w.calls(), [""; 0]);
    let six = w.clock.at((2026, 12, 27), (6, 0, 0));
    assert_eq!(w.schedules.next_of("a", "r"), Some(six));
    assert!(w.schedules.due_within(Duration::from_secs(1)));
    assert!(!w.schedules.due_within(Duration::ZERO));

    w.go_to(6, 0, 0).await;
    let until = six + Duration::from_secs(300);
    assert_eq!(
        w.running(),
        [Running {
            server_id: "a".to_string(),
            schedule_id: "r".to_string(),
            step: 1,
            doing: Step::Wait { seconds: 300 },
            until: Some(until),
        }]
    );
    // What is edited meanwhile is not what the run does.
    w.put("a", at_six("r", vec![power(Power::Restart)]));
    settle().await;
    assert_eq!(w.running()[0].doing, Step::Wait { seconds: 300 });
    w.put("a", restart_in_five());
    w.go_to(6, 4, 59).await;
    w.hold("stop a");
    w.go_to(6, 5, 0).await;
    assert_eq!(w.running()[0].step, 2);
    assert_eq!(w.result("a", "r"), None);
    w.let_go("stop a").await;

    let calls = std::mem::take(&mut *w.hands.calls.lock().unwrap());
    let calls: Vec<_> = calls
        .iter()
        .map(|(at, call)| (*at, call.as_str()))
        .collect();
    assert_eq!(
        calls,
        [
            (six, "a: say 곧 다시 시작"),
            (until, "stop a to restart"),
            (until, "start a")
        ]
    );
    assert_eq!(w.running(), []);
    assert_eq!(
        w.last("a", "r"),
        Some(LastRun {
            at: six,
            result: RunResult::Done
        })
    );
    let tomorrow = six + Duration::from_secs(24 * HOUR);
    assert_eq!(w.schedules.next_of("a", "r"), Some(tomorrow));
}

#[tokio::test(start_paused = true)]
async fn a_failed_step_ends_the_rest_and_is_told() {
    let w = World::new().await;
    w.hands.turn_on("a");
    let steps = vec![say("백업"), Step::Backup, power(Power::Stop)];
    w.put("a", at_six("x", steps));
    let mut start = at_six("s", vec![power(Power::Start)]);
    start.only_running = false;
    w.put("b", start);
    let failing = ["backup a", "start b"].map(String::from);
    w.hands.failing.lock().unwrap().extend(failing);
    w.go_to(6, 0, 0).await;
    let mut calls = w.calls();
    calls.sort();
    assert_eq!(calls, ["a: say 백업", "backup a (이름 x)", "start b"]);
    let failed = |step, kind: &str| {
        Some(RunResult::Failed {
            step,
            kind: kind.to_string(),
        })
    };
    assert_eq!(w.result("a", "x"), failed(1, "DiskFull"));
    assert_eq!(w.result("b", "s"), failed(0, "EulaNotAccepted"));
    let told = w.told();
    for (server, schedule) in [("a", "x"), ("b", "s")] {
        assert!(told.contains(&Told::Failed {
            server_id: server.to_string(),
            schedule_id: schedule.to_string(),
        }));
    }
    assert_eq!(told.len(), 2);
}

#[tokio::test(start_paused = true)]
async fn a_server_is_not_stopped_for_a_backup_that_takes_rights() {
    let w = World::new().await;
    w.hands.turn_on("a");
    w.hands.no_rights.lock().unwrap().insert("a".to_string());
    let steps = vec![power(Power::Stop), Step::Backup, power(Power::Start)];
    w.put("a", at_six("x", steps));
    w.go_to(6, 0, 0).await;
    assert_eq!(*w.hands.asked.lock().unwrap(), ["a"]);
    // Nothing was stopped, backed up or started.
    assert_eq!(w.calls(), [""; 0]);
    assert_eq!(
        w.result("a", "x"),
        Some(RunResult::Failed {
            step: 0,
            kind: "NeedsRights".to_string(),
        })
    );
    assert_eq!(
        w.told(),
        [Told::Failed {
            server_id: "a".to_string(),
            schedule_id: "x".to_string(),
        }]
    );
}

/// Only a stop after which the server is backed up while it is off, and started
/// again: one that stays off loses nothing by being stopped.
#[tokio::test(start_paused = true)]
async fn it_is_asked_only_before_a_stop_that_a_backup_and_a_start_follow() {
    let cases = [
        (
            vec![power(Power::Stop), Step::Backup, power(Power::Start)],
            true,
        ),
        (
            vec![command("stop"), Step::Backup, power(Power::Start)],
            true,
        ),
        (
            vec![
                power(Power::Stop),
                Step::Wait { seconds: 1 },
                Step::Backup,
                power(Power::Restart),
            ],
            true,
        ),
        (vec![power(Power::Stop), Step::Backup], false),
        (vec![command("stop"), Step::Backup], false),
        (vec![power(Power::Stop)], false),
        (
            vec![power(Power::Stop), power(Power::Start), Step::Backup],
            false,
        ),
        (
            vec![power(Power::Restart), Step::Backup, power(Power::Start)],
            false,
        ),
        (
            vec![command("list"), Step::Backup, power(Power::Start)],
            false,
        ),
        (
            vec![Step::Backup, power(Power::Stop), power(Power::Start)],
            false,
        ),
    ];
    for (steps, asked) in cases {
        let w = World::new().await;
        w.hands.turn_on("a");
        w.put("a", at_six("x", steps.clone()));
        w.go_to(6, 1, 0).await;
        let told = w.hands.asked.lock().unwrap().len();
        assert_eq!(told, usize::from(asked), "{steps:?}: {:?}", w.calls());
    }
}

#[tokio::test(start_paused = true)]
async fn a_server_that_is_off_is_skipped_only_if_wanted() {
    let w = World::new().await;
    w.put("a", at_six("skips", vec![power(Power::Restart)]));
    let mut anyway = at_six("starts", vec![power(Power::Restart), say("켜짐")]);
    anyway.only_running = false;
    w.put("b", anyway);
    let mut says = at_six("says", vec![say("아무도 없음"), power(Power::Start)]);
    says.only_running = false;
    says.when = daily(7, 0);
    w.put("a", says);
    w.go_to(6, 0, 0).await;
    assert_eq!(w.calls(), ["start b", "b: say 켜짐"]);
    assert_eq!(w.result("a", "skips"), Some(RunResult::SkippedOff));
    assert_eq!(w.result("b", "starts"), Some(RunResult::Done));
    // Run by hand it is skipped as well.
    w.schedules.run_now("a", "skips").unwrap();
    settle().await;
    assert_eq!(w.calls(), [""; 0]);
    // A message to a server that is off ends it.
    w.go_to(7, 0, 0).await;
    assert_eq!(w.calls(), [""; 0]);
    assert_eq!(w.result("a", "says"), Some(RunResult::Stopped));
    assert_eq!(w.told(), []);
}

#[tokio::test(start_paused = true)]
async fn a_start_or_a_stop_that_is_not_needed_is_passed_over() {
    let w = World::new().await;
    let steps = vec![
        power(Power::Stop),
        power(Power::Start),
        power(Power::Start),
        say("켜짐"),
    ];
    let mut one = at_six("x", steps);
    one.only_running = false;
    w.put("a", one);
    w.go_to(6, 0, 0).await;
    assert_eq!(w.calls(), ["start a", "a: say 켜짐"]);
    assert_eq!(w.result("a", "x"), Some(RunResult::Done));
}

#[tokio::test(start_paused = true)]
async fn a_server_the_user_stops_meanwhile_is_not_started_again() {
    let w = World::new().await;
    w.hands.turn_on("a");
    w.put("a", restart_in_five());
    w.go_to(6, 0, 0).await;
    let since = w.clock.now();
    // One that is still stopping counts as well.
    w.hands.set(
        "a",
        RunState::Stopping {
            since,
            overdue: false,
        },
    );
    w.go_to(6, 5, 0).await;
    w.hands.set("a", RunState::Stopped);
    settle().await;
    assert_eq!(w.calls(), ["a: say 곧 다시 시작"]);
    assert_eq!(w.result("a", "r"), Some(RunResult::Stopped));
    assert_eq!(w.told(), []);
}

#[tokio::test(start_paused = true)]
async fn a_server_the_schedule_stopped_itself_goes_on() {
    let w = World::new().await;
    w.hands.turn_on("a");
    let steps = vec![
        power(Power::Stop),
        Step::Backup,
        Step::Wait { seconds: 60 },
        power(Power::Start),
    ];
    w.put("a", at_six("x", steps));
    w.go_to(6, 0, 0).await;
    let first = ["stop a", "backup a (이름 x)", "backed up a"];
    assert_eq!(w.calls(), first);
    w.pass(60).await;
    assert_eq!(w.calls(), ["start a"]);
    assert_eq!(w.result("a", "x"), Some(RunResult::Done));

    // But not one that the user started and stopped since.
    w.schedules.run_now("a", "x").unwrap();
    settle().await;
    assert_eq!(w.calls(), first);
    w.hands.turn_on("a");
    w.hands.set("a", RunState::Stopped);
    w.pass(60).await;
    assert_eq!(w.calls(), [""; 0]);
    assert_eq!(w.result("a", "x"), Some(RunResult::Stopped));
}

#[tokio::test(start_paused = true)]
async fn switching_off_deleting_or_stopping_ends_a_run() {
    type End = fn(&World);
    let ends: [End; 4] = [
        |w| w.edit("a", "r", |one| one.on = false),
        |w| w.delete("a", "r"),
        |w| w.schedules.stop("a", "r"),
        |w| w.hands.servers.lock().unwrap().retain(|id| id != "a"),
    ];
    for (which, end) in ends.into_iter().enumerate() {
        let results = [Some(RunResult::Stopped), None, Some(RunResult::Stopped)];
        // While it waits.
        let w = World::new().await;
        w.hands.turn_on("a");
        w.put("a", restart_in_five());
        w.go_to(6, 0, 0).await;
        assert_eq!(w.calls(), ["a: say 곧 다시 시작"]);
        end(&w);
        w.jump_to(6, 5, 0).await;
        assert_eq!(w.calls(), [""; 0], "{which}");
        assert_eq!(w.running(), []);
        if let Some(result) = results.get(which) {
            assert_eq!(w.result("a", "r"), *result);
        }

        // While the server stops for the restart: it is not started then.
        let w = World::new().await;
        w.hands.turn_on("a");
        w.put("a", at_six("r", vec![power(Power::Restart)]));
        w.hold("stop a");
        w.go_to(6, 0, 0).await;
        end(&w);
        settle().await;
        w.let_go("stop a").await;
        assert_eq!(w.calls(), ["stop a to restart"], "{which}");
        assert_eq!(w.told(), []);

        // While it waits for its turn.
        let w = World::new().await;
        w.hands.turn_on("a");
        w.put("a", at_six("b", vec![Step::Backup]));
        w.put("a", at_six("r", vec![power(Power::Restart)]));
        w.hold("backup a");
        w.go_to(6, 0, 0).await;
        assert_eq!(w.running().len(), 2);
        end(&w);
        w.let_go("backup a").await;
        assert_eq!(w.calls(), ["backup a (이름 b)", "backed up a"], "{which}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_restart_deleted_as_the_stop_ends_starts_nothing() {
    for is_before in [true, false] {
        let w = World::new().await;
        w.hands.turn_on("a");
        w.put("a", at_six("r", vec![power(Power::Restart)]));
        settle().await;
        let plans = w.plans.clone();
        let delete: Hook = Box::new(move || {
            let deleted = plans.change("a", |plans| {
                plans.schedules.clear();
                Ok(())
            });
            deleted.unwrap();
        });
        let hook = match is_before {
            true => &w.hands.before_off,
            false => &w.hands.after_off,
        };
        *hook.lock().unwrap() = Some(delete);
        w.go_to(6, 0, 0).await;
        assert!(hook.lock().unwrap().is_none());
        assert_eq!(w.calls(), ["stop a to restart"], "{is_before}");
        assert_eq!(w.running(), []);
    }
}

#[tokio::test(start_paused = true)]
async fn no_change_is_overlooked_while_others_look() {
    let w = World::new().await;
    w.put("a", at_six("x", vec![say("a")]));
    for round in 0..300 {
        let on = round % 2 == 0;
        std::thread::scope(|scope| {
            let writing = scope.spawn(|| w.edit("a", "x", |one| one.on = !on));
            while !writing.is_finished() {
                w.schedules.next_of("a", "x");
            }
        });
        let is_due = w.schedules.next_of("a", "x").is_some();
        assert_eq!(is_due, !on, "{round}");
    }
}

#[tokio::test(start_paused = true)]
async fn run_by_hand_takes_what_could_be_read_at_last() {
    for _ in 0..20 {
        let w = World::new().await;
        w.hands.turn_on("a");
        let file = w.paths.state.join("plans").join("a.json");
        w.put("a", at_six("x", vec![say("새 글")]));
        let new = fs::read(&file).unwrap();
        w.put("a", at_six("x", vec![say("옛 글")]));
        settle().await;
        fs::write(&file, "{").unwrap();
        w.put("b", at_six("x", vec![say("b")]));
        settle().await;
        let is_over = AtomicBool::new(false);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                while !is_over.load(Ordering::SeqCst) {
                    fs::write(&file, "{").unwrap();
                    fs::write(&file, &new).unwrap();
                }
            });
            while w.schedules.run_now("a", "x").is_err() {}
            is_over.store(true, Ordering::SeqCst);
        });
        settle().await;
        assert_eq!(w.calls(), ["a: say 새 글"]);
    }
}

#[tokio::test(start_paused = true)]
async fn another_time_zone_counts_anew_but_repeats_nothing() {
    let w = World::new().await;
    w.hands.turn_on("a");
    w.put("a", at_six("done", vec![say("여섯 시")]));
    let mut later = at_six("later", vec![say("일곱 시")]);
    later.when = daily(7, 0);
    w.put("a", later);
    w.go_to(6, 5, 0).await;
    assert_eq!(w.calls(), ["a: say 여섯 시"]);
    // Five past five.
    *w.clock.zone.lock().unwrap() = Zone::Taipei;
    let next = |id| w.clock.shown(w.schedules.next_of("a", id).unwrap());
    assert_eq!(next("done"), "2026-12-28 06:00:00");
    assert_eq!(next("later"), "2026-12-27 07:00:00");
    w.go_to(6, 0, 0).await;
    assert_eq!(w.calls(), [""; 0]);
    w.go_to(7, 0, 0).await;
    assert_eq!(w.calls(), ["a: say 일곱 시"]);
    // Far away it is still the evening before, and this morning is done.
    *w.clock.zone.lock().unwrap() = Zone::NewYork;
    assert_eq!(next("done"), "2026-12-28 06:00:00");
}

/// An update that is about to begin goes by what was seen last, up to ten seconds ago.
#[tokio::test(start_paused = true)]
async fn what_was_seen_ahead_counts_only_by_the_clock_it_was_counted_by() {
    let soon = Duration::from_secs(300);
    let w = World::new().await;
    w.put("a", at_six("backup", vec![Step::Backup]));
    // Six o'clock is over, and it is due in a day.
    w.go_to(6, 59, 50).await;
    let ahead = w.schedules.ahead();
    let due = |ahead: &Ahead| ahead.due["a"]["backup"];
    assert!(w.schedules.is_by_this_clock(&ahead));
    assert!(due(&ahead) > w.clock.now() + soon);
    // In the next time zone it is due in ten seconds, before anything looks again.
    *w.clock.zone.lock().unwrap() = Zone::Taipei;
    assert!(!w.schedules.is_by_this_clock(&ahead));
    assert!(w.schedules.due_within(soon));
    let now = w.schedules.ahead();
    assert!(due(&now) <= w.clock.now() + soon);
    assert!(w.schedules.is_by_this_clock(&now));
    // So does a clock that is set back.
    *w.clock.now.lock().unwrap() -= Duration::from_secs(2 * 3600);
    assert!(!w.schedules.is_by_this_clock(&now));
}

#[tokio::test(start_paused = true)]
async fn a_backup_that_goes_on_after_a_stop_still_holds_up_a_restart() {
    let w = World::new().await;
    w.hands.turn_on("a");
    w.put("a", at_six("b", vec![Step::Backup, power(Power::Stop)]));
    w.hold("backup a");
    w.go_to(6, 0, 0).await;
    w.schedules.stop("a", "b");
    settle().await;
    assert_eq!(w.result("a", "b"), Some(RunResult::Stopped));
    w.put("a", at_six("r", vec![power(Power::Restart)]));
    w.schedules.run_now("a", "r").unwrap();
    settle().await;
    assert_eq!(w.calls(), ["backup a (이름 b)"]);
    w.let_go("backup a").await;
    assert_eq!(w.calls(), ["backed up a", "stop a to restart", "start a"]);
}

#[tokio::test(start_paused = true)]
async fn editing_counts_from_the_next_time() {
    let w = World::new().await;
    w.hands.turn_on("a");
    w.put("a", restart_in_five());
    w.go_to(6, 0, 0).await;
    // The run goes on as it was, whatever is edited.
    w.edit("a", "r", |one| {
        one.steps = vec![say("새 글")];
        one.when = daily(6, 3);
    });
    w.go_to(6, 3, 0).await;
    w.go_to(6, 5, 0).await;
    assert_eq!(
        w.calls(),
        ["a: say 곧 다시 시작", "stop a to restart", "start a"]
    );
    let next = w.clock.at((2026, 12, 28), (6, 3, 0));
    assert_eq!(w.schedules.next_of("a", "r"), Some(next));
    // A time that is over when it is set is not made up for.
    w.edit("a", "r", |one| one.when = daily(6, 4));
    settle().await;
    assert_eq!(w.calls(), [""; 0]);
    w.edit("a", "r", |one| one.when = daily(6, 10));
    w.go_to(6, 10, 0).await;
    assert_eq!(w.calls(), ["a: say 새 글"]);
}

#[tokio::test(start_paused = true)]
async fn one_that_is_off_can_be_run_by_hand() {
    let w = World::new().await;
    w.hands.turn_on("a");
    let mut one = at_six(
        "x",
        vec![say("하나"), Step::Wait { seconds: 60 }, say("둘")],
    );
    one.on = false;
    w.put("a", one);
    assert_eq!(w.schedules.next_of("a", "x"), None);
    w.go_to(6, 0, 0).await;
    assert_eq!(w.calls(), [""; 0]);
    w.schedules.run_now("a", "x").unwrap();
    w.schedules.run_now("a", "x").unwrap();
    settle().await;
    w.pass(60).await;
    assert_eq!(w.calls(), ["a: say 하나", "a: say 둘"]);
    // One that is stopped before it began does nothing.
    w.schedules.run_now("a", "x").unwrap();
    w.schedules.stop("a", "x");
    settle().await;
    assert_eq!(w.calls(), [""; 0]);

    w.edit("a", "x", |one| one.steps.clear());
    assert!(matches!(
        w.schedules.run_now("a", "x"),
        Err(Error::BadSchedule(_))
    ));
    assert!(matches!(
        w.schedules.run_now("c", "x"),
        Err(Error::UnknownServer(_))
    ));
}

fn every(id: &str, minutes: u32) -> Schedule {
    Schedule {
        when: When::Every { minutes },
        ..at_six(id, vec![Step::Backup])
    }
}

#[tokio::test(start_paused = true)]
async fn six_minutes_late_is_missed_but_the_automatic_backup_runs_once() {
    let w = World::new().await;
    w.hands.turn_on("a");
    w.plans
        .change("a", |plans| {
            plans.set_auto_backup(Some(When::Every { minutes: 180 }));
            Ok(())
        })
        .unwrap();
    w.put("a", at_six("late", vec![say("늦음")]));
    let mut in_time = at_six("in-time", vec![say("맞음")]);
    in_time.when = daily(14, 5);
    w.put("a", in_time);
    let mut waits = restart_in_five();
    waits.when = daily(5, 59);
    w.put("a", waits);
    w.go_to(5, 59, 0).await;
    assert_eq!(w.calls(), ["a: say 곧 다시 시작"]);

    // Asleep for eight hours, in the middle of a wait.
    w.go_to(14, 10, 0).await;
    let mut calls = w.calls();
    calls.sort();
    assert_eq!(
        calls,
        ["a: say 맞음", "backed up a", "backup a (every 180)"]
    );
    assert_eq!(w.result("a", "late"), Some(RunResult::Missed));
    assert_eq!(w.result("a", "r"), Some(RunResult::Missed));
    assert_eq!(w.result("a", AUTO_BACKUP), Some(RunResult::SkippedNobody));
    assert_eq!(w.told(), []);
    let next = w.clock.at((2026, 12, 27), (15, 0, 0));
    assert_eq!(w.schedules.next_of("a", AUTO_BACKUP), Some(next));

    // Five minutes are not too late, six are.
    w.edit("a", "late", |one| one.when = daily(14, 20));
    w.go_to(14, 25, 0).await;
    assert_eq!(w.calls(), ["a: say 늦음"]);
    w.edit("a", "late", |one| one.when = daily(14, 30));
    w.go_to(14, 36, 0).await;
    assert_eq!(w.calls(), [""; 0]);
    assert_eq!(w.result("a", "late"), Some(RunResult::Missed));
}

#[tokio::test(start_paused = true)]
async fn a_step_that_sleep_held_up_is_missed() {
    let w = World::new().await;
    w.hands.turn_on("a");
    w.put("a", at_six("x", vec![Step::Backup, power(Power::Restart)]));
    w.hold("backup a");
    w.go_to(6, 0, 0).await;
    w.go_to(14, 0, 0).await;
    w.let_go("backup a").await;
    assert_eq!(w.calls(), ["backup a (이름 x)", "backed up a"]);
    assert_eq!(w.result("a", "x"), Some(RunResult::Missed));
}

#[tokio::test(start_paused = true)]
async fn a_clock_set_back_does_not_repeat() {
    let w = World::new().await;
    w.hands.turn_on("a");
    w.put("a", at_six("x", vec![say("여섯 시")]));
    w.go_to(6, 1, 0).await;
    assert_eq!(w.calls(), ["a: say 여섯 시"]);
    w.go_to(5, 59, 0).await;
    w.go_to(6, 1, 0).await;
    assert_eq!(w.calls(), [""; 0]);

    // One that was far ahead does not put all off until then.
    *w.clock.now.lock().unwrap() = w.clock.at((2027, 12, 27), (12, 0, 0));
    settle().await;
    *w.clock.now.lock().unwrap() = w.clock.at((2026, 12, 28), (5, 0, 0));
    settle().await;
    let next = w.clock.at((2026, 12, 28), (6, 0, 0));
    assert_eq!(w.schedules.next_of("a", "x"), Some(next));
}

#[tokio::test(start_paused = true)]
async fn a_clock_set_back_makes_no_wait_longer() {
    let w = World::new().await;
    w.hands.turn_on("a");
    w.put("a", restart_in_five());
    w.go_to(6, 0, 0).await;
    w.go_to(6, 2, 0).await;
    w.go_to(5, 32, 0).await;
    w.calls();
    w.pass(179).await;
    assert_eq!(w.calls(), [""; 0]);
    w.pass(1).await;
    assert_eq!(w.calls(), ["stop a to restart", "start a"]);
}

#[tokio::test(start_paused = true)]
async fn a_run_still_going_is_not_started_twice() {
    let w = World::new().await;
    w.hands.turn_on("a");
    w.put("a", every("x", 15));
    w.hold("backup a");
    w.go_to(6, 0, 0).await;
    w.go_to(6, 4, 0).await;
    w.go_to(6, 15, 0).await;
    assert_eq!(w.calls(), ["backup a (이름 x)"]);
    assert_eq!(w.running().len(), 1);
    w.let_go("backup a").await;
    assert_eq!(w.calls(), ["backed up a"]);
    w.go_to(6, 30, 0).await;
    assert_eq!(w.calls(), ["backup a (이름 x)", "backed up a"]);
}

#[tokio::test(start_paused = true)]
async fn at_the_same_time_backup_goes_first_and_start_last() {
    let w = World::new().await;
    w.hands.turn_on("a");
    // The other way round than they are to go.
    w.put("a", at_six("start", vec![power(Power::Start)]));
    w.edit("a", "start", |one| one.only_running = false);
    w.put("a", at_six("stop", vec![power(Power::Stop)]));
    w.put("a", at_six("command", vec![command("weather clear")]));
    w.put("a", at_six("say", vec![say("안녕")]));
    w.put("a", at_six("backup", vec![Step::Backup]));
    w.go_to(6, 0, 0).await;
    let calls = w.calls();
    let place = |call: &str| {
        let found = calls.iter().position(|one| one == call);
        found.unwrap_or_else(|| panic!("{call} in {calls:?}"))
    };
    assert_eq!(calls.len(), 6);
    assert!(place("backup a (이름 backup)") < place("backed up a"));
    assert!(place("backed up a") < place("a: weather clear"));
    assert!(place("a: say 안녕") < place("stop a"));
    assert!(place("a: weather clear") < place("stop a"));
    assert!(place("stop a") < place("start a"));
}

#[tokio::test(start_paused = true)]
async fn a_step_waits_until_the_restart_of_another_schedule_is_over() {
    let w = World::new().await;
    w.hands.turn_on("a");
    w.put("a", at_six("r", vec![power(Power::Restart)]));
    let mut later = at_six("later", vec![say("다시 켜짐")]);
    later.when = daily(6, 1);
    w.put("a", later);
    w.hold("stop a");
    w.go_to(6, 0, 0).await;
    w.go_to(6, 1, 0).await;
    assert_eq!(w.calls(), ["stop a to restart"]);
    w.let_go("stop a").await;
    assert_eq!(w.calls(), ["start a", "a: say 다시 켜짐"]);
}

#[tokio::test(start_paused = true)]
async fn a_wait_does_not_hold_up_another_schedule() {
    let w = World::new().await;
    w.hands.turn_on("a");
    w.put("a", restart_in_five());
    let mut other = at_six("x", vec![Step::Backup, command("list")]);
    other.when = daily(6, 1);
    w.put("a", other);
    w.go_to(6, 1, 0).await;
    w.calls();
    // Both came at once, and the wait still goes on.
    assert_eq!(w.running().len(), 1);
    assert_eq!(w.result("a", "x"), Some(RunResult::Done));
}

#[tokio::test(start_paused = true)]
async fn a_server_whose_plans_cannot_be_read_does_not_stop_the_others() {
    let w = World::new().await;
    w.hands.turn_on("a");
    w.hands.turn_on("b");
    w.put("b", at_six("x", vec![say("b")]));
    w.put("a", at_six("x", vec![say("a")]));
    settle().await;
    let file = w.paths.state.join("plans").join("a.json");
    let good = fs::read(&file).unwrap();
    fs::write(&file, "{").unwrap();
    // Something was written, so that they are read again.
    w.edit("b", "x", |one| one.name = "새 이름".to_string());
    w.go_to(6, 0, 0).await;
    assert_eq!(w.calls(), ["b: say b"]);
    assert!(w.schedules.run_now("a", "x").is_err());
    assert_eq!(fs::read(&file).unwrap(), b"{");
    // Once it can be read again it goes on.
    fs::write(&file, good).unwrap();
    w.go_to(6, 2, 0).await;
    assert_eq!(w.calls(), ["a: say a"]);
}

#[tokio::test(start_paused = true)]
async fn the_app_stays_for_a_schedule_that_may_do_something() {
    let w = World::new().await;
    assert!(!w.schedules.keeps_app());
    w.put("a", at_six("x", vec![say("a")]));
    assert!(!w.schedules.keeps_app());
    w.hands.turn_on("b");
    assert!(!w.schedules.keeps_app());
    w.hands.turn_on("a");
    assert!(w.schedules.keeps_app());
    w.hands.set("a", RunState::Stopped);
    w.edit("a", "x", |one| one.only_running = false);
    assert!(w.schedules.keeps_app());
    w.edit("a", "x", |one| {
        one.only_running = true;
        one.steps = vec![power(Power::Restart)];
    });
    assert!(w.schedules.keeps_app());
    w.edit("a", "x", |one| one.steps = vec![power(Power::Stop)]);
    assert!(!w.schedules.keeps_app());
}

/// Who shows what is due goes by this, and does not look by a clock of its own.
#[tokio::test(start_paused = true)]
async fn it_is_told_when_what_is_due_may_be_another() {
    let w = World::new().await;
    settle().await;
    let mut looked = w.schedules.looked();
    looked.mark_unchanged();
    w.put("a", at_six("x", vec![say("a")]));
    settle().await;
    assert!(looked.has_changed().unwrap(), "a schedule is new");
    looked.mark_unchanged();
    w.go_to(6, 0, 0).await;
    assert!(looked.has_changed().unwrap(), "it was due");
}

#[tokio::test(start_paused = true)]
async fn a_crash_is_answered_after_ten_seconds_and_three_times_at_most() {
    let w = World::new().await;
    let revive = |on| w.settings.lock().unwrap().restart_after_crash = on;
    // Not unless the user wants it.
    assert!(!w.settings.lock().unwrap().restart_after_crash);
    w.hands.turn_on("a");
    settle().await;
    w.hands.crash("a");
    settle().await;
    w.pass(11 * 60).await;
    assert_eq!(w.calls(), [""; 0]);
    revive(true);

    for _ in 0..2 {
        w.hands.turn_on("a");
        settle().await;
        w.hands.crash("a");
        settle().await;
        w.pass(9).await;
        assert_eq!(w.calls(), [""; 0]);
        w.pass(1).await;
        assert_eq!(w.calls(), ["start a"]);
    }
    assert_eq!(w.told(), []);
    // The third within ten minutes.
    w.hands.crash("a");
    settle().await;
    w.pass(10).await;
    w.pass(60).await;
    assert_eq!(w.calls(), [""; 0]);
    let server_id = "a".to_string();
    assert_eq!(w.told(), [Told::CrashLoop { server_id }]);

    // Later it is answered again.
    w.pass(11 * 60).await;
    w.hands.turn_on("a");
    settle().await;
    w.hands.crash("a");
    settle().await;
    w.pass(10).await;
    assert_eq!(w.calls(), ["start a"]);
}

/// It ended with another code before anyone saw it stopping.
#[tokio::test(start_paused = true)]
async fn a_server_that_was_told_to_stop_is_not_started_again() {
    let w = World::new().await;
    w.settings.lock().unwrap().restart_after_crash = true;
    w.hands.turn_on("a");
    settle().await;
    w.hands.states.lock().unwrap()["a"].send_modify(|now| {
        now.state = RunState::Crashed {
            code: Some(1),
            report: None,
        };
        now.run = None;
        now.asked = true;
    });
    settle().await;
    w.pass(11 * 60).await;
    assert_eq!(w.calls(), [""; 0]);
}

#[tokio::test(start_paused = true)]
async fn a_crash_is_not_answered_against_the_user() {
    let w = World::new().await;
    w.settings.lock().unwrap().restart_after_crash = true;
    let crash = async || {
        w.hands.turn_on("a");
        settle().await;
        w.hands.crash("a");
        settle().await;
    };
    // One that never came up.
    let since = w.clock.now();
    w.hands.set("a", RunState::Starting { since });
    settle().await;
    w.hands.crash("a");
    settle().await;
    w.pass(11 * 60).await;
    // One that failed to stop in order.
    w.hands.turn_on("a");
    settle().await;
    w.hands.set(
        "a",
        RunState::Stopping {
            since,
            overdue: false,
        },
    );
    settle().await;
    w.hands.crash("a");
    settle().await;
    w.pass(11 * 60).await;
    // The user was faster, and then stopped it.
    crash().await;
    w.hands.turn_on("a");
    w.hands.set("a", RunState::Stopped);
    w.pass(11 * 60).await;
    // Switched off meanwhile.
    crash().await;
    w.settings.lock().unwrap().restart_after_crash = false;
    w.pass(11 * 60).await;
    // Taken off the list meanwhile.
    w.settings.lock().unwrap().restart_after_crash = true;
    crash().await;
    w.hands.servers.lock().unwrap().retain(|id| id != "a");
    w.pass(11 * 60).await;
    assert_eq!(w.calls(), [""; 0]);
    assert_eq!(w.told(), []);
}

#[tokio::test(start_paused = true)]
async fn a_start_after_a_crash_that_fails_is_told_with_its_kind() {
    let w = World::new().await;
    w.settings.lock().unwrap().restart_after_crash = true;
    let (need_mb, free_mb) = (2, 1);
    let low = Problem::LowMemory { need_mb, free_mb };
    let crashed_again = Error::NotRunning("a".to_string());
    let unfinished = Error::RestoreUnfinished("a".to_string());
    let by_others = Error::AlreadyRunning("a".to_string());
    for (error, told) in [
        (StartError::Problems(vec![low]), Some("LowMemory")),
        (crashed_again.into(), Some("NotRunning")),
        (unfinished.into(), Some("RestoreUnfinished")),
        // The user was there and wanted something else.
        (Error::Cancelled.into(), None),
        (by_others.into(), None),
    ] {
        w.pass(11 * 60).await;
        w.hands.turn_on("a");
        settle().await;
        *w.hands.not_revived.lock().unwrap() = Some(error);
        w.hands.crash("a");
        settle().await;
        w.pass(10).await;
        assert_eq!(w.calls(), ["start a"]);
        let told = told.map(|kind| Told::NotRevived {
            server_id: "a".to_string(),
            kind: kind.to_string(),
        });
        assert_eq!(w.told(), Vec::from_iter(told));
    }
}

/// Starts the server at six, also if it is off.
fn start_at_six() -> Schedule {
    Schedule {
        only_running: false,
        ..at_six("s", vec![power(Power::Start)])
    }
}

fn restart_at_six() -> Schedule {
    at_six("r", vec![power(Power::Restart)])
}

/// However long that takes, and each once.
#[tokio::test(start_paused = true)]
async fn while_they_are_held_none_begins_and_what_was_due_does_after_it() {
    let w = World::new().await;
    w.put("a", start_at_six());
    w.put("b", every("e", 15));
    w.hands.turn_on("b");
    w.go_to(5, 58, 30).await;
    w.calls();
    let file = w.paths.state.join("held.json");
    assert!(w.schedules.hold(&file).unwrap());
    // It is there before anything is moved.
    assert!(file.exists());
    let refused = w.schedules.run_now("a", "s");
    assert!(matches!(refused, Err(Error::SchedulesHeld)), "{refused:?}");
    for (hour, minute) in [(5, 59), (6, 0), (6, 1), (6, 15), (6, 30), (6, 40)] {
        w.go_to(hour, minute, 0).await;
    }
    assert_eq!(w.calls(), [""; 0]);

    w.schedules.go_on();
    assert!(!file.exists());
    settle().await;
    let mut calls = w.calls();
    calls.sort_unstable();
    assert_eq!(calls, ["backed up b", "backup b (이름 e)", "start a"]);
    assert_eq!(w.result("a", "s"), Some(RunResult::Done));
    // And then as ever.
    w.go_to(6, 44, 0).await;
    assert_eq!(w.calls(), [""; 0]);
    w.go_to(6, 45, 0).await;
    assert_eq!(w.calls().len(), 2);
}

/// Once, however long the app was away, and also where the move was broken off.
#[tokio::test(start_paused = true)]
async fn what_was_due_begins_once_the_app_is_started_again() {
    for away in [60, 3 * 3600, 5 * 24 * 3600] {
        let mut w = World::new().await;
        w.put("a", start_at_six());
        settle().await;
        let file = w.paths.state.join("held.json");
        assert!(w.schedules.hold(&file).unwrap());
        w.go_to(6, 10, 0).await;
        w.work.abort();
        *w.clock.now.lock().unwrap() += Duration::from_secs(away);

        w.start_app_anew(&file);
        settle().await;
        assert_eq!(w.calls(), ["start a"], "{away}");
        assert!(!file.exists());
        // Not another time.
        w.start_app_anew(&file);
        settle().await;
        assert_eq!(w.calls(), [""; 0]);
    }
}

/// By a version of the app that knows of no holding, or because the note of it could
/// not be removed.
#[tokio::test(start_paused = true)]
async fn what_was_done_since_they_were_held_is_not_done_again() {
    // At the time itself, and by hand or late: that may have been for it.
    for (minute, second) in [(0, 0), (20, 7)] {
        let mut w = World::new().await;
        w.put("a", start_at_six());
        w.put("b", every("e", 15));
        w.hands.turn_on("b");
        settle().await;
        let file = w.paths.state.join("held.json");
        assert!(w.schedules.hold(&file).unwrap());
        w.go_to(6, 25, 0).await;
        w.work.abort();
        let at = w.clock.at((2026, 12, 27), (6, minute, second));
        let result = RunResult::Done;
        w.edit("a", "s", |one| one.last = Some(LastRun { at, result }));
        w.calls();

        w.start_app_anew(&file);
        settle().await;
        let mut calls = w.calls();
        calls.sort_unstable();
        // What nobody has done is still done.
        assert_eq!(calls, ["backed up b", "backup b (이름 e)"]);
        assert!(!file.exists());
    }
}

/// The clock was wrong when it was noted.
#[tokio::test(start_paused = true)]
async fn a_last_run_from_later_than_now_holds_up_nothing() {
    let mut w = World::new().await;
    w.put("a", start_at_six());
    let file = w.paths.state.join("held.json");
    let at = w.clock.at((2028, 1, 27), (6, 0, 0));
    let result = RunResult::Done;
    w.edit("a", "s", |one| one.last = Some(LastRun { at, result }));
    w.start_app_anew(&file);
    settle().await;
    w.go_to(6, 0, 0).await;
    assert_eq!(w.calls(), ["start a"]);
}

#[tokio::test(start_paused = true)]
async fn what_is_due_of_plans_that_cannot_be_read_is_kept_for_them_alone() {
    let mut w = World::new().await;
    w.put("a", start_at_six());
    let mut one = start_at_six();
    one.id = "t".to_string();
    w.put("b", one);
    settle().await;
    let file = w.paths.state.join("held.json");
    assert!(w.schedules.hold(&file).unwrap());
    w.go_to(6, 10, 0).await;
    let plans = w.paths.state.join("plans").join("a.json");
    let good = fs::read(&plans).unwrap();
    fs::write(&plans, "{").unwrap();
    // The one is not begun again by the start after the next.
    for calls in [vec!["start b"], vec![]] {
        w.plans = Arc::new(PlanStore::open(&w.paths));
        w.start_app_anew(&file);
        settle().await;
        assert_eq!(w.calls(), calls);
        assert!(file.exists());
    }

    fs::write(&plans, good).unwrap();
    w.go_to(7, 0, 0).await;
    assert_eq!(w.calls(), ["start a"]);
    assert!(!file.exists());
}

/// What was owed from before a move does not go with the next one that fails.
#[tokio::test(start_paused = true)]
async fn a_move_that_fails_takes_back_only_that_they_were_held_for_it() {
    let mut w = World::new().await;
    w.put("a", start_at_six());
    settle().await;
    let file = w.paths.state.join("held.json");
    assert!(w.schedules.hold(&file).unwrap());
    let noted = fs::read(&file).unwrap();
    w.go_to(6, 10, 0).await;
    let plans = w.paths.state.join("plans").join("a.json");
    let good = fs::read(&plans).unwrap();
    fs::write(&plans, "{").unwrap();
    w.plans = Arc::new(PlanStore::open(&w.paths));
    w.start_app_anew(&file);
    w.go_to(9, 0, 0).await;

    assert!(w.schedules.hold(&file).unwrap());
    w.go_to(9, 5, 0).await;
    w.schedules.go_on();
    // Only `a` owes something, and that from when it was held first.
    let of_a = |bytes: &[u8]| {
        let note: serde_json::Value = serde_json::from_slice(bytes).unwrap();
        note["a"].clone()
    };
    let left = fs::read(&file).expect("what it owes is written down no more");
    assert_eq!(of_a(&left), of_a(&noted));

    // The app ends before they can be read: only the note tells the next one.
    w.work.abort();
    fs::write(&plans, good).unwrap();
    *w.clock.now.lock().unwrap() += Duration::from_secs(3 * 3600);
    w.plans = Arc::new(PlanStore::open(&w.paths));
    w.start_app_anew(&file);
    settle().await;
    assert_eq!(w.calls(), ["start a"]);
    assert!(!file.exists());
}

#[tokio::test(start_paused = true)]
async fn they_are_not_held_where_that_cannot_be_written_down() {
    let w = World::new().await;
    w.put("a", start_at_six());
    settle().await;
    let file = w.paths.state.join("held.json");
    fs::create_dir(&file).unwrap();
    assert!(w.schedules.hold(&file).is_err());
    w.go_to(6, 0, 0).await;
    assert_eq!(w.calls(), ["start a"]);
}

#[tokio::test(start_paused = true)]
async fn they_are_not_held_while_one_goes_on() {
    let w = World::new().await;
    w.put("a", start_at_six());
    w.hold("start a");
    w.go_to(6, 0, 0).await;
    assert_eq!(w.running().len(), 1);
    let file = w.paths.state.join("held.json");
    let holds = || w.schedules.hold(&file).unwrap();
    assert!(!holds());
    w.let_go("start a").await;
    assert!(holds());
    w.schedules.go_on();

    // Nor while a server that crashed waits for its start.
    w.settings.lock().unwrap().restart_after_crash = true;
    w.hands.crash("a");
    settle().await;
    assert!(w.schedules.is_reviving());
    assert!(!holds());
    assert!(!file.exists());
}

#[tokio::test(start_paused = true)]
async fn restarts_of_many_servers_go_one_after_the_other() {
    let w = World::new().await;
    w.add(&["c", "d", "e"]);
    let servers = ["a", "b", "c", "d", "e"];
    for id in servers {
        w.hands.turn_on(id);
        w.put(id, restart_at_six());
        w.hold(&format!("start {id}"));
    }
    w.go_to(6, 0, 0).await;
    for (place, id) in servers.into_iter().enumerate() {
        // The others are still on, and none of them is being switched.
        assert_eq!(
            w.calls(),
            [format!("stop {id} to restart"), format!("start {id}")]
        );
        for later in &servers[place + 1..] {
            assert!(w.is_running(later), "{later}");
        }
        w.let_go(&format!("start {id}")).await;
        assert_eq!(w.result(id, "r"), Some(RunResult::Done));
    }
    assert_eq!(w.calls(), [""; 0]);
    assert_eq!(w.running(), []);
}

#[tokio::test(start_paused = true)]
async fn whoever_stops_a_server_is_obeyed_by_what_was_asked_for_before() {
    // While a restart stops it.
    let w = World::new().await;
    w.hands.turn_on("a");
    w.put("a", restart_at_six());
    w.hold("stop a");
    w.go_to(6, 0, 0).await;
    w.hands.told_to_stop("a");
    w.let_go("stop a").await;
    assert_eq!(w.calls(), ["stop a to restart"]);
    assert_eq!(w.result("a", "r"), Some(RunResult::Stopped));

    // While a restart, or a start, waits for its turn.
    for action in [Power::Restart, Power::Start] {
        let w = World::new().await;
        w.hands.turn_on("a");
        w.put("a", restart_at_six());
        w.hold("start a");
        let mut one = at_six("s", vec![power(action)]);
        one.only_running = false;
        w.put("b", one);
        if action == Power::Restart {
            w.hands.turn_on("b");
        }
        w.go_to(6, 0, 0).await;
        assert_eq!(w.calls(), ["stop a to restart", "start a"]);
        w.hands.told_to_stop("b");
        w.hands.set("b", RunState::Stopped);
        w.let_go("start a").await;
        assert_eq!(w.calls(), [""; 0], "{action:?}");
        assert_eq!(w.result("b", "s"), Some(RunResult::Stopped));
        // What is asked for later is done.
        w.put("b", {
            let mut later = at_six("t", vec![power(action)]);
            later.when = daily(7, 0);
            later.only_running = false;
            later
        });
        w.go_to(7, 0, 0).await;
        assert_eq!(w.calls(), ["start b"]);
    }

    // After a crash, told as it crashed or before it is started again.
    let w = World::new().await;
    w.settings.lock().unwrap().restart_after_crash = true;
    for is_first in [true, false] {
        w.hands.turn_on("a");
        settle().await;
        if is_first {
            w.hands.told_to_stop("a");
        }
        w.hands.crash("a");
        settle().await;
        if !is_first {
            w.hands.told_to_stop("a");
        }
        w.pass(11 * 60).await;
        assert_eq!(w.calls(), [""; 0]);
    }
    w.hands.turn_on("a");
    settle().await;
    w.hands.crash("a");
    settle().await;
    w.pass(10).await;
    assert_eq!(w.calls(), ["start a"]);
}

#[tokio::test(start_paused = true)]
async fn a_server_the_user_has_started_since_is_left_on() {
    let again = |w: &World, id: &str| {
        w.hands.told_to_stop(id);
        w.hands.set(id, RunState::Stopped);
        w.hands.turn_on(id);
    };
    // While a restart waits for its turn.
    let w = World::new().await;
    for id in ["a", "b"] {
        w.hands.turn_on(id);
        w.put(id, restart_at_six());
    }
    w.hold("start a");
    w.go_to(6, 0, 0).await;
    again(&w, "b");
    w.let_go("start a").await;
    assert_eq!(w.calls(), ["stop a to restart", "start a"]);
    assert_eq!(w.result("b", "r"), Some(RunResult::Stopped));
    assert!(w.is_running("b"));

    // While what ends it waits for a backup, or for its time.
    for step in [power(Power::Stop), power(Power::Restart), command("stop")] {
        for before in [Step::Backup, Step::Wait { seconds: 60 }] {
            let w = World::new().await;
            w.hands.turn_on("a");
            w.hold("backup a");
            let waits = before == Step::Backup;
            w.put("a", at_six("s", vec![before, step.clone()]));
            w.go_to(6, 0, 0).await;
            again(&w, "a");
            w.let_go("backup a").await;
            w.pass(60).await;
            let calls = w.calls();
            assert_eq!(calls.len(), if waits { 2 } else { 0 }, "{calls:?}");
            assert_eq!(w.result("a", "s"), Some(RunResult::Stopped), "{step:?}");
            assert!(w.is_running("a"));
        }
    }

    // One that is stopped while a restart waits for its time stays off.
    let w = World::new().await;
    w.hands.turn_on("a");
    let steps = vec![Step::Wait { seconds: 60 }, power(Power::Restart)];
    let mut one = at_six("s", steps);
    one.only_running = false;
    w.put("a", one);
    w.go_to(6, 0, 0).await;
    w.hands.told_to_stop("a");
    w.hands.set("a", RunState::Stopped);
    w.pass(60).await;
    assert_eq!(w.calls(), [""; 0]);
    assert_eq!(w.result("a", "s"), Some(RunResult::Stopped));
}

#[tokio::test(start_paused = true)]
async fn a_crash_of_a_run_of_the_user_is_answered_whatever_was_stopped_before() {
    let w = World::new().await;
    w.settings.lock().unwrap().restart_after_crash = true;
    w.hands.turn_on("a");
    settle().await;
    w.hold("start a");
    assert!(!w.schedules.is_reviving());
    w.hands.crash("a");
    settle().await;
    assert!(w.schedules.is_reviving(), "it is still to come");
    w.pass(10).await;
    assert_eq!(w.calls(), ["start a"]);
    assert!(w.schedules.is_reviving(), "it is under way");
    // The user stops it and starts it before that start is over.
    w.hands.told_to_stop("a");
    w.hands.turn_on("a");
    w.let_go("start a").await;
    assert!(!w.schedules.is_reviving());
    w.hands.crash("a");
    settle().await;
    w.pass(10).await;
    assert_eq!(w.calls(), ["start a"]);
}

#[tokio::test(start_paused = true)]
async fn it_is_said_when_a_restart_is_over_whatever_came_of_it() {
    let over = |w: &World| std::mem::take(&mut *w.hands.restarts_over.lock().unwrap());
    let a = |off| vec![("a".to_string(), off)];
    let restarting = async || {
        let w = World::new().await;
        w.hands.turn_on("a");
        w.put("a", restart_at_six());
        w
    };
    let w = restarting().await;
    w.go_to(6, 0, 0).await;
    assert_eq!(over(&w), a(false), "it is on again");

    // The start fails.
    let w = restarting().await;
    let failing = &w.hands.failing;
    failing.lock().unwrap().insert("start a".to_string());
    w.go_to(6, 0, 0).await;
    assert_eq!(over(&w), a(true));

    // The schedule is deleted while the server stops, which goes on.
    let w = restarting().await;
    w.hold("stop a");
    w.go_to(6, 0, 0).await;
    assert_eq!(over(&w), []);
    w.delete("a", "r");
    settle().await;
    assert_eq!(over(&w), a(false));

    // The same, right after the server has stopped.
    let w = restarting().await;
    let schedules = w.schedules.clone();
    let end: Hook = Box::new(move || schedules.stop("a", "r"));
    *w.hands.before_off.lock().unwrap() = Some(end);
    w.go_to(6, 0, 0).await;
    assert_eq!(w.calls(), ["stop a to restart"]);
    assert_eq!(over(&w).len(), 1);

    // One that stops the server for good is none.
    let w = World::new().await;
    w.hands.turn_on("a");
    w.put("a", at_six("s", vec![power(Power::Stop)]));
    w.go_to(6, 0, 0).await;
    assert_eq!(over(&w), []);
}

#[tokio::test(start_paused = true)]
async fn a_server_stays_on_until_its_turn_comes() {
    let w = World::new().await;
    w.put("a", start_at_six());
    w.hands.turn_on("b");
    w.put("b", restart_at_six());
    let mut says = at_six("says", vec![say("아직 켜져 있음")]);
    says.when = daily(6, 1);
    w.put("b", says);
    w.hold("start a");
    w.go_to(6, 0, 0).await;
    assert_eq!(w.calls(), ["start a"]);
    assert!(w.is_running("b"));
    assert_eq!(w.running().len(), 2);
    // A message does not wait for the restart that waits.
    w.go_to(6, 1, 0).await;
    assert_eq!(w.calls(), ["b: say 아직 켜져 있음"]);
    assert_eq!(w.result("b", "says"), Some(RunResult::Done));
    w.let_go("start a").await;
    assert_eq!(w.calls(), ["stop b to restart", "start b"]);
    assert_eq!(w.result("b", "r"), Some(RunResult::Done));
}

#[tokio::test(start_paused = true)]
async fn a_server_that_never_gets_ready_holds_the_others_up_for_three_minutes_only() {
    let w = World::new().await;
    w.add(&["c"]);
    for id in ["a", "b", "c"] {
        w.hands.turn_on(id);
        w.put(id, restart_at_six());
    }
    w.hold("start a");
    w.go_to(6, 0, 0).await;
    assert_eq!(w.calls(), ["stop a to restart", "start a"]);
    w.pass(179).await;
    assert_eq!(w.calls(), [""; 0]);
    w.pass(1).await;
    let others = [
        "stop b to restart",
        "start b",
        "stop c to restart",
        "start c",
    ];
    assert_eq!(w.calls(), others);
    // It goes on starting all the same.
    assert_eq!(w.result("a", "r"), None);
    assert_eq!(w.running().len(), 1);
    w.let_go("start a").await;
    assert!(w.is_running("a"));
    assert_eq!(w.result("a", "r"), Some(RunResult::Done));
    assert_eq!(w.calls(), [""; 0]);
}

#[tokio::test(start_paused = true)]
async fn a_failed_start_lets_the_next_one_go_at_once() {
    let w = World::new().await;
    w.add(&["c"]);
    for id in ["a", "b", "c"] {
        w.put(id, start_at_six());
    }
    w.hold("start a");
    w.hold("start b");
    let failing = &w.hands.failing;
    failing.lock().unwrap().insert("start a".to_string());
    let panicking = &w.hands.panicking;
    panicking.lock().unwrap().insert("start b".to_string());
    w.go_to(6, 0, 0).await;
    assert_eq!(w.calls(), ["start a"]);
    w.let_go("start a").await;
    assert_eq!(w.calls(), ["start b"]);
    assert!(matches!(
        w.result("a", "s"),
        Some(RunResult::Failed { step: 0, .. })
    ));
    // Nor is the turn lost with one that panics.
    w.let_go("start b").await;
    assert_eq!(w.calls(), ["start c"]);
    assert_eq!(w.result("c", "s"), Some(RunResult::Done));
    assert_eq!(w.running(), []);
}

#[tokio::test(start_paused = true)]
async fn a_schedule_stopped_while_it_waits_touches_nothing() {
    type End = fn(&World);
    let ends: [End; 4] = [
        |w| w.schedules.stop("b", "r"),
        |w| w.edit("b", "r", |one| one.on = false),
        |w| w.delete("b", "r"),
        |w| w.hands.servers.lock().unwrap().retain(|id| id != "b"),
    ];
    for (which, end) in ends.into_iter().enumerate() {
        let results = [Some(RunResult::Stopped), Some(RunResult::Stopped), None];
        let w = World::new().await;
        w.add(&["c"]);
        w.put("a", start_at_six());
        for id in ["b", "c"] {
            w.hands.turn_on(id);
            w.put(id, restart_at_six());
        }
        w.hold("start a");
        w.go_to(6, 0, 0).await;
        assert_eq!(w.calls(), ["start a"]);
        end(&w);
        settle().await;
        assert_eq!(w.running().len(), 2, "{which}");
        w.let_go("start a").await;
        // The next one goes, and this one is as it was.
        assert_eq!(w.calls(), ["stop c to restart", "start c"], "{which}");
        assert!(w.is_running("b"));
        if let Some(result) = results.get(which) {
            assert_eq!(w.result("b", "r"), *result);
        }
    }
}

#[tokio::test(start_paused = true)]
async fn waiting_for_the_turn_is_not_late() {
    let w = World::new().await;
    w.add(&["c"]);
    for id in ["a", "b"] {
        w.put(id, start_at_six());
        w.hold(&format!("start {id}"));
    }
    w.hands.turn_on("c");
    w.put("c", restart_at_six());
    w.go_to(6, 0, 0).await;
    w.pass(180).await;
    assert_eq!(w.calls(), ["start a", "start b"]);
    w.pass(179).await;
    assert_eq!(w.calls(), [""; 0]);
    // Six minutes after it was due.
    w.pass(1).await;
    assert_eq!(w.calls(), ["stop c to restart", "start c"]);
    assert_eq!(w.result("c", "r"), Some(RunResult::Done));
}

#[tokio::test(start_paused = true)]
async fn servers_that_crashed_together_start_one_after_the_other() {
    let w = World::new().await;
    w.settings.lock().unwrap().restart_after_crash = true;
    for id in ["a", "b"] {
        w.hands.turn_on(id);
        w.hold(&format!("start {id}"));
    }
    settle().await;
    w.hands.crash("a");
    w.hands.crash("b");
    settle().await;
    w.pass(10).await;
    let first = w.calls();
    assert_eq!(first.len(), 1, "{first:?}");
    let second = match first[0].as_str() {
        "start a" => "start b",
        _ => "start a",
    };
    w.let_go(&first[0]).await;
    assert_eq!(w.calls(), [second]);
    w.let_go(second).await;
    assert!(w.is_running("a") && w.is_running("b"));
}

#[tokio::test(start_paused = true)]
async fn a_backup_and_a_stop_do_not_wait_for_a_start() {
    let w = World::new().await;
    w.put("a", start_at_six());
    w.hands.turn_on("b");
    w.put("b", at_six("x", vec![Step::Backup, power(Power::Stop)]));
    w.hold("start a");
    w.go_to(6, 0, 0).await;
    let mut calls = w.calls();
    calls.sort();
    let done = ["backed up b", "backup b (이름 x)", "start a", "stop b"];
    assert_eq!(calls, done);
    assert_eq!(w.result("b", "x"), Some(RunResult::Done));
    assert_eq!(w.result("a", "s"), None);
}

#[tokio::test(start_paused = true)]
async fn a_server_that_was_launched_keeps_the_turn_when_its_schedule_is_stopped() {
    // Until it is ready, until three minutes are over, and not at all if it
    // was not launched.
    for which in 0..3 {
        let w = World::new().await;
        w.put("a", start_at_six());
        w.put("b", start_at_six());
        w.hold("start a");
        if which < 2 {
            let launching = &w.hands.launching;
            launching.lock().unwrap().insert("start a".to_string());
        }
        w.go_to(6, 0, 0).await;
        assert_eq!(w.calls(), ["start a"]);
        w.schedules.stop("a", "s");
        settle().await;
        assert_eq!(w.result("a", "s"), Some(RunResult::Stopped));
        match which {
            0 => {
                assert_eq!(w.calls(), [""; 0]);
                let since = w.clock.now();
                w.hands.set("a", RunState::Running { since });
                settle().await;
            }
            1 => {
                w.pass(179).await;
                assert_eq!(w.calls(), [""; 0]);
                w.pass(1).await;
            }
            _ => {}
        }
        assert_eq!(w.calls(), ["start b"], "{which}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_restart_that_stopped_for_too_long_waits_for_the_turn_again() {
    let w = World::new().await;
    for id in ["a", "b"] {
        w.hands.turn_on(id);
        w.put(id, restart_at_six());
    }
    w.hold("stop a");
    w.hold("start b");
    w.go_to(6, 0, 0).await;
    assert_eq!(w.calls(), ["stop a to restart"]);
    w.pass(180).await;
    assert_eq!(w.calls(), ["stop b to restart", "start b"]);
    w.let_go("stop a").await;
    assert_eq!(w.calls(), [""; 0]);
    // Switched off meanwhile it would not be started at all.
    w.let_go("start b").await;
    assert_eq!(w.calls(), ["start a"]);
    assert_eq!(w.result("a", "r"), Some(RunResult::Done));

    let w = World::new().await;
    for id in ["a", "b"] {
        w.hands.turn_on(id);
        w.put(id, restart_at_six());
    }
    w.hold("stop a");
    w.hold("start b");
    w.go_to(6, 0, 0).await;
    w.pass(180).await;
    w.let_go("stop a").await;
    w.edit("a", "r", |one| one.on = false);
    w.let_go("start b").await;
    assert_eq!(
        w.calls(),
        ["stop a to restart", "stop b to restart", "start b"]
    );
}

#[tokio::test(start_paused = true)]
async fn a_start_that_waits_is_done_once_the_server_is_on_by_other_hands() {
    let w = World::new().await;
    w.put("a", start_at_six());
    w.put("b", start_at_six());
    let mut stops = at_six("stops", vec![power(Power::Stop)]);
    stops.when = daily(6, 1);
    w.put("b", stops);
    w.hold("start a");
    w.go_to(6, 0, 0).await;
    w.hands.turn_on("b");
    settle().await;
    assert_eq!(w.result("b", "s"), Some(RunResult::Done));
    // It holds up nothing more of that server.
    w.go_to(6, 1, 0).await;
    assert_eq!(w.calls(), ["start a", "stop b"]);
    w.let_go("start a").await;
    assert_eq!(w.calls(), [""; 0]);

    // Nor is a server started that the user had on and stopped, however fast:
    // the run ends, and holds up nothing more of that server either.
    let w = World::new().await;
    w.put("a", start_at_six());
    w.put("b", start_at_six());
    let mut backs_up = at_six("x", vec![Step::Backup]);
    backs_up.when = daily(6, 1);
    backs_up.only_running = false;
    w.put("b", backs_up);
    w.hold("start a");
    w.go_to(6, 0, 0).await;
    w.hands.turn_on("b");
    w.hands.set("b", RunState::Stopped);
    settle().await;
    assert_eq!(w.result("b", "s"), Some(RunResult::Stopped));
    w.go_to(6, 1, 0).await;
    assert_eq!(w.calls(), ["start a", "backup b (이름 x)", "backed up b"]);
    w.let_go("start a").await;
    assert_eq!(w.calls(), [""; 0]);
}

#[tokio::test(start_paused = true)]
async fn a_revival_that_waits_gives_way_to_the_user() {
    let w = World::new().await;
    w.settings.lock().unwrap().restart_after_crash = true;
    w.put("a", start_at_six());
    w.hands.turn_on("b");
    let mut stops = at_six("stops", vec![power(Power::Stop)]);
    stops.when = daily(6, 1);
    w.put("b", stops);
    w.hold("start a");
    w.go_to(6, 0, 0).await;
    w.hands.crash("b");
    settle().await;
    w.pass(10).await;
    assert_eq!(w.calls(), ["start a"]);
    w.hands.turn_on("b");
    w.go_to(6, 1, 0).await;
    assert_eq!(w.calls(), ["stop b"]);
    w.let_go("start a").await;
    assert_eq!(w.calls(), [""; 0]);
}

#[tokio::test(start_paused = true)]
async fn a_server_that_was_launched_keeps_the_turn_while_it_stops() {
    let w = World::new().await;
    w.put("a", start_at_six());
    w.put("b", start_at_six());
    w.hold("start a");
    let launching = &w.hands.launching;
    launching.lock().unwrap().insert("start a".to_string());
    w.go_to(6, 0, 0).await;
    // The user stops the server, and the schedule with it.
    let since = w.clock.now();
    let overdue = false;
    w.hands.set("a", RunState::Stopping { since, overdue });
    w.schedules.stop("a", "s");
    settle().await;
    assert_eq!(w.calls(), ["start a"]);
    w.hands.set("a", RunState::Stopped);
    settle().await;
    assert_eq!(w.calls(), ["start b"]);
}

#[tokio::test(start_paused = true)]
async fn a_turn_that_launched_nothing_goes_on_though_the_server_starts_by_other_hands() {
    let w = World::new().await;
    w.add(&["c"]);
    w.put("a", start_at_six());
    w.hold("start a");
    let since = w.clock.now();
    w.hands.set("b", RunState::Starting { since });
    w.put("b", restart_at_six());
    let mut later = start_at_six();
    later.when = daily(6, 10);
    w.put("c", later);
    w.go_to(6, 0, 0).await;
    assert_eq!(w.calls(), ["start a"]);
    // The PC slept: the restart is missed when its turn has come.
    w.go_to(6, 10, 0).await;
    assert_eq!(w.result("b", "r"), Some(RunResult::Missed));
    assert_eq!(w.calls(), ["start c"]);
}

#[tokio::test(start_paused = true)]
async fn a_start_does_not_miss_the_end_of_a_stop() {
    // The server is started again before anyone saw it off.
    let w = World::new().await;
    let since = w.clock.now();
    let overdue = false;
    w.hands.turn_on("b");
    w.hands.set("b", RunState::Stopping { since, overdue });
    w.put("b", start_at_six());
    w.go_to(6, 0, 0).await;
    w.hands.set("b", RunState::Stopped);
    w.hands.turn_on("b");
    settle().await;
    assert_eq!(w.result("b", "s"), Some(RunResult::Done));
    assert_eq!(w.calls(), [""; 0]);

    // One that waits for its turn does not wait for a server that others
    // started and stop already.
    let w = World::new().await;
    w.put("a", start_at_six());
    w.put("b", start_at_six());
    w.hold("start a");
    w.go_to(6, 0, 0).await;
    w.hands.turn_on("b");
    w.hands.set("b", RunState::Stopping { since, overdue });
    settle().await;
    assert_eq!(w.result("b", "s"), Some(RunResult::Stopped));
    assert_eq!(w.calls(), ["start a"]);
}

#[tokio::test(start_paused = true)]
async fn a_restart_that_waits_again_leaves_a_server_alone_that_ran_meanwhile() {
    for stays_on in [false, true] {
        let w = World::new().await;
        for id in ["a", "b"] {
            w.hands.turn_on(id);
            w.put(id, restart_at_six());
        }
        w.hold("stop a");
        w.hold("start b");
        w.go_to(6, 0, 0).await;
        w.pass(180).await;
        w.let_go("stop a").await;
        w.calls();
        w.hands.turn_on("a");
        let result = match stays_on {
            true => RunResult::Done,
            false => {
                w.hands.set("a", RunState::Stopped);
                RunResult::Stopped
            }
        };
        settle().await;
        assert_eq!(w.result("a", "r"), Some(result), "{stays_on}");
        w.let_go("start b").await;
        assert_eq!(w.calls(), [""; 0], "{stays_on}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_start_looks_anew_at_a_run_that_began_while_it_waited_for_a_stop() {
    let stopping = |w: &World| {
        let since = w.clock.now();
        let overdue = false;
        w.hands.set("b", RunState::Stopping { since, overdue });
    };
    // Someone else starts it: that is waited for.
    let w = World::new().await;
    w.hands.turn_on("b");
    stopping(&w);
    w.put("b", start_at_six());
    w.go_to(6, 0, 0).await;
    let since = w.clock.now();
    w.hands.set("b", RunState::Stopped);
    w.hands.set("b", RunState::Starting { since });
    settle().await;
    assert_eq!(w.result("b", "s"), None);
    w.hands.set("b", RunState::Running { since });
    settle().await;
    assert_eq!(w.result("b", "s"), Some(RunResult::Done));
    assert_eq!(w.calls(), [""; 0]);

    // It is on and being stopped again: it is started once it is off.
    let w = World::new().await;
    w.hands.turn_on("b");
    stopping(&w);
    w.put("b", start_at_six());
    w.go_to(6, 0, 0).await;
    w.hands.set("b", RunState::Stopped);
    w.hands.turn_on("b");
    stopping(&w);
    settle().await;
    assert_eq!(w.result("b", "s"), None);
    assert_eq!(w.calls(), [""; 0]);
    w.hands.set("b", RunState::Stopped);
    settle().await;
    assert_eq!(w.calls(), ["start b"]);
    assert_eq!(w.result("b", "s"), Some(RunResult::Done));
}
