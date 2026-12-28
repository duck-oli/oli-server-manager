//! The short run of the app with administrator rights: how the app starts itself
//! once more for it, and which of its uses it was started for.
//!
//! What each use is given, does and ends with is its own: see `reach::firewall`.

pub(crate) mod place;

use std::ffi::{OsStr, OsString};
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

use windows::Win32::Foundation::RPC_E_CHANGED_MODE;
use windows::Win32::System::Com::{
    COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize,
};
use windows_sys::Win32::Foundation::{CloseHandle, ERROR_CANCELLED, GetLastError, WAIT_OBJECT_0};
use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;
use windows_sys::Win32::System::Threading::{GetExitCodeProcess, INFINITE, WaitForSingleObject};
use windows_sys::Win32::UI::Shell::{
    SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW,
    ShellExecuteExW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::SW_HIDE;

use self::place::{Held, hold, resolved};
use crate::files::handles::{Identity, identity};
use crate::reach::firewall;

/// Which file the app was started from.
static APP: OnceLock<Option<Identity>> = OnceLock::new();

/// Notes which file the app runs from. To be called before anything else, so that
/// `run` can tell whether another one has taken its place since.
pub fn note_app() {
    APP.get_or_init(|| {
        let app = resolved(&std::env::current_exe().ok()?)?;
        identity(&app).ok()
    });
}

/// Holds the file at `path` if it is still the one that was noted.
fn hold_app(path: &Path, noted: Identity) -> Option<Held> {
    hold(path).ok().filter(|held| held.id == noted)
}

/// The exit code, if the app was started for one of its uses of administrator
/// rights. Asked before anything else of the app begins: it opens no window, no
/// settings and no log.
pub fn answer(args: impl Iterator<Item = OsString>) -> Option<i32> {
    let args: Vec<OsString> = args.collect();
    firewall::answer(&args)
}

/// How a run with administrator rights came to its end.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Ended {
    /// With this exit code, whose meaning is that of the use.
    Code(i32),
    /// The user said no to Windows.
    Cancelled,
    /// Nothing was started, and the user may not have been asked.
    NotStarted,
    /// It did not end in time, or it cannot be told how. It may still go on.
    NoAnswer,
}

/// Starts the app once more as an administrator, which Windows asks the user
/// about, and waits for its end, no longer than `wait`. `line` is what follows the
/// name of the program.
///
/// What is started is the very file this app runs from: it is held from before the
/// question until the new process is there, and compared with what
/// [`note_app`] saw. A program of the user that exchanged it before the app was
/// started is not found out, as with every app that is installed for one user.
pub(crate) fn run(line: &str, wait: Duration) -> Ended {
    let Some((app, held)) = own_file() else {
        return Ended::NotStarted;
    };
    let app = wide(app.as_os_str());
    let verb = wide(OsStr::new("runas"));
    let line = wide(OsStr::new(line));
    // Not where the app happens to stand.
    let mut folder = [0u16; 260];
    // SAFETY: the text has the length that is given.
    let length = unsafe { GetSystemDirectoryW(folder.as_mut_ptr(), folder.len() as u32) };
    if length == 0 || length as usize >= folder.len() {
        return Ended::NotStarted;
    }
    let mut start = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI,
        lpVerb: verb.as_ptr(),
        lpFile: app.as_ptr(),
        lpParameters: line.as_ptr(),
        lpDirectory: folder.as_ptr(),
        nShow: SW_HIDE,
        ..Default::default()
    };
    // SAFETY: `start` says its own size, and its strings end in a zero and outlive
    // the call.
    let started = with_com(|| unsafe {
        if ShellExecuteExW(&mut start) != 0 {
            Ok(())
        } else {
            Err(GetLastError())
        }
    });
    drop(held);
    match started {
        Some(Ok(())) if !start.hProcess.is_null() => {}
        Some(Err(ERROR_CANCELLED)) => return Ended::Cancelled,
        _ => return Ended::NotStarted,
    }
    // Never without an end.
    let wait = wait.as_millis().min(u128::from(INFINITE - 1)) as u32;
    let mut code = 0;
    // SAFETY: the handle is this function's own and closed once.
    let ended = unsafe {
        let ended = WaitForSingleObject(start.hProcess, wait) == WAIT_OBJECT_0
            && GetExitCodeProcess(start.hProcess, &mut code) != 0;
        CloseHandle(start.hProcess);
        ended
    };
    if ended {
        Ended::Code(code.cast_signed())
    } else {
        Ended::NoAnswer
    }
}

/// The file this app runs from, held, if it is still the one that was noted.
fn own_file() -> Option<(PathBuf, Held)> {
    let noted = APP.get().copied().flatten()?;
    let app = resolved(&std::env::current_exe().ok()?)?;
    let held = hold_app(&app, noted)?;
    Some((app, held))
}

/// Runs `work` with COM, which is started and ended on this thread. What `work`
/// takes from COM must not outlive it. `None` if there is no COM to be had.
pub(crate) fn with_com<T>(work: impl FnOnce() -> T) -> Option<T> {
    struct Com;
    impl Drop for Com {
        fn drop(&mut self) {
            // SAFETY: ends the start below, on the same thread.
            unsafe { CoUninitialize() };
        }
    }
    // SAFETY: takes flags only.
    let started =
        unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
    // A thread that has COM in another way keeps it: what is used here takes both.
    let _com = if started.is_ok() {
        Some(Com)
    } else if started == RPC_E_CHANGED_MODE {
        None
    } else {
        return None;
    };
    Some(work())
}

pub(crate) fn wide(text: &OsStr) -> Vec<u16> {
    text.encode_wide().chain([0]).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn told(args: &[&str]) -> Option<i32> {
        answer(args.iter().map(OsString::from))
    }

    #[test]
    fn an_argument_of_neither_kind_starts_the_app_as_ever() {
        const ALLOW: &str = "--allow-in-firewall";
        for args in [
            &[][..],
            &[""],
            &["--demo"],
            &["--tray", ALLOW, r"C:\java.exe", "tcp:1"],
            &["--allow"],
            &["--allow-in-firewall-"],
            &["--ALLOW-IN-FIREWALL"],
        ] {
            assert_eq!(told(args), None, "{args:?}");
        }
    }

    /// Only what is refused before anything is looked at: the rest would be done.
    #[test]
    fn what_is_asked_of_the_firewall_gets_there() {
        for word in ["--allow-in-firewall", "--allow-in-firewall-over-block"] {
            assert_eq!(told(&[word]), Some(15));
            assert_eq!(told(&[word, "java.exe", "tcp:1"]), Some(15));
        }
    }

    #[test]
    fn only_the_very_file_the_app_runs_from_is_started() {
        let temp = tempfile::tempdir().unwrap();
        let app = resolved(temp.path()).unwrap().join("app.exe");
        std::fs::write(&app, "app").unwrap();
        let noted = hold(&app).unwrap().id;

        let held = hold_app(&app, noted).unwrap();
        let other = app.with_file_name("other.exe");
        std::fs::write(&other, "app").unwrap();
        assert!(std::fs::rename(&other, &app).is_err());
        assert!(std::fs::write(&app, "other").is_err());
        assert!(std::fs::remove_file(&app).is_err());
        drop(held);

        // With the same bytes, but another file.
        std::fs::rename(&app, app.with_file_name("before.exe")).unwrap();
        std::fs::rename(&other, &app).unwrap();
        assert!(hold_app(&app, noted).is_none());
    }
}
