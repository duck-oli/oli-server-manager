//! The other way round: an app that was started as an administrator starts itself
//! again as the user of the desktop, and ends. Else every server would run with
//! those rights, and with it whatever plugin the user puts in.
//!
//! The shell of the desktop runs as that user, and it is asked to start the app, as
//! Microsoft describes it. No password and no task is needed. Where it cannot be
//! done, or it cannot be told that it was, the app goes on as it is: that a server
//! starts comes first.

use std::ffi::{OsStr, OsString};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use windows::Win32::System::Com::{
    CLSCTX_LOCAL_SERVER, CoCreateInstance, IDispatch, IServiceProvider,
};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Shell::{
    CSIDL_DESKTOP, IShellBrowser, IShellDispatch2, IShellFolderViewDual, IShellWindows,
    SID_STopLevelBrowser, SVGIO_BACKGROUND, SWC_DESKTOP, SWFO_NEEDDISPATCH, ShellWindows,
};
use windows::core::{BSTR, Interface};
use windows_sys::Win32::Foundation::{LocalFree, WAIT_OBJECT_0};
use windows_sys::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows_sys::Win32::Security::{
    GetTokenInformation, SECURITY_ATTRIBUTES, TOKEN_ELEVATION_TYPE, TOKEN_QUERY,
    TokenElevationType, TokenElevationTypeFull,
};
use windows_sys::Win32::System::Threading::{
    CreateEventW, EVENT_MODIFY_STATE, GetCurrentProcess, OpenEventW, OpenProcessToken, SetEvent,
    WaitForSingleObject,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    ASFW_ANY, AllowSetForegroundWindow, SW_SHOWNORMAL,
};

use super::{wide, with_com};
use crate::APP_ID;

/// What the app started this way has last among its arguments, and then the id of
/// the process that started it. It never tries again itself, whatever its rights.
const GAVE_UP: &str = "--gave-up-rights";
/// How long the other one may take to say that it is there. A virus scanner can
/// look at it first.
const WAIT: Duration = Duration::from_secs(20);
/// Who may say so: whoever is logged on here, also without administrator rights,
/// which is what the label is for. It says no more than that this process may end.
const WHO: &str = "D:(A;;0x100002;;;IU)S:(ML;;NW;;;ME)";

/// How a start of the app begins.
#[derive(Debug, PartialEq, Eq)]
pub enum Begun {
    /// The app runs as the user of the desktop now, and this process is to end.
    Elsewhere,
    /// This one goes on, with these arguments.
    Here {
        args: Vec<OsString>,
        /// It has administrator rights that it was to give up: for the log.
        with_rights: bool,
    },
}

/// To be asked with the arguments of the app, after [`answer`](super::answer) and
/// before it opens anything. With `stays` it goes on with the rights it has: for one
/// that another process watches.
///
/// Only rights that Windows gave after its question count. Where the user has no
/// others, as with UAC off or as the built-in administrator, there is nobody else to
/// be, and the app goes on.
pub fn begin(args: Vec<OsString>, stays: bool) -> Begun {
    begin_with(args, stays, has_full_token(), start_again, say_there)
}

fn begin_with(
    mut args: Vec<OsString>,
    stays: bool,
    full: bool,
    again: impl FnOnce(&[OsString]) -> bool,
    there: impl FnOnce(u32),
) -> Begun {
    if let Some(before) = take_mark(&mut args) {
        there(before);
    } else if full && !stays && again(&args) {
        return Begun::Elsewhere;
    }
    Begun::Here {
        args,
        with_rights: full,
    }
}

/// Takes the mark out of the arguments, with the process it names.
fn take_mark(args: &mut Vec<OsString>) -> Option<u32> {
    let [.., mark, process] = args.as_slice() else {
        return None;
    };
    let process = process.to_str()?.parse().ok().filter(|_| mark == GAVE_UP)?;
    args.truncate(args.len() - 2);
    Some(process)
}

/// Whether this process has the full one of the two tokens of an administrator, the
/// one that Windows gives only after its question.
fn has_full_token() -> bool {
    let mut token = std::ptr::null_mut();
    // SAFETY: the handle of this process needs no closing, and `token` outlives the
    // call.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return false;
    }
    // SAFETY: the handle is new and belongs to no one else.
    let token = unsafe { OwnedHandle::from_raw_handle(token) };
    let mut kind: TOKEN_ELEVATION_TYPE = 0;
    let mut size = 0;
    // SAFETY: `kind` has the size that is given.
    let told = unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenElevationType,
            (&raw mut kind).cast(),
            size_of::<TOKEN_ELEVATION_TYPE>() as u32,
            &mut size,
        )
    };
    told != 0 && kind == TokenElevationTypeFull
}

/// Has the desktop start the app with `args`, and waits until it says that it is
/// there: whether it did.
fn start_again(args: &[OsString]) -> bool {
    let Some((app, there)) = std::env::current_exe().ok().zip(There::new()) else {
        return false;
    };
    let mark = [GAVE_UP.into(), std::process::id().to_string().into()];
    let line = command_line(args.iter().chain(&mark));
    let since = Instant::now();
    let (tell, told) = mpsc::channel();
    // On a thread that is left behind if the desktop does not answer.
    let asking = std::thread::Builder::new().spawn(move || {
        let _ = tell.send(ask_desktop(&app, &line));
    });
    asking.is_ok()
        && told.recv_timeout(WAIT) == Ok(true)
        && there.said_within(WAIT.saturating_sub(since.elapsed()))
}

/// An event by which the other one says that it is there.
struct There(OwnedHandle);

impl There {
    fn new() -> Option<There> {
        let (name, who) = (event_name(std::process::id()), wide(OsStr::new(WHO)));
        let mut descriptor = std::ptr::null_mut();
        // SAFETY: the text ends in a zero, and `descriptor` takes what is made.
        let made = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                who.as_ptr(),
                SDDL_REVISION_1,
                &mut descriptor,
                std::ptr::null_mut(),
            )
        };
        if made == 0 {
            return None;
        }
        let security = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor,
            bInheritHandle: 0,
        };
        // SAFETY: all of it outlives the call, and the descriptor is freed once after
        // it. The event stays set once it is.
        let event = unsafe {
            let event = CreateEventW(&security, 1, 0, name.as_ptr());
            LocalFree(descriptor);
            event
        };
        // SAFETY: the handle is new and belongs to no one else.
        (!event.is_null()).then(|| There(unsafe { OwnedHandle::from_raw_handle(event) }))
    }

    fn said_within(&self, wait: Duration) -> bool {
        let wait = u32::try_from(wait.as_millis()).unwrap_or(u32::MAX - 1);
        // SAFETY: the handle is open.
        unsafe { WaitForSingleObject(self.0.as_raw_handle(), wait) == WAIT_OBJECT_0 }
    }
}

fn event_name(process: u32) -> Vec<u16> {
    wide(OsStr::new(&format!(r"Local\{APP_ID}-{process}-gave-up")))
}

/// Tells `process`, which started this one, that it is there. Does nothing if nobody
/// waits any more.
fn say_there(process: u32) {
    let name = event_name(process);
    // SAFETY: the name ends in a zero, and the handle is used and closed only here.
    unsafe {
        let event = OpenEventW(EVENT_MODIFY_STATE, 0, name.as_ptr());
        if !event.is_null() {
            let event = OwnedHandle::from_raw_handle(event);
            SetEvent(event.as_raw_handle());
        }
    }
}

/// Whether the shell of the desktop took it to start `app`.
fn ask_desktop(app: &Path, line: &OsStr) -> bool {
    // SAFETY: takes a number only. The other one may bring its window forward, as
    // this one could.
    unsafe { AllowSetForegroundWindow(ASFW_ANY) };
    // SAFETY: COM is on, and nothing that is taken from it leaves the work.
    with_com(|| unsafe { shell_execute(app, line) }.is_ok()) == Some(true)
}

/// # Safety
/// COM is on.
unsafe fn shell_execute(app: &Path, line: &OsStr) -> windows::core::Result<()> {
    let text = |text: &OsStr| BSTR::from_wide(&text.encode_wide().collect::<Vec<u16>>());
    // As a shortcut does it.
    let folder = app.parent().unwrap_or(app).as_os_str();
    // SAFETY: every call takes and gives values that the crate owns and frees.
    unsafe {
        let windows: IShellWindows = CoCreateInstance(&ShellWindows, None, CLSCTX_LOCAL_SERVER)?;
        let mut window = 0;
        let desktop: IDispatch = windows.FindWindowSW(
            &VARIANT::from(CSIDL_DESKTOP as i32),
            &VARIANT::default(),
            SWC_DESKTOP,
            &mut window,
            SWFO_NEEDDISPATCH,
        )?;
        let browser: IShellBrowser = desktop
            .cast::<IServiceProvider>()?
            .QueryService(&SID_STopLevelBrowser)?;
        let view: IDispatch = browser
            .QueryActiveShellView()?
            .GetItemObject(SVGIO_BACKGROUND)?;
        let shell: IShellDispatch2 = view.cast::<IShellFolderViewDual>()?.Application()?.cast()?;
        shell.ShellExecute(
            &text(app.as_os_str()),
            &VARIANT::from(text(line)),
            &VARIANT::from(text(folder)),
            &VARIANT::default(),
            &VARIANT::from(SW_SHOWNORMAL),
        )
    }
}

/// The arguments as one line, which Windows and Rust take apart into the same ones:
/// backslashes count only before a quote.
fn command_line<'a>(args: impl Iterator<Item = &'a OsString>) -> OsString {
    const QUOTE: u16 = b'"' as u16;
    const BACKSLASH: u16 = b'\\' as u16;
    let mut line = Vec::new();
    for arg in args {
        if !line.is_empty() {
            line.push(u16::from(b' '));
        }
        line.push(QUOTE);
        let mut slashes = 0;
        for unit in arg.encode_wide() {
            if unit == QUOTE {
                line.extend(std::iter::repeat_n(BACKSLASH, slashes + 1));
            }
            slashes = if unit == BACKSLASH { slashes + 1 } else { 0 };
            line.push(unit);
        }
        line.extend(std::iter::repeat_n(BACKSLASH, slashes));
        line.push(QUOTE);
    }
    OsString::from_wide(&line)
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::super::tests::taken_apart;
    use super::*;

    fn args(of: &[&str]) -> Vec<OsString> {
        of.iter().map(OsString::from).collect()
    }

    /// How a start with `given` begins, what was started again, and who was told.
    fn begun(given: &[&str], stays: bool, full: bool, works: bool) -> (Begun, Vec<String>) {
        let did = RefCell::new(Vec::new());
        let again = |args: &[OsString]| {
            did.borrow_mut().push(format!("again {args:?}"));
            works
        };
        let there = |process| did.borrow_mut().push(format!("there {process}"));
        let begun = begin_with(args(given), stays, full, again, there);
        (begun, did.into_inner())
    }

    fn here(of: &[&str], with_rights: bool) -> Begun {
        let args = args(of);
        Begun::Here { args, with_rights }
    }

    #[test]
    fn started_as_an_administrator_the_app_starts_again_with_the_same_arguments() {
        for given in [&[][..], &["--tray"], &["--update-failed"]] {
            let again = format!("again {:?}", args(given));
            let told = begun(given, false, true, true);
            assert_eq!(told, (Begun::Elsewhere, vec![again.clone()]));
            // Where that does not work it goes on, and the log is to say so.
            let told = begun(given, false, true, false);
            assert_eq!(told, (here(given, true), vec![again]));
        }
    }

    #[test]
    fn without_a_second_token_or_while_it_is_watched_the_app_goes_on() {
        let usual = begun(&["--tray"], false, false, true);
        assert_eq!(usual, (here(&["--tray"], false), vec![]));
        let watched = begun(&["--updated", "7"], true, true, true);
        assert_eq!(watched, (here(&["--updated", "7"], true), vec![]));
    }

    #[test]
    fn the_second_one_never_tries_again_and_loses_the_mark() {
        for full in [false, true] {
            let told = begun(&["--tray", GAVE_UP, "42"], false, full, true);
            let there = vec!["there 42".to_string()];
            assert_eq!(told, (here(&["--tray"], full), there));
        }
        // Only at the end, and only with a process.
        for given in [&[GAVE_UP][..], &[GAVE_UP, "x"], &[GAVE_UP, "42", "--tray"]] {
            assert_eq!(
                begun(given, false, false, true),
                (here(given, false), vec![])
            );
        }
    }

    #[test]
    fn the_arguments_arrive_as_they_were() {
        let given = args(&[
            "--demo",
            "",
            "a b",
            r"C:\a b\",
            r#"say "hi""#,
            r#"\\"\"#,
            "가 나",
            "tab\there",
        ]);
        let line = command_line(given.iter());
        assert_eq!(taken_apart(line.to_str().unwrap()), given);
    }

    /// Has the desktop start a program of Windows that copies one file from a
    /// temporary folder to another. No rights are asked for.
    #[test]
    #[ignore = "starts a program by the desktop of the user"]
    fn the_desktop_starts_a_program_with_its_arguments() {
        let temp = tempfile::tempdir().unwrap();
        let (from, to) = (temp.path().join("from a"), temp.path().join("to b"));
        std::fs::create_dir(&from).unwrap();
        std::fs::write(from.join("file"), "text").unwrap();
        let windows = std::env::var_os("SystemRoot").unwrap();
        let copy = Path::new(&windows).join(r"System32\robocopy.exe");
        let line = command_line([&from, &to].map(|at| at.clone().into_os_string()).iter());
        assert!(ask_desktop(&copy, &line));
        let since = Instant::now();
        while !to.join("file").exists() && since.elapsed() < WAIT {
            std::thread::sleep(Duration::from_millis(100));
        }
        assert!(to.join("file").exists());
        // It lets go of the folders a moment later.
        std::thread::sleep(Duration::from_millis(500));
    }

    #[test]
    fn the_first_one_hears_that_the_second_is_there() {
        let there = There::new().unwrap();
        assert!(!there.said_within(Duration::ZERO));
        say_there(std::process::id());
        assert!(there.said_within(Duration::ZERO));
        drop(there);
        // Nobody waits any more.
        say_there(std::process::id());
    }
}
