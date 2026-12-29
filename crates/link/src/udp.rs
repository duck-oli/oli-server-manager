//! Datagrams of a mod, such as a voice, over the connection. They may be lost there
//! as anywhere, and one that comes late is of no use.
//!
//! Each belongs to a flow: the way of one program at the friend to one port of the
//! server. The flow lives as long as its stream (`Ask::Udp`), and the friend gives
//! it a number. What does not fit through the path goes in parts, each with a head
//! of six bytes: the flow, the datagram's number, which part, and of how many.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    sync::{Arc, Mutex},
    time::Duration,
};

use bytes::{BufMut, Bytes, BytesMut};
use iroh::endpoint::Connection;
use tokio::{sync::mpsc, time::Instant};

const HEAD: usize = 6;
/// The largest there is over IPv4.
const MAX_DATAGRAM: usize = 65_507;
/// How old one may be when it is handed on.
const MAX_AGE: Duration = Duration::from_millis(500);
/// How many of a flow wait to be handed on.
const QUEUE: usize = 64;
/// How many of a friend's are held of which parts are missing.
const MAX_PARTIAL: usize = 16;
/// For how long the number of a flow that ended is not given to another. What was
/// sent to the old one has arrived by then, or never does.
const APART: Duration = Duration::from_secs(5);

/// One that waits, since when.
type Waiting = (Instant, Bytes);

/// A queue with an end. What finds it full is thrown away.
pub(crate) fn queue() -> (Inlet, Outlet) {
    let (inlet, outlet) = mpsc::channel(QUEUE);
    (Inlet(inlet), Outlet(outlet))
}

#[derive(Clone)]
pub(crate) struct Inlet(mpsc::Sender<Waiting>);

impl Inlet {
    pub fn put(&self, since: Instant, datagram: Bytes) {
        self.0.try_send((since, datagram)).ok();
    }

    /// Whether nobody takes from it any more.
    pub fn is_closed(&self) -> bool {
        self.0.is_closed()
    }
}

pub(crate) struct Outlet(mpsc::Receiver<Waiting>);

impl Outlet {
    /// The next that is not too old. `None` once nobody puts any in.
    pub async fn next(&mut self) -> Option<Bytes> {
        loop {
            let (since, datagram) = self.0.recv().await?;
            if since.elapsed() <= MAX_AGE {
                return Some(datagram);
            }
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
    open: HashMap<u16, Inlet>,
    last: u16,
    partial: Partial,
    /// The numbers of flows that ended, the oldest first, and the same to look up.
    ended: VecDeque<(Instant, u16)>,
    resting: HashSet<u16>,
}

impl Flows {
    /// `None` if there is one of this number, or was within `APART`.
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
        let (inlet, outlet) = queue();
        self.open.insert(number, inlet);
        Some(outlet)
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
        // Nothing is held for a flow there is not.
        let Some(inlet) = self.open.get(&part.flow) else {
            return;
        };
        if let Some((since, whole)) = self.partial.add(part, now) {
            inlet.put(since, whole);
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

    /// Never waits: a datagram that cannot go is thrown away.
    pub fn send(&mut self, datagram: &[u8]) {
        self.sent = self.sent.wrapping_add(1);
        // The path can become narrower at any time, so it is asked each time.
        let Some(room) = self.all.connection.max_datagram_size() else {
            return;
        };
        for part in split(self.number, self.sent, datagram, room) {
            if self.all.connection.send_datagram(part).is_err() {
                return;
            }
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
    parts: Vec<Option<Bytes>>,
    length: usize,
}

impl Partial {
    /// The whole datagram, if this was the last part of it, and since when it waits.
    fn add(&mut self, part: Part, now: Instant) -> Option<Waiting> {
        if part.count == 1 {
            return (part.bytes.len() <= MAX_DATAGRAM).then_some((now, part.bytes));
        }
        self.0.retain(|one| now - one.since <= MAX_AGE);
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
        Some((one.since, whole.freeze()))
    }
}

#[cfg(test)]
mod tests {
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
        let (inlet, mut outlet) = queue();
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
}
