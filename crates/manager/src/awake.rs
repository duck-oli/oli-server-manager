//! Keeps the PC from going to sleep by itself while a server runs. The screen may
//! still turn off, and the user may still put the PC to sleep. Windows lets go of
//! it all when the app ends.

use std::{
    cell::{Cell, RefCell},
    io,
    os::windows::io::{AsRawHandle as _, FromRawHandle as _, OwnedHandle},
};

use windows_sys::Win32::{
    Foundation::{HANDLE, INVALID_HANDLE_VALUE},
    System::{
        Power::{
            PowerClearRequest, PowerCreateRequest, PowerRequestSystemRequired, PowerSetRequest,
        },
        Threading::{POWER_REQUEST_CONTEXT_SIMPLE_STRING, REASON_CONTEXT, REASON_CONTEXT_0},
    },
};

use crate::win::wide;

/// Why, as Windows shows it to who asks what keeps the PC awake.
const WHY: &str = "Minecraft 서버가 켜져 있습니다";
/// `POWER_REQUEST_CONTEXT_VERSION`, which `windows-sys` has among much else.
const VERSION: u32 = 0;

/// What Windows is asked for. The tests have their own.
trait Power {
    /// Keeps the PC from sleeping until [`Power::release`].
    fn hold(&self) -> io::Result<()>;
    fn release(&self) -> io::Result<()>;
    /// Ends the request whatever it was asked for: the next hold makes another.
    fn close(&self);
}

/// The request of Windows, made when it is first needed and closed with this. It
/// keeps the system awake and leaves the screen alone.
#[derive(Default)]
struct Request(RefCell<Option<OwnedHandle>>);

impl Request {
    fn handle(&self) -> io::Result<HANDLE> {
        if let Some(made) = self.0.borrow().as_ref() {
            return Ok(made.as_raw_handle());
        }
        let mut why = wide(WHY);
        let context = REASON_CONTEXT {
            Version: VERSION,
            Flags: POWER_REQUEST_CONTEXT_SIMPLE_STRING,
            Reason: REASON_CONTEXT_0 {
                SimpleReasonString: why.as_mut_ptr(),
            },
        };
        // SAFETY: `context` and the text it points to outlive the call, which
        // keeps a copy.
        let made = unsafe { PowerCreateRequest(&context) };
        if made == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: a handle that was just made and is this value's own.
        let made = unsafe { OwnedHandle::from_raw_handle(made) };
        Ok(self.0.borrow_mut().insert(made).as_raw_handle())
    }
}

/// What a call that says no left behind.
fn done(said: i32) -> io::Result<()> {
    if said == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

impl Power for Request {
    fn hold(&self) -> io::Result<()> {
        let request = self.handle()?;
        // SAFETY: the request is open as long as this value is.
        done(unsafe { PowerSetRequest(request, PowerRequestSystemRequired) })
    }

    fn release(&self) -> io::Result<()> {
        let request = self.handle()?;
        // SAFETY: the request is open as long as this value is.
        done(unsafe { PowerClearRequest(request, PowerRequestSystemRequired) })
    }

    fn close(&self) {
        // Windows ends what was asked with the handle.
        self.0.take();
    }
}

pub struct Awake {
    power: Box<dyn Power>,
    /// Whether Windows holds the PC awake for the app.
    held: Cell<bool>,
}

impl Awake {
    pub fn new() -> Awake {
        Awake::over(Box::new(Request::default()))
    }

    fn over(power: Box<dyn Power>) -> Awake {
        Awake {
            power,
            held: Cell::new(false),
        }
    }

    /// Keeps the PC awake, or lets it sleep again. What Windows refuses is in
    /// nobody's way, and a request it will not end is closed. Whether it is
    /// now as asked: if not, it is to be asked again.
    pub fn set(&self, on: bool) -> bool {
        // Windows counts what is asked: it is asked only for what it does not
        // have, so that one off is enough.
        if on == self.held.get() {
            return true;
        }
        let asked = if on {
            self.power.hold()
        } else {
            self.power.release()
        };
        match asked {
            Ok(()) => self.held.set(on),
            Err(error) => {
                tracing::warn!(
                    on,
                    code = error.raw_os_error(),
                    "Windows does not keep the PC awake as asked"
                );
                if !on {
                    self.power.close();
                    self.held.set(false);
                }
            }
        }
        self.held.get() == on
    }
}

impl Drop for Awake {
    fn drop(&mut self) {
        let _ = self.set(false);
    }
}

impl Default for Awake {
    fn default() -> Awake {
        Awake::new()
    }
}

#[cfg(test)]
mod tests {
    use std::{
        rc::Rc,
        sync::{Arc, Mutex},
    };

    use super::*;

    /// Counts as Windows does: each hold wants a release of its own.
    #[derive(Default)]
    struct Windows {
        holds: Cell<i32>,
        asked: Cell<usize>,
        refuses: Cell<bool>,
    }

    impl Windows {
        fn answer(&self, holds: i32) -> io::Result<()> {
            self.asked.set(self.asked.get() + 1);
            if self.refuses.get() {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            self.holds.set(self.holds.get() + holds);
            Ok(())
        }
    }

    impl Power for Rc<Windows> {
        fn hold(&self) -> io::Result<()> {
            self.answer(1)
        }

        fn release(&self) -> io::Result<()> {
            self.answer(-1)
        }

        fn close(&self) {
            self.holds.set(0);
        }
    }

    fn awake() -> (Awake, Rc<Windows>) {
        let windows = Rc::new(Windows::default());
        (Awake::over(Box::new(windows.clone())), windows)
    }

    #[derive(Clone, Default)]
    struct Log(Arc<Mutex<Vec<u8>>>);

    impl io::Write for Log {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// Against Windows itself, which needs no rights for it: that what is made
    /// and set here is taken.
    #[test]
    fn windows_takes_the_request_and_lets_it_go() {
        let request = Request::default();
        request.hold().unwrap();
        request.release().unwrap();
        // One that was closed is made anew.
        request.close();
        request.hold().unwrap();
        request.release().unwrap();
    }

    #[test]
    fn what_was_asked_for_twice_is_let_go_by_one_off() {
        let (awake, windows) = awake();
        awake.set(true);
        awake.set(true);
        assert_eq!(windows.holds.get(), 1);
        awake.set(false);
        assert_eq!(windows.holds.get(), 0);
        awake.set(false);
        assert_eq!(windows.asked.get(), 2, "nothing is let go of twice");
    }

    #[test]
    fn what_is_held_is_let_go_of_with_the_value() {
        let (awake, windows) = awake();
        awake.set(true);
        assert_eq!(windows.holds.get(), 1);
        drop(awake);
        assert_eq!(windows.holds.get(), 0);
    }

    #[test]
    fn a_request_windows_will_not_end_is_closed_and_made_anew() {
        let (awake, windows) = awake();
        awake.set(true);
        windows.refuses.set(true);
        awake.set(false);
        assert_eq!(windows.holds.get(), 0, "closing it ends it");

        windows.refuses.set(false);
        awake.set(true);
        assert_eq!(windows.holds.get(), 1);
        awake.set(false);
        assert_eq!(windows.holds.get(), 0);
    }

    #[test]
    fn a_refusal_of_windows_is_one_line_of_the_log_and_nothing_more() {
        // Without a subscriber for the other tests' threads, one of them that
        // reaches the line first can switch it off for this one too.
        let nowhere = tracing_subscriber::fmt()
            .with_writer(std::io::sink)
            .finish();
        let _ = tracing::subscriber::set_global_default(nowhere);
        let log = Log::default();
        let writer = log.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .with_writer(move || writer.clone())
            .finish();
        let (awake, windows) = awake();
        windows.refuses.set(true);
        tracing::subscriber::with_default(subscriber, || {
            assert!(!awake.set(true), "it is to be asked again");
            // There is nothing to let go of.
            assert!(awake.set(false));
        });
        assert_eq!(windows.asked.get(), 1);
        let log = String::from_utf8(log.0.lock().unwrap().clone()).unwrap();
        assert_eq!(log.lines().count(), 1, "{log}");
        assert!(log.contains("WARN"), "{log}");

        // Asked again, it may be taken.
        windows.refuses.set(false);
        awake.set(true);
        assert_eq!(windows.holds.get(), 1);
    }
}
