//! The short run of the app with administrator rights: how the app starts itself
//! once more for it, and which of its uses it was started for.
//!
//! What each use is given, does and ends with is its own: see `reach::firewall`
//! and `rights`. Started with such rights for none of them, the app gives them up,
//! see `desktop`.

mod desktop;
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

pub use self::desktop::{Before, Begun, begin};
use self::place::{Held, hold, resolved};
use crate::files::handles::{Identity, identity};
use crate::reach::firewall;
use crate::rights;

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

/// Holds the file at `path` if it is still the one that was noted, and no other
/// account can have changed it before.
fn hold_app(path: &Path, noted: Identity) -> Option<Held> {
    hold(path)
        .ok()
        .filter(|held| held.id == noted && !held.others_may_change())
}

/// The exit code, if the app was started for one of its uses of administrator
/// rights. Asked before anything else of the app begins: it opens no window, no
/// settings and no log.
pub fn answer(args: impl Iterator<Item = OsString>) -> Option<i32> {
    let args: Vec<OsString> = args.collect();
    firewall::answer(&args).or_else(|| rights::answer(&args))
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
/// name of the program. The question comes in front of the window `owner`, by its
/// handle; without one it may only blink in the task bar.
///
/// What is started is the very file this app runs from: it is held from before the
/// question until the new process is there, and compared with what
/// [`note_app`] saw. A program of the user that exchanged it before the app was
/// started is not found out, as with every app that is installed for one user. Where
/// another account of the PC could have done it, nothing is started: it would get
/// rights by it that it does not have.
pub(crate) fn run(line: &str, wait: Duration, owner: Option<isize>) -> Ended {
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
        hwnd: owner.map_or(std::ptr::null_mut(), |window| window as _),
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

/// The file this app runs from, held, if it is still the one that was noted and
/// nobody else may change it.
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
pub(crate) mod tests {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::UI::Shell::CommandLineToArgvW;

    use super::*;

    /// How the C library and Rust take a command line apart.
    pub(crate) fn taken_apart(line: &str) -> Vec<OsString> {
        let line = wide(OsStr::new(&format!("\"C:\\app.exe\" {line}")));
        let mut count = 0;
        // SAFETY: the line ends in a zero. What comes back is `count` strings that
        // end in one, in memory that is freed once they are copied.
        unsafe {
            let args = CommandLineToArgvW(line.as_ptr(), &mut count);
            assert!(!args.is_null());
            let taken = (1..count as usize)
                .map(|at| {
                    let text = windows::core::PCWSTR(*args.add(at));
                    text.to_string().unwrap().into()
                })
                .collect();
            LocalFree(args.cast());
            taken
        }
    }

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
            &["--allow-folder-"],
            &[
                "--tray",
                "--allow-folder",
                "servers",
                "S-1-5-21-1-2-3-1001",
                r"C:\new",
            ],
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

    /// Refused before anything is looked at, as above.
    #[test]
    fn what_is_asked_about_a_folder_gets_there() {
        assert_eq!(told(&["--allow-folder"]), Some(26));
        assert_eq!(
            told(&["--allow-folder", "servers", "S-1-1-0", r"C:\new"]),
            Some(26)
        );
        // Not both at once.
        let both = ["--allow-in-firewall", "java.exe", "tcp:1", "--allow-folder"];
        assert_eq!(told(&both), Some(15));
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

    #[test]
    fn nothing_is_started_from_where_other_accounts_may_change_it() {
        use crate::install::private::tests::{folder_for_all, folder_with};

        let temp = tempfile::tempdir().unwrap();
        let temp = resolved(temp.path()).unwrap();
        let started = |folder: &Path| {
            let app = folder.join("app.exe");
            if !app.exists() {
                std::fs::write(&app, "app").unwrap();
            }
            let noted = hold(&app).unwrap().id;
            hold_app(&app, noted).is_some()
        };
        let folder = |name: &str, entries: &str| {
            let folder = temp.join(name);
            folder_with(&folder, entries);
            folder
        };
        // In the user's own profile, and in a folder the app made.
        let own = temp.join("own");
        std::fs::create_dir(&own).unwrap();
        assert!(started(&own));
        let all = temp.join("all");
        folder_for_all(&all);
        assert!(!started(&all));
        let made = all.join("made");
        crate::install::private::make_own(&made).unwrap();
        assert!(started(&made));

        for (at, entries) in [
            "(A;;0x2;;;WD)",
            "(A;;0x40;;;BU)",
            "(A;;SD;;;BU)",
            "(A;;WD;;;AU)",
            "(A;OICIIO;GW;;;AU)",
            // Accounts that are there on every PC: the guest among them.
            "(A;OICI;0x1301bf;;;BG)",
            "(A;OICI;0x1301bf;;;LG)",
        ]
        .into_iter()
        .enumerate()
        {
            assert!(
                !started(&folder(&format!("bad {at}"), entries)),
                "{entries}"
            );
        }

        // As Windows has its programs: what installs Windows, whoever makes
        // something, and apps in a box, which get in only where their user does.
        let programs = "(A;OICI;FA;;;S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464)\
            (A;OICI;0x1200a9;;;BU)(A;OICIIO;GA;;;CO)(A;OICI;0x1200a9;;;AC)";
        assert!(started(&folder("programs", programs)));
        // No account has this SID, such as one of a Windows that was there before
        // or one a program made up: nobody gets in by it.
        let nobody =
            "(A;OICI;0x1301bf;;;S-1-5-21-1-2-3-1001)(A;OICI;FA;;;S-1-15-3-1024-1-2-3-4-5-6-7-8)";
        assert!(started(&folder("nobody", nobody)));

        // The file alone, in a folder nobody else may change.
        let done = std::process::Command::new("icacls")
            .arg(own.join("app.exe"))
            .args(["/grant", "*S-1-5-32-545:M", "/Q"])
            .output()
            .unwrap();
        assert!(done.status.success(), "{done:?}");
        assert!(!started(&own));
    }
}
