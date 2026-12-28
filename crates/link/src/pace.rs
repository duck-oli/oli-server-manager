//! How fast files are sent while somebody plays.
//!
//! To let the game go first within the connection is not enough: a file fills the
//! queue of the line, where all wait alike. In the trial a voice came 100 ms late
//! instead of 16, and 17 with the files held below what the line carries.

use std::{sync::Mutex, time::Duration};

use tokio::{
    sync::Notify,
    time::{Instant, timeout},
};

/// Until the line has been measured.
const FIRST: f64 = 1_000_000.0;
/// Where the measure gave nothing.
const LEAST: f64 = 50_000.0;
/// So much time may be made up for: a wait takes up to a thousandth of a second longer
/// than it was to.
const SLACK: f64 = 0.005;
/// Of the bytes on their way when a game begins, no more than what takes this many
/// seconds is waited for. With friends who do not read, the rest may not go at all.
const MOST_BEFORE: f64 = 2.0;
/// The shortest wait: a clock does not tell less apart, and one that does not move on
/// would be looked at for ever.
const TICK: f64 = 0.001;
/// The longest wait before the clock is looked at again.
const LOOK: f64 = 3600.0;

/// One for all friends, as they share the line.
pub(crate) struct Pace {
    line: Mutex<Line>,
    /// In the order they came. Who waits for a turn has taken nothing yet, and so
    /// leaves nothing behind.
    turn: tokio::sync::Mutex<()>,
    changed: Notify,
}

struct Line {
    /// Bytes in a second.
    rate: f64,
    /// The bytes that were let through and have not passed, at `at`.
    owed: f64,
    at: Instant,
}

impl Line {
    fn look(&mut self) {
        let now = Instant::now();
        let passed = (now - self.at).as_secs_f64() * self.rate;
        self.owed = (self.owed - passed).max(-SLACK * self.rate);
        self.at = now;
    }

    /// How long until nothing is owed.
    fn wait(&self) -> Duration {
        Duration::from_secs_f64((self.owed / self.rate).clamp(TICK, LOOK))
    }
}

impl Pace {
    pub fn new() -> Pace {
        Pace {
            line: Mutex::new(Line {
                rate: FIRST,
                owed: 0.0,
                at: Instant::now(),
            }),
            turn: tokio::sync::Mutex::new(()),
            changed: Notify::new(),
        }
    }

    /// Four fifths of what the line was measured to carry, in bytes in a second. With
    /// 0 it is not known.
    pub fn measured(&self, line: u64) {
        let mut now = self.line.lock().unwrap();
        now.look();
        now.rate = match line {
            0 => LEAST,
            line => line as f64 * 0.8,
        };
        drop(now);
        self.changed.notify_one();
    }

    /// Somebody begins to play, while so many bytes of files are on their way. They
    /// went without a pace, so the next wait until they have passed.
    pub fn begun(&self, on_way: usize) {
        let mut line = self.line.lock().unwrap();
        line.look();
        let before = (on_way as f64).min(MOST_BEFORE * line.rate);
        line.owed = line.owed.max(before);
    }

    /// Waits for the turn of so many bytes, behind all that asked before.
    pub async fn take(&self, bytes: usize) -> Grant<'_> {
        let _turn = self.turn.lock().await;
        loop {
            let wait = {
                let mut line = self.line.lock().unwrap();
                line.look();
                if line.owed <= 0.0 {
                    line.owed += bytes as f64;
                    return Grant {
                        pace: self,
                        bytes: bytes as f64,
                    };
                }
                line.wait()
            };
            // Sooner if the line turns out to be another. A change since the look
            // above is not missed.
            timeout(wait, self.changed.notified()).await.ok();
        }
    }
}

/// The turn of some bytes, given back unless they are `sent`.
pub(crate) struct Grant<'a> {
    pace: &'a Pace,
    bytes: f64,
}

impl Grant<'_> {
    pub fn sent(mut self) {
        self.bytes = 0.0;
    }
}

impl Drop for Grant<'_> {
    fn drop(&mut self) {
        if self.bytes > 0.0 {
            self.pace.line.lock().unwrap().owed -= self.bytes;
            self.pace.changed.notify_one();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    const PIECE: usize = 16 << 10;

    /// Three friends take a file at once. The clock is the test's: it goes on when
    /// all wait.
    async fn three_take(pace: &Arc<Pace>, pieces: usize) -> f64 {
        let began = Instant::now();
        let friends: Vec<_> = (0..3)
            .map(|_| {
                let pace = pace.clone();
                tokio::spawn(async move {
                    for _ in 0..pieces {
                        pace.take(PIECE).await.sent();
                    }
                })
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
        pace.measured(u64::MAX);
        pace.take(PIECE).await.sent();
    }

    #[tokio::test(start_paused = true)]
    async fn only_what_is_sent_takes_time() {
        let pace = Arc::new(Pace::new());
        pace.measured(5);
        let wait = async |pace: &Pace| {
            let began = Instant::now();
            tokio::time::timeout(Duration::from_secs(1000), pace.take(1))
                .await
                .unwrap()
                .sent();
            began.elapsed()
        };
        // Those who wait and go take nothing with them.
        pace.take(4).await.sent();
        for _ in 0..50 {
            let gone = tokio::time::timeout(Duration::from_millis(1), pace.take(PIECE));
            assert!(gone.await.is_err());
        }
        let waited = wait(&pace).await;
        assert!(waited < Duration::from_millis(1010), "{waited:?}");
        // Nor do those whose turn came, and who did not send.
        tokio::time::advance(Duration::from_secs(1)).await;
        drop(pace.take(PIECE).await);
        assert!(wait(&pace).await < Duration::from_millis(10));
        // A better measure counts at once for one who waits.
        pace.take(PIECE).await.sent();
        let (waited, ()) = tokio::join!(wait(&pace), async {
            tokio::time::sleep(Duration::from_secs(1)).await;
            pace.measured(5_000_000);
        });
        assert!(waited < Duration::from_millis(1100), "{waited:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn what_is_on_its_way_when_a_game_begins_goes_first() {
        let pace = Pace::new();
        pace.begun(500_000);
        let began = Instant::now();
        pace.take(PIECE).await.sent();
        let waited = began.elapsed();
        assert!((490..510).contains(&waited.as_millis()), "{waited:?}");
        // Of friends who do not read it may be much, which does not go at all.
        tokio::time::advance(Duration::from_secs(1)).await;
        pace.begun(1 << 30);
        let began = Instant::now();
        pace.take(PIECE).await.sent();
        assert!(began.elapsed() < Duration::from_millis(2100));
    }

    #[test]
    fn a_wait_is_never_nothing_and_never_without_end() {
        let wait = |owed, rate| {
            let at = Instant::now();
            Line { rate, owed, at }.wait()
        };
        // What is left of a byte by the rounding: without a wait it would be asked
        // again and again.
        assert_eq!(wait(1e-10, 1e6), Duration::from_millis(1));
        assert_eq!(wait(1e6, 1e6), Duration::from_secs(1));
        assert_eq!(wait(1e9, 0.8), Duration::from_secs(3600));
    }

    #[tokio::test(start_paused = true)]
    async fn a_pause_is_not_made_up_for() {
        let pace = Arc::new(Pace::new());
        tokio::time::advance(Duration::from_secs(60)).await;
        let rate = three_take(&pace, 1000).await;
        assert!(rate < 1_010_000.0, "{rate}");
    }
}
