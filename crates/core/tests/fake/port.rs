use std::net::TcpListener;
use std::ops::Range;
use std::sync::{Mutex, PoisonError};

/// Each run of tests has some of these for itself, so many at a time. Not those Windows
/// picks: from 49152 on it could give the same to a listener of another test at any time.
/// Nor those from 26000 to 30000, which the tests with real servers take from.
const PORTS: Range<u16> = 30_000..45_000;
const AT_ONCE: u16 = 100;

/// What this run has: the ports it has not given yet, and what holds them. The first of
/// each hundred is listened at until the run ends, which tells the others whose they are.
struct Own {
    left: Range<u16>,
    held: Vec<TcpListener>,
}

/// A port of 127.0.0.1 no program uses and no other test was given, also not by another
/// run of tests beside this one.
pub fn free_port() -> u16 {
    static OWN: Mutex<Own> = Mutex::new(Own {
        left: 0..0,
        held: Vec::new(),
    });
    let is_free = |port| TcpListener::bind(("127.0.0.1", port));
    let mut own = OWN.lock().unwrap_or_else(PoisonError::into_inner);
    loop {
        if let Some(port) = own.left.by_ref().find(|&port| is_free(port).is_ok()) {
            return port;
        }
        let mut firsts = PORTS.step_by(usize::from(AT_ONCE));
        let next = firsts.find_map(|first| Some((first, is_free(first).ok()?)));
        let (first, holds) = next.expect("other runs have all ports");
        own.held.push(holds);
        own.left = first + 1..first + AT_ONCE;
    }
}
