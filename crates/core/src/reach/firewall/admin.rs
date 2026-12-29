//! The run with administrator rights that puts rules in and takes the app's own
//! away: what the app is started with for it, see `elevated`, and what it does
//! there.
//!
//! Any program of the user can start it too, with the same question of Windows.
//! What it is given is therefore checked here as if it came from a stranger, and
//! the worst it can do is to let a file named `java.exe` on a drive of this PC be
//! reached at some ports, or no more by a rule of the app. It reads no settings and
//! writes no file.

use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE};
use windows_sys::Win32::System::Threading::CreateMutexW;

use super::place::is_java_path;
use super::policy::{Policy, plan, reckon};
use super::rules::{Java, OfThisPc, with_com};
use super::{NotAllowed, Wall, hold_same};
use crate::elevated::{self, Ended, wide};
use crate::files::handles::Identity;
use crate::reach::{PortKey, Proto};
use crate::{Error, Result};

/// What the app is started with to put rules in: this, the path of the
/// `java.exe`, which file it is as `file:1:2:3`, and the ports as `tcp:25565`. Then the ports that the app's own rules
/// are to let in no more, as `close:tcp:25565`. Nothing else is taken.
const ALLOW: &str = "--allow-in-firewall";
/// The same, and the user agreed to rules being switched off that block this
/// `java.exe`.
const ALLOW_OVER_BLOCK: &str = "--allow-in-firewall-over-block";
/// What the app is started with to take its own rules for one port away: this, the
/// path of the `java.exe`, which file it is, and the port.
const CLOSE: &str = "--close-in-firewall";
/// What stands before a port that is to be closed beside others that are opened.
const TO_CLOSE: &str = "close:";
/// More ports than any server has.
pub(super) const MAX_PORTS: usize = 100;
/// How long the run may go on putting rules in. It takes a second or two. What was
/// begun is taken back after that.
const DEADLINE: Duration = Duration::from_secs(45);
/// How long the app waits for its end: longer, so that it hears how it went.
const WAIT: Duration = Duration::from_secs(75);
/// Held by the one such run there can be, for all users of the PC.
const ALONE: &str = r"Global\mc-server-manager-firewall";

/// What the run is to do for one `java.exe`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Wish {
    Open {
        ports: Vec<PortKey>,
        /// Rules that block this `java.exe` are switched off for it.
        over_block: bool,
        /// Those that the app's own rules are to let in no more.
        close: Vec<PortKey>,
    },
    /// The app's own rules for this port go.
    Close(PortKey),
}

/// The exit code, if the app was started to change rules.
pub(crate) fn answer(args: &[OsString]) -> Option<i32> {
    answer_with(args, work)
}

fn answer_with(
    args: &[OsString],
    work: impl FnOnce(&Java, &Wish) -> Result<(), NotAllowed>,
) -> Option<i32> {
    let (first, rest) = args.split_first()?;
    let word = first.to_str()?;
    if ![ALLOW, ALLOW_OVER_BLOCK, CLOSE].contains(&word) {
        return None;
    }
    let done = match asked(word, rest) {
        Some((java, wish)) => work(&java, &wish),
        None => Err(NotAllowed::Failed),
    };
    Some(done.map_or_else(NotAllowed::code, |()| 0))
}

/// What is asked for, if every part of it is as it should be.
fn asked(word: &str, args: &[OsString]) -> Option<(Java, Wish)> {
    let [java, file, rest @ ..] = args else {
        return None;
    };
    let java = Java {
        path: PathBuf::from(java),
        id: file_of(file.to_str()?)?,
    };
    if !is_java_path(&java.path) {
        return None;
    }
    if word == CLOSE {
        let [port] = rest else {
            return None;
        };
        return Some((java, Wish::Close(port_of(port.to_str()?)?)));
    }
    let (mut ports, mut close) = (Vec::new(), Vec::new());
    for port in rest {
        let text = port.to_str()?;
        let (list, key) = match text.strip_prefix(TO_CLOSE) {
            Some(text) => (&mut close, port_of(text)?),
            // Those to close come last.
            None if !close.is_empty() => return None,
            None => (&mut ports, port_of(text)?),
        };
        if list.len() == MAX_PORTS {
            return None;
        }
        list.push(key);
    }
    let all: HashSet<&PortKey> = ports.iter().chain(&close).collect();
    let each_once = all.len() == ports.len() + close.len();
    let over_block = word == ALLOW_OVER_BLOCK;
    (each_once && !ports.is_empty()).then_some((
        java,
        Wish::Open {
            ports,
            over_block,
            close,
        },
    ))
}

/// Which file it is, as [`file_text`] writes it, and in no other spelling.
fn file_of(text: &str) -> Option<Identity> {
    let mut parts = text.strip_prefix("file:")?.split(':');
    let id = (
        parts.next()?.parse().ok()?,
        parts.next()?.parse().ok()?,
        parts.next()?.parse().ok()?,
    );
    (file_text(id) == text).then_some(id)
}

fn file_text((volume, file, created): Identity) -> String {
    format!("file:{volume}:{file}:{created}")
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
fn command_line(java: &str, file: Identity, wish: &Wish) -> String {
    let (word, open, close) = match wish {
        Wish::Close(port) => (CLOSE, std::slice::from_ref(port), &[][..]),
        Wish::Open {
            ports,
            over_block,
            close,
        } => {
            let word = if *over_block { ALLOW_OVER_BLOCK } else { ALLOW };
            (word, &ports[..], &close[..])
        }
    };
    let mut line = format!("{word} \"{java}\" {}", file_text(file));
    for port in open {
        line.push(' ');
        line.push_str(&port_text(*port));
    }
    for port in close {
        line.push(' ');
        line.push_str(TO_CLOSE);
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
    /// The port that it lets in now, if it is the app's own, see [`Rule::own_port`].
    ///
    /// [`Rule::own_port`]: super::policy::Rule::own_port
    fn own_port(&self, rule: &Self::Rule) -> Option<PortKey>;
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

/// Does what is wished for, or leaves the rules as they were.
fn grant<S: Site>(site: &S, wish: &Wish, late: &dyn Fn() -> bool) -> Result<(), NotAllowed> {
    match wish {
        Wish::Close(port) => take_away(site, &[*port], late),
        Wish::Open {
            ports,
            over_block,
            close,
        } => {
            change(site, ports, *over_block, late)?;
            // Friends can come in, which is what was asked for. What stays is told
            // of by the page, and is there for the next run.
            if !close.is_empty() {
                let _ = take_away(site, close, late);
            }
            Ok(())
        }
    }
}

/// Takes the app's own rules away that let these ports in, or leaves all as they
/// were. They are switched off first, which can be taken back, and leave the list
/// once none is on: one that stays there then does nothing.
pub(super) fn take_away<S: Site>(
    site: &S,
    ports: &[PortKey],
    late: &dyn Fn() -> bool,
) -> Result<(), NotAllowed> {
    let sure = |went: bool| went.then_some(()).ok_or(NotAllowed::Failed);
    let (policy, rules) = site.read().ok_or(NotAllowed::Failed)?;
    let own = policy.rules.iter().map(|rule| rule.own_port());
    let own: Vec<(S::Rule, PortKey)> = rules
        .into_iter()
        .zip(own)
        .filter_map(|(rule, port)| Some((rule, port.filter(|port| ports.contains(port))?)))
        .collect();
    let mut off = 0;
    let mut switch_off = || {
        for (rule, port) in &own {
            sure(!late())?;
            // It may have been changed since it was read.
            sure(site.own_port(rule) == Some(*port))?;
            off += 1;
            if !site.switch(rule, false) {
                return Err(NotAllowed::Managed);
            }
        }
        let (policy, _) = site.read().ok_or(NotAllowed::Failed)?;
        sure(!policy.ours().iter().any(|port| ports.contains(port)))
    };
    if let Err(why) = switch_off() {
        let mut all = true;
        for (rule, _) in own[..off].iter().rev() {
            all &= site.switch(rule, true);
        }
        return Err(if all { why } else { NotAllowed::Failed });
    }
    for (rule, port) in &own {
        // Windows removes by the name, which another rule can have too.
        let name = own_name(*port);
        if site.rename(rule, &name) && !site.remove(&name) {
            site.rename(rule, &name_of(*port));
        }
    }
    Ok(())
}

/// Lets the ports be reached, or leaves the rules as they were. No rule that was
/// there is deleted by this, only switched, so that all can be taken back.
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
fn work(java: &Java, wish: &Wish) -> Result<(), NotAllowed> {
    let start = Instant::now();
    let _alone = Alone::now(ALONE).ok_or(NotAllowed::Failed)?;
    // The one the user agreed to: another can have come to its place since.
    let _held = hold_same(java)?;
    let late = || start.elapsed() > DEADLINE;
    with_com(|| grant(&OfThisPc { java }, wish, &late))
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

/// Has the app do it with administrator rights, and waits for its end. The question
/// of Windows comes in front of the window `owner`.
pub(super) fn run(java: &Java, wish: &Wish, owner: Option<isize>) -> Result<()> {
    let path = java.path.to_str().filter(|_| is_java_path(&java.path));
    let path = path.ok_or(Error::Firewall(NotAllowed::JavaPlace))?;
    let line = command_line(path, java.id, wish);
    came_to(elevated::run(&line, WAIT, owner))
}

fn came_to(ended: Ended) -> Result<()> {
    match ended {
        Ended::Code(0) => Ok(()),
        Ended::Code(code) => Err(Error::Firewall(NotAllowed::of_code(code))),
        Ended::Cancelled => Err(Error::Cancelled),
        Ended::NotStarted | Ended::NoAnswer => Err(Error::Firewall(NotAllowed::Failed)),
    }
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};

    use super::super::policy::tests::{GAME, VOICE, blocks, lets, on, policy, rule};
    use super::super::policy::{App, Rule};
    use super::*;
    use crate::elevated::tests::taken_apart;

    const THIS: Identity = (1, 2, u64::MAX);
    const FILE: &str = "file:1:2:18446744073709551615";

    /// Two ports that nobody needs any more.
    const MAP: PortKey = PortKey {
        number: 8100,
        proto: Proto::Tcp,
    };
    const OLD: PortKey = PortKey {
        number: 25565,
        proto: Proto::Udp,
    };

    fn open(over_block: bool, close: &[PortKey]) -> Wish {
        Wish::Open {
            ports: PORTS.to_vec(),
            over_block,
            close: close.to_vec(),
        }
    }

    #[test]
    fn what_is_asked_for_arrives_as_it_was_sent() {
        for java in [
            r"C:\Java\bin\java.exe",
            r"D:\내 자바 (25)\bin 'x' & ^ $(a)\java.exe",
            r"C:\a  b\--allow-in-firewall-over-block\JAVA.EXE",
        ] {
            for wish in [
                open(false, &[]),
                open(true, &[]),
                open(true, &[MAP, OLD]),
                Wish::Close(VOICE),
            ] {
                let args = taken_apart(&command_line(java, THIS, &wish));
                let mut got = None;
                let code = answer_with(&args, |java, wish| {
                    got = Some((java.clone(), wish.clone()));
                    Ok(())
                });
                assert_eq!(code, Some(0));
                let java = Java {
                    path: java.into(),
                    id: THIS,
                };
                assert_eq!(got, Some((java, wish)));
            }
        }
    }

    #[test]
    fn nothing_is_done_if_one_part_is_not_as_it_should_be() {
        const JAVA: &str = r"C:\Java\bin\java.exe";
        let refused_as = |given: &[&str]| {
            let args: Vec<_> = given.iter().map(OsString::from).collect();
            let code = answer_with(&args, |_, _| panic!("{given:?} was taken"));
            assert_eq!(code, Some(NotAllowed::Failed.code()));
        };
        // Which file it is comes after the path, and has to be there.
        for word in [ALLOW, CLOSE] {
            refused_as(&[word, JAVA, "tcp:80"]);
            refused_as(&[word, FILE, JAVA, "tcp:80"]);
            for file in [
                "",
                "file:",
                "file:1:2",
                "file:1:2:3:4",
                "file:1:2:03",
                "file:1:2:+3",
                "file:1:2:",
                "file:4294967296:2:3",
                "FILE:1:2:3",
                "1:2:3",
            ] {
                refused_as(&[word, JAVA, file, "tcp:80"]);
            }
        }
        let refused_to = |word: &str, args: &[&str]| {
            let mut args = args.to_vec();
            args.insert(args.len().min(1), FILE);
            let given: Vec<_> = [word].iter().chain(&args).map(OsString::from).collect();
            let code = answer_with(&given, |_, _| panic!("{word} {args:?} was taken"));
            assert_eq!(code, Some(NotAllowed::Failed.code()));
        };
        let refused = |args: &[&str]| refused_to(ALLOW, args);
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
            refused(&[JAVA, "tcp:25565", &format!("{TO_CLOSE}{port}")]);
            refused_to(CLOSE, &[JAVA, port]);
        }
        // Closing alone has a word of its own, for one port.
        refused(&[JAVA, "close:tcp:80"]);
        refused(&[JAVA, "close:tcp:80", "tcp:81"]);
        refused(&[JAVA, "tcp:80", "close:tcp:80"]);
        refused(&[JAVA, "tcp:80", "close:tcp:81", "close:tcp:81"]);
        refused(&[JAVA, "tcp:80", "close:close:tcp:81"]);
        refused_to(CLOSE, &[]);
        refused_to(CLOSE, &[JAVA]);
        refused_to(CLOSE, &[JAVA, "close:tcp:80"]);
        refused_to(CLOSE, &[JAVA, "tcp:80", "tcp:81"]);
        refused_to(CLOSE, &["java.exe", "tcp:80"]);
        refused(&[JAVA, "tcp:80", "tcp:80"]);
        // Asked for twice, also in both ways.
        for word in [ALLOW, ALLOW_OVER_BLOCK, CLOSE] {
            refused(&[JAVA, "tcp:80", word]);
            refused(&[JAVA, "tcp:80", word, JAVA, "tcp:81"]);
        }
        let many: Vec<String> = (1..=MAX_PORTS + 1).map(|at| format!("udp:{at}")).collect();
        let many = [JAVA].into_iter().chain(many.iter().map(String::as_str));
        refused(&many.collect::<Vec<_>>());
        let many: Vec<String> = (1..=MAX_PORTS + 1)
            .map(|at| format!("close:udp:{at}"))
            .collect();
        let many = [JAVA, "tcp:1"]
            .into_iter()
            .chain(many.iter().map(String::as_str));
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
            let args: Vec<_> = args.iter().map(OsString::from).collect();
            assert_eq!(answer_with(&args, |_, _| panic!("this was taken")), None);
        }
    }

    #[test]
    fn why_it_failed_comes_back_through_the_exit_code() {
        for why in NotAllowed::ALL {
            let args = [ALLOW, r"C:\java.exe", FILE, "tcp:1"].map(OsString::from);
            let code = answer_with(&args, |_, _| Err(why)).unwrap();
            assert_eq!(NotAllowed::of_code(code), why);
        }
        for code in [1, 101, -1_073_741_819] {
            assert_eq!(NotAllowed::of_code(code), NotAllowed::Failed);
        }
    }

    #[test]
    fn only_a_run_that_ended_well_let_the_ports_in() {
        assert!(came_to(Ended::Code(0)).is_ok());
        assert!(matches!(came_to(Ended::Cancelled), Err(Error::Cancelled)));
        for (ended, why) in [
            (Ended::Code(12), NotAllowed::OtherRule),
            (Ended::Code(101), NotAllowed::Failed),
            (Ended::NotStarted, NotAllowed::Failed),
            (Ended::NoAnswer, NotAllowed::Failed),
        ] {
            let told = came_to(ended);
            assert!(matches!(told, Err(Error::Firewall(told)) if told == why));
        }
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

        fn own_port(&self, id: &usize) -> Option<PortKey> {
            let works = self.works();
            let rules = self.rules.borrow();
            let rule = rules.iter().find(|rule| rule.id == *id).unwrap();
            rule.rule.own_port().filter(|_| works && !self.meddled)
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

    /// What a server let in before, twice for one port as on two kinds of network,
    /// beside what is none of the app's rules for this Java.
    fn left_open() -> Fake {
        let own = |port: PortKey, app| rule(false, app, Some(port.proto), &port.number.to_string());
        let theirs = Rule {
            ours: false,
            ..own(MAP, App::This)
        };
        Fake::with(vec![
            ("oli server manager: TCP 25565", own(GAME, App::This)),
            ("oli server manager: TCP 8100", on(own(MAP, App::This), 2)),
            ("oli server manager: TCP 8100", on(own(MAP, App::This), 4)),
            ("oli server manager: TCP 8100", own(MAP, App::Other)),
            ("theirs", theirs),
            ("oli server manager: UDP 25565", own(OLD, App::This)),
        ])
    }

    fn names(fake: &Fake) -> Vec<String> {
        let state = fake.state().into_iter();
        state.map(|(name, on)| format!("{name} {on}")).collect()
    }

    #[test]
    fn closing_a_port_takes_only_the_own_rules_for_it_and_this_java() {
        let fake = left_open();
        assert_eq!(grant(&fake, &Wish::Close(MAP), &|| false), Ok(()));
        let left = [
            "oli server manager: TCP 25565 true",
            "oli server manager: TCP 8100 true",
            "theirs true",
            "oli server manager: UDP 25565 true",
        ];
        assert_eq!(names(&fake), left);
        assert!(fake.rules.borrow()[1].rule.app == App::Other);
        // Nothing is left to do for it.
        assert_eq!(grant(&fake, &Wish::Close(MAP), &|| false), Ok(()));
        assert_eq!(names(&fake), left);
    }

    #[test]
    fn letting_ports_in_also_takes_away_what_nobody_needs() {
        let fake = left_open();
        assert_eq!(grant(&fake, &open(false, &[MAP, OLD]), &|| false), Ok(()));
        let left = [
            "oli server manager: TCP 25565 true",
            "oli server manager: TCP 8100 true",
            "theirs true",
            "oli server manager: UDP 24454 true",
        ];
        assert_eq!(names(&fake), left);
        assert_eq!(fake.wall(), Wall::Open);
        // What is not named stays.
        let fake = left_open();
        assert_eq!(grant(&fake, &open(false, &[]), &|| false), Ok(()));
        assert_eq!(fake.state().len(), 7);
    }

    #[test]
    fn a_closing_that_fails_leaves_the_rules_on_or_at_least_all_off() {
        let steps = {
            let fake = left_open();
            grant(&fake, &Wish::Close(MAP), &|| false).unwrap();
            fake.steps.get()
        };
        let on = |fake: &Fake| {
            let state = fake.state().into_iter();
            state.filter(|(_, on)| *on).count()
        };
        for at in 0..steps {
            let fake = left_open();
            let before = fake.state();
            fake.breaks.set(Some(at));
            match grant(&fake, &Wish::Close(MAP), &|| false) {
                Err(_) => assert_eq!(fake.state(), before, "step {at}"),
                // Only that one could not be taken out of the list.
                Ok(()) => assert_eq!(on(&fake), 4, "step {at}"),
            }
        }
        for fake in [
            Fake {
                meddled: true,
                ..left_open()
            },
            left_open(),
        ] {
            let before = fake.state();
            let late = || !fake.meddled;
            let told = grant(&fake, &Wish::Close(MAP), &late);
            assert_eq!((told, fake.state()), (Err(NotAllowed::Failed), before));
        }
        // Kept in the list, it has its name again and is off.
        let fake = Fake {
            keeps: true,
            ..left_open()
        };
        assert_eq!(grant(&fake, &Wish::Close(MAP), &|| false), Ok(()));
        assert_eq!(names(&fake)[1], "oli server manager: TCP 8100 false");
    }

    #[test]
    fn friends_come_in_also_where_an_old_rule_cannot_be_taken_away() {
        let steps = |close: &[PortKey]| {
            let fake = left_open();
            grant(&fake, &open(false, close), &|| false).unwrap();
            fake.steps.get()
        };
        for at in steps(&[])..steps(&[MAP]) {
            let fake = left_open();
            fake.breaks.set(Some(at));
            assert_eq!(grant(&fake, &open(false, &[MAP]), &|| false), Ok(()));
            assert_eq!(fake.wall(), Wall::Open, "step {at}");
        }
    }
}
