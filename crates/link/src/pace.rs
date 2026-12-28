//! How fast files are sent while somebody plays.
//!
//! To let the game go first within the connection is not enough: a file fills the
//! queue of the line, where all wait alike. In the trial a voice came 100 ms late
//! instead of 16, and 17 with the files held below what the line carries.

use std::{sync::Mutex, time::Duration};

use tokio::time::{Instant, sleep_until};

/// Until the line has been measured.
const FIRST: u64 = 1_000_000;
/// So that a wrong measure does not stop the files for good.
const LEAST: u64 = 50_000;

/// One for all friends, as they share the line.
pub(crate) struct Pace(Mutex<Turn>);

struct Turn {
    /// Bytes in a second.
    rate: u64,
    /// When the bytes that were let through have passed.
    free: Instant,
}

impl Pace {
    pub fn new() -> Pace {
        Pace(Mutex::new(Turn {
            rate: FIRST,
            free: Instant::now(),
        }))
    }

    /// Four fifths of what the line was measured to carry, in bytes in a second.
    pub fn measured(&self, line: u64) {
        self.0.lock().unwrap().rate = (line / 5).saturating_mul(4).max(LEAST);
    }

    /// Waits for the turn of so many bytes, behind all that asked before.
    pub async fn take(&self, bytes: usize) {
        let turn = {
            let mut turn = self.0.lock().unwrap();
            let start = turn.free.max(Instant::now());
            turn.free = start + Duration::from_secs_f64(bytes as f64 / turn.rate as f64);
            start
        };
        sleep_until(turn).await;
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
                        pace.take(PIECE).await;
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
        // Nor does it stand still, or fly, by a measure that cannot be.
        pace.measured(0);
        let rate = three_take(&pace, 100).await;
        assert!((49_000.0..52_000.0).contains(&rate), "{rate}");
        pace.measured(u64::MAX);
        pace.take(PIECE).await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_pause_is_not_made_up_for() {
        let pace = Arc::new(Pace::new());
        tokio::time::advance(Duration::from_secs(60)).await;
        let rate = three_take(&pace, 1000).await;
        assert!(rate < 1_010_000.0, "{rate}");
    }
}
