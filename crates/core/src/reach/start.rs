//! The look at the address when a server is started: whether friends still have
//! the right one. ipify.org is asked at most once for servers that start
//! together, and mcstatus.io not at all. The address of this PC at home is
//! compared without asking anyone. No address or domain goes to the log.

use std::fmt;
use std::net::Ipv4Addr;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use tokio::sync::OnceCell;

use crate::Error;
use crate::reach::{Astray, Kept, Outside, Reach};
use crate::store::Store;

/// How long the address of the home that was learned counts for those that are
/// started after it: they are started together, though one takes longer to get
/// going than another.
const TOGETHER: Duration = Duration::from_secs(60);

/// What a start found that the user is to be told of.
#[derive(Clone, PartialEq, Eq)]
pub enum News {
    /// The address of the home is another one than friends were told. `address`
    /// is what to give them now, with its port as the page writes it.
    Moved {
        /// The new address of the home, which tells one change from another.
        home: Ipv4Addr,
        address: String,
        /// Of a server with a domain: why it does not lead to the new address.
        astray: Option<Astray>,
        /// The change was told before, at the start of another server.
        again: bool,
    },
    /// This PC has another address at home than when friends could last
    /// connect, which the router does not know of.
    Home,
}

impl fmt::Debug for News {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            News::Moved { astray, again, .. } => f
                .debug_struct("Moved")
                .field("astray", astray)
                .field("again", again)
                .finish_non_exhaustive(),
            News::Home => f.write_str("Home"),
        }
    }
}

/// The address of the home that is being asked for, or was, and when the answer
/// came. It is of one net: see [`Lookout::address`].
type Asked = OnceCell<(Option<Ipv4Addr>, Instant)>;

/// A server that was just started.
pub struct Started<'a> {
    pub id: &'a str,
    /// The port it listens at.
    pub port: u16,
    /// The address of this PC at home.
    pub lan: Option<Ipv4Addr>,
}

/// Looks at the address as servers are started.
pub struct Lookout {
    outside: Outside,
    together: Duration,
    asked: Mutex<(u64, Arc<Asked>)>,
    /// Held from noting that a change is told to telling it, so that the first
    /// of servers that start together is the one heard first.
    telling: tokio::sync::Mutex<()>,
}

impl Lookout {
    pub fn new(outside: Outside) -> Lookout {
        Lookout {
            outside,
            together: TOGETHER,
            asked: Mutex::default(),
            telling: tokio::sync::Mutex::default(),
        }
    }

    /// Replaces how long an answer counts for later starts, for tests.
    pub fn with_together(mut self, together: Duration) -> Lookout {
        self.together = together;
        self
    }

    /// What concerns this PC alone, for a server that begins: it asks nobody. What is news
    /// is told to `tell`. Returns whether the address outside is to be compared too, which
    /// is so only of a server that the user checked once. With the switch of the settings
    /// off nothing is looked at.
    pub async fn begins(
        &self,
        reach: &Arc<Reach>,
        store: &Arc<Store>,
        started: &Started<'_>,
        mut tell: impl FnMut(News),
    ) -> bool {
        let (reach, store, id) = (reach.clone(), store.clone(), started.id.to_string());
        let lan = started.lan;
        let first = tokio::task::spawn_blocking(move || {
            if !store.settings().look_at_address {
                return None;
            }
            let kept = reach.get(&id);
            let home = lan.is_some_and(|lan| reach.told(|told| told.at_home(&kept, lan)));
            // Without one from before there is nothing to compare with.
            Some((kept.outside.is_some(), home))
        });
        let Ok(Some((compares, home))) = first.await else {
            return false;
        };
        if home {
            tell(News::Home);
        }
        compares
    }

    /// Compares the address of the home with what is kept of a server that has begun. What
    /// is news is kept and then told to `tell`.
    ///
    /// It is dropped if the record changed meanwhile, the switch was turned off or `may`
    /// says so of the record. A domain whose lookup gets no answer leaves all as it was.
    pub async fn compares(
        &self,
        reach: &Arc<Reach>,
        store: &Arc<Store>,
        started: Started<'_>,
        address: Ipv4Addr,
        may: impl Fn(&Kept) -> bool + Send + 'static,
        mut tell: impl FnMut(News),
    ) {
        let Started { id, port, .. } = started;
        let before = {
            let (reach, id) = (reach.clone(), id.to_string());
            tokio::task::spawn_blocking(move || reach.get(&id)).await
        };
        let Ok(before) = before else {
            return;
        };
        if before.outside.is_none() {
            return;
        }
        let same = before.outside == Some(address);
        // A domain can follow the address some time after it was found not to.
        let follows = before.domain.is_some() && before.astray.is_some() && before.moved.is_some();
        if same && !follows {
            return;
        }
        let astray = match &before.domain {
            Some(domain) => {
                // Right before the name goes out, and of the record that it is from.
                if !may(&before) {
                    return;
                }
                // Without an answer nothing is known: the next start looks again.
                let Some(points) = self.outside.points_to(domain).await else {
                    return;
                };
                Astray::of(Some(&points), address)
            }
            None => None,
        };
        let settings = store.clone();
        let last = changing(reach, store, id, move |kept| {
            let still = *kept == before && settings.settings().look_at_address && may(kept);
            still
                .then(|| kept.started_outside(address, astray, port, SystemTime::now()))
                .flatten()
        });
        let Some((_, Some(mut news))) = last.await else {
            return;
        };
        let _telling = self.telling.lock().await;
        if let News::Moved { again, .. } = &mut news {
            let (reach, astray) = (reach.clone(), astray.is_some());
            let before = tokio::task::spawn_blocking(move || {
                reach.told(|told| told.of_outside(address, astray))
            });
            *again = before.await.unwrap_or_default();
        }
        tell(news);
    }

    /// The address of the home, asked for once by those that ask together. One
    /// that did not come is asked for again by the next. `net` is another number where
    /// this PC was seen to come from another address since.
    pub async fn address(&self, net: u64) -> Option<Ipv4Addr> {
        let asked = {
            let mut latest = self.asked.lock().unwrap_or_else(PoisonError::into_inner);
            let over = |(found, at): &(Option<Ipv4Addr>, Instant)| {
                found.is_none() || at.elapsed() >= self.together
            };
            if latest.0 != net || latest.1.get().is_some_and(over) {
                *latest = (net, Arc::default());
            }
            latest.1.clone()
        };
        let answer = asked.get_or_init(|| async {
            let found = self.outside.address().await.ok();
            (found, Instant::now())
        });
        answer.await.0
    }

    /// The same where nobody has to be asked for it.
    pub fn known(&self, net: u64) -> Option<Ipv4Addr> {
        let latest = self.asked.lock().unwrap_or_else(PoisonError::into_inner);
        let (found, at) = latest.1.get().filter(|_| latest.0 == net)?;
        found.filter(|_| at.elapsed() < self.together)
    }

    /// Whom it asks.
    pub fn outside(&self) -> &Outside {
        &self.outside
    }
}

/// Changes the record of a server off the thread that asks, and gives what it is
/// then with what `change` said. `None` if it could not be done, as of a server
/// that left the list.
async fn changing<T: Send + 'static>(
    reach: &Arc<Reach>,
    store: &Arc<Store>,
    id: &str,
    change: impl FnOnce(&mut Kept) -> T + Send + 'static,
) -> Option<(Kept, T)> {
    let (reach, store, id) = (reach.clone(), store.clone(), id.to_string());
    let done = tokio::task::spawn_blocking(move || {
        let mut said = None;
        match reach.change(&store, &id, |kept| said = Some(change(kept))) {
            Ok(kept) => said.map(|said| (kept, said)),
            Err(Error::UnknownServer(_)) => None,
            Err(error) => {
                // Not the error itself: it names the folder of the app.
                let kind = match error {
                    Error::Io { source, .. } => Some(source.kind()),
                    _ => None,
                };
                tracing::warn!(server = id, ?kind, "cannot keep the address of a start");
                None
            }
        }
    });
    done.await.ok().flatten()
}
