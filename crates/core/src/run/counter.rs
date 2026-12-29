//! Counting how large the folders of servers are: in one thread for all, one after
//! the other, while everything else goes first.

use std::collections::VecDeque;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};

use windows_sys::Win32::System::Threading::{
    GetCurrentThread, SetThreadPriority, THREAD_MODE_BACKGROUND_BEGIN, THREAD_MODE_BACKGROUND_END,
    THREAD_PRIORITY,
};

use super::Step;
use super::meter::spawn;
use super::slot::{Shared, Slot};
use crate::config;
use crate::metrics::measure;

/// Lets the folder of a server be counted soon, with all that is in it by now.
pub(super) fn count(slot: &Arc<Slot>) {
    slot.meter.count_begins();
    slot.shared.counter.add(slot, false);
}

/// `count` for who looks at the room of the server. If they have gone when its
/// turn comes, it is not counted, and its size is as old as it was.
pub(super) fn count_for_look(slot: &Arc<Slot>) {
    slot.meter.count_begins();
    slot.shared.counter.add(slot, true);
}

/// The folders that are to be counted.
#[derive(Default)]
pub(super) struct Counter {
    queue: Mutex<Queue>,
    added: Condvar,
}

#[derive(Default)]
struct Queue {
    /// One that is being counted is not among them any more, so that it can be
    /// added again. And whether it is only for who looks at it.
    waiting: VecDeque<(Arc<Slot>, bool)>,
    has_thread: bool,
}

impl Counter {
    fn add(&self, slot: &Arc<Slot>, for_look: bool) {
        let mut queue = self.lock();
        let shared = &slot.shared;
        if shared.over.load(Ordering::SeqCst) {
            return;
        }
        let mut waiting = queue.waiting.iter_mut();
        if let Some((_, only_for_look)) = waiting.find(|(other, _)| Arc::ptr_eq(other, slot)) {
            // Once it is asked for on purpose it is counted whoever looks.
            *only_for_look &= for_look;
            return;
        }
        if !queue.has_thread {
            let shared = shared.clone();
            queue.has_thread = spawn("count folders".to_string(), move || keep_counting(&shared));
        }
        if queue.has_thread {
            queue.waiting.push_back((slot.clone(), for_look));
            self.added.notify_one();
        }
    }

    /// Ends the thread, once `over` says so.
    pub(super) fn close(&self) {
        // The queue would keep the servers, and they the queue.
        let waiting = std::mem::take(&mut self.lock().waiting);
        self.added.notify_all();
        drop(waiting);
    }

    /// The next one, once there is one. `None` when it is over.
    fn next(&self, shared: &Shared) -> Option<(Arc<Slot>, bool)> {
        let mut queue = self.lock();
        loop {
            if shared.over.load(Ordering::SeqCst) {
                return None;
            }
            if let Some(slot) = queue.waiting.pop_front() {
                return Some(slot);
            }
            let added = self.added.wait(queue);
            queue = added.unwrap_or_else(PoisonError::into_inner);
        }
    }

    fn lock(&self) -> MutexGuard<'_, Queue> {
        self.queue.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

fn keep_counting(shared: &Arc<Shared>) {
    while let Some((slot, for_look)) = shared.counter.next(shared) {
        if for_look && shared.shows_room(&slot.id).is_none() {
            slot.meter.size_is_old();
            continue;
        }
        (shared.on_step)(Step::Counting);
        let Some((dir, world)) = slot.meter.place().or_else(|| {
            let dir = shared.store.dir(&slot.id)?;
            let world = config::world(&dir).unwrap_or_default();
            Some((dir, world))
        }) else {
            continue;
        };
        let stop = || shared.over.load(Ordering::SeqCst);
        let counted = in_background(|| measure(&dir, &world, &stop));
        if let Some(folder) = counted {
            slot.meter.counted(folder);
        }
    }
}

/// Does something while all others go first, also to the disk. Nothing in it may
/// hold what someone else waits for.
fn in_background<T>(work: impl FnOnce() -> T) -> T {
    /// Goes back to normal, also after a panic.
    struct Normal;
    impl Drop for Normal {
        fn drop(&mut self) {
            set_mode(THREAD_MODE_BACKGROUND_END);
        }
    }
    fn set_mode(mode: THREAD_PRIORITY) {
        // SAFETY: the handle stands for this thread. If it fails, the work is just
        // done as usual.
        unsafe { SetThreadPriority(GetCurrentThread(), mode) };
    }
    set_mode(THREAD_MODE_BACKGROUND_BEGIN);
    let _normal = Normal;
    work()
}

#[cfg(test)]
mod tests {
    use windows_sys::Win32::Foundation::{
        ERROR_THREAD_MODE_ALREADY_BACKGROUND, ERROR_THREAD_MODE_NOT_BACKGROUND, GetLastError,
    };

    use super::*;

    /// Why Windows refuses to change the mode of this thread to this one.
    fn refusal(mode: THREAD_PRIORITY) -> u32 {
        // SAFETY: the handle stands for this thread.
        unsafe {
            match SetThreadPriority(GetCurrentThread(), mode) {
                0 => GetLastError(),
                _ => 0,
            }
        }
    }

    /// Windows itself is asked: the numbers of the priorities are the same if the
    /// whole process has a low one.
    #[test]
    fn counting_lets_others_go_first() {
        let end = THREAD_MODE_BACKGROUND_END;
        assert_eq!(refusal(end), ERROR_THREAD_MODE_NOT_BACKGROUND);
        let inside = in_background(|| refusal(THREAD_MODE_BACKGROUND_BEGIN));
        assert_eq!(inside, ERROR_THREAD_MODE_ALREADY_BACKGROUND);
        assert_eq!(refusal(end), ERROR_THREAD_MODE_NOT_BACKGROUND);
    }
}
