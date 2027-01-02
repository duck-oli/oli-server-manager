//! Puts a new version of an app in place once this one is over, and brings this
//! one back if the new one does not come up. Where it cannot be brought back, the
//! start of the app after it tries again. It goes only once the new one has come
//! up.
//!
//! The version that ends stays for a while without a window: the new one tells it
//! through an event of Windows that it has come up. One that ends without having
//! said so is taken back.
//!
//! `app` is the name an app is known by, as [`crate::single`] takes it: two apps
//! that are updated at the same time do not meet. What is `passed_on` is given to
//! whichever version is started, after how it came about.

use std::{
    io,
    os::windows::{io::AsRawHandle as _, process::CommandExt as _},
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

use windows_sys::Win32::{
    Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0},
    System::Threading::{
        CreateEventW, EVENT_MODIFY_STATE, OpenEventW, SetEvent, WaitForMultipleObjects,
    },
};

use crate::{
    Error, Result,
    single::{self, Instance},
    update::{Places, Release},
};

/// How long the new version may take to say that it is up. It is not ended if
/// it takes longer: it may be slow, and may have servers by then.
const UP_LIMIT: Duration = Duration::from_secs(120);
/// How long one the user started is watched. Longer than it may take to open its
/// window.
const TRIAL: Duration = Duration::from_secs(40);
const UPDATED: &str = "--updated";
const FAILED: &str = "--update-failed";
/// Of the new version, which did not come up and could not be taken back. It
/// tries itself as it starts, see [`take_back_late`].
pub const STUCK: &str = "--update-stuck";

/// How this start of the app came about.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Origin {
    #[default]
    User,
    /// By the version before, the process with this id, which waits to hear that
    /// all is well.
    Updated(u32),
    /// Back from a version that did not come up, or could not be put in place.
    Failed,
}

impl Origin {
    pub fn of(mut args: impl Iterator<Item = String>) -> Origin {
        match args.next().as_deref() {
            Some(UPDATED) => args
                .next()
                .and_then(|id| id.parse().ok())
                .map_or(Origin::User, Origin::Updated),
            Some(FAILED) => Origin::Failed,
            _ => Origin::User,
        }
    }

    /// Tells the version before that this one is up. Does nothing if none waits.
    pub fn say_up(self, app: &str) {
        let Origin::Updated(id) = self else {
            return;
        };
        let name = wide(&event_name(app, id));
        // SAFETY: the name ends in a zero and outlives the call. The handle is
        // used and closed only here.
        unsafe {
            let event = OpenEventW(EVENT_MODIFY_STATE, 0, name.as_ptr());
            if !event.is_null() {
                SetEvent(event);
                CloseHandle(event);
            }
        }
    }
}

fn event_name(app: &str, process: u32) -> String {
    format!(r"Local\{app}-{process}-updated")
}

/// `text` as Windows wants it, with its closing zero.
fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

struct Event(HANDLE);

impl Event {
    /// What a version started by this process says it is up with.
    fn new(app: &str) -> io::Result<Event> {
        let name = wide(&event_name(app, std::process::id()));
        // SAFETY: the name ends in a zero and outlives the call. The event stays
        // set once it is.
        let event = unsafe { CreateEventW(std::ptr::null(), 1, 0, name.as_ptr()) };
        if event.is_null() {
            Err(io::Error::last_os_error())
        } else {
            Ok(Event(event))
        }
    }
}

impl Drop for Event {
    fn drop(&mut self) {
        // SAFETY: the handle is this value's own and closed only here.
        unsafe {
            CloseHandle(self.0);
        }
    }
}

/// What became of the new version.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Became {
    Up,
    /// It neither said that it is up nor ended.
    Slow,
    /// This version was started again.
    TakenBack,
    /// It did not come up, and this one could not be put back.
    Stuck,
}

/// Puts the new version in place and starts it. Only for when this one has let
/// go of what the two must not have at the same time. Returns when it is known how
/// that went.
///
/// `guard` is that of the only instance. Until the new version is in place it
/// keeps the user from starting this one again, which would then be taken for the
/// new one.
pub fn exchange<G>(
    places: &Places,
    release: &Release,
    guard: G,
    app: &str,
    passed_on: &[&str],
) -> Became {
    exchange_within(places, release, guard, app, passed_on, [UP_LIMIT, TRIAL])
}

fn exchange_within<G>(
    places: &Places,
    release: &Release,
    guard: G,
    app: &str,
    passed_on: &[&str],
    [limit, trial]: [Duration; 2],
) -> Became {
    let version = release.version;
    let with = |how: &[&str]| {
        let args: Vec<String> = how
            .iter()
            .chain(passed_on)
            .map(ToString::to_string)
            .collect();
        args
    };
    if let Err(error) = persist(|| places.swap(release)) {
        tracing::error!(kind = error.kind(), %version, "the new version cannot be put in place");
        drop(guard);
        start(places, &with(&[FAILED]));
        return Became::TakenBack;
    }
    let event = Event::new(app);
    drop(guard);
    // Without the event the new version would be taken back for nothing.
    let Ok(event) = event else {
        start(places, &with(&[]));
        return Became::Slow;
    };
    let child = start(places, &with(&[UPDATED, &std::process::id().to_string()]));
    let mut became = child.map_or(Became::TakenBack, |child| wait(&event, &child, limit));
    let mut again = None;
    if became == Became::TakenBack {
        // The user may have started the new one again meanwhile. It works if it is
        // still there when it would have given up.
        let since = Instant::now();
        while single::runs(app) && since.elapsed() < trial {
            std::thread::sleep(Duration::from_millis(200));
        }
        // Nor may one start while it is taken back.
        match single::acquire(app, true, || {}) {
            // One that is ended by now was up too.
            Ok(Instance::Second | Instance::Ending) => became = Became::Up,
            Ok(Instance::First(guard)) => again = Some(guard),
            Err(_) => {}
        }
    }
    match became {
        Became::Up => tracing::info!(%version, "the new version is up"),
        Became::Slow => tracing::warn!(%version, "the new version says nothing"),
        // Found out below, and said there.
        Became::Stuck => {}
        Became::TakenBack => {
            tracing::error!(%version, "the new version did not come up and is taken back");
            // Noted first: whatever ends this process, a later start can do it.
            if let Err(error) = places.note_undo(release) {
                let kind = error.kind();
                tracing::warn!(kind, "cannot note that a version is to be taken back");
            }
            let back = persist(|| places.undo());
            drop(again);
            match back {
                Ok(()) => {
                    start(places, &with(&[FAILED]));
                }
                Err(error) => {
                    let kind = error.kind();
                    tracing::error!(kind, "the version before cannot be put back");
                    became = Became::Stuck;
                    // It is not told that it is the one before: it is not.
                    start(places, &with(&[STUCK]));
                }
            }
        }
    }
    became
}

/// Takes back a version that did not come up, where that could not be done then.
/// `guard` is that of this process. `None` once the one before is in place and
/// started: this one has to end then.
pub fn take_back_late<G>(places: &Places, passed_on: &[&str], guard: G) -> Option<G> {
    if !places.to_undo() {
        return Some(guard);
    }
    match persist(|| places.undo()) {
        Ok(()) => {
            drop(guard);
            let args = [FAILED].iter().chain(passed_on);
            start(places, &args.map(ToString::to_string).collect::<Vec<_>>());
            None
        }
        Err(error) => {
            let kind = error.kind();
            tracing::error!(kind, "the version before cannot be put back yet");
            Some(guard)
        }
    }
}

/// This version has come up well: the one before is of no more use and goes. One
/// that could not be taken back and has come up after all stays. Takes its time:
/// the one before may still wait to hear that this one is up.
pub fn came_up_well(places: &Places) {
    places.keep();
    for _ in 0..10 {
        if places.clean_old() {
            return;
        }
        std::thread::sleep(Duration::from_secs(2));
    }
}

/// Tries a few times what a virus scanner that reads a new file can hinder.
fn persist(work: impl Fn() -> Result<()>) -> Result<()> {
    for _ in 0..5 {
        match work() {
            Err(Error::Io { .. }) => std::thread::sleep(Duration::from_millis(500)),
            done => return done,
        }
    }
    work()
}

/// Starts the app of `places` with `args`, on its own.
pub fn start(places: &Places, args: &[String]) -> Option<Child> {
    // Of a group of its own, so that nothing meant for this one ends it.
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x200;
    Command::new(places.exe())
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NEW_PROCESS_GROUP)
        .spawn()
        .inspect_err(|error| tracing::error!(kind = ?error.kind(), "the app cannot be started"))
        .ok()
}

fn wait(event: &Event, child: &Child, limit: Duration) -> Became {
    // The event first: one that said it is up and ended since was up.
    let handles = [event.0, child.as_raw_handle()];
    let limit = u32::try_from(limit.as_millis()).unwrap_or(u32::MAX - 1);
    // SAFETY: both handles are open as long as what they are borrowed from.
    match unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, limit) } {
        WAIT_OBJECT_0 => Became::Up,
        ended if ended == WAIT_OBJECT_0 + 1 => Became::TakenBack,
        _ => Became::Slow,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::single::Guard;
    use std::path::{Path, PathBuf};

    const APP: &str = "mcsm-test-handover";

    #[test]
    fn a_start_says_how_it_came_about() {
        let of = |args: &[&str]| Origin::of(args.iter().map(ToString::to_string));
        assert_eq!(of(&[]), Origin::User);
        assert_eq!(of(&["--updated", "42"]), Origin::Updated(42));
        assert_eq!(of(&["--updated", "42", "more"]), Origin::Updated(42));
        assert_eq!(of(&["--updated"]), Origin::User);
        assert_eq!(of(&["--updated", r"Global\x"]), Origin::User);
        assert_eq!(of(&["--update-failed"]), Origin::Failed);
        // That one is the new version, and is not told that it is the old one.
        assert_eq!(of(&["--update-stuck"]), Origin::User);
        assert_eq!(of(&["--demo"]), Origin::User);
    }

    struct Of {
        places: Places,
        release: Release,
    }

    fn places(dir: &Path) -> (PathBuf, Of) {
        let exe = dir.join("app.exe");
        std::fs::write(&exe, "old").unwrap();
        let new = std::fs::read(std::env::current_exe().unwrap()).unwrap();
        std::fs::write(dir.join("app.exe.update-new"), &new).unwrap();
        let release = Release::made_up("9.0.0".parse().unwrap(), &new);
        let of = Of {
            places: Places::of(&exe),
            release,
        };
        (exe, of)
    }

    /// The event is named after this process, so that one test would hear what
    /// another one says: whoever uses it has it alone.
    fn event_alone() -> std::sync::MutexGuard<'static, ()> {
        static EVENT: std::sync::Mutex<()> = std::sync::Mutex::new(());
        EVENT.lock().unwrap_or_else(|failed| failed.into_inner())
    }

    /// `places` with a new version that Windows cannot start.
    fn cannot_run(dir: &Path) -> (PathBuf, Of) {
        let (exe, mut of) = places(dir);
        std::fs::write(dir.join("app.exe.update-new"), NO_PROGRAM).unwrap();
        of.release = Release::made_up("9.0.0".parse().unwrap(), NO_PROGRAM);
        (exe, of)
    }

    const NO_PROGRAM: &[u8] = b"no program";
    const LIMITS: [Duration; 2] = [Duration::from_secs(20), Duration::from_secs(1)];

    fn first(app: &str) -> Guard {
        match single::acquire(app, true, || {}) {
            Ok(Instance::First(guard)) => guard,
            _ => panic!("another one runs"),
        }
    }

    fn exchange_of(of: &Of, guard: Guard, app: &str, limits: [Duration; 2]) -> Became {
        exchange_within(&of.places, &of.release, guard, app, &[], limits)
    }

    fn run(of: &Of, name: &str) -> Became {
        let _alone = event_alone();
        let app = format!("mcsm-test-{}-{name}", std::process::id());
        let became = exchange_of(of, first(&app), &app, LIMITS);
        // It is let go of in the end, for whichever version runs.
        first(&app);
        became
    }

    #[test]
    fn a_program_that_cannot_run_is_taken_back() {
        let dir = tempfile::tempdir().unwrap();
        let (exe, of) = cannot_run(dir.path());
        assert_eq!(run(&of, "cannot-run"), Became::TakenBack);
        assert_eq!(std::fs::read(&exe).unwrap(), b"old");
    }

    #[test]
    fn a_program_that_ends_without_a_word_is_taken_back() {
        let dir = tempfile::tempdir().unwrap();
        let (exe, of) = places(dir.path());
        // The harness of the tests knows no `--updated`, says so and ends.
        assert_eq!(run(&of, "no-word"), Became::TakenBack);
        assert_eq!(std::fs::read(&exe).unwrap(), b"old");
        assert!(!dir.path().join("app.exe.update-old").exists());
    }

    #[test]
    fn a_new_version_the_user_has_started_meanwhile_is_left_alone() {
        let _alone = event_alone();
        let dir = tempfile::tempdir().unwrap();
        // It is known at once that it did not come up, however busy the PC is.
        let (exe, of) = cannot_run(dir.path());
        let app = format!("mcsm-test-{}-meanwhile", std::process::id());
        let ours = first(&format!("{app}-before"));
        let _users = first(&app);
        let became = exchange_of(&of, ours, &app, LIMITS);
        assert_eq!(became, Became::Up);
        assert_eq!(std::fs::read(&exe).unwrap(), NO_PROGRAM);
    }

    #[test]
    fn one_the_user_has_started_that_ends_too_is_taken_back() {
        let _alone = event_alone();
        let dir = tempfile::tempdir().unwrap();
        let (exe, of) = places(dir.path());
        let app = format!("mcsm-test-{}-ends-too", std::process::id());
        let ours = first(&format!("{app}-before"));
        let users = first(&app);
        let ends = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs(3));
            drop(users);
        });
        let limits = [Duration::from_secs(20), Duration::from_secs(15)];
        let became = exchange_of(&of, ours, &app, limits);
        ends.join().unwrap();
        assert_eq!(became, Became::TakenBack);
        assert_eq!(std::fs::read(&exe).unwrap(), b"old");
    }

    /// The new one does not come up, and something holds it while the one before
    /// is to have its place back.
    #[test]
    fn a_version_that_cannot_be_put_back_is_not_told_as_put_back_and_is_tried_again() {
        let _alone = event_alone();
        let dir = tempfile::tempdir().unwrap();
        let (exe, of) = places(dir.path());
        let app = format!("mcsm-test-{}-stuck", std::process::id());
        let ours = first(&format!("{app}-before"));
        let users = first(&app);
        let new = exe.clone();
        let holds = std::thread::spawn(move || {
            // Once it is in its place, however long that takes on a busy PC.
            while !std::fs::metadata(&new).is_ok_and(|exe| exe.len() > 3) {
                std::thread::sleep(Duration::from_millis(20));
            }
            // As a scanner does: others may read and run it, and that is all.
            let mut only_reading = std::fs::OpenOptions::new();
            std::os::windows::fs::OpenOptionsExt::share_mode(only_reading.read(true), 1);
            let held = loop {
                // While it is put there it is still held.
                match only_reading.open(&new) {
                    Ok(held) => break held,
                    Err(_) => std::thread::sleep(Duration::from_millis(20)),
                }
            };
            drop(users);
            held
        });
        let limits = [Duration::from_secs(20), Duration::from_secs(15)];

        let became = exchange_of(&of, ours, &app, limits);

        let held = holds.join().unwrap();
        let before = dir.path().join("app.exe.update-old");
        assert_eq!(became, Became::Stuck);
        assert_eq!(std::fs::read(&before).unwrap(), b"old");
        assert!(of.places.to_undo());

        // At the next start, by then let go of.
        drop(held);
        let guard = first(&app);
        let kept = take_back_late(&of.places, &[], guard);
        assert!(kept.is_none(), "the one before has to be started");
        assert_eq!(std::fs::read(&exe).unwrap(), b"old");
        assert!(!of.places.to_undo());
        first(&app);
    }

    #[test]
    fn what_was_to_be_taken_back_is_forgotten_once_another_exe_is_there() {
        let dir = tempfile::tempdir().unwrap();
        let (exe, of) = places(dir.path());
        std::fs::write(dir.path().join("app.exe.update-old"), "older").unwrap();
        // The exe there is not the one of the release that did not come up.
        of.places.note_undo(&of.release).unwrap();
        let guard = first(&format!("mcsm-test-{}-other", std::process::id()));

        let kept = take_back_late(&of.places, &[], guard);

        assert!(kept.is_some());
        assert_eq!(std::fs::read(&exe).unwrap(), b"old");
        assert!(!of.places.to_undo());
    }

    #[test]
    fn the_version_before_goes_once_this_one_has_come_up() {
        let dir = tempfile::tempdir().unwrap();
        let (exe, of) = places(dir.path());
        let before = dir.path().join("app.exe.update-old");
        std::fs::write(&before, "older").unwrap();
        of.places.note_undo(&of.release).unwrap();

        came_up_well(&of.places);

        assert!(!before.exists());
        assert!(!of.places.to_undo());
        assert!(exe.is_file());
    }

    #[test]
    fn one_that_says_it_is_up_is_believed_even_if_it_ends() {
        let _alone = event_alone();
        let event = Event::new(APP).unwrap();
        Origin::Updated(std::process::id()).say_up(APP);
        let mut child = Command::new("cmd").args(["/c", "exit"]).spawn().unwrap();
        child.wait().unwrap();
        assert_eq!(wait(&event, &child, Duration::ZERO), Became::Up);
    }

    /// Two apps may be updated at the same time, by one and the same process id
    /// only in a test: what one says is not heard for the other.
    #[test]
    fn what_one_app_says_is_not_heard_for_another() {
        let _alone = event_alone();
        let event = Event::new(APP).unwrap();
        Origin::Updated(std::process::id()).say_up("mcsm-test-another-app");
        let mut child = Command::new("cmd").args(["/c", "exit"]).spawn().unwrap();
        child.wait().unwrap();
        assert_eq!(wait(&event, &child, Duration::ZERO), Became::TakenBack);
        Origin::Updated(std::process::id()).say_up(APP);
        assert_eq!(wait(&event, &child, Duration::ZERO), Became::Up);
    }

    /// The versions that are out wait on this very name.
    #[test]
    fn the_event_of_the_manager_is_named_as_it_always_was() {
        let named = event_name(crate::APP_ID, 42);
        assert_eq!(named, r"Local\mc-server-manager-42-updated");
    }
}
