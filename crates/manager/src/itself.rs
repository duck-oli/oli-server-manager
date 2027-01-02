//! The looks at the address that the app makes by itself: whether a server that was just
//! started still has the one that friends were given, and whether friends get in by it. The
//! second is of the game's port alone, only after the user has agreed to just that, and
//! nobody is told of it: it is on the page. All servers wait in one row.

use std::{
    collections::{HashMap, HashSet},
    hash::{BuildHasher, RandomState},
    net::Ipv4Addr,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant},
};

use mcsm_core::{
    CoreCtx,
    reach::{Answer, Checked, Kept, Lookout, Started},
    run::{RunState, Supervisor},
    store::Store,
};
use tokio::{
    sync::{Notify, broadcast},
    task::spawn_blocking,
    time::{sleep, sleep_until, timeout},
};

use crate::{
    backend::{AddressNews, Asks, asks_of},
    lan::lan_ip,
    link::States,
};

/// How often it is looked which are due. Nobody outside is asked for that.
const TICK: Duration = Duration::from_secs(30);
/// Between two times that somebody outside is asked.
const APART: Duration = match cfg!(test) {
    true => Duration::from_millis(300),
    false => Duration::from_secs(10),
};
/// How long the folder of one server may hold up the others.
const READS: Duration = Duration::from_secs(5);
/// No server is asked about more often, whatever changes.
const AGAIN: Duration = Duration::from_secs(10 * 60);
/// How old a good answer may be when a server is started.
const OLD: Duration = Duration::from_secs(12 * 60 * 60);
/// How often one is asked about that stays on.
const DAY: Duration = Duration::from_secs(24 * 60 * 60);

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What an answer is of: with any other it is of no use.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Now {
    run: Option<u64>,
    port: u16,
    /// The address of this PC at home.
    lan: Option<Ipv4Addr>,
    /// Another number each time the connection for friends was seen to come from another
    /// address. That one is not taken for the address of the home.
    moves: u64,
}

struct Tried {
    at: Instant,
    now: Now,
    /// There was no answer, for the first time.
    once_more: bool,
}

fn is_due(kept: &Kept, now: &Now, tried: Option<&Tried>) -> bool {
    due_at(kept, now, tried, Instant::now())
}

/// `at` is when that is asked.
fn due_at(kept: &Kept, now: &Now, tried: Option<&Tried>, at: Instant) -> bool {
    let checked = kept.checked(now.port);
    let ago = checked.and_then(|checked| checked.at.elapsed().ok());
    let since = |tried: &Tried| at.saturating_duration_since(tried.at);
    // Also where the user has just asked.
    if ago.is_some_and(|ago| ago < AGAIN) || tried.is_some_and(|one| since(one) < AGAIN) {
        return false;
    }
    match tried.filter(|tried| tried.now.run == now.run) {
        None => {
            let open = checked.is_some_and(|checked| checked.java == Answer::Open);
            let before = |since| checked.is_none_or(|checked| checked.at < since);
            let moved = kept.moved.is_some_and(before) || kept.moved_at_home(now.lan);
            !open || moved || ago.is_none_or(|ago| ago >= OLD)
        }
        Some(tried) => tried.now != *now || tried.once_more || since(tried) >= DAY,
    }
}

/// The servers that were just started and whose address is still to be compared, with the
/// run of each.
#[derive(Default)]
pub(crate) struct Starts {
    of: Mutex<HashMap<String, u64>>,
    wake: Notify,
}

impl Starts {
    pub fn add(&self, id: &str, run: u64) {
        {
            let mut of = locked(&self.of);
            // Who was slow to read the files of an older run comes after the newer one.
            if of.get(id).is_some_and(|waits| *waits >= run) {
                return;
            }
            of.insert(id.to_string(), run);
        }
        self.wake.notify_one();
    }

    fn done(&self, id: &str, run: u64) {
        let mut of = locked(&self.of);
        // Not one that began meanwhile.
        if of.get(id) == Some(&run) {
            of.remove(id);
        }
    }
}

/// The servers whose folder is being read. One that hangs has one thread, however often it
/// is asked for.
#[derive(Clone, Default)]
struct Reads(Arc<Mutex<HashSet<String>>>);

struct Reading(Reads, String);

impl Drop for Reading {
    fn drop(&mut self) {
        locked(&self.0.0).remove(&self.1);
    }
}

impl Reads {
    /// `None` also for one that takes too long, or did before and has not come back.
    async fn read<T: Send + 'static>(
        &self,
        id: &str,
        read: impl FnOnce(&str) -> Option<T> + Send + 'static,
    ) -> Option<T> {
        if !locked(&self.0).insert(id.to_string()) {
            return None;
        }
        let reading = Reading(self.clone(), id.to_string());
        let read = spawn_blocking(move || read(&reading.1));
        timeout(READS, read).await.ok()?.ok().flatten()
    }
}

/// Says of a look whether it may still go, and be kept: right before anything leaves this PC
/// for it, also to look up a name, and as it is written down.
struct Gate {
    store: Arc<Store>,
    states: States,
    /// See [`Now::moves`].
    moves: Counted,
    id: String,
    /// It is for a start of the server, and not by itself.
    start: bool,
    now: Now,
    domain: Option<String>,
    domain_port: Option<u16>,
    /// What the user has checked last.
    last: Option<Checked>,
}

pub(crate) type Counted = Arc<dyn Fn() -> u64 + Send + Sync>;

impl Gate {
    fn open(&self, kept: &Kept, port: u16, lan: Option<Ipv4Addr>) -> bool {
        let now = Now {
            run: self.now.run,
            port,
            lan,
            moves: (self.moves)(),
        };
        now == self.now
            && allowed(&self.store, self.start)
            && run_of(&self.states, &self.id, self.start) == Some(self.now.run)
            && (&kept.domain, kept.domain_port) == (&self.domain, self.domain_port)
            && kept.last == self.last
    }
}

/// Whether the user lets it be looked. Of a start only the address of the home is asked for,
/// and only where the user has checked the server.
fn allowed(store: &Store, start: bool) -> bool {
    let settings = store.settings();
    settings.look_at_address && (start || settings.looks_itself)
}

/// The run of a server that there is something to look at of.
fn run_of(states: &States, id: &str, start: bool) -> Option<Option<u64>> {
    let states = states(id);
    let now = states.borrow();
    let on = match now.state {
        RunState::Running { .. } | RunState::Left { .. } => true,
        _ => start && now.state.is_ours(),
    };
    on.then_some(now.run)
}

/// What the looks need.
pub(crate) struct Needs {
    pub ctx: CoreCtx,
    pub supervisor: Arc<Supervisor>,
    pub states: States,
    /// See [`Now::moves`].
    pub moves: Counted,
    pub lookout: Arc<Mutex<Arc<Lookout>>>,
    pub starts: Arc<Starts>,
    /// Who hears that the address is another one.
    pub news: broadcast::Sender<AddressNews>,
}

pub(crate) struct Looks {
    of: Needs,
    reads: Reads,
    tried: HashMap<String, Tried>,
    /// When the address of the home was asked for, for each server.
    homes: HashMap<String, Instant>,
    /// When anybody was asked last.
    asked: Option<Instant>,
}

impl Looks {
    pub fn new(of: Needs) -> Looks {
        Looks {
            of,
            reads: Reads::default(),
            tried: HashMap::new(),
            homes: HashMap::new(),
            asked: None,
        }
    }

    pub async fn run(mut self) {
        let starts = self.of.starts.clone();
        let mut next = Instant::now() + TICK;
        loop {
            tokio::select! {
                () = sleep_until(next.into()) => {
                    self.pass().await;
                    next = Instant::now() + TICK;
                }
                () = starts.wake.notified() => self.starts().await,
            }
        }
    }

    /// Looks at all that are due now.
    pub async fn pass(&mut self) {
        self.starts().await;
        if !allowed(&self.of.ctx.store, false) {
            return;
        }
        let mut due = Vec::new();
        for id in self.of.ctx.store.ids() {
            if let Some((kept, gate)) = self.gate(&id, None).await
                && is_due(&kept.newest(), &gate.now, self.tried.get(&id))
            {
                due.push(id);
            }
        }
        // Another order each time.
        let chance = RandomState::new();
        due.sort_by_key(|id| chance.hash_one(id));
        for id in due {
            // Somebody waits for these.
            self.starts().await;
            self.look(&id).await;
        }
    }

    /// The port of the server, what is kept of it and the address of this PC at home.
    async fn read(&self, id: &str) -> Option<(u16, Kept, Option<Ipv4Addr>)> {
        let (ctx, supervisor) = (self.of.ctx.clone(), self.of.supervisor.clone());
        let read = move |id: &str| {
            let (port, _) = supervisor.listening(id).ok()?;
            let kept = ctx.reach.read(id).ok()?;
            (port != 0).then(|| (port, kept, lan_ip()))
        };
        self.reads.read(id, read).await
    }

    /// What is kept of a server, and what says whether a look at it may go on. `start` is the
    /// run that it is for. `None` where there is nothing to look at.
    async fn gate(&self, id: &str, start: Option<u64>) -> Option<(Kept, Arc<Gate>)> {
        let of = &self.of;
        let run = match start {
            Some(run) => Some(run),
            None => run_of(&of.states, id, false)?,
        };
        let moves = (of.moves)();
        let (port, kept, lan) = self.read(id).await?;
        let now = Now {
            run,
            port,
            lan,
            moves,
        };
        let gate = Gate {
            store: of.ctx.store.clone(),
            states: of.states.clone(),
            moves: of.moves.clone(),
            id: id.to_string(),
            start: start.is_some(),
            now,
            domain: kept.domain.clone(),
            domain_port: kept.domain_port,
            last: kept.last.clone(),
        };
        gate.open(&kept, port, lan).then(|| (kept, Arc::new(gate)))
    }

    async fn may(&self, gate: &Gate) -> bool {
        let read = self.read(&gate.id).await;
        read.is_some_and(|(port, kept, lan)| gate.open(&kept, port, lan))
    }

    /// Waits until somebody may be asked again.
    async fn turn(&self) {
        let ago = self.asked.map(|asked| asked.elapsed());
        sleep(ago.map_or(Duration::ZERO, |ago| APART.saturating_sub(ago))).await;
    }

    fn lookout(&self) -> Arc<Lookout> {
        locked(&self.of.lookout).clone()
    }

    fn asked_of_late(&self, id: &str) -> bool {
        let asked = self.homes.get(id);
        asked.is_some_and(|at| at.elapsed() < AGAIN)
    }

    /// The address of the home, and `Some(None)` where it could not be learned. `None` where
    /// it may not be asked for, or not again yet.
    async fn home(&mut self, gate: &Gate) -> Option<Option<Ipv4Addr>> {
        let lookout = self.lookout();
        let known = lookout.known(gate.now.moves);
        if known.is_some() {
            return Some(known);
        }
        if self.asked_of_late(&gate.id) {
            return None;
        }
        self.turn().await;
        if !self.may(gate).await {
            return None;
        }
        self.homes.insert(gate.id.clone(), Instant::now());
        let home = lookout.address(gate.now.moves).await;
        self.asked = Some(Instant::now());
        Some(home)
    }

    /// Compares the address of the home for the servers that were just started.
    async fn starts(&mut self) {
        let starts = self.of.starts.clone();
        let mut waiting: Vec<_> = locked(&starts.of).clone().into_iter().collect();
        // What is learned for the others serves those that it was asked for of late.
        waiting.sort_by_key(|(id, _)| self.asked_of_late(id));
        for (id, run) in waiting {
            let goes_on = run_of(&self.of.states, &id, true) == Some(Some(run));
            if !goes_on || !allowed(&self.of.ctx.store, true) {
                starts.done(&id, run);
                continue;
            }
            // Another time where its drive hangs or it was asked for it of late.
            let Some((_, gate)) = self.gate(&id, Some(run)).await else {
                continue;
            };
            let Some(home) = self.home(&gate).await else {
                continue;
            };
            // A domain is looked up for it.
            if !self.may(&gate).await {
                continue;
            }
            if let Some(home) = home {
                self.compares(home, &gate).await;
            }
            // What was learned of another net than this one is no answer.
            if (self.of.moves)() == gate.now.moves {
                starts.done(&id, run);
            }
        }
    }

    async fn compares(&self, home: Ipv4Addr, gate: &Arc<Gate>) {
        let (ctx, news) = (&self.of.ctx, &self.of.news);
        let (id, port, lan) = (&*gate.id, gate.now.port, gate.now.lan);
        let tell = |found| {
            // Nobody listens once the window's side is gone.
            let _ = news.send(AddressNews {
                server: id.to_string(),
                news: found,
            });
        };
        let gate = gate.clone();
        let may = move |kept: &Kept| gate.open(kept, port, lan_ip());
        let started = Started { id, port, lan };
        self.lookout()
            .compares(&ctx.reach, &ctx.store, started, home, may, tell)
            .await;
    }

    /// `None` for one that no friend could get to, or that does not tell of itself.
    async fn asks(&self, id: &str) -> Option<Asks> {
        let (ctx, supervisor) = (self.of.ctx.clone(), self.of.supervisor.clone());
        let asks = move |id: &str| asks_of(&ctx, &supervisor, id).ok();
        let asks = self.reads.read(id, asks).await?;
        (asks.answers && !asks.only_here).then_some(asks)
    }

    /// Asks whether friends get in to a server.
    async fn look(&mut self, id: &str) {
        let Some((kept, gate)) = self.gate(id, None).await else {
            return;
        };
        if !is_due(&kept.newest(), &gate.now, self.tried.get(id)) {
            return;
        }
        let Some(asks) = self.asks(id).await else {
            return;
        };
        let Some(home) = self.home(&gate).await else {
            return;
        };
        let (lookout, domain) = (self.lookout(), asks.domain.as_deref());
        let outside = lookout.outside();
        // That is asked of the name that goes out.
        let is_it = asks.domain == gate.domain;
        if domain.is_some() && !(self.may(&gate).await && is_it) {
            return;
        }
        let astray = outside.astray(domain, home).await;
        self.turn().await;
        if !self.may(&gate).await {
            return;
        }
        let found = outside.look_from((home, astray), domain, asks.port, None, true);
        let mut found = found.await;
        self.asked = Some(Instant::now());
        found.shut_here = asks.shut_here;
        let was_once_more = self.tried.get(id).is_some_and(|tried| tried.once_more);
        let tried = Tried {
            at: Instant::now(),
            now: gate.now.clone(),
            once_more: found.checked.java == Answer::Unknown && !was_once_more,
        };
        self.tried.insert(id.to_string(), tried);
        let (ctx, supervisor) = (self.of.ctx.clone(), self.of.supervisor.clone());
        let write = move |id: &str| {
            let (port, _) = supervisor.listening(id).ok()?;
            let lan = lan_ip();
            let noted = ctx.reach.change(&ctx.store, id, |later| {
                if gate.open(later, port, lan) {
                    later.note_by_itself(&found, lan);
                }
            });
            if noted.is_err() {
                tracing::warn!("what was found of the address cannot be kept");
            }
            Some(())
        };
        let _ = self.reads.read(id, write).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mcsm_core::reach::Found;
    use std::{sync::mpsc, time::SystemTime};

    const LAN: Ipv4Addr = Ipv4Addr::new(192, 168, 0, 10);

    fn kept(java: Answer, ago: Duration) -> Kept {
        let mut kept = Kept::default();
        let found = Found {
            at_home: Some([203, 0, 113, 9].into()),
            port: 25565,
            checked: Checked {
                at: SystemTime::now() - ago,
                java,
                bedrock: None,
                again_in: None,
            },
            astray: None,
            domain: None,
            shut_here: false,
            repeat: false,
        };
        kept.note(&found, Some(LAN));
        kept
    }

    fn now(run: u64) -> Now {
        Now {
            run: Some(run),
            port: 25565,
            lan: Some(LAN),
            moves: 0,
        }
    }

    /// Who looks first at the files of a server can be slow to do so.
    #[test]
    fn a_start_takes_the_place_of_an_older_one_alone() {
        let starts = Starts::default();
        let waits = || locked(&starts.of).get("a").copied();
        starts.add("a", 2);
        starts.add("a", 1);
        assert_eq!(waits(), Some(2));
        starts.add("a", 3);
        starts.done("a", 2);
        assert_eq!(waits(), Some(3));
        starts.done("a", 3);
        assert_eq!(waits(), None);
    }

    /// One thread for a folder that hangs, and none of the others waits for it.
    #[tokio::test]
    async fn a_folder_that_hangs_is_read_once_and_holds_up_nobody() {
        let reads = Reads::default();
        let (answers, hangs) = mpsc::channel::<()>();
        let waits = move |_: &str| hangs.recv().ok();
        let began = Instant::now();
        assert_eq!(reads.read("a", waits).await, None);
        assert!(began.elapsed() >= READS);
        let began = Instant::now();
        assert_eq!(reads.read("a", |_| Some(1)).await, None);
        assert_eq!(reads.read("b", |_| Some(2)).await, Some(2));
        assert!(began.elapsed() < READS, "{:?}", began.elapsed());
        answers.send(()).unwrap();
        while reads.read("a", |_| Some(3)).await != Some(3) {
            assert!(began.elapsed() < Duration::from_secs(20));
            sleep(Duration::from_millis(5)).await;
        }
    }

    /// So long ago, and when that is.
    fn tried(ago: Duration, now: Now, once_more: bool) -> (Tried, Instant) {
        let at = Instant::now();
        let tried = Tried { at, now, once_more };
        (tried, at + ago)
    }

    #[test]
    fn a_server_that_was_started_is_due_unless_it_was_open_of_late() {
        let hour = Duration::from_secs(60 * 60);
        let minute = Duration::from_secs(60);
        let due = |kept: &Kept| is_due(kept, &now(1), None);
        assert!(due(&Kept::default()), "nobody ever looked");
        assert!(!due(&kept(Answer::Open, hour)));
        assert!(due(&kept(Answer::Open, 13 * hour)));
        assert!(due(&kept(Answer::Closed, hour)));
        assert!(due(&kept(Answer::Unknown, hour)));
        // The user has just asked.
        assert!(!due(&kept(Answer::Closed, minute)));
        // It is of another port, or of another address.
        let other = Now {
            port: 25570,
            ..now(1)
        };
        let open = kept(Answer::Open, hour);
        assert!(is_due(&open, &other, None));
        let other = Now {
            lan: Some([192, 168, 0, 11].into()),
            ..now(1)
        };
        assert!(is_due(&open, &other, None));
    }

    #[test]
    fn one_that_stays_on_is_due_when_something_changes_or_after_a_day() {
        let minute = Duration::from_secs(60);
        let kept = kept(Answer::Closed, 30 * 60 * minute);
        let due = |now: &Now, (tried, at): &(Tried, Instant)| due_at(&kept, now, Some(tried), *at);
        let twenty = 20 * minute;
        assert!(!due(&now(1), &tried(twenty, now(1), false)));
        assert!(due(&now(1), &tried(DAY, now(1), false)));
        let moved = Now { moves: 1, ..now(1) };
        assert!(due(&moved, &tried(twenty, now(1), false)));
        // No answer: once more after ten minutes.
        assert!(due(&now(1), &tried(twenty, now(1), true)));
        // Started anew.
        assert!(due(&now(2), &tried(twenty, now(1), false)));
        // Whatever it is, not more often than every ten minutes.
        for now_ in [now(2), moved, now(1)] {
            assert!(!due(&now_, &tried(9 * minute, now(1), true)));
        }
    }
}
