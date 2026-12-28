//! The run with administrator rights: how the app starts itself for it, and what it
//! does there.
//!
//! Any program of the user can start it too, with the same question of Windows.
//! What it is given is therefore checked here as if it came from a stranger, and
//! the worst it can do is to let a file named `java.exe` on a drive of this PC be
//! reached at some ports. It reads no settings and writes no file.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, ERROR_CANCELLED, GetLastError, HANDLE, WAIT_OBJECT_0,
};
use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;
use windows_sys::Win32::System::Threading::{
    CreateMutexW, GetExitCodeProcess, WaitForSingleObject,
};
use windows_sys::Win32::UI::Shell::{
    SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW,
    ShellExecuteExW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::SW_HIDE;

use super::place::{Held, hold, hold_java, is_java_path, resolved};
use super::policy::{Policy, plan, reckon};
use super::rules::{Java, OfThisPc, with_com};
use super::{NotAllowed, Wall, wide};
use crate::files::handles::{Identity, identity};
use crate::reach::{PortKey, Proto};
use crate::{Error, Result};

/// What the app is started with to put rules in: this, the path of the
/// `java.exe`, and the ports as `tcp:25565`. Nothing else is taken.
const ALLOW: &str = "--allow-in-firewall";
/// The same, and the user agreed to rules being switched off that block this
/// `java.exe`.
const ALLOW_OVER_BLOCK: &str = "--allow-in-firewall-over-block";
/// More ports than any server has.
pub(super) const MAX_PORTS: usize = 100;
/// How long the run may go on putting rules in. It takes a second or two. What was
/// begun is taken back after that.
const DEADLINE: Duration = Duration::from_secs(45);
/// How long the app waits for its end: longer, so that it hears how it went.
const WAIT_MS: u32 = 75_000;
/// Held by the one such run there can be, for all users of the PC.
const ALONE: &str = r"Global\mc-server-manager-firewall";

/// Which file the app was started from.
static APP: OnceLock<Option<Identity>> = OnceLock::new();

/// Notes which file the app runs from. To be called before anything else, so that
/// [`super::allow`] can tell whether another one has taken its place since.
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

/// The exit code, if the app was started to put rules in. Asked before anything
/// else of the app begins: it opens no window, no settings and no log.
pub fn answer(args: impl Iterator<Item = OsString>) -> Option<i32> {
    answer_with(args, put_in)
}

fn answer_with(
    args: impl Iterator<Item = OsString>,
    work: impl FnOnce(&Path, &[PortKey], bool) -> Result<(), NotAllowed>,
) -> Option<i32> {
    let args: Vec<OsString> = args.collect();
    let (first, rest) = args.split_first()?;
    let over_block = match first.to_str() {
        Some(ALLOW) => false,
        Some(ALLOW_OVER_BLOCK) => true,
        _ => return None,
    };
    let done = match asked(rest) {
        Some((java, ports)) => work(&java, &ports, over_block),
        None => Err(NotAllowed::Failed),
    };
    Some(done.map_or_else(NotAllowed::code, |()| 0))
}

/// What is asked for, if every part of it is as it should be.
fn asked(args: &[OsString]) -> Option<(PathBuf, Vec<PortKey>)> {
    let (java, ports) = args.split_first()?;
    let java = PathBuf::from(java);
    if !is_java_path(&java) || ports.is_empty() || ports.len() > MAX_PORTS {
        return None;
    }
    let mut keys = Vec::with_capacity(ports.len());
    for port in ports {
        let key = port_of(port.to_str()?)?;
        if keys.contains(&key) {
            return None;
        }
        keys.push(key);
    }
    Some((java, keys))
}

/// A port as [`port_text`] writes it, and in no other spelling.
fn port_of(text: &str) -> Option<PortKey> {
    let (proto, number) = text.split_once(':')?;
    let key = PortKey {
        number: number.parse().ok().filter(|number| *number > 0)?,
        proto: match proto {
            "tcp" => Proto::Tcp,
            "udp" => Proto::Udp,
            _ => return None,
        },
    };
    (port_text(key) == text).then_some(key)
}

fn port_text(key: PortKey) -> String {
    let proto = match key.proto {
        Proto::Tcp => "tcp",
        Proto::Udp => "udp",
    };
    format!("{proto}:{}", key.number)
}

/// What follows the name of the program. Between quotes only a quote and the
/// backslashes before one mean something else than themselves, and the path has
/// passed [`is_java_path`]: it holds no quote and ends in `java.exe`.
fn command_line(java: &str, ports: &[PortKey], over_block: bool) -> String {
    let word = if over_block { ALLOW_OVER_BLOCK } else { ALLOW };
    let mut line = format!("{word} \"{java}\"");
    for port in ports {
        line.push(' ');
        line.push_str(&port_text(*port));
    }
    line
}

/// The firewall, as far as putting rules in goes. The tests have one of their own.
pub(super) trait Site {
    type Rule: Clone;

    /// What there is now, with the rules beside those of the policy.
    fn read(&self) -> Option<(Policy, Vec<Self::Rule>)>;
    /// Puts in a rule for the `java.exe` that is off, under a name that no other
    /// has. It can be there although this fails.
    fn add(&self, own: &str, port: PortKey, profiles: i32) -> Option<Self::Rule>;
    fn rename(&self, rule: &Self::Rule, name: &str) -> bool;
    fn switch(&self, rule: &Self::Rule, on: bool) -> bool;
    /// Whether it is on and blocks what comes in to exactly this `java.exe`.
    fn still_blocks(&self, rule: &Self::Rule) -> bool;
    /// Removes the rule of this name. Windows knows no other way to say which.
    fn remove(&self, own: &str) -> bool;
}

/// The way back. All is noted here before it is done.
struct Done<R> {
    /// The rules that were put in: the name of its own that each had first, and the
    /// rule once it was found.
    added: Vec<(String, Option<R>)>,
    /// Rules that were there, and whether they were on.
    switched: Vec<(R, bool)>,
}

/// The name a rule has that lets `port` in. The rule of another Java can have the
/// same.
fn name_of(port: PortKey) -> String {
    let proto = match port.proto {
        Proto::Tcp => "TCP",
        Proto::Udp => "UDP",
    };
    our_name(&format!("{proto} {}", port.number))
}

/// The beginning by which the rules of the app are known, and `rest`.
pub(super) fn our_name(rest: &str) -> String {
    format!("{}: {rest}", crate::APP_NAME)
}

/// A name that no other rule has.
pub(super) fn own_name(port: PortKey) -> String {
    format!("{} {}", name_of(port), uuid::Uuid::new_v4())
}

/// Lets the ports be reached, or leaves the rules as they were. No rule that was
/// there is ever deleted, only switched, so that all can be taken back.
pub(super) fn change<S: Site>(
    site: &S,
    ports: &[PortKey],
    over_block: bool,
    late: &dyn Fn() -> bool,
) -> Result<(), NotAllowed> {
    let mut done = Done {
        added: Vec::new(),
        switched: Vec::new(),
    };
    let went = go_through(site, ports, over_block, late, &mut done);
    if went.is_ok() || take_back(site, &done) {
        went
    } else {
        Err(NotAllowed::Failed)
    }
}

fn go_through<S: Site>(
    site: &S,
    ports: &[PortKey],
    over_block: bool,
    late: &dyn Fn() -> bool,
    done: &mut Done<S::Rule>,
) -> Result<(), NotAllowed> {
    let sure = |went: bool| went.then_some(()).ok_or(NotAllowed::Failed);
    let (policy, rules) = site.read().ok_or(NotAllowed::Failed)?;
    let steps = plan(&policy, ports, over_block)?;
    if steps.is_empty() {
        return Ok(());
    }
    // They are for the kinds of network that are on, so that a PC that is carried
    // elsewhere does not stay open there.
    for port in steps.add {
        sure(!late())?;
        let own = own_name(port);
        done.added.push((own.clone(), None));
        let rule = site.add(&own, port, policy.guarded());
        let rule = rule.ok_or(NotAllowed::Failed)?;
        if let Some((_, noted)) = done.added.last_mut() {
            *noted = Some(rule.clone());
        }
        sure(site.rename(&rule, &name_of(port)))?;
    }
    // Only now that all are there. What blocks is still on, and goes before them.
    for (_, rule) in &done.added {
        sure(!late())?;
        sure(rule.as_ref().is_some_and(|rule| site.switch(rule, true)))?;
    }
    let mut blocks = Vec::new();
    for (at, rule) in rules.into_iter().enumerate() {
        if steps.off.contains(&at) {
            blocks.push(rule);
        } else if steps.on.contains(&at) {
            sure(!late())?;
            done.switched.push((rule.clone(), false));
            sure(site.switch(&rule, true))?;
        }
    }
    for rule in blocks {
        sure(!late())?;
        // It may have been changed since it was read.
        sure(site.still_blocks(&rule))?;
        done.switched.push((rule.clone(), true));
        if !site.switch(&rule, false) {
            // Rules could be put in, so it is this one that cannot be changed.
            return Err(NotAllowed::Managed);
        }
    }
    // Windows says that a rule was put in also where it does not count.
    let (policy, _) = site.read().ok_or(NotAllowed::Failed)?;
    sure(reckon(&policy, ports) == Wall::Open && !late())
}

/// Whether all could be taken back. Goes on where one could not, and first with
/// what blocks.
fn take_back<S: Site>(site: &S, done: &Done<S::Rule>) -> bool {
    let mut all = true;
    for (rule, was_on) in done.switched.iter().rev() {
        all &= site.switch(rule, *was_on);
    }
    for (own, rule) in &done.added {
        if let Some(rule) = rule {
            // Should it stay, it is at least off.
            all &= site.switch(rule, false);
            all &= site.rename(rule, own);
        }
        all &= site.remove(own);
    }
    all
}

/// What the run with administrator rights does.
fn put_in(java: &Path, ports: &[PortKey], over_block: bool) -> Result<(), NotAllowed> {
    let start = Instant::now();
    let _alone = Alone::now(ALONE).ok_or(NotAllowed::Failed)?;
    let held = hold_java(java).ok_or(NotAllowed::JavaPlace)?;
    let java = Java {
        path: java.to_path_buf(),
        id: held.id,
    };
    let late = || start.elapsed() > DEADLINE;
    with_com(|| change(&OfThisPc { java: &java }, ports, over_block, &late))
}

/// Being the only one, for as long as it is kept.
struct Alone(HANDLE);

impl Alone {
    fn now(name: &str) -> Option<Alone> {
        let name = wide(OsStr::new(name));
        // SAFETY: the name ends in a zero. The error is that of the call before.
        let (mutex, error) = unsafe {
            let mutex = CreateMutexW(std::ptr::null(), 0, name.as_ptr());
            (mutex, GetLastError())
        };
        if mutex.is_null() {
            return None;
        }
        let alone = Alone(mutex);
        (error != ERROR_ALREADY_EXISTS).then_some(alone)
    }
}

impl Drop for Alone {
    fn drop(&mut self) {
        // SAFETY: the handle is this value's own and closed only here.
        unsafe { CloseHandle(self.0) };
    }
}

/// Starts the app once more as an administrator, which Windows asks the user
/// about, and waits for its end.
///
/// What is started is the very file this app runs from: it is held from before the
/// question until the new process is there, and compared with what
/// [`note_app`] saw. A program of the user that exchanged it before the app was
/// started is not found out, as with every app that is installed for one user.
pub(super) fn run(
    java: &str,
    ports: &[PortKey],
    over_block: bool,
    owner: Option<isize>,
) -> Result<()> {
    let failed = || Error::Firewall(NotAllowed::Failed);
    let noted = APP.get().copied().flatten().ok_or_else(failed)?;
    let app = std::env::current_exe().ok().and_then(|app| resolved(&app));
    let app = app.ok_or_else(failed)?;
    let held = hold_app(&app, noted).ok_or_else(failed)?;
    let app = wide(app.as_os_str());
    let verb = wide(OsStr::new("runas"));
    let line = wide(OsStr::new(&command_line(java, ports, over_block)));
    // Not where the app happens to stand.
    let mut folder = [0u16; 260];
    // SAFETY: the text has the length that is given.
    let length = unsafe { GetSystemDirectoryW(folder.as_mut_ptr(), folder.len() as u32) };
    if length == 0 || length as usize >= folder.len() {
        return Err(failed());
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
    let refused = with_com(|| unsafe {
        let started = ShellExecuteExW(&mut start) != 0;
        Ok((!started).then(|| GetLastError()))
    });
    drop(held);
    match refused.map_err(Error::Firewall)? {
        Some(ERROR_CANCELLED) => return Err(Error::Cancelled),
        Some(_) => return Err(failed()),
        None if start.hProcess.is_null() => return Err(failed()),
        None => {}
    }
    let mut code = 0;
    // SAFETY: the handle is this function's own and closed once.
    let ended = unsafe {
        let ended = WaitForSingleObject(start.hProcess, WAIT_MS) == WAIT_OBJECT_0
            && GetExitCodeProcess(start.hProcess, &mut code) != 0;
        CloseHandle(start.hProcess);
        ended
    };
    match code.cast_signed() {
        0 if ended => Ok(()),
        code => Err(Error::Firewall(NotAllowed::of_code(code))),
    }
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};

    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::UI::Shell::CommandLineToArgvW;

    use super::super::policy::tests::{GAME, VOICE, blocks, lets, on, policy, rule};
    use super::super::policy::{App, Rule};
    use super::*;

    /// How the C library and Rust take a command line apart.
    fn taken_apart(line: &str) -> Vec<OsString> {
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

    #[test]
    fn what_is_asked_for_arrives_as_it_was_sent() {
        for java in [
            r"C:\Java\bin\java.exe",
            r"D:\내 자바 (25)\bin 'x' & ^ $(a)\java.exe",
            r"C:\a  b\--allow-in-firewall-over-block\JAVA.EXE",
        ] {
            for over_block in [false, true] {
                let args = taken_apart(&command_line(java, &[GAME, VOICE], over_block));
                let mut got = None;
                let code = answer_with(args.into_iter(), |java, ports, over_block| {
                    got = Some((java.to_path_buf(), ports.to_vec(), over_block));
                    Ok(())
                });
                assert_eq!(code, Some(0));
                assert_eq!(got, Some((java.into(), vec![GAME, VOICE], over_block)));
            }
        }
    }

    #[test]
    fn nothing_is_done_if_one_part_is_not_as_it_should_be() {
        const JAVA: &str = r"C:\Java\bin\java.exe";
        let refused = |args: &[&str]| {
            let given = [ALLOW].iter().chain(args).map(OsString::from);
            let code = answer_with(given, |_, _, _| panic!("{args:?} was taken"));
            assert_eq!(code, Some(NotAllowed::Failed.code()));
        };
        refused(&[]);
        refused(&[JAVA]);
        for port in [
            "",
            "25565",
            "tcp",
            "tcp:",
            "tcp:0",
            "tcp:65536",
            "tcp:-1",
            "tcp:+80",
            "tcp:080",
            "tcp: 80",
            "tcp:80 ",
            "tcp:80,81",
            "tcp:80-90",
            "tcp:*",
            "TCP:80",
            "icmp:80",
            "tcp:80:90",
            "--demo",
        ] {
            refused(&[JAVA, port]);
            refused(&[JAVA, "tcp:25565", port]);
        }
        refused(&[JAVA, "tcp:80", "tcp:80"]);
        let many: Vec<String> = (1..=MAX_PORTS + 1).map(|at| format!("udp:{at}")).collect();
        let many = [JAVA].into_iter().chain(many.iter().map(String::as_str));
        refused(&many.collect::<Vec<_>>());
        for java in [
            "",
            "java.exe",
            r"bin\java.exe",
            r"\Java\java.exe",
            r"C:java.exe",
            r"C:\Java\javaw.exe",
            r"C:\Java\java.exe\",
            r"C:\Java\java.exe ",
            r"C:\Java\java.exe.",
            r"C:\Java\..\java.exe",
            r"C:\Java\.\java.exe",
            r"C:\\Java\java.exe",
            r"C:/Java/java.exe",
            r"C:\Java\other.exe:java.exe",
            r"C:\%PATH%\java.exe",
            "C:\\a\nb\\java.exe",
            r#"C:\a"b\java.exe"#,
            r"\\pc\share\java.exe",
            r"\\?\C:\Java\java.exe",
            r"\\.\C:\Java\java.exe",
        ] {
            refused(&[java, "tcp:25565"]);
        }
    }

    #[test]
    fn any_other_start_of_the_app_is_left_alone() {
        for args in [&[][..], &["--demo"], &["--tray", ALLOW], &["--allow"]] {
            let args = args.iter().map(OsString::from);
            assert_eq!(answer_with(args, |_, _, _| panic!("this was taken")), None);
        }
    }

    #[test]
    fn why_it_failed_comes_back_through_the_exit_code() {
        for why in NotAllowed::ALL {
            let args = [ALLOW, r"C:\java.exe", "tcp:1"].map(OsString::from);
            let code = answer_with(args.into_iter(), |_, _, _| Err(why)).unwrap();
            assert_eq!(NotAllowed::of_code(code), why);
        }
        for code in [1, 101, -1_073_741_819] {
            assert_eq!(NotAllowed::of_code(code), NotAllowed::Failed);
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

    #[test]
    fn there_is_one_such_run_at_a_time() {
        let name = format!(r"Local\mcsm-test-{}", uuid::Uuid::new_v4());
        let first = Alone::now(&name).unwrap();
        assert!(Alone::now(&name).is_none());
        drop(first);
        assert!(Alone::now(&name).is_some());
    }

    #[derive(Clone)]
    struct Named {
        id: usize,
        name: String,
        rule: Rule,
    }

    /// A firewall that is none, whose step number `breaks` goes wrong.
    #[derive(Default)]
    struct Fake {
        rules: RefCell<Vec<Named>>,
        steps: Cell<usize>,
        breaks: Cell<Option<usize>>,
        /// The run is over at that step, as when the PC loses its power.
        ends: bool,
        /// Someone changes the rules that block once they were read.
        meddled: bool,
        /// New rules are taken and do not count.
        deaf: bool,
        /// Nothing can be removed.
        keeps: bool,
    }

    impl Fake {
        fn with(rules: Vec<(&str, Rule)>) -> Fake {
            let fake = Fake::default();
            for (name, rule) in rules {
                fake.push(name, rule);
            }
            fake
        }

        fn push(&self, name: &str, rule: Rule) -> usize {
            let mut rules = self.rules.borrow_mut();
            let id = rules.iter().map(|rule| rule.id + 1).max().unwrap_or(0);
            let name = name.to_string();
            rules.push(Named { id, name, rule });
            id
        }

        fn works(&self) -> bool {
            let step = self.steps.replace(self.steps.get() + 1);
            let breaks = self.breaks.get() == Some(step);
            if breaks && self.ends {
                std::panic::resume_unwind(Box::new("over"));
            }
            !breaks
        }

        /// The names of all rules, and which are on.
        fn state(&self) -> Vec<(String, bool)> {
            let rules = self.rules.borrow();
            let state = rules.iter().map(|rule| (rule.name.clone(), rule.rule.on));
            state.collect()
        }

        fn wall(&self) -> Wall {
            let rules = self.rules.borrow();
            let rules = rules.iter().map(|rule| rule.rule.clone());
            reckon(&policy(rules.collect()), &PORTS)
        }

        fn edit(&self, id: usize, edit: impl FnOnce(&mut Named)) {
            let mut rules = self.rules.borrow_mut();
            edit(rules.iter_mut().find(|rule| rule.id == id).unwrap());
        }
    }

    impl Site for Fake {
        type Rule = usize;

        fn read(&self) -> Option<(Policy, Vec<usize>)> {
            let rules = self.rules.borrow();
            let told = rules.iter().map(|rule| rule.rule.clone()).collect();
            let ids = rules.iter().map(|rule| rule.id).collect();
            self.works().then(|| (policy(told), ids))
        }

        fn add(&self, own: &str, port: PortKey, profiles: i32) -> Option<usize> {
            let app = if self.deaf { App::Other } else { App::This };
            let new = rule(false, app, Some(port.proto), &port.number.to_string());
            let id = self.push(own, on(Rule { on: false, ..new }, profiles));
            self.works().then_some(id)
        }

        fn rename(&self, id: &usize, name: &str) -> bool {
            let works = self.works();
            if works {
                self.edit(*id, |rule| rule.name = name.to_string());
            }
            works
        }

        fn switch(&self, id: &usize, on: bool) -> bool {
            let works = self.works();
            if works {
                self.edit(*id, |rule| rule.rule.on = on);
            }
            works
        }

        fn still_blocks(&self, id: &usize) -> bool {
            let mut blocks = self.works();
            self.edit(*id, |rule| {
                if self.meddled {
                    rule.rule.app = App::Other;
                }
                let rule = &rule.rule;
                blocks &= rule.on && rule.blocks && rule.app == App::This;
            });
            blocks
        }

        fn remove(&self, own: &str) -> bool {
            let works = self.works() && !self.keeps;
            if works {
                self.rules.borrow_mut().retain(|rule| rule.name != own);
            }
            works
        }
    }

    const PORTS: [PortKey; 2] = [GAME, VOICE];

    /// Two that block this Java, as Windows makes them, and one of another.
    fn blocked() -> Fake {
        let block = |app, proto| rule(true, app, Some(proto), "*");
        Fake::with(vec![
            ("Java", block(App::This, Proto::Tcp)),
            ("Java", block(App::Other, Proto::Tcp)),
            ("Java", block(App::This, Proto::Udp)),
        ])
    }

    /// `blocked` with the voice chat let in once, which was switched off.
    fn half_done() -> Fake {
        let fake = blocked();
        let own = rule(false, App::This, Some(Proto::Udp), "24454");
        let own = Rule { on: false, ..own };
        fake.push("oli server manager: UDP 24454", on(own, 2));
        fake
    }

    /// `blocked` once the ports are let in.
    fn opened() -> Vec<(String, bool)> {
        let state = [
            ("Java", false),
            ("Java", true),
            ("Java", false),
            ("oli server manager: TCP 25565", true),
            ("oli server manager: UDP 24454", true),
        ];
        state.map(|(name, on)| (name.to_string(), on)).to_vec()
    }

    fn run(fake: &Fake) -> Result<(), NotAllowed> {
        change(fake, &PORTS, true, &|| false)
    }

    #[test]
    fn what_blocks_is_switched_off_and_stays_in_the_list() {
        let fake = blocked();
        assert_eq!(run(&fake), Ok(()));
        assert_eq!(fake.state(), opened());
        assert_eq!(fake.wall(), Wall::Open);
    }

    #[test]
    fn a_rule_that_was_switched_off_is_switched_on_and_not_put_in_again() {
        let fake = half_done();
        assert_eq!(run(&fake), Ok(()));
        let (mut state, mut wanted) = (fake.state(), opened());
        state.sort();
        wanted.sort();
        assert_eq!(state, wanted);
    }

    #[test]
    fn a_step_that_fails_leaves_the_rules_as_they_were() {
        for make in [blocked, half_done] {
            let fake = make();
            run(&fake).unwrap();
            let steps = fake.steps.get();
            assert!(steps > 7, "{steps}");
            for at in 0..steps {
                let fake = make();
                let before = fake.state();
                fake.breaks.set(Some(at));
                assert!(run(&fake).is_err(), "step {at}");
                assert_eq!(fake.state(), before, "step {at}");
            }
        }
    }

    #[test]
    fn a_new_rule_that_cannot_be_removed_is_at_least_off() {
        let steps = {
            let fake = blocked();
            run(&fake).unwrap();
            fake.steps.get()
        };
        // After the first reading, with which nothing was done yet.
        for at in 1..steps {
            let fake = Fake {
                keeps: true,
                ..blocked()
            };
            fake.breaks.set(Some(at));
            assert_eq!(run(&fake), Err(NotAllowed::Failed), "step {at}");
            let state = fake.state();
            assert!(state.len() > 3, "step {at}");
            assert!(state[..3].iter().all(|(_, on)| *on), "{at}: {state:?}");
            assert!(state[3..].iter().all(|(_, on)| !on), "{at}: {state:?}");
        }
    }

    #[test]
    fn a_run_that_is_late_puts_back_what_it_did() {
        // Two are put in and switched on, two that block are switched off, and the
        // last look at the time is after the last reading.
        for steps in 0..=7 {
            let left = Cell::new(steps);
            let late = || left.replace(left.get().max(1) - 1) == 0;
            let fake = blocked();
            let before = fake.state();
            let went = change(&fake, &PORTS, true, &late);
            if steps == 7 {
                assert_eq!((went, fake.state()), (Ok(()), opened()));
            } else {
                assert_eq!(went, Err(NotAllowed::Failed), "after {steps}");
                assert_eq!(fake.state(), before, "after {steps}");
            }
        }
    }

    #[test]
    fn a_rule_that_was_changed_meanwhile_is_not_switched_off() {
        let fake = Fake {
            meddled: true,
            ..blocked()
        };
        let before = fake.state();
        assert_eq!(run(&fake), Err(NotAllowed::Failed));
        assert_eq!(fake.state(), before);
    }

    #[test]
    fn rules_that_do_not_count_are_no_success() {
        let fake = Fake {
            deaf: true,
            ..Fake::default()
        };
        assert_eq!(run(&fake), Err(NotAllowed::Failed));
        assert_eq!(fake.state(), []);
    }

    #[test]
    fn the_next_run_brings_an_interrupted_one_to_its_end() {
        let steps = {
            let fake = blocked();
            run(&fake).unwrap();
            fake.steps.get()
        };
        for at in 0..steps {
            let fake = Fake {
                ends: true,
                ..blocked()
            };
            fake.breaks.set(Some(at));
            let ended = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(&fake)));
            assert!(ended.is_err(), "step {at}");
            fake.breaks.set(None);
            assert_eq!(run(&fake), Ok(()), "step {at}");
            assert_eq!(fake.wall(), Wall::Open);
            // One for each port, whatever was left.
            assert_eq!(fake.state().len(), 5, "step {at}");
        }
    }

    #[test]
    fn nothing_is_touched_if_it_would_not_help() {
        let foreign = || {
            Fake::with(vec![
                ("Java", blocks(App::This, "*")),
                ("other", blocks(App::Any, "*")),
            ])
        };
        for (fake, over_block, why) in [
            (blocked(), false, NotAllowed::ThisJava),
            (foreign(), true, NotAllowed::OtherRule),
        ] {
            let before = fake.state();
            assert_eq!(change(&fake, &PORTS, over_block, &|| false), Err(why));
            assert_eq!((fake.state(), fake.steps.get()), (before, 1));
        }
        let open = Fake::with(vec![("mine", lets(App::This, "*"))]);
        assert_eq!(change(&open, &[GAME], false, &|| false), Ok(()));
        let mine = vec![("mine".to_string(), true)];
        assert_eq!((open.state(), open.steps.get()), (mine, 1));
    }
}
