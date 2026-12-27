//! The one stop of all servers for the end of a session. It begins when Windows
//! asks whether the session may end, and whatever hears of the end afterwards
//! waits for that same stop.

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    time::Duration,
};

use gpui_kit::block_on;

use crate::backend::{Backend, Fut};

pub struct SessionStop {
    backend: Rc<dyn Backend>,
    limit: Duration,
    begun: Cell<bool>,
    /// The stop that began, until it has been waited for.
    stopping: RefCell<Option<Fut<()>>>,
    then: Box<dyn Fn()>,
}

impl SessionStop {
    /// `limit` counts from [`SessionStop::begin`].
    pub fn new(backend: Rc<dyn Backend>, limit: Duration) -> SessionStop {
        SessionStop {
            backend,
            limit,
            begun: Cell::new(false),
            stopping: RefCell::new(None),
            then: Box::new(|| {}),
        }
    }

    /// Does `then` after each wait, before Windows may end the process.
    pub fn then(mut self, then: impl Fn() + 'static) -> SessionStop {
        self.then = Box::new(then);
        self
    }

    /// Tells all servers to stop, once. Returns at once.
    pub fn begin(&self) {
        if !self.begun.replace(true) {
            *self.stopping.borrow_mut() = Some(self.backend.stop_all(self.limit));
        }
    }

    /// Holds the calling thread until the stop that began is done, or its limit
    /// is over. Waiting a second time is no wait at all.
    pub fn wait(&self) {
        self.begin();
        let stopping = self.stopping.borrow_mut().take();
        if let Some(stopping) = stopping {
            block_on(stopping);
        }
        (self.then)();
    }

    /// Windows called the end off. The next one asks again, and the servers
    /// that were told to stop are backed up as they would have been otherwise.
    pub fn cancel(&self) {
        if self.begun.replace(false) {
            self.backend.session_goes_on();
        }
        self.stopping.borrow_mut().take();
    }

    /// The app is about to end. `live`: servers still run.
    pub fn before_exit(&self, live: bool) {
        if self.begun.get() || live {
            self.wait();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;
    use crate::demo::{Call, DemoBackend};

    fn session() -> (Rc<DemoBackend>, SessionStop) {
        let backend = Rc::new(DemoBackend::new());
        let session = SessionStop::new(backend.clone(), Duration::from_secs(1));
        (backend, session)
    }

    fn stops(backend: &DemoBackend) -> usize {
        let calls = backend.calls();
        calls.iter().filter(|call| **call == Call::StopAll).count()
    }

    #[test]
    fn every_handler_of_the_end_waits_for_the_same_stop() {
        let (backend, session) = session();
        let done = Rc::new(Cell::new(0));
        let count = done.clone();
        let session = session.then(move || count.set(count.get() + 1));
        session.begin();
        assert_eq!(stops(&backend), 1, "it begins with the question");
        session.begin();
        session.wait();
        // GPUI's observer.
        session.before_exit(true);
        session.wait();
        assert_eq!(stops(&backend), 1);
        assert!(done.get() >= 1, "what is to be done after waiting is done");

        // Windows called it off, and asks again later.
        session.cancel();
        session.cancel();
        let calls = backend.calls();
        let went_on = calls.iter().filter(|call| **call == Call::SessionGoesOn);
        assert_eq!(went_on.count(), 1, "what the stop left out is made up for");
        session.begin();
        assert_eq!(stops(&backend), 2);
    }

    #[test]
    fn an_end_without_a_question_of_windows_stops_what_runs() {
        let (backend, session) = session();
        session.before_exit(false);
        assert_eq!(stops(&backend), 0);
        session.before_exit(true);
        assert_eq!(stops(&backend), 1);
    }
}
