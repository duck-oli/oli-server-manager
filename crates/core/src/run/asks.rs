//! Where the servers that run are asked who is there: one runtime for all servers,
//! made when the first is asked, which stays. Each question is a task of it, which
//! keeps no thread while it waits for its answer: however many servers do not
//! answer, the others are asked on time, and no thread is started for a question. Whose
//! an answer is, is asked of Windows in one of the threads the runtime has for that.
//!
//! Nothing that can hang is done here. A drive is asked in a thread of its own.

use std::future::Future;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use tokio::runtime::{Builder, Handle, Runtime};

#[derive(Default)]
pub(super) struct Asks {
    runtime: Mutex<Option<Runtime>>,
    /// How many threads it has started so far.
    threads: Arc<AtomicUsize>,
}

impl Asks {
    /// Has `asked` done beside all else that is asked. `false` if that cannot be.
    pub(super) fn ask(&self, asked: impl Future<Output = ()> + Send + 'static) -> bool {
        let Some(runtime) = self.handle() else {
            return false;
        };
        drop(runtime.spawn(asked));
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
    /// Whoever lets go of it last can be one of its own tasks, or someone who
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
    use std::time::Duration;

    use super::*;

    const PATIENCE: Duration = Duration::from_secs(30);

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
            assert!(asks.ask(async move { tell.send(n).unwrap() }));
            assert_eq!(told.recv_timeout(PATIENCE), Ok(n));
            let waited = asks.wait_for(async {
                tokio::time::sleep(Duration::from_millis(1)).await;
                n
            });
            assert_eq!(waited, Some(n));
        }
        assert_eq!(asks.threads.load(Ordering::SeqCst), 1);
    }

    /// More of them than any number of threads there could be.
    #[test]
    fn those_that_wait_for_an_answer_hold_up_no_other() {
        let asks = Asks::default();
        for _ in 0..100 {
            assert!(asks.ask(std::future::pending()));
        }
        let (tell, told) = mpsc::channel();
        assert!(asks.ask(async move { tell.send(()).unwrap() }));
        told.recv_timeout(PATIENCE).unwrap();
        assert_eq!(asks.threads.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn it_can_be_let_go_of_where_nothing_may_wait() {
        let asks = Asks::default();
        assert!(asks.ask(async {}));
        drop(asks);
    }

    /// As when the last thing a server that is gone was asked ends after all else.
    #[test]
    fn the_last_question_can_be_the_one_that_lets_go_of_it() {
        let asks = Arc::new(Asks::default());
        let (held, last) = (asks.clone(), Arc::downgrade(&asks));
        let (go, wait) = tokio::sync::oneshot::channel::<()>();
        let (tell, told) = mpsc::channel();
        assert!(asks.ask(async move {
            let _ = wait.await;
            drop(held);
            tell.send(()).unwrap();
        }));
        drop(asks);
        go.send(()).unwrap();
        told.recv_timeout(PATIENCE).unwrap();
        assert!(last.upgrade().is_none());
    }
}
