//! Datagrams of a mod, such as a voice, over the connection. They may be lost there
//! as anywhere, and one that comes late is of no use.
//!
//! Each belongs to a flow: the way of one program at the friend to one port of the
//! server. The flow lives as long as its stream (`Ask::Udp`), and the friend gives
//! it a number. What does not fit through the path goes in parts, each with a head
//! of six bytes: the flow, the datagram's number, which part, and of how many.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    convert::Infallible,
    future::pending,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, SystemTime},
};

use bytes::{BufMut, Bytes, BytesMut};
use iroh::endpoint::Connection;
use tokio::{
    sync::mpsc,
    time::{Instant, sleep},
};

const HEAD: usize = 6;
/// The largest there is over IPv4.
const MAX_DATAGRAM: usize = 65_507;
/// How old one may be when it is handed on.
const MAX_AGE: Duration = Duration::from_millis(500);
/// How many of a flow wait to be handed on.
const QUEUE: usize = 64;
/// And how many bytes: four of the largest, or all of a voice that can wait.
const QUEUE_BYTES: usize = 256 << 10;
/// How many bytes wait of all flows that share a count: those of one connection,
/// which is one friend, or of the programs at one port. Parts of which some are
/// missing are bounded by `MAX_PARTIAL` besides.
const WAITING: usize = 1 << 20;
const _: () = assert!(MAX_DATAGRAM <= QUEUE_BYTES && QUEUE_BYTES <= WAITING);
/// How many of a friend's are held of which parts are missing.
const MAX_PARTIAL: usize = 16;
/// For how long the number of a flow that ended is not given to another. What was
/// sent to the old one has arrived by then, or never does.
const APART: Duration = Duration::from_secs(5);

/// How many bytes wait, of all flows that share it.
pub(crate) type Count = Arc<AtomicUsize>;

/// How many bytes of one flow wait, and of all it shares `all` with.
struct Held {
    flow: AtomicUsize,
    all: Count,
}

impl Held {
    /// Whether there is room for so many more, which are counted then.
    fn takes(&self, bytes: usize) -> bool {
        if self.flow.fetch_add(bytes, Ordering::SeqCst) + bytes > QUEUE_BYTES {
            self.flow.fetch_sub(bytes, Ordering::SeqCst);
            return false;
        }
        if self.all.fetch_add(bytes, Ordering::SeqCst) + bytes > WAITING {
            self.gives_back(bytes);
            return false;
        }
        true
    }

    fn gives_back(&self, bytes: usize) {
        self.flow.fetch_sub(bytes, Ordering::SeqCst);
        self.all.fetch_sub(bytes, Ordering::SeqCst);
    }
}

#[cfg(test)]
thread_local! {
    /// How far the clock of the day of a test is ahead.
    pub(crate) static AHEAD: std::cell::Cell<Duration> =
        const { std::cell::Cell::new(Duration::ZERO) };
}

/// The time of the day, which is what Windows tells the age of a socket by, and
/// which goes on while the PC sleeps.
pub(crate) fn day() -> SystemTime {
    let now = SystemTime::now();
    #[cfg(test)]
    let now = now + AHEAD.get();
    now
}

/// A moment, by the clock that only goes on and by the one of the day.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Stamp {
    pub at: Instant,
    pub day: SystemTime,
}

impl Stamp {
    pub(crate) fn now() -> Stamp {
        Stamp {
            at: Instant::now(),
            day: day(),
        }
    }

    /// How long ago it was. A PC that slept may not have counted that by the one
    /// clock, and the other may have been set: whichever says more is taken.
    pub(crate) fn age(&self) -> Duration {
        let by_day = day().duration_since(self.day).unwrap_or_default();
        self.at.elapsed().max(by_day)
    }
}

/// One that waits, since when. Counted until it is dropped, wherever that is.
struct Waiting {
    came: Stamp,
    datagram: Bytes,
    /// As long as the datagram was when it came.
    bytes: usize,
    held: Arc<Held>,
}

impl Drop for Waiting {
    fn drop(&mut self) {
        self.held.gives_back(self.bytes);
    }
}

/// A queue with an end, in number and in bytes, which are counted in `all` too.
/// What finds it full, or `all`, is thrown away.
pub(crate) fn queue(all: &Count) -> (Inlet, Outlet) {
    let (inlet, outlet) = mpsc::channel(QUEUE);
    let held = Arc::new(Held {
        flow: AtomicUsize::new(0),
        all: all.clone(),
    });
    let outlet = Outlet {
        queue: outlet,
        oldest: None,
    };
    (Inlet(inlet, held), outlet)
}

#[derive(Clone)]
pub(crate) struct Inlet(mpsc::Sender<Waiting>, Arc<Held>);

impl Inlet {
    #[cfg(test)]
    pub fn put(&self, since: Instant, datagram: Bytes) {
        let day = day();
        self.put_at(Stamp { at: since, day }, datagram);
    }

    /// One that came at `came`.
    pub fn put_at(&self, came: Stamp, datagram: Bytes) {
        let bytes = datagram.len();
        if !self.1.takes(bytes) {
            return;
        }
        let held = self.1.clone();
        // One that does not go in is dropped, and so counted no longer.
        let waiting = Waiting {
            came,
            datagram,
            bytes,
            held,
        };
        self.0.try_send(waiting).ok();
    }

    /// Whether nobody takes from it any more.
    pub fn is_closed(&self) -> bool {
        self.0.is_closed()
    }
}

pub(crate) struct Outlet {
    queue: mpsc::Receiver<Waiting>,
    /// The oldest, where it was taken out to be watched.
    oldest: Option<Waiting>,
}

impl Outlet {
    /// The next that is not too old. `None` once nobody puts any in.
    pub async fn next(&mut self) -> Option<Bytes> {
        loop {
            let mut waiting = match self.oldest.take() {
                Some(oldest) => oldest,
                None => self.queue.recv().await?,
            };
            if waiting.came.age() <= MAX_AGE {
                return Some(std::mem::take(&mut waiting.datagram));
            }
        }
    }

    /// The one that `waits` found, with when it came. `None` if it has become
    /// too old since, or there is none.
    pub fn taken(&mut self) -> Option<(Stamp, Bytes)> {
        let mut waiting = self.oldest.take()?;
        let came = waiting.came;
        (came.age() <= MAX_AGE).then(|| (came, std::mem::take(&mut waiting.datagram)))
    }

    /// Until one waits that is not too old. It stays there for `next`.
    pub async fn waits(&mut self) {
        loop {
            let oldest = match self.oldest.take() {
                Some(oldest) => oldest,
                None => match self.queue.recv().await {
                    Some(oldest) => oldest,
                    None => pending().await,
                },
            };
            if oldest.came.age() <= MAX_AGE {
                self.oldest = Some(oldest);
                return;
            }
        }
    }

    /// While nobody can take from it: throws away each as it becomes too old, so
    /// that it counts no longer. It does not come back.
    pub async fn shed(&mut self) -> Infallible {
        loop {
            let oldest = match self.oldest.take() {
                Some(oldest) => oldest,
                None => match self.queue.recv().await {
                    Some(oldest) => oldest,
                    None => pending().await,
                },
            };
            // By both clocks, each time it is looked at: after a sleep of the PC
            // what is too old goes at once, and not when the clock that did not
            // count the sleep says so.
            let Some(left) = MAX_AGE.checked_sub(oldest.came.age()) else {
                continue;
            };
            // Still there for `next` if this is given up meanwhile.
            self.oldest = Some(oldest);
            sleep(left).await;
            self.oldest = None;
        }
    }
}

/// All flows of one connection.
pub(crate) struct Datagrams {
    connection: Connection,
    flows: Mutex<Flows>,
}

#[derive(Default)]
struct Flows {
    open: HashMap<u16, Gate>,
    /// How many bytes wait in all of them.
    waiting: Count,
    last: u16,
    partial: Partial,
    /// The numbers of flows that ended, the oldest first, and the same to look up.
    ended: VecDeque<(Instant, u16)>,
    resting: HashSet<u16>,
}

/// Where the datagrams of a flow go in, once its way is allowed.
struct Gate {
    inlet: Inlet,
    allowed: bool,
}

impl Flows {
    /// `None` if there is one of this number, or was within `APART`. Nothing is
    /// taken for it before `allow`.
    fn open(&mut self, number: u16, now: Instant) -> Option<Outlet> {
        while let Some((since, old)) = self.ended.front()
            && now - *since >= APART
        {
            self.resting.remove(old);
            self.ended.pop_front();
        }
        if self.open.contains_key(&number) || self.resting.contains(&number) {
            return None;
        }
        let (inlet, outlet) = queue(&self.waiting);
        let allowed = false;
        self.open.insert(number, Gate { inlet, allowed });
        Some(outlet)
    }

    fn allow(&mut self, number: u16) {
        if let Some(gate) = self.open.get_mut(&number) {
            gate.allowed = true;
        }
    }

    #[cfg(test)]
    fn waiting(&self) -> usize {
        self.waiting.load(Ordering::SeqCst)
    }

    fn close(&mut self, number: u16, now: Instant) {
        self.open.remove(&number);
        self.partial.0.retain(|one| one.flow != number);
        self.ended.push_back((now, number));
        self.resting.insert(number);
    }

    /// Hands on a datagram of which this was the last part.
    fn take(&mut self, datagram: Bytes, now: Instant) {
        let Some(part) = Part::read(datagram) else {
            return;
        };
        // Nothing is held for a flow there is not, or whose way is not allowed yet.
        let Some(gate) = self.open.get(&part.flow).filter(|gate| gate.allowed) else {
            return;
        };
        if let Some((since, whole)) = self.partial.add(part, now) {
            gate.inlet.put_at(since, whole);
        }
    }
}

impl Datagrams {
    pub fn new(connection: Connection) -> Arc<Datagrams> {
        Arc::new(Datagrams {
            connection,
            flows: Mutex::default(),
        })
    }

    /// Hands on what comes, until the connection ends.
    pub async fn run(&self) {
        while let Ok(datagram) = self.connection.read_datagram().await {
            self.flows.lock().unwrap().take(datagram, Instant::now());
        }
    }

    /// The flow of a number the friend gave. `None` if that is in use, or was a
    /// moment ago.
    pub fn open(self: &Arc<Self>, number: u16) -> Option<Flow> {
        let outlet = self.flows.lock().unwrap().open(number, Instant::now())?;
        Some(Flow {
            all: self.clone(),
            number,
            sent: 0,
            outlet,
        })
    }

    #[cfg(test)]
    pub fn count(&self) -> usize {
        self.flows.lock().unwrap().open.len()
    }

    /// A flow of a number that is free. There are far fewer streams than numbers.
    pub fn open_next(self: &Arc<Self>) -> Flow {
        loop {
            let number = {
                let mut flows = self.flows.lock().unwrap();
                flows.last = flows.last.wrapping_add(1);
                flows.last
            };
            if let Some(flow) = self.open(number) {
                return flow;
            }
        }
    }
}

pub(crate) struct Flow {
    all: Arc<Datagrams>,
    pub number: u16,
    sent: u16,
    outlet: Outlet,
}

impl Flow {
    pub async fn next(&mut self) -> Option<Bytes> {
        self.outlet.next().await
    }

    /// What comes for it, and where what goes is sent: for one that takes from the
    /// first while it sends.
    pub fn ends(&mut self) -> (&mut Outlet, impl FnMut(&[u8]) + '_) {
        let Flow {
            all,
            number,
            sent,
            outlet,
        } = self;
        (outlet, move |datagram| send(all, *number, sent, datagram))
    }

    /// From here on what comes for it is taken: its way is allowed.
    pub fn allow(&self) {
        self.all.flows.lock().unwrap().allow(self.number);
    }

    /// Never waits: a datagram that cannot go is thrown away.
    pub fn send(&mut self, datagram: &[u8]) {
        send(&self.all, self.number, &mut self.sent, datagram);
    }
}

/// Sends a datagram of the flow `number`, of which `sent` went before.
fn send(all: &Datagrams, number: u16, sent: &mut u16, datagram: &[u8]) {
    *sent = sent.wrapping_add(1);
    // The path can become narrower at any time, so it is asked each time.
    let Some(room) = all.connection.max_datagram_size() else {
        return;
    };
    for part in split(number, *sent, datagram, room) {
        if all.connection.send_datagram(part).is_err() {
            return;
        }
    }
}

impl Drop for Flow {
    fn drop(&mut self) {
        let mut flows = self.all.flows.lock().unwrap();
        flows.close(self.number, Instant::now());
    }
}

/// The parts of a datagram for a path that lets `room` bytes through, each made as
/// it is asked for. None if there would be too many.
fn split(flow: u16, number: u16, datagram: &[u8], room: usize) -> impl Iterator<Item = Bytes> {
    let room = room.saturating_sub(HEAD);
    let count = match (datagram.len(), room) {
        (0, _) => 1,
        (_, 0) => 0,
        (length, _) => length.div_ceil(room),
    };
    let count = u8::try_from(count).unwrap_or(0);
    (0..count).map(move |at| {
        let start = usize::from(at) * room;
        let part = &datagram[start..datagram.len().min(start + room)];
        let mut bytes = BytesMut::with_capacity(HEAD + part.len());
        bytes.put_u16(flow);
        bytes.put_u16(number);
        bytes.put_u8(at);
        bytes.put_u8(count);
        bytes.put_slice(part);
        bytes.freeze()
    })
}

struct Part {
    flow: u16,
    number: u16,
    at: u8,
    count: u8,
    bytes: Bytes,
}

impl Part {
    fn read(mut datagram: Bytes) -> Option<Part> {
        if datagram.len() < HEAD {
            return None;
        }
        let bytes = datagram.split_off(HEAD);
        let part = Part {
            flow: u16::from_be_bytes([datagram[0], datagram[1]]),
            number: u16::from_be_bytes([datagram[2], datagram[3]]),
            at: datagram[4],
            count: datagram[5],
            bytes,
        };
        (part.at < part.count).then_some(part)
    }
}

/// The datagrams of which parts are missing, the oldest first.
#[derive(Default)]
struct Partial(VecDeque<Incomplete>);

struct Incomplete {
    flow: u16,
    number: u16,
    since: Instant,
    /// The same by the clock of the day.
    day: SystemTime,
    parts: Vec<Option<Bytes>>,
    length: usize,
}

impl Partial {
    /// The whole datagram, if this was the last part of it, and since when it waits.
    fn add(&mut self, part: Part, now: Instant) -> Option<(Stamp, Bytes)> {
        let day = day();
        if part.count == 1 {
            let came = Stamp { at: now, day };
            return (part.bytes.len() <= MAX_DATAGRAM).then_some((came, part.bytes));
        }
        // By the clock of the day too: the other may not count a sleep of the PC.
        let young = |one: &Incomplete| {
            let by_day = day.duration_since(one.day).unwrap_or_default();
            now - one.since <= MAX_AGE && by_day <= MAX_AGE
        };
        self.0.retain(young);
        let same = |one: &Incomplete| (one.flow, one.number) == (part.flow, part.number);
        let at = match self.0.iter().position(same) {
            Some(at) => at,
            None => {
                if self.0.len() == MAX_PARTIAL {
                    self.0.pop_front();
                }
                self.0.push_back(Incomplete {
                    flow: part.flow,
                    number: part.number,
                    since: now,
                    day,
                    parts: vec![None; part.count.into()],
                    length: 0,
                });
                self.0.len() - 1
            }
        };
        let one = &mut self.0[at];
        let place = one.parts.get_mut(usize::from(part.at));
        // Two that do not fit together, or more than any datagram has.
        let fits = place.is_some_and(|place| {
            one.length += part.bytes.len();
            one.length -= place.replace(part.bytes).map_or(0, |before| before.len());
            one.length <= MAX_DATAGRAM
        });
        if !fits || one.parts.len() != usize::from(part.count) {
            self.0.remove(at);
            return None;
        }
        if one.parts.iter().any(Option::is_none) {
            return None;
        }
        let one = self.0.remove(at)?;
        let mut whole = BytesMut::with_capacity(one.length);
        one.parts
            .iter()
            .flatten()
            .for_each(|part| whole.put_slice(part));
        let came = Stamp {
            at: one.since,
            day: one.day,
        };
        Some((came, whole.freeze()))
    }
}

#[cfg(test)]
mod tests {
    #[tokio::test(start_paused = true)]
    async fn what_became_too_old_in_a_sleep_of_the_pc_is_let_go_at_once() {
        use std::sync::atomic::Ordering::SeqCst;
        let waiting = Count::default();
        let (inlet, mut outlet) = queue(&waiting);
        for _ in 0..3 {
            inlet.put(Instant::now(), Bytes::from_static(&[0; 100]));
        }
        let moment = Duration::from_millis(1);
        // Windows is being asked, and nothing is taken.
        assert!(tokio::time::timeout(moment, outlet.shed()).await.is_err());
        assert_eq!(waiting.load(SeqCst), 300);
        // The clock that only goes on did not count the sleep.
        AHEAD.set(MAX_AGE + moment);
        assert!(tokio::time::timeout(moment, outlet.shed()).await.is_err());
        assert_eq!(waiting.load(SeqCst), 0);
        AHEAD.set(Duration::ZERO);
    }

    #[tokio::test]
    async fn what_waited_through_a_sleep_of_the_pc_is_too_old() {
        let (inlet, mut outlet) = queue(&Count::default());
        inlet.put(Instant::now(), Bytes::from_static(b"a"));
        inlet.put(Instant::now(), Bytes::from_static(b"b"));
        outlet.waits().await;
        // The clock that only goes on did not count the sleep.
        AHEAD.set(MAX_AGE + Duration::from_millis(1));
        assert!(outlet.taken().is_none());
        inlet.put(Instant::now(), Bytes::from_static(b"c"));
        assert_eq!(outlet.next().await.unwrap(), "c");
        AHEAD.set(Duration::ZERO);
    }

    use super::*;

    fn parts(number: u16, datagram: &[u8], room: usize) -> Vec<Part> {
        let parts = split(1, number, datagram, room);
        parts.map(|part| Part::read(part).unwrap()).collect()
    }

    #[test]
    fn only_what_does_not_fit_is_split() {
        let voice = [5; 1275];
        assert_eq!(split(1, 1, &voice, 1281).count(), 1);
        assert_eq!(split(1, 1, &voice, 1280).count(), 2);
        assert_eq!(split(1, 1, &[], 1280).count(), 1);
        assert!(split(1, 1, &voice, 1280).all(|part| part.len() <= 1280));
        // A path that lets nothing through, or too little at a time.
        assert_eq!(split(1, 1, &voice, 6).count(), 0);
        assert_eq!(split(1, 1, &[0; 255], 7).count(), 255);
        assert_eq!(split(1, 1, &[0; 256], 7).count(), 0);
    }

    #[test]
    fn what_fits_goes_without_a_list_of_its_parts() {
        let voice = [5; 160];
        let before = crate::counted::all();
        let parts = split(1, 1, &voice, 1200).count();
        // The one piece is the part itself.
        assert_eq!((parts, crate::counted::all() - before), (1, 1));
    }

    #[test]
    fn parts_in_any_order_make_the_whole() {
        let sent: Vec<u8> = (0..MAX_DATAGRAM).map(|at| (at / 7) as u8).collect();
        let now = Instant::now();
        let mut partial = Partial::default();
        let mut all = parts(1, &sent, 1162);
        // One comes twice.
        all.push(parts(1, &sent, 1162).pop().unwrap());
        let mut whole = None;
        for part in all.into_iter().rev() {
            assert!(whole.is_none());
            whole = partial.add(part, now);
        }
        assert!(whole.unwrap().1 == sent);
        assert!(partial.0.is_empty());
    }

    #[test]
    fn what_a_stranger_sends_is_held_in_bounds() {
        let now = Instant::now();
        let mut partial = Partial::default();
        for number in 0..100 {
            partial.add(parts(number, &[0; 20], 16).remove(0), now);
            assert!(partial.0.len() <= MAX_PARTIAL);
        }
        // The oldest went first.
        assert_eq!(partial.0[0].number, 100 - MAX_PARTIAL as u16);
        // What is too old goes with the next that comes.
        let later = now + MAX_AGE + Duration::from_millis(1);
        partial.add(parts(100, &[0; 20], 16).remove(0), later);
        assert_eq!(partial.0.len(), 1);

        // More than any datagram has.
        let mut partial = Partial::default();
        let large = parts(1, &[0; MAX_DATAGRAM], 1406);
        assert!(large.len() < 200);
        for part in large {
            let part = Part { count: 200, ..part };
            assert!(partial.add(part, now).is_none());
        }
        assert_eq!(partial.0[0].length, MAX_DATAGRAM);
        let one = Part {
            flow: 1,
            number: 1,
            at: 199,
            count: 200,
            bytes: Bytes::from_static(&[0]),
        };
        assert!(partial.add(one, now).is_none());
        assert!(partial.0.is_empty());

        // Heads that cannot be.
        for head in [
            &[0, 1, 0, 1, 0, 0][..],
            &[0, 1, 0, 1, 2, 2],
            &[0, 1, 0, 1, 0],
        ] {
            assert!(Part::read(Bytes::copy_from_slice(head)).is_none());
        }
        let two = parts(1, &[0; 20], 16).remove(0);
        let three = Part {
            count: 3,
            ..parts(1, &[0; 20], 16).remove(1)
        };
        partial.add(two, now);
        assert!(partial.add(three, now).is_none());
        assert!(partial.0.is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn a_queue_has_an_end_and_what_is_old_is_thrown_away() {
        let (inlet, mut outlet) = queue(&Count::default());
        for at in 0..100 {
            inlet.put(Instant::now(), Bytes::copy_from_slice(&[at]));
        }
        for at in 0..QUEUE as u8 {
            assert_eq!(outlet.next().await.unwrap()[0], at);
        }
        inlet.put(Instant::now(), Bytes::from_static(b"old"));
        tokio::time::advance(MAX_AGE).await;
        inlet.put(Instant::now(), Bytes::from_static(b"new"));
        assert_eq!(outlet.next().await.unwrap(), "old");
        inlet.put(Instant::now(), Bytes::from_static(b"older"));
        tokio::time::advance(MAX_AGE + Duration::from_millis(1)).await;
        inlet.put(Instant::now(), Bytes::from_static(b"newer"));
        drop(inlet);
        // "new" and "older" are gone.
        assert_eq!(outlet.next().await.unwrap(), "newer");
        assert!(outlet.next().await.is_none());
    }

    #[tokio::test(start_paused = true)]
    async fn parts_wait_from_the_first_on() {
        let mut flows = Flows::default();
        let mut outlet = flows.open(1, Instant::now()).unwrap();
        flows.allow(1);
        for (number, pause, comes) in [(1, 400, false), (2, 100, true)] {
            let parts: Vec<Bytes> = split(1, number, &[number as u8; 20], 16).collect();
            flows.take(parts[0].clone(), Instant::now());
            tokio::time::advance(Duration::from_millis(pause)).await;
            flows.take(parts[1].clone(), Instant::now());
            tokio::time::advance(Duration::from_millis(200)).await;
            let next = tokio::time::timeout(Duration::from_millis(1), outlet.next()).await;
            assert_eq!(next.is_ok(), comes, "{number}");
        }
    }

    #[test]
    fn a_number_and_its_parts_are_of_one_opening() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut flows = Flows::default();
        let _first = flows.open(1, at(0)).unwrap();
        flows.allow(1);
        flows.take(split(1, 1, &[0; 20], 16).next().unwrap(), at(0));
        assert_eq!(flows.partial.0.len(), 1);
        flows.close(1, at(100));
        assert!(flows.partial.0.is_empty());
        // What is still on its way would come to the next one.
        assert!(flows.open(1, at(101)).is_none());
        assert!(flows.open(1, at(5000)).is_none());
        assert!(flows.open(2, at(5000)).is_some());
        assert!(flows.open(1, at(5200)).is_some());
        assert!(flows.open(1, at(5200)).is_none());
    }

    /// A datagram of so many bytes in one part.
    fn whole(flow: u16, number: u16, length: usize) -> Bytes {
        let bytes = vec![number as u8; length];
        split(flow, number, &bytes, length + HEAD).next().unwrap()
    }

    /// How many wait in it.
    fn waiting_in(outlet: &mut Outlet) -> usize {
        let aside = usize::from(outlet.oldest.take().is_some());
        aside + std::iter::from_fn(|| outlet.queue.try_recv().ok()).count()
    }

    #[tokio::test(start_paused = true)]
    async fn nothing_is_taken_for_a_flow_before_its_way_is_allowed() {
        let now = Instant::now();
        let mut flows = Flows::default();
        let mut outlet = flows.open(1, now).unwrap();
        flows.take(whole(1, 1, 5), now);
        flows.take(split(1, 2, &[0; 20], 16).next().unwrap(), now);
        assert_eq!((flows.waiting(), flows.partial.0.len()), (0, 0));
        flows.allow(1);
        flows.take(whole(1, 3, 4), now);
        assert_eq!(flows.waiting(), 4);
        assert_eq!(outlet.next().await.unwrap(), [3; 4][..]);
        assert_eq!((flows.waiting(), waiting_in(&mut outlet)), (0, 0));
    }

    #[tokio::test(start_paused = true)]
    async fn what_becomes_too_old_while_nobody_takes_it_counts_no_longer() {
        let all = Count::default();
        let (inlet, mut outlet) = queue(&all);
        let held = || all.load(Ordering::SeqCst);
        let ms = Duration::from_millis;
        inlet.put(Instant::now(), Bytes::from_static(&[1; 100]));
        tokio::time::advance(ms(300)).await;
        inlet.put(Instant::now(), Bytes::from_static(&[2; 10]));
        assert_eq!(held(), 110);
        // A flow that is being opened.
        assert!(tokio::time::timeout(ms(250), outlet.shed()).await.is_err());
        assert_eq!(held(), 10);
        // What is not too old yet is still there to be sent.
        assert_eq!(outlet.next().await.unwrap(), [2; 10][..]);
        inlet.put(Instant::now(), Bytes::from_static(&[3; 5]));
        assert!(tokio::time::timeout(ms(501), outlet.shed()).await.is_err());
        assert_eq!((held(), waiting_in(&mut outlet)), (0, 0));
    }

    #[test]
    fn what_waits_has_an_end_in_bytes_for_a_flow_and_for_a_friend() {
        let now = Instant::now();
        let mut flows = Flows::default();
        let mut outlets: Vec<Outlet> = (1..=6)
            .map(|flow| {
                let outlet = flows.open(flow, now).unwrap();
                flows.allow(flow);
                outlet
            })
            .collect();
        // The largest answers of a mod: a flow holds four of them.
        for number in 0..10 {
            flows.take(whole(1, number, MAX_DATAGRAM), now);
        }
        assert_eq!(flows.waiting(), 4 * MAX_DATAGRAM);
        // And a friend sixteen, however many flows they are in.
        for flow in 2..=6 {
            for number in 0..4 {
                flows.take(whole(flow, number, MAX_DATAGRAM), now);
            }
        }
        assert_eq!(flows.waiting(), 16 * MAX_DATAGRAM);
        assert!(flows.waiting() <= WAITING);
        // What is taken makes room, for that flow and for the others.
        assert_eq!(waiting_in(&mut outlets[0]), 4);
        assert_eq!(flows.waiting(), 12 * MAX_DATAGRAM);
        flows.take(whole(6, 9, MAX_DATAGRAM), now);
        assert_eq!(flows.waiting(), 13 * MAX_DATAGRAM);
        // And so does a flow that ends with some still waiting.
        flows.close(2, now);
        drop(outlets.remove(1));
        assert_eq!(flows.waiting(), 9 * MAX_DATAGRAM);

        // A voice is held by its number long before: all that can wait of it fits.
        let voice = 1275;
        assert!(QUEUE * voice <= QUEUE_BYTES);
        for number in 0..100 {
            flows.take(whole(1, number, voice), now);
        }
        assert_eq!(waiting_in(&mut outlets[0]), QUEUE);
        // One that is too old gives its room back as well.
        assert_eq!(flows.waiting(), 9 * MAX_DATAGRAM);
    }
}
