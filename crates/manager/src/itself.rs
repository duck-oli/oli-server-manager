//! The looks from outside that the app makes by itself, whether friends get in by the
//! address: of the game's port alone, and only after the user has once agreed to a look.
//! Nobody is told of one, it is on the page. All servers wait in one row.

use std::{
    collections::HashMap,
    hash::{BuildHasher, RandomState},
    net::Ipv4Addr,
    sync::Arc,
    time::{Duration, Instant},
};

use mcsm_core::{
    CoreCtx,
    reach::{Answer, Kept, Outside},
    run::{RunState, Supervisor},
};
use tokio::{
    task::spawn_blocking,
    time::{sleep, timeout},
};

use crate::{
    backend::{Asks, asks_of},
    lan::lan_ip,
    link::States,
};

/// How often it is looked which are due. Nobody outside is asked for that.
const TICK: Duration = Duration::from_secs(30);
/// Between two that are asked about.
const APART: Duration = match cfg!(test) {
    true => Duration::from_millis(300),
    false => Duration::from_secs(10),
};
/// How long what is asked may take to be read.
const READS: Duration = Duration::from_secs(10);
/// No server is asked about more often, whatever changes.
const AGAIN: Duration = Duration::from_secs(10 * 60);
/// How old a good answer may be when a server is started.
const OLD: Duration = Duration::from_secs(12 * 60 * 60);
/// How often one is asked about that stays on.
const DAY: Duration = Duration::from_secs(24 * 60 * 60);
/// How long the address of the home that was asked for counts for the next servers.
const TOGETHER: Duration = Duration::from_secs(60);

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
            let moved = kept.moved.is_some() || kept.moved_at_home(now.lan);
            !open || moved || ago.is_none_or(|ago| ago >= OLD)
        }
        Some(tried) => tried.now != *now || tried.once_more || since(tried) >= DAY,
    }
}

pub(crate) struct Looks {
    ctx: CoreCtx,
    supervisor: Arc<Supervisor>,
    states: States,
    /// See [`Now::moves`].
    moves: Box<dyn Fn() -> u64 + Send + Sync>,
    outside: Outside,
    tried: HashMap<String, Tried>,
    home: Option<(Ipv4Addr, Instant)>,
}

impl Looks {
    pub fn new(
        ctx: CoreCtx,
        supervisor: Arc<Supervisor>,
        states: States,
        moves: Box<dyn Fn() -> u64 + Send + Sync>,
        outside: Outside,
    ) -> Looks {
        Looks {
            ctx,
            supervisor,
            states,
            moves,
            outside,
            tried: HashMap::new(),
            home: None,
        }
    }

    pub async fn run(mut self) {
        loop {
            sleep(TICK).await;
            self.pass().await;
        }
    }

    /// Asks about all that are due now.
    pub async fn pass(&mut self) {
        let mut due = Vec::new();
        for id in self.ctx.store.ids() {
            if let Some((kept, now)) = self.read(&id).await
                && is_due(&kept, &now, self.tried.get(&id))
            {
                due.push(id);
            }
        }
        // Another order each time.
        let chance = RandomState::new();
        due.sort_by_key(|id| chance.hash_one(id));
        for (at, id) in due.iter().enumerate() {
            if at > 0 {
                sleep(APART).await;
            }
            self.look(id).await;
        }
    }

    /// What is kept of a server that runs. `None` where nobody is to be asked, by what the
    /// user has set.
    async fn read(&self, id: &str) -> Option<(Kept, Now)> {
        let run = {
            let states = (self.states)(id);
            let now = states.borrow();
            let runs = matches!(now.state, RunState::Running { .. } | RunState::Left { .. });
            runs.then_some(now.run)?
        };
        let moves = (self.moves)();
        let (ctx, supervisor, id) = (self.ctx.clone(), self.supervisor.clone(), id.to_string());
        let read = spawn_blocking(move || {
            let settings = ctx.store.settings();
            let (port, _) = supervisor.listening(&id).ok()?;
            if !settings.asked_outside || !settings.look_at_address || port == 0 {
                return None;
            }
            let lan = lan_ip();
            let now = Now {
                run,
                port,
                lan,
                moves,
            };
            Some((ctx.reach.read(&id).ok()?, now))
        });
        read.await.ok().flatten()
    }

    /// `None` for one that no friend could get to, or that does not tell of itself.
    async fn asks(&self, id: &str) -> Option<Asks> {
        let (ctx, supervisor, id) = (self.ctx.clone(), self.supervisor.clone(), id.to_string());
        let asks = spawn_blocking(move || asks_of(&ctx, &supervisor, &id).ok());
        // One whose drive does not answer holds up no other.
        let asks = timeout(READS, asks).await.ok()?.ok().flatten()?;
        (asks.answers && !asks.only_here).then_some(asks)
    }

    async fn look(&mut self, id: &str) {
        let (Some((kept, now)), Some(asks)) = (self.read(id).await, self.asks(id).await) else {
            return;
        };
        let tried = self.tried.get(id);
        if !is_due(&kept, &now, tried) {
            return;
        }
        let was_once_more = tried.is_some_and(|tried| tried.once_more);
        self.home = self.home.filter(|(_, at)| at.elapsed() < TOGETHER);
        if self.home.is_none() {
            let home = self.outside.address().await.ok();
            self.home = home.map(|home| (home, Instant::now()));
        }
        let home = self.home.map(|(home, _)| home);
        let (domain, port) = (asks.domain.as_deref(), asks.port);
        let found = self.outside.look_from(home, domain, port, None, true);
        let mut found = found.await;
        found.shut_here = asks.shut_here;
        let tried = Tried {
            at: Instant::now(),
            now: now.clone(),
            once_more: found.checked.java == Answer::Unknown && !was_once_more,
        };
        self.tried.insert(id.to_string(), tried);
        // That took a while: of another run or another port it says nothing any more.
        let after = self.read(id).await;
        if !after.is_some_and(|(kept, after)| after == now && kept.asked_port(now.port) == port) {
            return;
        }
        let (ctx, id) = (self.ctx.clone(), id.to_string());
        let noted = spawn_blocking(move || {
            ctx.reach.change(&ctx.store, &id, |later| {
                // The user has not asked meanwhile.
                if later.last == kept.last {
                    later.note_by_itself(&found, now.lan);
                }
            })
        });
        if !matches!(noted.await, Ok(Ok(_))) {
            tracing::warn!("what was found of the address cannot be kept");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mcsm_core::reach::{Checked, Found};
    use std::time::SystemTime;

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
