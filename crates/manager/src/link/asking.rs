//! Questions that are asked one at a time: who comes while one is being asked
//! waits, and shares the answer of the next, which begins after they came.

use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

use tokio::runtime::Handle;

/// An answer, and how many had come when its question began.
type Answered<T> = Option<(u64, Arc<T>)>;

pub(super) struct Asking<T> {
    /// The last one; who holds it is asking.
    last: Arc<tokio::sync::Mutex<Answered<T>>>,
    came: AtomicU64,
}

impl<T> Default for Asking<T> {
    fn default() -> Asking<T> {
        Asking {
            last: Default::default(),
            came: AtomicU64::new(0),
        }
    }
}

impl<T: Send + Sync + 'static> Asking<T> {
    /// The answer to a question that began after this was called. `None` if it
    /// broke off. `question` may wait: it runs where a thread may.
    pub async fn ask(
        &self,
        runtime: &Handle,
        question: impl FnOnce() -> T + Send + 'static,
    ) -> Option<Arc<T>> {
        let ticket = self.came.fetch_add(1, Ordering::SeqCst) + 1;
        // In the order they came.
        let mut last = self.last.clone().lock_owned().await;
        if let Some((began, answer)) = &*last
            && *began >= ticket
        {
            return Some(answer.clone());
        }
        let began = self.came.load(Ordering::SeqCst);
        // Holds its turn until the answer is there, also if who asked is gone.
        let asked = runtime.spawn_blocking(move || {
            let answer = Arc::new(question());
            *last = Some((began, answer.clone()));
            answer
        });
        asked.await.ok()
    }

    /// The same on a thread that may wait.
    pub fn ask_now(&self, question: impl FnOnce() -> T) -> Arc<T> {
        let mut last = self.last.blocking_lock();
        let began = self.came.load(Ordering::SeqCst);
        let answer = Arc::new(question());
        *last = Some((began, answer.clone()));
        answer
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Mutex, atomic::AtomicUsize, mpsc};
    use std::time::Duration;

    use super::*;

    #[test]
    fn who_waits_shares_the_answer_of_a_question_that_began_after_they_came() {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let asking = Arc::new(Asking::<usize>::default());
        let asked = Arc::new(AtomicUsize::new(0));
        let (go, wait) = mpsc::channel::<()>();
        let wait = Arc::new(Mutex::new(wait));
        // Each question waits for a word, and answers which one it is.
        let ask = || {
            let (asking, asked, wait) = (asking.clone(), asked.clone(), wait.clone());
            let handle = runtime.handle().clone();
            runtime.spawn(async move {
                let question = move || {
                    let number = asked.fetch_add(1, Ordering::SeqCst) + 1;
                    wait.lock().unwrap().recv().ok();
                    number
                };
                *asking.ask(&handle, question).await.unwrap()
            })
        };
        let first = ask();
        while asked.load(Ordering::SeqCst) == 0 {
            std::thread::sleep(Duration::from_millis(1));
        }
        // While it is asked: many come, and some of them leave again.
        let waiting: Vec<_> = (0..50).map(|_| ask()).collect();
        let gone: Vec<_> = (0..10).map(|_| ask()).collect();
        std::thread::sleep(Duration::from_millis(200));
        gone.iter().for_each(|one| one.abort());
        std::thread::sleep(Duration::from_millis(50));
        for _ in 0..100 {
            go.send(()).unwrap();
        }

        assert_eq!(runtime.block_on(first).unwrap(), 1);
        for one in waiting {
            assert_eq!(runtime.block_on(one).unwrap(), 2);
        }
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(asked.load(Ordering::SeqCst), 2, "nothing is left behind");
    }
}
