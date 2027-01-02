//! What is seen of a connection while it stands: what its way carries, whether
//! anything comes at all, and what of it goes to the log. No address and no number of
//! a PC is written there.

use std::{
    net::SocketAddr,
    pin::pin,
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
    time::Duration,
};

use futures_util::StreamExt;
use iroh::{
    Endpoint, RelayUrl, TransportAddr, Watcher,
    endpoint::{Connection, PathId},
};
use tokio::time::{Instant, sleep, timeout_at};

use crate::net::CLOSED;

/// After so long without anything of the other side the two are said to be apart. At 5
/// seconds quiet connections were, as iroh gives a sign of life every 5.
const SILENT: Duration = Duration::from_secs(10);
/// How often it is looked whether anything has come.
const LOOK: Duration = Duration::from_secs(1);
/// How often it is written how the way is while somebody plays.
const MINUTE: Duration = Duration::from_secs(60);

/// How long the other side may take to answer a leave, beside the way there and back.
const ANSWERS: Duration = Duration::from_millis(50);
/// For the way there and back where it is not known, between two ways.
const UNSEEN: Duration = Duration::from_millis(300);

/// What iroh tells of the way in use at one moment. The counts are of all there was.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Seen {
    pub way: PathId,
    /// How long a packet takes there and back.
    pub there_and_back: Duration,
    pub bytes: u64,
    pub packets: u64,
    pub lost: u64,
}

impl Seen {
    /// `None` between two ways.
    pub fn of(connection: &Connection) -> Option<Seen> {
        let paths = connection.paths();
        let path = paths.iter().find(|path| path.is_selected())?;
        let stats = path.stats();
        Some(Seen {
            way: path.id(),
            there_and_back: stats.rtt,
            bytes: stats.udp_tx.bytes,
            packets: stats.sent_packets,
            lost: stats.lost_packets,
        })
    }
}

/// For how long nothing has come over a connection. iroh holds it longer than `SILENT`,
/// as the net of a PC can be gone for a moment and a game outlives that.
pub(crate) struct Silence {
    came: u64,
    since: Instant,
}

impl Silence {
    pub fn new() -> Silence {
        Silence {
            came: 0,
            since: Instant::now(),
        }
    }

    /// Looks once more after a moment: whether it is silent now.
    pub async fn look(&mut self, connection: &Connection) -> bool {
        sleep(LOOK).await;
        self.heard(connection.stats().udp_rx.datagrams)
    }

    fn heard(&mut self, came: u64) -> bool {
        if came != self.came {
            (self.came, self.since) = (came, Instant::now());
        }
        self.since.elapsed() >= SILENT
    }
}

/// The leave that is taken of those who are in, when this end closes: each answers once it
/// has heard of it, and is waited for no longer than that can take. iroh by itself waits
/// some seconds for who does not answer, also for one that was only dialled.
#[derive(Default)]
pub(crate) struct Farewell(Mutex<Option<Instant>>);

impl Farewell {
    /// Closes the connection to one who was in.
    pub fn say(&self, connection: &Connection) {
        let there_and_back = Seen::of(connection).map_or(UNSEEN, |seen| seen.there_and_back);
        let is_closed = connection.close_reason().is_some();
        connection.close(CLOSED, b"");
        if is_closed {
            return;
        }
        let until = Instant::now() + there_and_back * 3 / 2 + ANSWERS;
        let mut last = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        *last = (*last).max(Some(until));
    }

    /// Ends the endpoint, once all have answered or could have. One that has dialled nobody
    /// waits for nobody else, and is given `least` to end whole: cut off in it, it lets go
    /// of its ports only after a while.
    pub async fn heard(&self, endpoint: &Endpoint, least: Duration) {
        let last = *self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let least = Instant::now() + least;
        let until = last.map_or(least, |last| last.max(least));
        let _ = timeout_at(until, endpoint.close()).await;
    }
}

/// Counted as long as it lives.
pub(crate) struct Counted<'a>(&'a AtomicUsize);

impl Counted<'_> {
    pub fn one(of: &AtomicUsize) -> Counted<'_> {
        of.fetch_add(1, Ordering::SeqCst);
        Counted(of)
    }
}

impl Drop for Counted<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// By which way a connection goes, for the log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Road {
    Direct,
    /// Over the relay of this region.
    Relay(String),
}

impl Road {
    pub fn of(connection: &Connection) -> Option<Road> {
        let paths = connection.paths();
        let path = paths.iter().find(|path| path.is_selected())?;
        Some(match path.remote_addr() {
            TransportAddr::Relay(url) => Road::Relay(region(url)),
            _ => Road::Direct,
        })
    }

    /// As it is written.
    pub fn name(&self) -> &str {
        match self {
            Road::Direct => "direct",
            Road::Relay(region) => region,
        }
    }
}

/// The region of one of iroh's relays, as `aps1-1`. Of any other relay the name could
/// tell whose it is.
pub(crate) fn region(relay: &RelayUrl) -> String {
    let host = relay.host_str().unwrap_or_default().trim_end_matches('.');
    match host.strip_suffix(".relay.n0.iroh.link") {
        Some(region) if !region.contains('.') => region.into(),
        _ => "another relay".into(),
    }
}

/// Writes how the way is, once a minute while `games` are on. `number` is that of the
/// other side.
pub(crate) async fn tell_of(number: u64, connection: &Connection, games: &AtomicUsize) {
    let mut before = None;
    loop {
        sleep(MINUTE).await;
        let (Some(seen), Some(road)) = (Seen::of(connection), Road::of(connection)) else {
            before = None;
            continue;
        };
        if games.load(Ordering::SeqCst) > 0 {
            let last = before.filter(|last: &Seen| last.way == seen.way);
            let (packets, lost) = last.map_or((seen.packets, seen.lost), |last| {
                (seen.packets - last.packets, seen.lost - last.lost)
            });
            let (ms, road) = (seen.there_and_back.as_millis(), road.name());
            tracing::info!(number, road, ms, packets, lost, "the way of a game");
        }
        before = Some(seen);
    }
}

/// Writes which relay this PC is at, and how far each was from it then: the others come
/// to it there.
pub(crate) async fn tell_of_relay(endpoint: Endpoint) {
    let mut homes = pin!(endpoint.home_relay_status().stream());
    let mut last = None;
    while let Some(home) = homes.next().await {
        let Some(home) = home.first().map(|home| region(home.url())) else {
            continue;
        };
        if last.as_ref() == Some(&home) {
            continue;
        }
        let report = endpoint.net_report().get();
        let far: Vec<_> = report
            .iter()
            .flat_map(|report| report.relay_latency.iter())
            .map(|(how, relay, far)| format!("{} {how:?} {}", region(relay), far.as_millis()))
            .collect();
        let udp = report.as_ref().map(|report| report.has_udp());
        tracing::info!(relay = home, ?far, ?udp, "the relay of this PC");
        last = Some(home);
    }
}

/// Counts in `moves` how often this PC is seen from outside at another address than
/// before. And tells friends of `port` at that address, where a router may let it through:
/// what goes out can be seen to come from another port. iroh tries it beside all others,
/// and it goes to no one but them.
pub(crate) async fn say_where(endpoint: Endpoint, port: Option<u16>, moves: Arc<AtomicU64>) {
    let mut reports = pin!(endpoint.net_report().stream());
    let mut last = None;
    while let Some(report) = reports.next().await {
        // One that learned nothing does not take it back.
        let Some(seen) = report.and_then(|report| report.global_v4) else {
            continue;
        };
        let before = last.replace(*seen.ip());
        if before == last {
            continue;
        }
        if before.is_some() {
            moves.fetch_add(1, Ordering::SeqCst);
        }
        if let Some(port) = port {
            if let Some(before) = before {
                let at = SocketAddr::from((before, port));
                endpoint.remove_external_addr(&at).await;
            }
            let at = SocketAddr::from((*seen.ip(), port));
            endpoint.add_external_addr(at).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_relay_of_irohs_is_named() {
        let of = |url: &str| region(&url.parse().unwrap());
        assert_eq!(of("https://aps1-1.relay.n0.iroh.link./"), "aps1-1");
        assert_eq!(of("https://usw1-1.relay.n0.iroh.link"), "usw1-1");
        for other in [
            "https://alice.example.com",
            "http://127.0.0.1:80",
            "https://alice.x.relay.n0.iroh.link",
            "https://relay.n0.iroh.link.example.com",
        ] {
            assert_eq!(of(other), "another relay");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn it_is_silent_after_ten_seconds_and_no_more_once_something_comes() {
        let mut silence = Silence::new();
        let second = Duration::from_secs(1);
        assert!(!silence.heard(1));
        sleep(9 * second).await;
        assert!(!silence.heard(1));
        sleep(second).await;
        assert!(silence.heard(1));
        assert!(!silence.heard(2));
        sleep(9 * second).await;
        assert!(!silence.heard(2));
    }
}
