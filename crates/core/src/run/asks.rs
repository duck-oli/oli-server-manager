//! Where the servers that run are asked who is there, and a drive for its room:
//! one runtime for all servers, made when the first is asked, which stays. Its
//! threads take one question after the other, so none is started for each.

use std::future::Future;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use tokio::runtime::{Builder, Handle, Runtime};

/// How long a thread that has nothing to ask stays for the next question. Longer
/// than the time between two looks, so that it is there for the next.
const KEPT: Duration = Duration::from_secs(60);
/// How many can be asked at once. One that does not answer, or a drive that hangs,
/// keeps one of them, and the others go on.
const AT_ONCE: usize = 16;

#[derive(Default)]
pub(super) struct Asks {
    runtime: Mutex<Option<Runtime>>,
    /// How many threads it has started so far.
    threads: Arc<AtomicUsize>,
}

impl Asks {
    /// Does `work`, which may wait, on a thread that is not the caller's. `false`
    /// if that cannot be.
    pub(super) fn ask(&self, work: impl FnOnce() + Send + 'static) -> bool {
        let Some(runtime) = self.handle() else {
            return false;
        };
        drop(runtime.spawn_blocking(work));
        true
    }

    /// Waits for `asked` in this thread. `None` if nothing can be asked.
    pub(super) fn wait_for<T>(&self, asked: impl Future<Output = T>) -> Option<T> {
        Some(self.handle()?.block_on(asked))
    }

    fn handle(&self) -> Option<Handle> {
        let mut runtime = self.runtime.lock().unwrap_or_else(PoisonError::into_inner);
        if runtime.is_none() {
            let threads = self.threads.clone();
            let built = Builder::new_multi_thread()
                .worker_threads(1)
                .max_blocking_threads(AT_ONCE)
                .thread_keep_alive(KEPT)
                .thread_name("ask servers")
                .on_thread_start(move || {
                    threads.fetch_add(1, Ordering::SeqCst);
                })
                .enable_all()
                .build();
            if let Err(error) = &built {
                tracing::warn!(kind = %error.kind(), "cannot start what asks the servers");
            }
            *runtime = built.ok();
        }
        runtime.as_ref().map(|runtime| runtime.handle().clone())
    }
}

impl Drop for Asks {
    /// Whoever lets go of it last can be one of its own threads, or someone who
    /// may not wait: nothing is waited for.
    fn drop(&mut self) {
        let runtime = self.runtime.get_mut();
        let runtime = runtime.unwrap_or_else(PoisonError::into_inner);
        if let Some(runtime) = runtime.take() {
            runtime.shutdown_background();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use super::*;

    #[test]
    fn many_questions_start_no_thread_each() {
        let asks = Asks::default();
        assert_eq!(
            asks.threads.load(Ordering::SeqCst),
            0,
            "none before the first"
        );
        let (tell, told) = mpsc::channel();
        for n in 0..200 {
            let tell = tell.clone();
            assert!(asks.ask(move || tell.send(n).unwrap()));
            // One after the other, as a server is asked.
            assert_eq!(told.recv_timeout(Duration::from_secs(30)), Ok(n));
            let waited = asks.wait_for(async {
                tokio::time::sleep(Duration::from_millis(1)).await;
                n
            });
            assert_eq!(waited, Some(n));
        }
        // The one that keeps the time, and one or two that ask.
        let threads = asks.threads.load(Ordering::SeqCst);
        assert!((2..=3).contains(&threads), "{threads}");
    }

    #[test]
    fn one_that_hangs_holds_up_no_other() {
        let asks = Asks::default();
        let (hold, held) = mpsc::channel::<()>();
        let (tell, told) = mpsc::channel();
        assert!(asks.ask(move || {
            let _ = held.recv();
        }));
        assert!(asks.ask(move || tell.send(()).unwrap()));
        told.recv_timeout(Duration::from_secs(30)).unwrap();
        drop(hold);
    }

    #[tokio::test]
    async fn it_can_be_let_go_of_where_nothing_may_wait() {
        let asks = Asks::default();
        assert!(asks.ask(|| {}));
        drop(asks);
    }

    /// As when the last thing a server that is gone was asked ends after all else.
    #[test]
    fn the_last_question_can_be_the_one_that_lets_go_of_it() {
        let asks = Arc::new(Asks::default());
        let (held, last) = (asks.clone(), Arc::downgrade(&asks));
        let (go, wait) = mpsc::channel::<()>();
        let (tell, told) = mpsc::channel();
        assert!(asks.ask(move || {
            let _ = wait.recv();
            drop(held);
            tell.send(()).unwrap();
        }));
        drop(asks);
        go.send(()).unwrap();
        told.recv_timeout(Duration::from_secs(30)).unwrap();
        assert!(last.upgrade().is_none());
    }
}
