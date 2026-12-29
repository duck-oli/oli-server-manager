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
use windows_sys::Win32::Foundation::{HANDLE, LocalFree, WAIT_ABANDONED_0, WAIT_OBJECT_0};
use windows_sys::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows_sys::Win32::Security::{
    GetTokenInformation, SECURITY_ATTRIBUTES, TOKEN_ELEVATION_TYPE, TOKEN_QUERY,
    TokenElevationType, TokenElevationTypeFull,
};
use windows_sys::Win32::System::Threading::{
    CreateEventW, CreateMutexW, EVENT_MODIFY_STATE, GetCurrentProcess, MUTEX_MODIFY_STATE,
    OpenEventW, OpenMutexW, OpenProcessToken, SYNCHRONIZATION_SYNCHRONIZE, SetEvent,
    WaitForMultipleObjects,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    ASFW_ANY, AllowSetForegroundWindow, SW_SHOWNORMAL,
};

use super::{wide, with_com};
use crate::APP_ID;

/// What the app started this way has last among its arguments, and then the id of
/// the process that started it. It never tries again itself, whatever its rights.
const GAVE_UP: &str = "--gave-up-rights";
/// How long the other one may take until it is up. A virus scanner can look at it
/// first.
const WAIT: Duration = Duration::from_secs(20);
/// How long one that has ended may take to let go of what it had.
const LET_GO: Duration = Duration::from_secs(5);
/// Who may say how it goes: whoever is logged on here, also without administrator
/// rights, which is what the label is for. It says no more than that this process
/// may end or go on.
const WHO: &str = "D:(A;;0x100003;;;IU)S:(ML;;NW;;;ME)";

/// How a start of the app begins.
#[derive(Debug, PartialEq)]
pub enum Begun {
    /// The app runs as the user of the desktop now, and this process is to end.
    Elsewhere,
    /// This one goes on, with these arguments.
    Here {
        args: Vec<OsString>,
        /// It has administrator rights that it was to give up: for the log.
        with_rights: bool,
        /// The one that started this one and waits to hear that it is up. To be
        /// kept until this process ends.
        before: Option<Before>,
    },
}

/// To be asked with the arguments of the app, after [`answer`](super::answer) and
/// before it opens anything. With `stays` it goes on with the rights it has: for one
/// that another process watches. `busy` says whether an app has the guard of the
/// only one: this one goes on only once the other has let go of it.
///
/// Only rights that Windows gave after its question count. Where the user has no
/// others, as with UAC off or as the built-in administrator, there is nobody else to
/// be, and the app goes on.
pub fn begin(args: Vec<OsString>, stays: bool, busy: impl Fn() -> bool) -> Begun {
    let again = |args: &[OsString]| start_again(args, busy);
    begin_with(args, stays, has_full_token(), again, Before::meet)
}

fn begin_with(
    mut args: Vec<OsString>,
    stays: bool,
    full: bool,
    again: impl FnOnce(&[OsString]) -> bool,
    meet: impl FnOnce(u32) -> Before,
) -> Begun {
    let before = take_mark(&mut args).map(meet);
    if before.is_none() && full && !stays && again(&args) {
        return Begun::Elsewhere;
    }
    Begun::Here {
        args,
        with_rights: full,
        before,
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

/// Has the desktop start the app with `args`, and waits until that one says that it
/// is up: whether it did. If it ends before, this is known at once.
fn start_again(args: &[OsString], busy: impl Fn() -> bool) -> bool {
    let after = After::expect(std::process::id());
    let Some((app, after)) = std::env::current_exe().ok().zip(after) else {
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
        && after.is_up_within(WAIT.saturating_sub(since.elapsed()), busy)
}

/// What the one that was started tells of itself, on the side of the one before.
struct After {
    /// Set once it runs and has `alive`.
    begun: OwnedHandle,
    /// Set once it is up.
    up: OwnedHandle,
    /// A mutex that is its own from then on, and that Windows gives free when it
    /// ends, however it does.
    alive: OwnedHandle,
}

impl After {
    /// For one that is started by the process `before`.
    fn expect(before: u32) -> Option<After> {
        let who = wide(OsStr::new(WHO));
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
        let [begun, up, alive] = [BEGUN, UP, ALIVE].map(|what| name(before, what));
        // SAFETY: all of it outlives the calls, and the descriptor is freed once after
        // them. The events stay set once they are, and the mutex is nobody's yet.
        let made = unsafe {
            let made = [
                CreateEventW(&security, 1, 0, begun.as_ptr()),
                CreateEventW(&security, 1, 0, up.as_ptr()),
                CreateMutexW(&security, 0, alive.as_ptr()),
            ];
            LocalFree(descriptor);
            made
        };
        let [begun, up, alive] = made.map(owned);
        Some(After {
            begun: begun?,
            up: up?,
            alive: alive?,
        })
    }

    /// Whether it is up before `limit` is over. `false` at once if it ends before, and
    /// then nobody is `busy` any more.
    fn is_up_within(&self, limit: Duration, busy: impl Fn() -> bool) -> bool {
        let since = Instant::now();
        if wait(&[&self.begun], limit) != Some(0) {
            return false;
        }
        // Being up counts first: one that has handed over has ended too.
        match wait(
            &[&self.up, &self.alive],
            limit.saturating_sub(since.elapsed()),
        ) {
            Some(0) => true,
            None => false,
            Some(_) => {
                // Its thread is over, and Windows closes the rest a moment later.
                let since = Instant::now();
                loop {
                    std::thread::sleep(Duration::from_millis(100));
                    if !busy() || since.elapsed() > LET_GO {
                        return false;
                    }
                }
            }
        }
    }
}

/// The process that started this one, on the side of this one.
#[derive(Debug)]
pub struct Before {
    process: u32,
    /// This thread has it as long as it runs.
    _alive: Option<OwnedHandle>,
}

impl PartialEq for Before {
    fn eq(&self, other: &Before) -> bool {
        self.process == other.process
    }
}

impl Before {
    /// Tells `process` that this one runs, and lets it see when this thread, which is
    /// to be the first one, ends.
    fn meet(process: u32) -> Before {
        let name = name(process, ALIVE);
        // SAFETY: the name ends in a zero and outlives the call.
        let alive = owned(unsafe {
            OpenMutexW(
                SYNCHRONIZATION_SYNCHRONIZE | MUTEX_MODIFY_STATE,
                0,
                name.as_ptr(),
            )
        });
        let alive = alive.filter(|alive| wait(&[alive], Duration::ZERO).is_some());
        if alive.is_some() {
            set(process, BEGUN);
        }
        Before {
            process,
            _alive: alive,
        }
    }

    /// Tells it that this one is up, or that another is that does what was asked. It
    /// ends then.
    pub fn say_up(&self) {
        set(self.process, UP);
    }

    /// Whether it still waits: if this one ends, that one goes on.
    pub fn waits(&self) -> bool {
        open(self.process, UP).is_some()
    }
}

const BEGUN: &str = "begun";
const UP: &str = "up";
const ALIVE: &str = "alive";

/// What the two know `what` by, where `before` started the other.
fn name(before: u32, what: &str) -> Vec<u16> {
    wide(OsStr::new(&format!(
        r"Local\{APP_ID}-{before}-gave-up-{what}"
    )))
}

/// Takes a handle that is new and belongs to no one else, or is null.
fn owned(handle: HANDLE) -> Option<OwnedHandle> {
    // SAFETY: as above.
    (!handle.is_null()).then(|| unsafe { OwnedHandle::from_raw_handle(handle) })
}

/// The event `what` of `before`, if there is one.
fn open(before: u32, what: &str) -> Option<OwnedHandle> {
    let name = name(before, what);
    // SAFETY: the name ends in a zero and outlives the call.
    owned(unsafe { OpenEventW(EVENT_MODIFY_STATE, 0, name.as_ptr()) })
}

/// Sets the event `what` of `before`. Does nothing if nobody waits any more.
fn set(before: u32, what: &str) {
    if let Some(event) = open(before, what) {
        // SAFETY: the handle is open.
        unsafe { SetEvent(event.as_raw_handle()) };
    }
}

/// Which of these came first within `limit`.
fn wait(of: &[&OwnedHandle], limit: Duration) -> Option<usize> {
    let handles: Vec<HANDLE> = of.iter().map(|one| one.as_raw_handle()).collect();
    let limit = u32::try_from(limit.as_millis()).unwrap_or(u32::MAX - 1);
    // SAFETY: the handles are open as long as what they are borrowed from.
    let came = unsafe { WaitForMultipleObjects(handles.len() as u32, handles.as_ptr(), 0, limit) };
    let at = |first: u32| Some(came.checked_sub(first)? as usize).filter(|at| *at < of.len());
    // A mutex whose owner has ended is told of in another way.
    at(WAIT_OBJECT_0).or_else(|| at(WAIT_ABANDONED_0))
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
        let begun = begin_with(args(given), stays, full, again, before);
        (begun, did.into_inner())
    }

    fn before(process: u32) -> Before {
        Before {
            process,
            _alive: None,
        }
    }

    fn here(of: &[&str], with_rights: bool) -> Begun {
        Begun::Here {
            args: args(of),
            with_rights,
            before: None,
        }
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
            let here = Begun::Here {
                args: args(&["--tray"]),
                with_rights: full,
                before: Some(before(42)),
            };
            assert_eq!(told, (here, vec![]));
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

    /// The titles of the windows of a process that can be seen, with their handles.
    fn windows_of(process: u32) -> Vec<(isize, String)> {
        use windows_sys::Win32::Foundation::{HWND, LPARAM};
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            EnumWindows, GetWindowTextW, GetWindowThreadProcessId, IsWindowVisible,
        };
        struct Found(u32, Vec<(isize, String)>);
        unsafe extern "system" fn note(window: HWND, found: LPARAM) -> i32 {
            // SAFETY: it is the one below, which outlives the call of `EnumWindows`.
            let found = unsafe { &mut *(found as *mut Found) };
            let (mut process, mut title) = (0, [0u16; 200]);
            // SAFETY: both outlive the calls, and the title has the length given.
            let (visible, length) = unsafe {
                GetWindowThreadProcessId(window, &mut process);
                (
                    IsWindowVisible(window) != 0,
                    GetWindowTextW(window, title.as_mut_ptr(), title.len() as i32),
                )
            };
            if visible && process == found.0 {
                let title = String::from_utf16_lossy(&title[..length as usize]);
                found.1.push((window as isize, title));
            }
            1
        }
        let mut found = Found(process, Vec::new());
        // SAFETY: `note` is called only during the call.
        unsafe { EnumWindows(Some(note), &raw mut found as LPARAM) };
        found.1
    }

    /// The real app as the second one, without any rights: `MCSM_TRIAL_APP` names the
    /// exe and `MCSM_TRIAL_DATA` a folder for its data, never the user's own. No other
    /// app may run. Shows a window for a moment.
    #[test]
    #[ignore = "starts the real app on the desktop of the user"]
    fn the_real_app_says_that_it_is_up_or_ends_and_is_heard() {
        let app = std::env::var_os("MCSM_TRIAL_APP").unwrap();
        let data = std::path::PathBuf::from(std::env::var_os("MCSM_TRIAL_DATA").unwrap());
        let busy = || {
            let name = wide(OsStr::new(&format!(r"Local\{APP_ID}-running")));
            // SAFETY: the name ends in a zero.
            let guard = unsafe { OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, 0, name.as_ptr()) };
            owned(guard).is_some()
        };
        assert!(!busy(), "an app runs already");
        let start = |number: u32, args: &[&str], home: &Path| {
            let process = nobody(number);
            let after = After::expect(process).unwrap();
            let child = std::process::Command::new(&app)
                .args(args)
                .args([GAVE_UP, &process.to_string()])
                .env("USERPROFILE", home)
                .env("LOCALAPPDATA", home.join("local"))
                .env("APPDATA", home.join("roaming"))
                .spawn()
                .unwrap();
            let since = Instant::now();
            let up = after.is_up_within(LONG, busy);
            println!("{args:?}: up {up} after {:?}", since.elapsed());
            (child, up, since.elapsed())
        };
        let end = |mut child: std::process::Child| {
            let _ = child.kill();
            child.wait().unwrap();
            let since = Instant::now();
            while busy() && since.elapsed() < LET_GO {
                std::thread::sleep(Duration::from_millis(50));
            }
            assert!(!busy());
        };
        let good = data.join("good");
        std::fs::create_dir_all(good.join("local")).unwrap();
        std::fs::create_dir_all(good.join("roaming")).unwrap();

        let (child, up, _) = start(4, &[], &good);
        let windows = windows_of(child.id());
        println!("windows: {windows:?}, the guard is held: {}", busy());
        end(child);
        assert!(up && windows.iter().any(|(_, title)| title == crate::APP_NAME));

        let (mut child, up, _) = start(5, &["--tray"], &good);
        let windows = windows_of(child.id());
        let runs = child.try_wait().unwrap().is_none();
        println!(
            "windows: {windows:?}, it runs: {runs}, the guard is held: {}",
            busy()
        );
        end(child);
        assert!(up && runs && windows.is_empty());

        // A file is where its folder is to be.
        let bad = data.join("bad");
        std::fs::create_dir_all(&bad).unwrap();
        std::fs::write(bad.join("local"), "").unwrap();
        let (mut child, up, took) = start(6, &[], &bad);
        std::thread::sleep(Duration::from_secs(1));
        let ended = child.try_wait().unwrap();
        println!(
            "it ended with {ended:?}, windows: {:?}",
            windows_of(child.id())
        );
        end(child);
        assert!(!up && ended.is_some() && took < LONG / 4);
    }

    /// A process that is none, for the names: the tests run side by side.
    fn nobody(number: u32) -> u32 {
        std::process::id() ^ (number << 28)
    }

    const LONG: Duration = Duration::from_secs(60);

    #[test]
    fn the_first_one_ends_only_once_the_second_is_up() {
        let process = nobody(1);
        let after = After::expect(process).unwrap();
        // Nobody came.
        assert!(!after.is_up_within(Duration::ZERO, || false));
        let (go, wait) = mpsc::channel();
        let second = std::thread::spawn(move || {
            let before = Before::meet(process);
            assert!(before.waits());
            wait.recv().unwrap();
            before.say_up();
        });
        // It runs, which is not enough.
        assert!(!after.is_up_within(Duration::from_millis(500), || false));
        go.send(()).unwrap();
        assert!(after.is_up_within(LONG, || panic!("it is up")));
        second.join().unwrap();
        // Also where it has ended since, such as one that has handed over.
        assert!(after.is_up_within(LONG, || panic!("it was up")));
    }

    #[test]
    fn the_first_one_goes_on_at_once_if_the_second_ends_before_it_is_up() {
        let process = nobody(2);
        let after = After::expect(process).unwrap();
        let second = std::thread::spawn(move || {
            let _before = Before::meet(process);
            std::thread::sleep(Duration::from_millis(200));
        });
        // Not before the guard of the only one is free again.
        let looks = std::cell::Cell::new(0);
        let busy = || looks.replace(looks.get() + 1) < 2;
        let since = Instant::now();
        assert!(!after.is_up_within(LONG, busy));
        assert!(since.elapsed() < LONG / 2 && looks.get() == 3);
        second.join().unwrap();
    }

    #[test]
    fn the_second_one_knows_when_nobody_waits_any_more() {
        let process = nobody(3);
        assert!(!Before::meet(process).waits());
        let after = After::expect(process).unwrap();
        let before = Before::meet(process);
        assert!(before.waits());
        drop(after);
        assert!(!before.waits());
        before.say_up();
    }
}
