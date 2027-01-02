//! Work on the disk for each of some servers, where one whose drive does not answer
//! holds up none of the others.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use tokio::{sync::mpsc, task::spawn_blocking, time::timeout};

/// How long one server may take before the next ones are gone on with beside it.
const SLOW: Duration = Duration::from_secs(1);

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What was read of each server, by its id.
pub(crate) struct Each<T> {
    last: Mutex<HashMap<String, T>>,
    /// Those that are being read. Nobody else reads them meanwhile, so that one that
    /// hangs has one thread, however often it is asked for.
    reading: Mutex<HashSet<String>>,
    /// One round after the other: what is asked for now is read now, and is not what a
    /// round that began before has found.
    turn: tokio::sync::Mutex<()>,
}

impl<T> Default for Each<T> {
    fn default() -> Each<T> {
        Each {
            last: Mutex::default(),
            reading: Mutex::default(),
            turn: Default::default(),
        }
    }
}

pub(crate) struct Read<T> {
    /// What was read, in the order that was asked for. `None` for one that was never read
    /// yet, or whose reading broke off.
    pub each: Vec<(String, Option<T>)>,
    /// One of them has not come back yet: what is here of it is from before, if anything.
    pub late: bool,
}

impl<T: Clone + Send + 'static> Each<T> {
    /// Whether this one is being read and has not come back yet.
    pub fn hangs(&self, id: &str) -> bool {
        locked(&self.reading).contains(id)
    }

    /// Reads all of `ids`, one after the other on one thread as long as none of them is
    /// slow. Of one that does not come back it gives what was read last, and calls
    /// `late` once it does come back.
    pub async fn read(
        self: &Arc<Self>,
        ids: Vec<String>,
        read: impl Fn(&str) -> T + Send + Sync + 'static,
        late: impl Fn() + Send + Sync + 'static,
    ) -> Read<T> {
        let _turn = self.turn.lock().await;
        let round = Arc::new(Round {
            each: self.clone(),
            left: Mutex::new(ids.iter().cloned().collect()),
            over: Mutex::new(false),
            read,
            late,
        });
        let (tell, mut told) = mpsc::unbounded_channel();
        // Each thread that hangs is left behind, and the last one drops its end.
        let mut tell = Some(tell);
        while let Some(tells) = tell.take() {
            let (on, again) = (round.clone(), tells.clone());
            spawn_blocking(move || on.go(&tells));
            loop {
                match timeout(SLOW, told.recv()).await {
                    Ok(Some(Told::One)) => {}
                    Ok(_) => break,
                    Err(_) => {
                        if !locked(&round.left).is_empty() {
                            tell = Some(again);
                        }
                        break;
                    }
                }
            }
        }
        // From here on one that comes back says so itself.
        *locked(&round.over) = true;
        let mut last = locked(&self.last);
        last.retain(|id, _| ids.contains(id));
        // Under this lock: one that has come back by now is here as it was read.
        let late = {
            let reading = locked(&self.reading);
            ids.iter().any(|id| reading.contains(id))
        };
        let each = ids.into_iter().map(|id| {
            let read = last.get(&id).cloned();
            (id, read)
        });
        let each = each.collect();
        Read { each, late }
    }
}

enum Told {
    One,
    /// There is nothing left.
    All,
}

struct Round<T, R, L> {
    each: Arc<Each<T>>,
    left: Mutex<VecDeque<String>>,
    over: Mutex<bool>,
    read: R,
    late: L,
}

impl<T, R: Fn(&str) -> T, L: Fn()> Round<T, R, L> {
    fn go(&self, tells: &mpsc::UnboundedSender<Told>) {
        loop {
            let next = locked(&self.left).pop_front();
            let Some(id) = next else {
                break;
            };
            if !locked(&self.each.reading).insert(id.clone()) {
                continue;
            }
            let reading = Reading {
                each: &self.each,
                id: &id,
            };
            let read = (self.read)(&id);
            let over = {
                // Before it is said whether it came in time.
                let over = locked(&self.over);
                locked(&self.each.last).insert(id.clone(), read);
                drop(reading);
                *over
            };
            if over {
                (self.late)();
            }
            let _ = tells.send(Told::One);
        }
        let _ = tells.send(Told::All);
    }
}

/// Given back also where the reading panics.
struct Reading<'a, T> {
    each: &'a Each<T>,
    id: &'a str,
}

impl<T> Drop for Reading<'_, T> {
    fn drop(&mut self) {
        locked(&self.each.reading).remove(self.id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        sync::atomic::{AtomicUsize, Ordering},
        time::Instant,
    };

    fn ids(of: &[&str]) -> Vec<String> {
        of.iter().map(|id| id.to_string()).collect()
    }

    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn one_that_hangs_holds_up_none_and_comes_later() {
        let each = Arc::new(Each::default());
        let gate = Arc::new(Mutex::new(()));
        let (reads, lates) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        let look = || {
            let (gate, reads, lates) = (gate.clone(), reads.clone(), lates.clone());
            let read = move |id: &str| {
                if id == "b" {
                    drop(gate.lock());
                }
                reads.fetch_add(1, Ordering::SeqCst) + 1
            };
            let late = move || {
                lates.fetch_add(1, Ordering::SeqCst);
            };
            each.read(ids(&["a", "b", "c", "d"]), read, late)
        };
        let of = |read: &Read<usize>| -> Vec<Option<usize>> {
            read.each.iter().map(|(_, read)| *read).collect()
        };
        let held = gate.lock().unwrap();
        let first = look().await;
        assert_eq!(of(&first), [Some(1), None, Some(2), Some(3)]);
        assert!(each.hangs("b") && first.late);
        // It is not waited for again, and has no second thread.
        let began = Instant::now();
        let second = look().await;
        assert!(began.elapsed() < SLOW, "{:?}", began.elapsed());
        assert_eq!(of(&second), [Some(4), None, Some(5), Some(6)]);
        assert_eq!(lates.load(Ordering::SeqCst), 0);

        drop(held);
        while lates.load(Ordering::SeqCst) == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(!each.hangs("b"));
        let third = look().await;
        assert_eq!(of(&third), [Some(8), Some(9), Some(10), Some(11)]);
        assert_eq!(lates.load(Ordering::SeqCst), 1);
        assert!(!third.late);

        // What was read last holds while it hangs once more.
        let _held = gate.lock().unwrap();
        let fourth = look().await;
        assert_eq!(of(&fourth)[1], Some(9));
        assert!(fourth.late, "it is from before");
        drop(_held);
    }

    /// As where a name was saved while the list was being read.
    #[tokio::test]
    async fn what_is_asked_for_is_read_after_that() {
        let each = Arc::new(Each::default());
        let now = Arc::new(AtomicUsize::new(1));
        let look = || {
            let now = now.clone();
            let read = move |_: &str| {
                let read = now.load(Ordering::SeqCst);
                std::thread::sleep(Duration::from_millis(200));
                read
            };
            each.read(ids(&["a"]), read, || {})
        };
        let later = async {
            tokio::time::sleep(Duration::from_millis(50)).await;
            now.store(2, Ordering::SeqCst);
            look().await
        };
        let (_, later) = tokio::join!(look(), later);
        assert_eq!(later.each[0].1, Some(2));
    }

    #[tokio::test]
    async fn one_that_breaks_off_is_read_again() {
        let each = Arc::new(Each::default());
        let breaks = Arc::new(AtomicUsize::new(1));
        for expected in [[Some(0), None, None], [Some(0), Some(0), Some(0)]] {
            let breaks = breaks.clone();
            let read = move |id: &str| {
                let first = id == "b" && breaks.fetch_sub(1, Ordering::SeqCst) == 1;
                assert!(!first, "as it should here");
                0
            };
            let read = each.read(ids(&["a", "b", "c"]), read, || {}).await;
            let of: Vec<Option<usize>> = read.each.iter().map(|(_, read)| *read).collect();
            assert!(of[0] == expected[0] && of[1] == expected[1], "{of:?}");
            assert!(!each.hangs("b"));
        }
    }
}
