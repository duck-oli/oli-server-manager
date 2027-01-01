//! What is seen of a connection while it stands.

use std::time::Duration;

use iroh::endpoint::{Connection, PathId};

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
