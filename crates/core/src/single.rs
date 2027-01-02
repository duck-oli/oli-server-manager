//! Only one of the app runs for a user's session: two of them would manage the
//! same servers, which damages worlds. A second start wakes the window of the
//! first and ends, and touches no file. Where the first has no window any more and only
//! ends, the second waits for that and takes its place.

use std::{
    io,
    sync::{Mutex, PoisonError},
    thread::JoinHandle,
    time::{Duration, Instant},
};

use windows_sys::Win32::{
    Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, WAIT_OBJECT_0},
    System::{
        RemoteDesktop::ProcessIdToSessionId,
        Threading::{
            CreateEventW, CreateMutexW, GetCurrentProcessId, INFINITE, OpenMutexW,
            SYNCHRONIZATION_SYNCHRONIZE, SetEvent, WaitForMultipleObjects,
        },
    },
    UI::WindowsAndMessaging::{ASFW_ANY, AllowSetForegroundWindow},
};

/// How long a start waits for one that is ending, which may still write to a slow disk.
const ENDING: Duration = Duration::from_secs(30);
/// Between two looks at it.
const LOOK: Duration = Duration::from_millis(20);

/// `text` as Windows wants it, with its closing zero.
fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

struct Handle(HANDLE);

// SAFETY: a handle of a mutex or an event can be used from any thread.
unsafe impl Send for Handle {}

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: the handle is this value's own and closed only here.
        unsafe {
            CloseHandle(self.0);
        }
    }
}

fn made(handle: HANDLE) -> io::Result<Handle> {
    if handle.is_null() {
        Err(io::Error::last_os_error())
    } else {
        Ok(Handle(handle))
    }
}

/// The names of the mutex and the event, which carry the user's session so that
/// two users of the PC do not meet.
fn names(app: &str, session: u32) -> (String, String) {
    (
        format!(r"Local\{app}-{session}-running"),
        format!(r"Local\{app}-{session}-wake"),
    )
}

/// The user's session, which names of things of the app that must not meet
/// those of another user carry.
pub fn session() -> u32 {
    let mut session = 0;
    // SAFETY: `session` outlives the call.
    unsafe {
        ProcessIdToSessionId(GetCurrentProcessId(), &mut session);
    }
    session
}

/// The name of a mutex that is there while the first only ends.
fn ending_name(app: &str) -> String {
    format!(r"Local\{app}-{}-ending", session())
}

pub enum Instance {
    /// Kept as long as the app runs.
    First(Guard),
    /// Another one runs and has been told to come forward.
    Second,
}

/// The name of a mutex for the installer, which can only look for one that is always
/// the same. Windows keeps the sessions of its users apart by itself here.
fn plain_name(app: &str) -> String {
    format!(r"Local\{app}-running")
}

/// Owns all handles. The thread that waits only borrows two of them, so that
/// none is closed twice, also when the thread cannot be made.
pub struct Guard {
    app: String,
    stop: Handle,
    waiting: Option<JoinHandle<()>>,
    _wake: Handle,
    mutex: Option<Handle>,
    /// Says to later starts that this one ends.
    ending: Mutex<Option<Handle>>,
    /// Tells the installer that the app runs.
    _plain: Option<Handle>,
}

/// A handle someone else owns and closes.
#[derive(Clone, Copy)]
struct Borrowed(HANDLE);

// SAFETY: a handle of an event can be used from any thread.
unsafe impl Send for Borrowed {}

impl Drop for Guard {
    fn drop(&mut self) {
        // SAFETY: the event is open.
        unsafe {
            SetEvent(self.stop.0);
        }
        // Before the handles are closed, which happens after this.
        if let Some(waiting) = self.waiting.take() {
            let _ = waiting.join();
        }
        // In this order: who sees that none is ending finds the place free.
        self.mutex.take();
        self.ending
            .get_mut()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
    }
}

impl Guard {
    /// From now on a second start waits until this is dropped and is the first then:
    /// nothing is left here that it could wake.
    pub fn ending(&self) {
        let name = wide(&ending_name(&self.app));
        // SAFETY: the name ends in a zero and outlives the call.
        let made = made(unsafe { CreateMutexW(std::ptr::null(), 0, name.as_ptr()) });
        let mut ending = self.ending.lock().unwrap_or_else(PoisonError::into_inner);
        *ending = made.ok();
    }
}

fn is_there(name: &str) -> bool {
    let name = wide(name);
    // SAFETY: the name ends in a zero and outlives the call.
    made(unsafe { OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, 0, name.as_ptr()) }).is_ok()
}

/// Whether one runs, which hears nothing of being asked.
pub fn runs(app: &str) -> bool {
    is_there(&names(app, session()).0)
}

/// `on_wake` is called, on a thread of its own, each time a second start asks
/// for the window of this one. A second start that does not `wake` only ends:
/// one that the user did not ask for brings no window forward. Waits for one that is
/// [ending](Guard::ending), and so is not for a thread that draws.
pub fn acquire(app: &str, wake: bool, on_wake: impl Fn() + Send + 'static) -> io::Result<Instance> {
    let (ending, until) = (ending_name(app), Instant::now() + ENDING);
    while is_there(&ending) && Instant::now() < until {
        std::thread::sleep(LOOK);
    }
    let (mutex_name, event_name) = names(app, session());
    let (mutex_name, event_name) = (wide(&mutex_name), wide(&event_name));
    // The event first: whoever finds the mutex finds it too.
    // SAFETY: the names end in a zero and outlive the calls.
    let woken = made(unsafe { CreateEventW(std::ptr::null(), 0, 0, event_name.as_ptr()) })?;
    // SAFETY: as above.
    let mutex = unsafe { CreateMutexW(std::ptr::null(), 0, mutex_name.as_ptr()) };
    // SAFETY: nothing comes between the call above and this one.
    let existed = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
    let mutex = made(mutex)?;
    if existed {
        if wake {
            // SAFETY: the event is open. This process was just started by the
            // user, so it may let the first one take the foreground.
            unsafe {
                AllowSetForegroundWindow(ASFW_ANY);
                SetEvent(woken.0);
            }
        }
        return Ok(Instance::Second);
    }
    let plain = wide(&plain_name(app));
    // SAFETY: as above. Without it the installer finds the exe in use, no more.
    let plain = made(unsafe { CreateMutexW(std::ptr::null(), 0, plain.as_ptr()) }).ok();
    // SAFETY: an event without a name that stays set once set.
    let stop = made(unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) })?;
    let (woken_by, stopped_by) = (Borrowed(woken.0), Borrowed(stop.0));
    let waiting = std::thread::Builder::new()
        .name("second starts".to_string())
        .spawn(move || {
            // Whole, so that the closure takes them as what may be sent.
            let (woken_by, stopped_by) = (woken_by, stopped_by);
            let handles = [woken_by.0, stopped_by.0];
            loop {
                // SAFETY: `Guard` closes them only after it has waited for this
                // thread to end.
                let woken = unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, INFINITE) };
                if woken != WAIT_OBJECT_0 {
                    break;
                }
                on_wake();
            }
        })?;
    Ok(Instance::First(Guard {
        app: app.to_string(),
        stop,
        waiting: Some(waiting),
        _wake: woken,
        mutex: Some(mutex),
        ending: Mutex::new(None),
        _plain: plain,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{sync::mpsc, time::Duration};

    fn installer_sees(app: &str) -> bool {
        let name = wide(&plain_name(app));
        // SAFETY: the name ends in a zero and outlives the call.
        made(unsafe { OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, 0, name.as_ptr()) }).is_ok()
    }

    #[test]
    fn a_second_start_only_wakes_the_first() {
        let app = format!("mcsm-test-{}", std::process::id());
        let (woke, waked) = mpsc::channel();
        let first = acquire(&app, true, move || woke.send(()).unwrap()).unwrap();
        assert!(matches!(first, Instance::First(_)));
        assert!(runs(&app) && installer_sees(&app));
        assert!(waked.try_recv().is_err());

        // One that Windows started for the notification area brings no window.
        let quiet = acquire(&app, false, || panic!("a second one waits for no one")).unwrap();
        assert!(matches!(quiet, Instance::Second));
        assert!(waked.recv_timeout(Duration::from_millis(300)).is_err());

        let second = acquire(&app, true, || panic!("a second one waits for no one")).unwrap();
        assert!(matches!(second, Instance::Second));
        waked.recv_timeout(Duration::from_secs(10)).unwrap();

        drop(first);
        assert!(!runs(&app) && !installer_sees(&app));
        // The next start is the first again.
        let next = acquire(&app, false, || ()).unwrap();
        assert!(matches!(next, Instance::First(_)));
    }

    /// Its window is gone and nobody would hear that it is woken.
    #[test]
    fn a_start_while_the_first_ends_waits_and_takes_its_place() {
        let app = format!("mcsm-test-ending-{}", std::process::id());
        let first = acquire(&app, true, || panic!("one that ends is not woken")).unwrap();
        let Instance::First(first) = first else {
            panic!("there is another");
        };
        first.ending();
        let (came, comes) = mpsc::channel();
        let name = app.clone();
        let second = std::thread::spawn(move || {
            let second = acquire(&name, true, || ()).unwrap();
            came.send(matches!(second, Instance::First(_))).unwrap();
            second
        });
        let early = comes.recv_timeout(Duration::from_millis(300));
        assert!(early.is_err(), "it did not wait");
        drop(first);
        assert!(comes.recv_timeout(Duration::from_secs(10)).unwrap());
        // That one is not ending: the next only wakes it.
        let third = acquire(&app, true, || ()).unwrap();
        assert!(matches!(third, Instance::Second));
        drop(second.join().unwrap());
        assert!(!runs(&app));
    }

    #[test]
    fn the_names_carry_the_session() {
        let (mutex, event) = names("app", 3);
        assert_eq!(mutex, r"Local\app-3-running");
        assert_eq!(event, r"Local\app-3-wake");
        assert_ne!(names("app", 1), names("app", 2));
    }
}
