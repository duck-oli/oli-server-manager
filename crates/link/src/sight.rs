//! What is seen of a connection while it stands: what its way carries, and whether
//! anything comes at all.

use std::{
    sync::atomic::{AtomicUsize, Ordering},
    time::Duration,
};

use iroh::endpoint::{Connection, PathId};
use tokio::time::{Instant, sleep};

/// After so long without anything of the other side the two are said to be apart. At 5
/// seconds quiet connections were, as iroh gives a sign of life every 5.
const SILENT: Duration = Duration::from_secs(10);
/// How often it is looked whether anything has come.
const LOOK: Duration = Duration::from_secs(1);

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

#[cfg(test)]
mod tests {
    use super::*;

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
