//! How fast files are sent while somebody plays.
//!
//! To let the game go first within the connection is not enough: a file fills the
//! queue of the line, where all wait alike. In the trial a voice came 100 ms late
//! instead of 16, and 17 with the files held below what the line carries.
//!
//! All friends share the line of this PC, and each has a way of their own from there,
//! which can be that of a slow relay. What it carries is not told by anybody: it is
//! felt by how much longer a packet takes than on the same way when it is empty.

use std::{future::poll_fn, io, pin::Pin, sync::Mutex, task::Poll, time::Duration};

use tokio::{
    io::AsyncWrite,
    time::{Instant, sleep},
};

use crate::{
    relayed::{File, Takes},
    sight::Seen,
};

/// Until the line has been measured, in bytes in a second.
const FIRST: f64 = 1_000_000.0;
/// Where the measure gave nothing.
const LEAST: f64 = 50_000.0;
/// The shortest wait: a clock does not tell less apart.
const TICK: Duration = Duration::from_millis(1);
/// The longest, after which it is looked again whether anybody still plays, and what
/// the line was measured to carry.
const LOOK: Duration = Duration::from_millis(250);
/// On a busy PC a wait takes longer than it was to. So much may be made up for: about
/// one piece at the first rate.
const LATE: Duration = Duration::from_millis(20);
/// A piece takes no longer than this on the way, but where it would be smaller than a
/// packet.
const MOMENT: Duration = Duration::from_millis(20);
const LEAST_PIECE: f64 = 1200.0;
/// No friend waits longer than this for what is on its way to them.
const MOST: Duration = Duration::from_secs(2);

/// The line that all friends share, or the way of one.
pub(crate) struct Pace {
    line: Mutex<Line>,
    /// Who waits, in the order they came.
    turn: tokio::sync::Mutex<()>,
}

struct Line {
    rate: f64,
    /// When all that was charged has passed.
    free: Instant,
}

impl Line {
    fn time_of(&self, bytes: usize) -> Duration {
        Duration::from_secs_f64(bytes as f64 / self.rate)
    }

    fn charge(&mut self, now: Instant, bytes: usize) {
        let start = now.checked_sub(LATE).map_or(now, |at| self.free.max(at));
        self.free = start + self.time_of(bytes);
    }

    /// How much goes in one piece: no more than holds up the game for a moment.
    fn piece(&self) -> usize {
        (self.rate * MOMENT.as_secs_f64()).max(LEAST_PIECE) as usize
    }
}

impl Pace {
    pub fn new() -> Pace {
        Pace {
            line: Mutex::new(Line {
                rate: FIRST,
                free: Instant::now(),
            }),
            turn: tokio::sync::Mutex::new(()),
        }
    }

    /// Four fifths of what it was measured to carry. With 0 it is not known.
    pub fn measured(&self, bytes_per_second: u64) {
        let rate = match bytes_per_second {
            0 => LEAST,
            line => line as f64 * 0.8,
        };
        let mut line = self.line.lock().unwrap();
        // What was charged passes at the new rate from here on.
        let left = line.free.saturating_duration_since(Instant::now());
        let left = left.as_secs_f64() * line.rate / rate;
        line.free = Instant::now() + Duration::from_secs_f64(left);
        line.rate = rate;
    }

    /// Writes some of `bytes`, and says how many. While somebody plays it waits for
    /// the line and the friend's `way` to be free, and charges both what `to` accepted
    /// at the moment it does. One that accepts nothing is charged nothing, and holds
    /// up nobody.
    async fn write(
        &self,
        way: &Pace,
        to: &mut (impl AsyncWrite + Unpin),
        bytes: &[u8],
        played: &impl Fn() -> bool,
    ) -> io::Result<Written> {
        loop {
            // The way first: who waits for a slow one has no turn at the line.
            for pace in [way, self] {
                let _turn = pace.turn.lock().await;
                while played()
                    && let Some(wait) = pace.wait()
                {
                    sleep(wait).await;
                }
            }
            // `None` if another was faster, while `to` accepted nothing.
            let written = poll_fn(|cx| {
                let mut lines = [way, self].map(|pace| pace.line.lock().unwrap());
                let now = Instant::now();
                let paced = played();
                if paced && lines.iter().any(|line| line.free > now) {
                    return Poll::Ready(None);
                }
                let piece = match paced {
                    true => &bytes[..bytes.len().min(lines[0].piece())],
                    false => bytes,
                };
                Pin::new(&mut *to).poll_write(cx, piece).map(|wrote| {
                    let wrote = wrote.map(|bytes| Written { bytes, paced });
                    if let Ok(Written { bytes, paced: true }) = wrote {
                        for line in &mut lines {
                            line.charge(now, bytes);
                        }
                    }
                    Some(wrote)
                })
            });
            if let Some(written) = written.await {
                return written;
            }
        }
    }

    /// How long to wait before the line is looked at again. `None` if it is free.
    fn wait(&self) -> Option<Duration> {
        let free = self.line.lock().unwrap().free;
        let left = free.saturating_duration_since(Instant::now());
        (!left.is_zero()).then(|| left.clamp(TICK, LOOK))
    }
}

struct Written {
    bytes: usize,
    paced: bool,
}

/// What of the files of one friend went without a pace, before anybody played. When a
/// game begins it is still on its way, and that friend's files wait until it has
/// passed. Nobody else's do.
pub(crate) struct Backlog {
    behind: Mutex<Behind>,
    /// The friend's way, beside the line that all share.
    way: Pace,
    felt: Mutex<Felt>,
}

struct Behind {
    /// Not waited for yet.
    bytes: usize,
    /// Another one after each time they were waited for.
    period: u64,
    until: Instant,
    /// While whose play it is waited until then.
    play: u64,
}

impl Backlog {
    pub fn new() -> Backlog {
        Backlog {
            behind: Mutex::new(Behind {
                bytes: 0,
                period: 0,
                until: Instant::now(),
                play: 0,
            }),
            way: Pace::new(),
            felt: Mutex::new(Felt::new()),
        }
    }

    /// Looks at the friend's way while files go over it, as long as it is waited for.
    /// `seen` is `None` while there is none.
    pub async fn feel(&self, seen: impl Fn() -> Option<Seen>, played: impl Fn() -> bool) {
        loop {
            if let Some(seen) = seen() {
                let felt = self.felt.lock().unwrap().look(seen, played());
                // Another of the friend's files has just looked.
                if let Some(carries) = felt {
                    self.way.measured(carries as u64);
                }
            }
            sleep(LOOK).await;
        }
    }

    /// As `Pace::wait`. The bytes are turned into time once, however often games begin.
    fn wait(&self, pace: &Pace, play: Option<u64>) -> Option<Duration> {
        let mut behind = self.behind.lock().unwrap();
        let now = Instant::now();
        if play != Some(behind.play) {
            // The games it was waited for have ended.
            behind.until = now;
        }
        behind.play = play?;
        let bytes = std::mem::take(&mut behind.bytes);
        if bytes > 0 {
            behind.period += 1;
        }
        let time = [pace, &self.way].map(|pace| pace.line.lock().unwrap().time_of(bytes));
        let time = time[0].max(time[1]);
        behind.until = (behind.until.max(now) + time).min(now + MOST);
        let left = behind.until - now;
        (!left.is_zero()).then(|| left.clamp(TICK, LOOK))
    }
}

/// What of one file is on its way. Whatever becomes of it, it is not for ever.
pub(crate) struct OnWay<'a> {
    backlog: &'a Backlog,
    bytes: usize,
    /// How many of them it has put into the backlog, in which period.
    ahead: usize,
    period: u64,
}

impl OnWay<'_> {
    pub fn new(backlog: &Backlog) -> OnWay<'_> {
        OnWay {
            backlog,
            bytes: 0,
            ahead: 0,
            period: 0,
        }
    }

    pub fn bytes(&self) -> usize {
        self.bytes
    }

    /// Writes some of `bytes` at the pace, and says how many.
    pub async fn write(
        &mut self,
        pace: &Pace,
        to: &mut (impl AsyncWrite + Unpin),
        bytes: &[u8],
        play: impl Fn() -> Option<u64>,
    ) -> io::Result<usize> {
        while let Some(wait) = self.backlog.wait(pace, play()) {
            sleep(wait).await;
        }
        let way = &self.backlog.way;
        let written = pace.write(way, to, bytes, &|| play().is_some()).await?;
        self.bytes += written.bytes;
        if !written.paced {
            let mut behind = self.backlog.behind.lock().unwrap();
            if self.period != behind.period {
                (self.ahead, self.period) = (0, behind.period);
            }
            self.ahead += written.bytes;
            behind.bytes += written.bytes;
        }
        Ok(written.bytes)
    }

    /// Writes some of `bytes` where there is room for it beside the games at a relay, and
    /// says how many. `None` where that does not hold. The `line` holds besides, if it is
    /// given.
    pub async fn write_in_room(
        &mut self,
        file: &File<'_>,
        line: Option<&Pace>,
        to: &mut (impl AsyncWrite + Unpin),
        bytes: &[u8],
    ) -> io::Result<Option<usize>> {
        loop {
            if let Some(line) = line {
                let _turn = line.turn.lock().await;
                if let Some(wait) = line.wait() {
                    sleep(wait).await;
                    // It may be that nobody plays any more.
                    return Ok(Some(0));
                }
            }
            let takes = poll_fn(|cx| {
                let mut line = line.map(|line| line.line.lock().unwrap());
                let now = Instant::now();
                if line.as_ref().is_some_and(|line| line.free > now) {
                    return Poll::Ready(Takes::Full);
                }
                file.takes(|room| {
                    let some = &bytes[..room.min(bytes.len())];
                    let wrote = Pin::new(&mut *to).poll_write(cx, some);
                    if let (Poll::Ready(Ok(bytes)), Some(line)) = (&wrote, &mut line) {
                        line.charge(now, *bytes);
                    }
                    wrote
                })
            });
            match takes.await {
                Takes::Free => return Ok(None),
                Takes::Full => file.waits().await,
                Takes::Wrote(wrote) => {
                    let bytes = wrote?;
                    self.bytes += bytes;
                    return Ok(Some(bytes));
                }
            }
        }
    }

    /// The friend says so. One who says it too early fills the way of their own game
    /// only: each connection has its own `SEND_WINDOW`.
    pub fn read(&mut self, bytes: usize) {
        self.bytes = self.bytes.saturating_sub(bytes);
        // What went ahead is the last of it, and so is read last. Nothing is taken from
        // what other files put there, or what was waited for.
        let read = self.ahead.saturating_sub(self.bytes);
        self.ahead -= read;
        let mut behind = self.backlog.behind.lock().unwrap();
        if self.period == behind.period {
            behind.bytes -= read;
        }
    }
}

impl Drop for OnWay<'_> {
    fn drop(&mut self) {
        self.read(usize::MAX);
    }
}

/// What a way is felt to carry, in bytes in a second.
struct Felt {
    last: Option<(Instant, Seen)>,
    /// The shortest time there and back since `since`, and in the time before that:
    /// so long it takes where nothing waits on the way.
    shortest: [Duration; 2],
    since: Instant,
    carries: f64,
    /// It was never too much yet.
    begins: bool,
}

/// More than four fifths of it are never used: as fast as the line before it was
/// measured.
const CARRIES: f64 = FIRST / 0.8;
/// How a way begins that nothing is known of: a slow one is not filled for seconds
/// before that is felt, and a good one is at its full pace after half a second.
const BEGINS: f64 = CARRIES / 4.0;
/// So much longer may a packet take than on the empty way, or a quarter of that time.
const WAITS: Duration = Duration::from_millis(25);
/// For how long the shortest time counts: a way can become longer for good.
const SHORTEST: Duration = Duration::from_secs(60);
/// Of fewer packets than these it says nothing that one was lost.
const PACKETS: u64 = 20;

impl Felt {
    fn new() -> Felt {
        Felt {
            last: None,
            shortest: [Duration::MAX; 2],
            since: Instant::now(),
            carries: BEGINS,
            begins: true,
        }
    }

    /// What the way carries, by this look. `None` if the last was only just now.
    fn look(&mut self, seen: Seen, played: bool) -> Option<f64> {
        let now = Instant::now();
        let before = self.last.filter(|(_, before)| before.way == seen.way);
        if let Some((at, _)) = before
            && now - at < LOOK / 2
        {
            return None;
        }
        self.last = Some((now, seen));
        let Some((at, before)) = before else {
            *self = Felt {
                last: self.last,
                shortest: [seen.there_and_back, Duration::MAX],
                ..Felt::new()
            };
            return Some(self.carries);
        };
        if now - self.since >= SHORTEST {
            self.shortest = [Duration::MAX, self.shortest[0]];
            self.since = now;
        }
        self.shortest[0] = self.shortest[0].min(seen.there_and_back);
        let empty = self.shortest[0].min(self.shortest[1]);
        let waits = seen.there_and_back - empty;
        let may = WAITS.max(empty / 4);
        let packets = seen.packets.saturating_sub(before.packets);
        let lost = seen.lost.saturating_sub(before.lost);
        let too_much = waits > may || packets >= PACKETS && lost * 20 > packets;
        let went = seen.bytes.saturating_sub(before.bytes) as f64 / (now - at).as_secs_f64();
        self.carries = match (too_much, played) {
            // Files fill every way as long as they may: so much went through it.
            (true, false) => went,
            (true, true) => {
                let part = may.as_secs_f64() / waits.as_secs_f64().max(f64::MIN_POSITIVE);
                self.carries * part.clamp(0.5, 0.8)
            }
            (false, false) => self.carries.max(went),
            // Only where it was used is there anything to learn.
            (false, true) if went < self.carries / 2.0 => self.carries,
            (false, true) if self.begins => self.carries * 2.0,
            (false, true) => self.carries * 1.05,
        };
        self.begins &= !too_much;
        self.carries = self.carries.clamp(LEAST / 0.8, CARRIES);
        Some(self.carries)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use iroh::endpoint::PathId;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    use tokio::{io::sink, time::timeout};

    const PIECE: usize = 16 << 10;

    /// Writes all of it, as if somebody played.
    async fn all(pace: &Pace, bytes: usize) {
        let mut left = bytes;
        while left > 0 {
            let piece = vec![0; left.min(PIECE)];
            let wrote = pace
                .write(&Pace::new(), &mut sink(), &piece, &|| true)
                .await
                .unwrap();
            assert!(wrote.paced);
            left -= wrote.bytes;
        }
    }

    /// Three friends take a file at once. The clock is the test's: it goes on when
    /// all wait.
    async fn three_take(pace: &Arc<Pace>, pieces: usize) -> f64 {
        let began = Instant::now();
        let friends: Vec<_> = (0..3)
            .map(|_| {
                let pace = pace.clone();
                tokio::spawn(async move { all(&pace, pieces * PIECE).await })
            })
            .collect();
        for friend in friends {
            friend.await.unwrap();
        }
        (3 * pieces * PIECE) as f64 / began.elapsed().as_secs_f64()
    }

    #[tokio::test(start_paused = true)]
    async fn all_friends_together_stay_below_the_line() {
        let pace = Arc::new(Pace::new());
        let rate = three_take(&pace, 1000).await;
        assert!((990_000.0..1_010_000.0).contains(&rate), "{rate}");
        pace.measured(5_000_000);
        let rate = three_take(&pace, 1000).await;
        assert!((3_960_000.0..4_040_000.0).contains(&rate), "{rate}");
        // A slow line is a line, and holds.
        pace.measured(40_000);
        let rate = three_take(&pace, 100).await;
        assert!((31_000.0..32_500.0).contains(&rate), "{rate}");
        // Only one that nobody knows gets the least there is.
        pace.measured(0);
        let rate = three_take(&pace, 100).await;
        assert!((48_000.0..52_000.0).contains(&rate), "{rate}");
        // Measures that cannot be, one after the other.
        pace.measured(1);
        all(&pace, PIECE).await;
        pace.measured(u64::MAX);
        all(&pace, PIECE).await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_pause_is_not_made_up_for() {
        let pace = Arc::new(Pace::new());
        tokio::time::advance(Duration::from_secs(60)).await;
        let rate = three_take(&pace, 1000).await;
        assert!(rate < 1_010_000.0, "{rate}");
    }

    #[tokio::test(start_paused = true)]
    async fn only_what_is_accepted_is_charged() {
        let pace = Pace::new();
        // It has room for 100 bytes, and then for none.
        let (mut slow, _unread) = tokio::io::duplex(100);
        let free = || pace.line.lock().unwrap().free;
        let wrote = pace
            .write(&Pace::new(), &mut slow, &[0; PIECE], &|| true)
            .await;
        assert_eq!(wrote.unwrap().bytes, 100);
        assert!(free() <= Instant::now() + Duration::from_micros(100));
        tokio::time::advance(Duration::from_secs(1)).await;
        let before = free();
        let second = Duration::from_secs(1);
        let way = Pace::new();
        let held = timeout(second, pace.write(&way, &mut slow, &[0; PIECE], &|| true));
        // Others go on meanwhile, at the pace.
        let began = Instant::now();
        let (held, ()) = tokio::join!(held, all(&pace, 500_000));
        let took = began.elapsed();
        assert!(held.is_err());
        assert_eq!(took, second);
        let charged = free() - before.max(began - LATE);
        assert!((charged.as_secs_f64() - 0.5).abs() < 0.01, "{charged:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn who_waits_goes_on_when_the_last_game_ends_or_the_line_is_better() {
        let pace = Pace::new();
        pace.measured(1000);
        let plays = AtomicBool::new(true);
        for ends in [true, false] {
            all(&pace, PIECE).await;
            let began = Instant::now();
            let played = || plays.load(Ordering::SeqCst);
            let mut to = sink();
            let way = Pace::new();
            let write = pace.write(&way, &mut to, &[0; PIECE], &played);
            let change = async {
                sleep(Duration::from_secs(1)).await;
                match ends {
                    true => plays.store(false, Ordering::SeqCst),
                    false => pace.measured(10_000_000),
                }
            };
            let (wrote, ()) = tokio::join!(write, change);
            assert_eq!(wrote.unwrap().paced, !ends);
            assert!(began.elapsed() < Duration::from_millis(1300));
            plays.store(true, Ordering::SeqCst);
        }
    }

    /// How long it took to write so much, in ms.
    async fn sends(file: &mut OnWay<'_>, pace: &Pace, bytes: usize, play: Option<u64>) -> u128 {
        let began = Instant::now();
        let mut left = bytes;
        while left > 0 {
            let piece = vec![0; left.min(PIECE)];
            left -= file
                .write(pace, &mut sink(), &piece, || play)
                .await
                .unwrap();
        }
        began.elapsed().as_millis()
    }

    #[tokio::test(start_paused = true)]
    async fn what_went_before_a_game_is_waited_for_once_and_by_that_friend() {
        let pace = Pace::new();
        let (one, other) = (Backlog::new(), Backlog::new());
        let (mut one, mut other) = (OnWay::new(&one), OnWay::new(&other));
        assert_eq!(sends(&mut one, &pace, 500_000, None).await, 0);
        one.read(100_000);
        assert!(sends(&mut other, &pace, 1000, Some(1)).await <= 1);
        assert!((399..=402).contains(&sends(&mut one, &pace, 1000, Some(1)).await));
        // Games that end and begin again bring nothing new.
        for play in 2..12 {
            assert!(sends(&mut one, &pace, 1000, Some(play)).await <= 2);
        }
        // However much it is, and also when the friend has read nothing.
        assert_eq!(sends(&mut one, &pace, 10_000_000, None).await, 0);
        assert!((1999..=2002).contains(&sends(&mut one, &pace, 1000, Some(12)).await));
    }

    #[tokio::test(start_paused = true)]
    async fn a_file_takes_back_only_what_it_went_ahead_with() {
        let pace = Pace::new();
        let backlog = Backlog::new();
        let (mut old, mut new) = (OnWay::new(&backlog), OnWay::new(&backlog));
        // One goes at the pace. Then the game ends, and another goes without.
        sends(&mut old, &pace, 200_000, Some(1)).await;
        sends(&mut new, &pace, 200_000, None).await;
        old.read(50_000);
        drop(old);
        assert!((199..=202).contains(&sends(&mut new, &pace, 1000, Some(2)).await));

        // What was waited for is not taken back from what came later either.
        let (mut old, mut newer) = (OnWay::new(&backlog), OnWay::new(&backlog));
        sends(&mut old, &pace, 100_000, None).await;
        assert!(sends(&mut old, &pace, 1000, Some(3)).await >= 99);
        sends(&mut newer, &pace, 100_000, None).await;
        drop(old);
        assert!((99..=102).contains(&sends(&mut newer, &pace, 1000, Some(4)).await));

        // Of one file the older bytes are read first.
        sends(&mut newer, &pace, 100_000, None).await;
        newer.read(newer.bytes() - 60_000);
        assert!((59..=62).contains(&sends(&mut new, &pace, 1000, Some(5)).await));
    }

    #[tokio::test(start_paused = true)]
    async fn a_wait_ends_with_the_last_game() {
        let pace = Pace::new();
        let backlog = Backlog::new();
        let mut file = OnWay::new(&backlog);
        sends(&mut file, &pace, 1_000_000, None).await;
        let some = Duration::from_millis(100);
        assert!(
            timeout(some, sends(&mut file, &pace, 1000, Some(1)))
                .await
                .is_err()
        );
        // Nobody looked while nobody played.
        assert!(sends(&mut file, &pace, 1000, Some(2)).await <= 2);
        // And somebody did.
        sends(&mut file, &pace, 1_000_000, None).await;
        assert!(
            timeout(some, sends(&mut file, &pace, 1000, Some(3)))
                .await
                .is_err()
        );
        assert_eq!(sends(&mut file, &pace, 1, None).await, 0);
        assert!(sends(&mut file, &pace, 1000, Some(3)).await <= 2);
    }

    #[tokio::test(start_paused = true)]
    async fn the_slowest_line_holds_too() {
        let pace = Pace::new();
        pace.measured(1);
        let began = Instant::now();
        all(&pace, 3 * PIECE).await;
        // Two of them had to pass, at 0.8 bytes in a second.
        let least = Duration::from_secs(2 * PIECE as u64 * 10 / 8);
        assert!(began.elapsed() >= least - Duration::from_secs(1));
    }

    /// A way that carries so much and takes so long when it is empty. What is more
    /// waits before it. Gives how long a packet waited there at most, and how much of a
    /// file went through in a second, both once the way has been felt.
    async fn goes_over(carries: f64, empty: Duration) -> (Duration, f64) {
        let backlog = Backlog::new();
        let (began, tick) = (Instant::now(), Duration::from_millis(10));
        let state = Mutex::new((empty, 0.0));
        let seen = || {
            let (there_and_back, bytes) = *state.lock().unwrap();
            let packets = bytes as u64 / 1200;
            Some(Seen {
                way: PathId::ZERO,
                there_and_back,
                bytes: bytes as u64,
                packets,
                lost: 0,
            })
        };
        let way = async {
            let (mut waits, mut most, mut went) = (0.0_f64, 0.0_f64, 0.0);
            loop {
                sleep(tick).await;
                let sent = backlog.way.line.lock().unwrap().rate * tick.as_secs_f64();
                waits = (waits + sent - carries * tick.as_secs_f64()).max(0.0);
                let longer = Duration::from_secs_f64(waits / carries);
                let mut state = state.lock().unwrap();
                // As iroh tells it: an eighth of each new time.
                state.0 = (state.0 * 7 + empty + longer) / 8;
                state.1 += sent;
                let since = began.elapsed();
                if since > Duration::from_secs(5) {
                    most = most.max(waits / carries);
                    went += sent;
                }
                if since > Duration::from_secs(35) {
                    return (Duration::from_secs_f64(most), went / 30.0);
                }
            }
        };
        tokio::select! {
            gone = way => gone,
            () = backlog.feel(seen, || true) => unreachable!(),
        }
    }

    #[tokio::test(start_paused = true)]
    async fn files_leave_room_on_a_slow_way_and_use_a_good_one() {
        for ms in [5, 70, 280] {
            for carries in [100_000.0, 300_000.0, 700_000.0] {
                let empty = Duration::from_millis(ms);
                let (waits, went) = goes_over(carries, empty).await;
                let what = format!("{carries} at {ms} ms: {waits:?}, {went}");
                assert!(waits < Duration::from_millis(250), "{what}");
                assert!(went > carries * 0.5, "{what}");
            }
            let (waits, went) = goes_over(5_000_000.0, Duration::from_millis(ms)).await;
            assert_eq!(waits, Duration::ZERO);
            // As fast as before the way was felt.
            assert!(went > FIRST * 0.99, "{went}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn another_way_is_felt_anew_and_a_lossy_one_is_used_less() {
        let mut felt = Felt::new();
        let second = Duration::from_secs(1);
        let seen = |way, ms, packets, lost| Seen {
            way,
            there_and_back: Duration::from_millis(ms),
            bytes: packets * 1200,
            packets,
            lost,
        };
        let (relay, direct) = (PathId::ZERO, PathId::MAX);
        let mut looks = Vec::new();
        for (way, ms, packets, lost) in [
            (relay, 300, 0, 0),
            (relay, 300, 1000, 0),
            (relay, 300, 2000, 0),
            (relay, 300, 3000, 100),
            // A way that is ten times as short says nothing of the other.
            (direct, 30, 3000, 100),
            (relay, 300, 3000, 100),
            (relay, 301, 4000, 100),
        ] {
            looks.push(felt.look(seen(way, ms, packets, lost), true).unwrap());
            sleep(second).await;
        }
        assert_eq!(looks[..3], [BEGINS, 2.0 * BEGINS, CARRIES]);
        assert!(looks[3] <= 0.8 * CARRIES);
        assert_eq!(looks[4..6], [BEGINS, BEGINS]);
        assert_eq!(looks[6], 2.0 * BEGINS);
        // Two files of a friend look at one way: it counts once.
        assert!(felt.look(seen(relay, 300, 4000, 100), true).is_some());
        assert_eq!(felt.look(seen(relay, 300, 4000, 100), true), None);
    }

    /// A friend behind a slow relay takes nothing of the pace from the others.
    #[tokio::test(start_paused = true)]
    async fn a_slow_way_holds_up_no_other_friend() {
        let pace = Pace::new();
        let (slow, good) = (Backlog::new(), Backlog::new());
        slow.way.measured(50_000);
        let (mut one, mut other) = (OnWay::new(&slow), OnWay::new(&good));
        let (slow, good) = tokio::join!(
            sends(&mut one, &pace, 400_000, Some(1)),
            sends(&mut other, &pace, 5_000_000, Some(1)),
        );
        // It shares the line too, which holds it up now and then.
        assert!((9_500..11_000).contains(&slow), "{slow}");
        assert!((4_900..5_700).contains(&good), "{good}");
    }
}
