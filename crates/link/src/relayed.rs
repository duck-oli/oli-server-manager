//! How much of the files is on its way to friends over a relay while somebody plays over
//! it.
//!
//! iroh has one connection to a relay for all friends, and what lies in its queue goes in
//! order, whosoever it is. A public relay was seen to carry 40 kB in a second: a MB of
//! files there held up every game by more than 20 seconds. So all files there share one
//! window, and each friend has one besides, as the way from the relay on is their own. A
//! window is as large as the way carries without a queue that a player feels: that is
//! seen by how much longer a packet takes until it is confirmed than at its shortest. A
//! rate alone does not do, as what was sent too much stays in the queue.

use std::{
    any::Any,
    collections::{HashMap, VecDeque},
    future::pending,
    io, mem,
    pin::pin,
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
    task::{Poll, ready},
    time::Duration,
};

use futures_util::StreamExt;
use iroh::endpoint::{Connection, Controller, ControllerFactory, ControllerMetrics, RttEstimator};
use noq_proto::congestion::CubicConfig;
use tokio::time::{Instant, sleep};

/// So much longer may a packet take than at its shortest.
const WAITS: Duration = Duration::from_millis(100);
/// How much a window grows each time: a packet.
const PACKET: f64 = 1200.0;
const LEAST: f64 = 2.0 * PACKET;
const MOST: f64 = (8 << 20) as f64;
/// How it begins: on the slowest way seen that takes 300 ms.
const BEGINS: f64 = 10.0 * PACKET;
/// After so long without a file nothing is known of the way any more.
const FORGETS: Duration = Duration::from_secs(10);
/// Between two looks whether there is room.
const TICK: Duration = Duration::from_millis(5);
/// The shortest time between two changes of a window.
const ROUND: Duration = Duration::from_millis(50);
/// How often the files stop for a moment, so that the shortest time is seen again: of a
/// queue that is always there nobody could tell.
const EMPTIES: Duration = Duration::from_secs(20);
/// For how long the shortest time counts: a way can become longer for good.
const SHORTEST: Duration = Duration::from_secs(60);
/// What a stream has taken and not sent after this waits for something else.
const UNSENT: Duration = Duration::from_secs(1);
/// A friend of whom nothing comes back for so long, and twice the time a packet took, may
/// be gone: what is on its way to them lies with the relay and holds up nobody else.
const GONE: Duration = Duration::from_secs(1);
/// After this a packet goes out for each friend with files, whatever is counted.
const BOUND: Duration = Duration::from_secs(1);

/// What iroh confirms of one way of a connection.
#[derive(Debug, Default)]
pub(crate) struct Flight {
    /// Sent and not confirmed yet.
    on_way: AtomicU64,
    /// All that was ever sent.
    sent: AtomicU64,
    /// The shortest time until one was confirmed, since it was last asked for.
    took: Mutex<Option<Duration>>,
}

impl Flight {
    fn sends(&self, bytes: u64) {
        self.sent.fetch_add(bytes, Ordering::Relaxed);
        self.on_way.fetch_add(bytes, Ordering::Relaxed);
    }

    fn loses(&self, bytes: u64) {
        let less = |on_way: u64| Some(on_way.saturating_sub(bytes));
        let (set, get) = (Ordering::Relaxed, Ordering::Relaxed);
        self.on_way.try_update(set, get, less).ok();
    }

    fn hears(&self) -> Option<Duration> {
        let mut took = self.took.lock().unwrap_or_else(PoisonError::into_inner);
        took.take()
    }

    fn confirms(&self, took: Duration) {
        let mut least = self.took.lock().unwrap_or_else(PoisonError::into_inner);
        *least = Some(least.map_or(took, |least| least.min(took)));
    }

    /// Of the way by which a connection goes, if that is over a relay.
    pub fn of(connection: &Connection) -> Option<Arc<Flight>> {
        let paths = connection.paths();
        let way = paths.iter().find(|path| path.is_selected())?;
        if !way.is_relay() {
            return None;
        }
        let state = connection.congestion_state(way.id())?.into_any();
        Some(state.downcast::<Seeing>().ok()?.flight.clone())
    }
}

/// What iroh takes by itself to send no more than a way carries, and looked at besides.
#[derive(Debug)]
struct Seeing {
    by: Box<dyn Controller>,
    flight: Arc<Flight>,
}

#[derive(Debug, Default)]
pub(crate) struct Seen(Arc<CubicConfig>);

impl ControllerFactory for Seen {
    fn build(self: Arc<Self>, now: std::time::Instant, mtu: u16) -> Box<dyn Controller> {
        Box::new(Seeing {
            by: self.0.clone().build(now, mtu),
            flight: Arc::default(),
        })
    }
}

type At = std::time::Instant;

impl Controller for Seeing {
    fn on_sent(&mut self, now: At, bytes: u64, last: u64) {
        self.by.on_sent(now, bytes, last);
    }

    fn on_packet_sent(&mut self, now: At, bytes: u16, number: u64) {
        self.flight.sends(bytes.into());
        self.by.on_packet_sent(now, bytes, number);
    }

    fn on_cwnd_limited(&mut self) {
        self.by.on_cwnd_limited();
    }

    fn on_ack(
        &mut self,
        now: At,
        sent: At,
        bytes: u64,
        pn: u64,
        limited: bool,
        rtt: &RttEstimator,
    ) {
        self.flight.confirms(now.saturating_duration_since(sent));
        self.by.on_ack(now, sent, bytes, pn, limited, rtt);
    }

    fn on_end_acks(&mut self, now: At, in_flight: u64, limited: bool, largest: Option<u64>) {
        // As iroh counts it. What it finds to be lost by this answer is told after it.
        self.flight.on_way.store(in_flight, Ordering::Relaxed);
        self.by.on_end_acks(now, in_flight, limited, largest);
    }

    fn on_congestion_event(
        &mut self,
        now: At,
        sent: At,
        persistent: bool,
        ecn: bool,
        bytes: u64,
        largest: u64,
    ) {
        self.by
            .on_congestion_event(now, sent, persistent, ecn, bytes, largest);
    }

    fn on_packet_lost(&mut self, bytes: u16, number: u64, now: At) {
        self.flight.loses(bytes.into());
        self.by.on_packet_lost(bytes, number, now);
    }

    fn on_spurious_congestion_event(&mut self) {
        self.by.on_spurious_congestion_event();
    }

    fn on_mtu_update(&mut self, mtu: u16) {
        self.by.on_mtu_update(mtu);
    }

    fn on_ack_frequency_update(&mut self, threshold: u64, delay: Duration) {
        self.by.on_ack_frequency_update(threshold, delay);
    }

    fn window(&self) -> u64 {
        self.by.window()
    }

    fn metrics(&self) -> ControllerMetrics {
        self.by.metrics()
    }

    fn clone_box(&self) -> Box<dyn Controller> {
        Box::new(Seeing {
            by: self.by.clone_box(),
            flight: self.flight.clone(),
        })
    }

    fn initial_window(&self) -> u64 {
        self.by.initial_window()
    }

    fn into_any(self: Box<Self>) -> Box<dyn Any> {
        self
    }
}

/// How much may be on its way, as it was found out by what is confirmed.
struct Window {
    size: f64,
    /// Nothing waited on the way yet.
    begins: bool,
    /// Whether files wanted more since the last change.
    full: bool,
    changed: Instant,
    /// The least that a packet took longer than at its shortest, since the last change.
    waits: Option<Duration>,
}

impl Window {
    fn new(now: Instant) -> Window {
        Window {
            size: BEGINS,
            begins: true,
            full: false,
            changed: now,
            waits: None,
        }
    }

    fn sees(&mut self, waits: Duration) {
        self.waits = Some(self.waits.map_or(waits, |least| least.min(waits)));
    }

    /// Once in the time that a packet `takes`, as nothing is seen of a change before.
    /// While the files stop it does not grow.
    fn look(&mut self, now: Instant, takes: Duration, stop: bool) {
        if now - self.changed < takes.max(ROUND) {
            return;
        }
        let Some(waits) = self.waits.take() else {
            return;
        };
        self.changed = now;
        if waits > WAITS {
            let takes = takes.max(waits).as_secs_f64();
            let part = 1.0 - (waits - WAITS).as_secs_f64() / takes;
            self.size *= part.max(0.5);
            self.begins = false;
        } else if self.full && !stop {
            self.size += match self.begins {
                true => self.size,
                false => PACKET.max(self.size / 16.0),
            };
        }
        self.size = self.size.clamp(LEAST, MOST);
        self.full = false;
    }

    /// What is left of it. None for less than a packet.
    fn left(&mut self, on_way: f64) -> Option<f64> {
        let left = self.size - on_way;
        self.full |= left < PACKET;
        (left >= PACKET).then_some(left)
    }
}

/// All friends who come over a relay at this moment.
pub(crate) struct Relayed {
    shared: Mutex<Shared>,
    files: AtomicU64,
}

struct Shared {
    /// By the number of the connection.
    friends: HashMap<u64, Friend>,
    /// For all of them, as the connection to the relay is one.
    window: Window,
    /// When there was last a file, and when they last stopped.
    last: Instant,
    emptied: Instant,
    /// Until when they stop.
    empties: Instant,
    /// Whether somebody has come since.
    comes: bool,
}

struct Friend {
    flight: Arc<Flight>,
    /// The games there are, without what goes to other ports of a server.
    plays: Arc<AtomicUsize>,
    /// For this one alone, whose own way can be the slower one.
    window: Window,
    /// The shortest time since `since`, and in the time before that.
    shortest: [Duration; 2],
    since: Instant,
    /// What a packet took of late, and when that was seen.
    takes: Duration,
    heard: Instant,
    /// What the streams have taken and iroh has not sent yet, the oldest first.
    unsent: VecDeque<Unsent>,
    /// Up to where of `Flight::sent` that is counted.
    sent: u64,
    /// When something of a file last went.
    went: Instant,
    /// The files there was no room for, who waits longest first.
    waiting: Vec<Waiting>,
}

struct Waiting {
    file: u64,
    /// When it last looked: one that does something else meanwhile holds up no other.
    looked: Instant,
}

struct Unsent {
    file: u64,
    bytes: u64,
    at: Instant,
}

/// What a file was told.
pub(crate) enum Takes {
    /// Nobody plays over a relay, or this friend does not come over one.
    Free,
    /// There is no room.
    Full,
    Wrote(io::Result<usize>),
}

impl Friend {
    fn new(flight: Arc<Flight>, plays: Arc<AtomicUsize>, now: Instant) -> Friend {
        Friend {
            sent: flight.sent.load(Ordering::Relaxed),
            flight,
            plays,
            window: Window::new(now),
            shortest: [Duration::MAX; 2],
            since: now,
            takes: Duration::ZERO,
            heard: now,
            unsent: VecDeque::new(),
            went: now,
            waiting: Vec::new(),
        }
    }

    /// Whether this file has waited longest, of those that still look.
    fn is_next(&mut self, file: u64, now: Instant) -> bool {
        self.waiting
            .retain(|waiting| now - waiting.looked < BOUND || waiting.file == file);
        match self.waiting.iter_mut().find(|waiting| waiting.file == file) {
            Some(waiting) => waiting.looked = now,
            None => self.waiting.push(Waiting { file, looked: now }),
        }
        self.waiting[0].file == file
    }

    /// Takes in what iroh has sent and heard since. Says how much longer a packet took
    /// than at its shortest, if one was confirmed.
    fn hears(&mut self, now: Instant) -> Option<Duration> {
        let sent = self.flight.sent.load(Ordering::Relaxed);
        let mut went = sent - mem::replace(&mut self.sent, sent);
        while let Some(first) = self.unsent.front_mut() {
            let part = went.min(first.bytes);
            (first.bytes, went) = (first.bytes - part, went - part);
            if first.bytes > 0 && now - first.at < UNSENT {
                break;
            }
            self.unsent.pop_front();
        }
        let took = self.flight.hears()?;
        if now - self.since >= SHORTEST {
            self.shortest = [Duration::MAX, self.shortest[0]];
            self.since = now;
        }
        self.shortest[0] = self.shortest[0].min(took);
        (self.takes, self.heard) = (took, now);
        Some(took - self.shortest[0].min(self.shortest[1]))
    }

    fn on_way(&self) -> f64 {
        let unsent: u64 = self.unsent.iter().map(|unsent| unsent.bytes).sum();
        (self.flight.on_way.load(Ordering::Relaxed) + unsent) as f64
    }

    /// Something is on its way, and nothing comes back.
    fn is_gone(&self, now: Instant) -> bool {
        let late = (2 * self.takes).min(3 * GONE);
        now - self.heard > GONE + late && self.on_way() > 0.0
    }
}

impl Relayed {
    pub fn new() -> Relayed {
        let now = Instant::now();
        Relayed {
            shared: Mutex::new(Shared {
                friends: HashMap::new(),
                window: Window::new(now),
                last: now,
                emptied: now,
                empties: now,
                comes: false,
            }),
            files: AtomicU64::new(0),
        }
    }

    /// Keeps in mind by which way a friend comes, as long as it is waited for.
    pub async fn follow(&self, number: u64, connection: &Connection, plays: &Arc<AtomicUsize>) {
        let _leaves = Leaves(self, number);
        let mut paths = pin!(connection.paths_stream());
        loop {
            self.comes(number, Flight::of(connection), plays);
            if paths.next().await.is_none() {
                pending::<()>().await;
            }
        }
    }

    fn comes(&self, number: u64, by: Option<Arc<Flight>>, plays: &Arc<AtomicUsize>) {
        let mut shared = self.lock();
        let Some(flight) = by else {
            shared.friends.remove(&number);
            return;
        };
        let known = shared.friends.get(&number);
        if known.is_some_and(|friend| Arc::ptr_eq(&friend.flight, &flight)) {
            return;
        }
        // What was counted of another way goes with it.
        let friend = Friend::new(flight, plays.clone(), Instant::now());
        // It is seen soon how long a packet to them takes at its shortest.
        shared.comes = true;
        shared.friends.insert(number, friend);
    }

    /// As it is while another friend has all the room, as long as it is waited for.
    #[cfg(test)]
    pub async fn is_filled(&self) {
        let flight = Arc::<Flight>::default();
        flight.sends(1 << 30);
        self.comes(u64::MAX, Some(flight.clone()), &Arc::default());
        loop {
            flight.confirms(Duration::from_millis(1));
            sleep(Duration::from_millis(100)).await;
        }
    }

    /// Also after a panic: what is counted is put right by what comes next.
    fn lock(&self) -> MutexGuard<'_, Shared> {
        self.shared.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// How many games go over a relay.
    pub fn plays(&self) -> usize {
        let shared = self.lock();
        let friends = shared.friends.values();
        friends
            .map(|friend| friend.plays.load(Ordering::SeqCst))
            .sum()
    }

    /// A file for a friend.
    pub fn file(&self, number: u64) -> File<'_> {
        File {
            relayed: self,
            number,
            id: self.files.fetch_add(1, Ordering::Relaxed),
        }
    }
}

/// A file that shares the windows. Dropped, it holds nothing of them any more.
pub(crate) struct File<'a> {
    relayed: &'a Relayed,
    /// Of the friend's connection.
    number: u64,
    id: u64,
}

impl File<'_> {
    /// Has `write` write as much as there is room for. Only what it says to have written
    /// is counted: one that waits holds nothing.
    pub fn takes(&self, write: impl FnOnce(usize) -> Poll<io::Result<usize>>) -> Poll<Takes> {
        let mut shared = self.relayed.lock();
        let now = Instant::now();
        let plays = |friend: &Friend| friend.plays.load(Ordering::SeqCst) > 0;
        if !shared.friends.contains_key(&self.number) || !shared.friends.values().any(plays) {
            return Poll::Ready(Takes::Free);
        }
        let Some(room) = shared.room(self, now) else {
            return Poll::Ready(Takes::Full);
        };
        // From here on it waits for the stream, if for anything.
        let wrote = ready!(write(room));
        if let (Ok(bytes), Some(friend)) = (&wrote, shared.friends.get_mut(&self.number)) {
            friend.went = now;
            friend.unsent.push_back(Unsent {
                file: self.id,
                bytes: *bytes as u64,
                at: now,
            });
        }
        Poll::Ready(Takes::Wrote(wrote))
    }

    /// Until it is worth to look again after `Full`.
    pub async fn waits(&self) {
        sleep(TICK).await;
    }
}

impl Drop for File<'_> {
    fn drop(&mut self) {
        let mut shared = self.relayed.lock();
        if let Some(friend) = shared.friends.get_mut(&self.number) {
            friend.unsent.retain(|unsent| unsent.file != self.id);
            friend.waiting.retain(|waiting| waiting.file != self.id);
        }
    }
}

struct Leaves<'a>(&'a Relayed, u64);

impl Drop for Leaves<'_> {
    fn drop(&mut self) {
        self.0.lock().friends.remove(&self.1);
    }
}

impl Shared {
    fn room(&mut self, file: &File<'_>, now: Instant) -> Option<usize> {
        self.look(now);
        let stop = now < self.empties;
        let mut all = 0.0;
        let mut gone = 0.0;
        for friend in self.friends.values() {
            match friend.is_gone(now) {
                // At most half for all of them, so that the others go on.
                true => gone += friend.on_way().min(self.window.size / 4.0),
                false => all += friend.on_way(),
            }
        }
        all += gone.min(self.window.size / 2.0);
        let friend = self.friends.get_mut(&file.number)?;
        let own = friend.window.left(friend.on_way());
        let room = match stop {
            true => Some(LEAST - all).filter(|left| *left >= PACKET),
            false => self.window.left(all),
        };
        let room = room.zip(own).map(|(all, own)| all.min(own));
        // A count that is wrong holds nobody for ever: one after the other may go.
        let room = room.or_else(|| {
            let is_next = friend.is_next(file.id, now);
            (is_next && now - friend.went >= BOUND).then_some(PACKET)
        })?;
        friend.waiting.retain(|waiting| waiting.file != file.id);
        Some(room as usize)
    }

    fn look(&mut self, now: Instant) {
        if now - self.last >= FORGETS {
            self.window = Window::new(now);
            self.emptied = now;
        }
        // Nobody has listened meanwhile.
        let paused = now - self.last >= GONE;
        let forgets = now - self.last >= FORGETS;
        self.last = now;
        let stop = now < self.empties;
        for friend in self.friends.values_mut() {
            if paused {
                friend.heard = now;
            }
            if forgets {
                friend.window = Window::new(now);
            }
            if let Some(waits) = friend.hears(now) {
                friend.window.sees(waits);
                // Where one comes through without a wait, others wait on their own way.
                // One of whom little is heard has not seen how short it can be.
                if friend.plays.load(Ordering::SeqCst) > 0 || now - friend.went < BOUND {
                    self.window.sees(waits);
                }
            }
            friend.window.look(now, friend.takes, stop);
        }
        let friends = self.friends.values().filter(|friend| !friend.is_gone(now));
        let takes = friends
            .map(|friend| friend.takes)
            .filter(|takes| !takes.is_zero());
        let (least, most) = takes.fold((Duration::MAX, Duration::ZERO), |(least, most), takes| {
            (least.min(takes), most.max(takes))
        });
        if most.is_zero() {
            return;
        }
        self.window.look(now, least, stop);
        if now - self.emptied >= EMPTIES || mem::take(&mut self.comes) {
            self.emptied = now;
            self.empties = now + most.min(Duration::from_secs(1)) + WAITS;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: usize = 16 << 10;

    fn friend(relayed: &Relayed, number: u64) -> (Arc<Flight>, Arc<AtomicUsize>) {
        let (flight, plays) = (Arc::<Flight>::default(), Arc::default());
        relayed.comes(number, Some(flight.clone()), &plays);
        (flight, plays)
    }

    /// Two at a relay, of whom the first plays, and nothing is known of the way.
    fn two() -> (Relayed, [Arc<Flight>; 2], Arc<AtomicUsize>) {
        let relayed = Relayed::new();
        let (one, plays) = friend(&relayed, 1);
        plays.store(1, Ordering::SeqCst);
        let (other, _) = friend(&relayed, 2);
        (relayed, [one, other], plays)
    }

    /// What a stream takes that has room for all: `None` if there is none beside the
    /// games.
    fn takes(file: &File<'_>) -> Option<usize> {
        match file.takes(|room| Poll::Ready(Ok(room.min(ALL)))) {
            Poll::Ready(Takes::Wrote(bytes)) => Some(bytes.unwrap()),
            Poll::Ready(Takes::Full) => None,
            _ => panic!("it is free"),
        }
    }

    fn is_free(file: &File<'_>) -> bool {
        matches!(file.takes(|_| unreachable!()), Poll::Ready(Takes::Free))
    }

    #[tokio::test(start_paused = true)]
    async fn only_files_over_a_relay_wait_and_only_while_somebody_plays_there() {
        let (relayed, [_, flight], plays) = two();
        let [one, other, direct] = [1, 2, 3].map(|number| relayed.file(number));
        plays.store(0, Ordering::SeqCst);
        assert!(is_free(&one) && is_free(&other));
        plays.store(1, Ordering::SeqCst);
        assert_eq!(relayed.plays(), 1);
        assert!(is_free(&direct));
        // What one has is not there for the other, whether iroh has sent it or not.
        assert_eq!(takes(&other), Some(BEGINS as usize));
        assert_eq!(takes(&one), None);
        flight.sends(BEGINS as u64);
        assert_eq!(takes(&one), None);
        // Who changes to the direct way waits no more, and nobody for them.
        relayed.comes(2, None, &plays);
        assert!(is_free(&other));
        assert!(takes(&one).is_some());
        drop(Leaves(&relayed, 1));
        assert!(is_free(&one));
    }

    #[tokio::test(start_paused = true)]
    async fn a_write_that_waits_holds_nothing_and_a_file_that_stops_gives_all_back() {
        let (relayed, [one, other], _) = two();
        let (first, second) = (relayed.file(1), relayed.file(2));
        for _ in 0..3 {
            assert!(second.takes(|_| Poll::Pending).is_pending());
        }
        let error = || Poll::Ready(Err(io::ErrorKind::ConnectionReset.into()));
        assert!(matches!(
            second.takes(|_| error()),
            Poll::Ready(Takes::Wrote(Err(_)))
        ));
        assert_eq!(takes(&first), Some(BEGINS as usize));
        one.sends(BEGINS as u64);
        one.loses(BEGINS as u64);

        // Of two of one friend only what the one had is given back.
        let third = relayed.file(2);
        let part = |file: &File<'_>, bytes| {
            let wrote = file.takes(|room| Poll::Ready(Ok(room.min(bytes))));
            assert!(matches!(wrote, Poll::Ready(Takes::Wrote(Ok(wrote))) if wrote == bytes));
        };
        part(&second, 9000);
        part(&third, 3000);
        assert_eq!(takes(&first), None);
        drop(second);
        assert_eq!(takes(&first), Some(9000));
        // Nor does it come back with what is written next.
        sleep(UNSENT).await;
        one.sends(9000);
        one.loses(9000);
        other.sends(0);
        part(&third, 1000);
        assert_eq!(takes(&first), Some(BEGINS as usize - 1000));
    }

    #[tokio::test(start_paused = true)]
    async fn what_was_on_its_way_goes_with_the_way() {
        let (relayed, [_, old], plays) = two();
        let (first, second) = (relayed.file(1), relayed.file(2));
        old.sends(5000);
        assert_eq!(takes(&second), Some(BEGINS as usize - 5000));
        assert_eq!(takes(&first), None);
        relayed.comes(2, Some(Arc::default()), &plays);
        // The old file is of the old way, and takes nothing back from the new one.
        let new = relayed.file(2);
        let few = new.takes(|_| Poll::Ready(Ok(4000)));
        assert!(matches!(few, Poll::Ready(Takes::Wrote(Ok(4000)))));
        drop(second);
        assert_eq!(takes(&first), Some(BEGINS as usize - 4000));
    }

    #[tokio::test(start_paused = true)]
    async fn what_is_lost_is_not_on_its_way() {
        let now = std::time::Instant::now();
        let mut seeing = Arc::new(Seen::default()).build(now, 1200);
        for number in 0..10 {
            seeing.on_packet_sent(now, 1200, number);
        }
        let flight = seeing.clone_box().into_any().downcast::<Seeing>();
        let flight = flight.unwrap().flight;
        let relayed = Relayed::new();
        let plays = Arc::new(AtomicUsize::new(1));
        relayed.comes(1, Some(flight.clone()), &plays);
        let file = relayed.file(1);
        assert_eq!(takes(&file), None);
        // The last of them, after which nothing is confirmed any more.
        seeing.on_end_acks(now, 6000, false, Some(4));
        for number in 5..10 {
            seeing.on_packet_lost(1200, number, now);
        }
        assert_eq!(flight.on_way.load(Ordering::Relaxed), 0);
        assert_eq!(takes(&file), Some(BEGINS as usize));
    }

    /// How much the first gets in ten seconds over a way of 40 kB/s and 200 ms.
    async fn gets(relayed: &Relayed, flight: &Arc<Flight>) -> usize {
        let file = relayed.file(1);
        let (tick, mut all) = (Duration::from_millis(5), 0);
        let (began, mut free) = (Instant::now(), Instant::now());
        let mut out = VecDeque::new();
        while began.elapsed() < Duration::from_secs(10) {
            let now = Instant::now();
            let packet = |room: usize| Poll::Ready(Ok(room.min(PACKET as usize)));
            let mut packets = 0;
            while let Poll::Ready(Takes::Wrote(Ok(bytes))) = file.takes(packet) {
                packets += 1;
                assert!(packets < 10_000, "there is no end of room");
                flight.sends(bytes as u64);
                free = free.max(now) + Duration::from_secs_f64(bytes as f64 / 40_000.0);
                out.push_back((now, free + Duration::from_millis(200), bytes));
            }
            while let Some((sent, _, bytes)) = out.pop_front_if(|(_, back, _)| *back <= now) {
                flight.confirms(now - sent);
                flight.loses(bytes as u64);
                all += bytes;
            }
            sleep(tick).await;
        }
        // All of it arrives, at the end too.
        flight.loses(out.iter().map(|(_, _, bytes)| *bytes as u64).sum());
        all
    }

    #[tokio::test(start_paused = true)]
    async fn who_does_not_answer_any_more_holds_up_nobody() {
        let (relayed, [one, _], _) = two();
        let alone = gets(&relayed, &one).await;
        assert!(alone > 250_000, "{alone}");
        // Three go without a word while files were sent to them.
        let gone: Vec<_> = (2..5).map(|number| friend(&relayed, number)).collect();
        for (flight, _) in &gone {
            flight.confirms(Duration::from_secs(8));
            flight.sends(1 << 20);
        }
        sleep(Duration::from_secs(1)).await;
        gets(&relayed, &one).await;
        let beside = gets(&relayed, &one).await;
        assert!(beside * 2 >= alone, "{beside} of {alone}");
    }

    #[tokio::test(start_paused = true)]
    async fn a_packet_goes_out_whatever_is_counted() {
        let (relayed, [one, _], _) = two();
        one.sends(1 << 30);
        let file = relayed.file(1);
        let mut went = Vec::new();
        let began = Instant::now();
        while began.elapsed() < Duration::from_secs(5) {
            went.extend(takes(&file));
            sleep(TICK).await;
        }
        assert_eq!(went, [PACKET as usize; 4]);
    }

    #[tokio::test(start_paused = true)]
    async fn the_files_of_a_friend_go_by_turns_where_there_is_no_room() {
        let (relayed, [one, _], _) = two();
        one.sends(1 << 30);
        let files = [1; 4].map(|number| relayed.file(number));
        let (mut went, began) = (Vec::new(), Instant::now());
        // Always asked in the same order. The first has something else to do for a while.
        while began.elapsed() < Duration::from_millis(9500) {
            let second = began.elapsed().as_secs();
            for (number, file) in files.iter().enumerate() {
                let busy = number == 0 && second >= 5;
                if !busy && takes(file).is_some() {
                    went.push(number);
                }
            }
            sleep(TICK).await;
        }
        // Its turn is waited for once, and then the others go on.
        assert_eq!(went, [0, 1, 2, 3, 1, 2, 3, 1]);
    }

    #[tokio::test(start_paused = true)]
    async fn files_go_on_after_a_panic() {
        let (relayed, _, _) = two();
        let file = relayed.file(1);
        let panics = || file.takes(|_| panic!("as a stream could"));
        let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(panics));
        assert!(caught.is_err());
        assert_eq!(takes(&file), Some(BEGINS as usize));
        assert_eq!(relayed.plays(), 1);
    }
}
