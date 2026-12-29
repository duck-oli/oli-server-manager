//! What a server sends and receives, told by a small agent in its Java.
//!
//! The agent, whose sources are in `agent/`, only counts, and sends the sums since
//! the start to a port of 127.0.0.1. Anyone on this PC can send there, so only what
//! has the token of this one start counts.

mod folder;

use std::fs::File;
use std::io::{self, Read};
use std::net::{Ipv4Addr, UdpSocket};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Component, Path, PathBuf, Prefix};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};
use tokio::sync::watch;
use uuid::Uuid;
use windows_sys::Win32::Globalization::{
    CP_ACP, CP_UTF8, GetACP, WC_NO_BEST_FIT_CHARS, WideCharToMultiByte,
};
use windows_sys::Win32::Networking::WinSock::WSAEMSGSIZE;
use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ;

use crate::install::private;
use crate::metrics::{Net, NetRead};
use crate::paths::{Paths, simplified};
use crate::store::write_atomic;
use crate::{APP_ID, Error, Result};

pub(crate) use folder::{StartFolder, clean};

const JAR: &[u8] = include_bytes!("../assets/net-agent.jar");
/// The longest packet there is: the token and three numbers.
const MAX_PACKET: usize = 32 + 2 * 21 + PARTIAL.len() + 20;
/// Follows the sums if they are not all there was, with how often some were lost.
const PARTIAL: &str = " partial ";
/// After how long without a report nothing is known any more. One comes every
/// second, or every ten where Java is older than 14.
const SILENCE: Duration = Duration::from_secs(25);
/// After how long an agent that says nothing is taken to have failed. A server that
/// starts can keep it waiting.
const GIVE_UP: Duration = Duration::from_secs(120);
/// The shortest time a rate is told of. Reports that were held up come at once.
const MIN_TIME: Duration = Duration::from_millis(500);
const FOLDER: &str = "net-agent";
/// How long a socket that does not work is left alone.
const RETRY: Duration = Duration::from_millis(100);
/// Longest path every Java opens, in UTF-16 units.
const MAX_PATH: usize = 259;

/// What is known of what a server sends and receives.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum NetState {
    /// Nothing yet, or nothing any more.
    #[default]
    Waiting,
    Measuring {
        /// In bytes a second, lately. `None` if some were lost meanwhile.
        rate: Option<Net>,
        /// In bytes, since the server started.
        total: Net,
        /// Whether that is all there was. Once it is not it never is again.
        complete: bool,
    },
    /// It cannot be told for this server as it was started.
    Unsupported(NoNet),
}

/// Why the network of a server cannot be measured.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoNet {
    /// Its Java cannot do it. That of Adoptium can.
    Java,
    /// The user's own options for Java are in the way: a recording of their own, an
    /// archive of classes, or fewer modules.
    Options,
    /// Something went wrong.
    Failed,
}

/// What one packet says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentReport {
    Total {
        /// In bytes, since the server started.
        total: Net,
        /// How often some were or may have been lost. They are not in the sums.
        gaps: u64,
    },
    Unsupported(NoNet),
}

/// Reads a packet: `<token> <up> <down>`, with `partial <gaps>` after it if some were
/// lost, or `<token> unsupported` and `java`, `options` or `failed`. `None` if it is
/// anything else.
pub fn parse_packet(token: &str, p: &[u8]) -> Option<AgentReport> {
    if p.len() > MAX_PACKET {
        return None;
    }
    let text = std::str::from_utf8(p).ok()?;
    let said = text.strip_prefix(token)?.strip_prefix(' ')?;
    if let Some(why) = said.strip_prefix("unsupported ") {
        return Some(AgentReport::Unsupported(match why {
            "java" => NoNet::Java,
            "options" => NoNet::Options,
            "failed" => NoNet::Failed,
            _ => return None,
        }));
    }
    let number = |text: &str| -> Option<u64> {
        let digits = text.bytes().all(|byte| byte.is_ascii_digit());
        digits.then(|| text.parse().ok())?
    };
    let (sums, gaps) = match said.split_once(PARTIAL) {
        Some((sums, gaps)) => (sums, number(gaps).filter(|&gaps| gaps > 0)?),
        None => (said, 0),
    };
    let (up, down) = sums.split_once(' ')?;
    Some(AgentReport::Total {
        total: Net {
            up: number(up)?,
            down: number(down)?,
        },
        gaps,
    })
}

/// The last report of an agent.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Counted {
    at: Instant,
    total: Net,
    gaps: u64,
    rate: Option<Net>,
    /// The report the rate was last told at.
    rated: (Instant, Net),
}

impl Counted {
    /// Takes the next sums. Nothing in a report ever gets less.
    fn next(last: Option<Counted>, at: Instant, total: Net, gaps: u64) -> Option<Counted> {
        let Some(last) = last.filter(|last| last.gaps <= gaps) else {
            return last.is_none().then_some(Counted {
                at,
                total,
                gaps,
                rate: (gaps == 0).then(Net::default),
                rated: (at, total),
            });
        };
        if total.up < last.total.up || total.down < last.total.down {
            return None;
        }
        let next = Counted {
            at,
            total,
            gaps,
            ..last
        };
        // What was lost would be missing in the rate.
        if gaps != last.gaps {
            return Some(Counted {
                rate: None,
                rated: (at, total),
                ..next
            });
        }
        Some(match rate(last.rated, (at, total)) {
            Some(rate) => Counted {
                rate: Some(rate),
                rated: (at, total),
                ..next
            },
            None => next,
        })
    }
}

/// The average between two sums, or `None` if there is no time between them.
fn rate((from, before): (Instant, Net), (to, after): (Instant, Net)) -> Option<Net> {
    let time = to.saturating_duration_since(from);
    if time < MIN_TIME {
        return None;
    }
    let a_second = |before: u64, after: u64| {
        let bytes = after.saturating_sub(before) as f64;
        (bytes / time.as_secs_f64()).round() as u64
    };
    Some(Net {
        up: a_second(before.up, after.up),
        down: a_second(before.down, after.down),
    })
}

/// The average rate between the report that was told of last, `told`, and the newest
/// one, which takes its place. So nothing is told of twice, and what cannot be told
/// yet is part of the next rate.
///
/// `None` if there is no newer report, or one that came at once with it, if none came
/// for a while, and if some bytes between the two were lost.
pub(crate) fn rate_since(
    told: &mut Option<Counted>,
    newest: Option<Counted>,
    now: Instant,
) -> Option<Net> {
    let newest = newest?;
    if now.saturating_duration_since(newest.at) >= SILENCE {
        return None;
    }
    let Some(before) = told.filter(|before| before.gaps == newest.gaps) else {
        *told = Some(newest);
        return None;
    };
    let rate = rate((before.at, before.total), (newest.at, newest.total))?;
    *told = Some(newest);
    Some(rate)
}

/// What a reading knows of the network, by the newest report there is. `told` is as
/// with `rate_since`.
pub(crate) fn net_since(
    told: &mut Option<Counted>,
    newest: Option<Counted>,
    now: Instant,
) -> NetRead {
    let before = *told;
    match rate_since(told, newest, now) {
        Some(rate) => {
            let since = before.map_or(now, |before| before.at);
            NetRead::New(rate, now.saturating_duration_since(since))
        }
        // The next report is to come yet.
        None if before.is_some()
            && *told == before
            && newest.is_some_and(|newest| now.saturating_duration_since(newest.at) < SILENCE) =>
        {
            NetRead::Awaited
        }
        None => NetRead::Unknown,
    }
}

/// Listens to the agent of one server, from its start to its end. Dropping it ends
/// the thread that does.
pub struct NetAgent {
    port: u16,
    listener: Arc<Listener>,
    state: watch::Receiver<NetState>,
    /// The jar Java is to open, which no one can change or remove meanwhile: without
    /// it Java would not start. And the folder for its files.
    held: OnceLock<(File, Arc<StartFolder>)>,
}

struct Listener {
    socket: UdpSocket,
    /// Of this start alone. Never to be shown or logged.
    token: String,
    over: AtomicBool,
    last: Mutex<Option<Counted>>,
    limits: Limits,
}

/// After how long without a report what is known changes.
#[derive(Clone, Copy)]
struct Limits {
    /// Nothing is known any more.
    silence: Duration,
    /// The agent has failed.
    give_up: Duration,
}

impl NetAgent {
    /// Begins to listen on a port of 127.0.0.1 that Windows picks.
    pub fn listen() -> Result<NetAgent> {
        NetAgent::with_limits(Limits {
            silence: SILENCE,
            give_up: GIVE_UP,
        })
    }

    fn with_limits(limits: Limits) -> Result<NetAgent> {
        let failed = |source| Error::Io {
            path: PathBuf::from("127.0.0.1"),
            source,
        };
        let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).map_err(failed)?;
        let port = socket.local_addr().map_err(failed)?.port();
        let listener = Arc::new(Listener {
            socket,
            // 16 random bytes, but for six bits that say so.
            token: Uuid::new_v4().simple().to_string(),
            over: AtomicBool::new(false),
            last: Mutex::default(),
            limits,
        });
        let (tell, state) = watch::channel(NetState::Waiting);
        let ear = listener.clone();
        std::thread::Builder::new()
            .name("net agent".to_string())
            .spawn(move || ear.listen(&tell))
            .map_err(failed)?;
        Ok(NetAgent {
            port,
            listener,
            state,
            held: OnceLock::new(),
        })
    }

    /// The option that has the Java of a server in `dir` load the agent:
    /// `-javaagent:<jar>=<port>,<token>,` and the folder for Java's files. That one is
    /// in `program_data` if Java could not write to the app's own.
    ///
    /// `None` if that could keep Java from starting, since the jar cannot be written
    /// or its path is not one that every Java can open, or if there is no such folder.
    /// Also when asked again: the folder is for one start.
    pub fn jvm_arg(
        &self,
        paths: &Paths,
        dir: &Path,
        program_data: Option<&Path>,
    ) -> Option<String> {
        let hash = Sha256::digest(JAR);
        let name: String = hash[..4].iter().map(|byte| format!("{byte:02x}")).collect();
        let jar = paths.agent.join(format!("net-agent-{name}.jar"));
        let jar = std::path::absolute(jar).ok()?;
        let path = jar.to_str().filter(|_| opens_everywhere(&jar))?;
        let provided = std::fs::create_dir_all(&paths.agent)
            .and_then(|()| provide(&jar))
            .and_then(|jar| {
                let (way, folder) = provide_folder(paths, dir, program_data)?;
                Ok((way, (jar, Arc::new(folder))))
            });
        match provided {
            Ok((folder, held)) => {
                self.held.set(held).ok()?;
                let (port, token) = (self.port, &self.listener.token);
                Some(format!("-javaagent:{path}={port},{token},{folder}"))
            }
            Err(error) => {
                tracing::warn!(kind = %error.kind(), "cannot provide what measures the network");
                None
            }
        }
    }

    /// What is known, now and from now on.
    pub fn state(&self) -> watch::Receiver<NetState> {
        self.state.clone()
    }

    /// The folder for the files of Java, once there is an option that names it.
    pub(crate) fn folder(&self) -> Option<Arc<StartFolder>> {
        self.held.get().map(|(_, folder)| folder.clone())
    }

    pub(crate) fn last(&self) -> Option<Counted> {
        *self.listener.last()
    }
}

impl Drop for NetAgent {
    fn drop(&mut self) {
        self.listener.over.store(true, Ordering::SeqCst);
        // Wakes the thread. If this fails it wakes by itself after a while.
        let address = (Ipv4Addr::LOCALHOST, self.port);
        let _ = self.listener.socket.send_to(&[], address);
    }
}

impl Listener {
    fn listen(&self, state: &watch::Sender<NetState>) {
        let mut packet = [0; MAX_PACKET + 1];
        // Since the start, or the last report.
        let mut heard = Instant::now();
        loop {
            let limit = match *state.borrow() {
                NetState::Measuring { .. } => self.limits.silence,
                _ => self.limits.give_up,
            };
            let left = limit.saturating_sub(heard.elapsed());
            // A moment later, so that it is over then.
            let _ = self.socket.set_read_timeout(Some(left + MIN_TIME));
            let read = self.socket.recv(&mut packet);
            if self.over.load(Ordering::SeqCst) {
                return;
            }
            match read {
                Ok(length) => {
                    if let Some(report) = parse_packet(&self.token, &packet[..length])
                        && self.take(report, state)
                    {
                        heard = Instant::now();
                    }
                }
                Err(error) => {
                    let harmless = [io::ErrorKind::TimedOut, io::ErrorKind::WouldBlock];
                    // Windows says so of a packet that is too long.
                    let is_long = error.raw_os_error() == Some(WSAEMSGSIZE);
                    if !is_long && !harmless.contains(&error.kind()) {
                        std::thread::sleep(RETRY);
                    }
                }
            }
            // Whoever else sends does not hide that the agent does not.
            let silent = heard.elapsed();
            let now = *state.borrow();
            if matches!(now, NetState::Measuring { .. }) && silent >= self.limits.silence {
                tell(state, NetState::Waiting);
            }
            if now == NetState::Waiting && silent >= self.limits.give_up {
                tell(state, NetState::Unsupported(NoNet::Failed));
            }
        }
    }

    /// Whether the report is one an agent sends.
    fn take(&self, report: AgentReport, state: &watch::Sender<NetState>) -> bool {
        let (total, gaps) = match report {
            AgentReport::Total { total, gaps } => (total, gaps),
            AgentReport::Unsupported(why) => {
                *self.last() = None;
                tell(state, NetState::Unsupported(why));
                return true;
            }
        };
        let mut last = self.last();
        let Some(next) = Counted::next(*last, Instant::now(), total, gaps) else {
            return false;
        };
        *last = Some(next);
        drop(last);
        let known = NetState::Measuring {
            rate: next.rate,
            total,
            complete: gaps == 0,
        };
        tell(state, known);
        true
    }

    fn last(&self) -> MutexGuard<'_, Option<Counted>> {
        self.last.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Changes the state if it is another one.
fn tell(state: &watch::Sender<NetState>, new: NetState) {
    state.send_if_modified(|old| std::mem::replace(old, new) != new);
}

/// Where the agents have Java keep its files, each server in a folder of its own.
pub(crate) fn agent_folder(paths: &Paths) -> PathBuf {
    paths.tmp.join(FOLDER)
}

/// `agent_folder` where Java cannot write to that one, in a place all users of the PC
/// share.
pub(crate) fn shared_folder(program_data: &Path) -> PathBuf {
    program_data.join(APP_ID).join(FOLDER)
}

/// Makes the shared folder and holds it. The files tell the addresses of players, so
/// no other user may read them.
pub(crate) fn hold_shared(program_data: &Path) -> Result<Vec<File>> {
    private::make_closed(program_data, &shared_folder(program_data))
}

/// Makes the folder for the files of Java, whose server runs in `dir`, and gives how
/// Java is to be told of it.
fn provide_folder(
    paths: &Paths,
    dir: &Path,
    program_data: Option<&Path>,
) -> io::Result<(String, StartFolder)> {
    let own = std::path::absolute(agent_folder(paths))?;
    let (way, folder) = if let Some(way) = way_to(&own, dir) {
        std::fs::create_dir_all(&own)?;
        (way, StartFolder::make(&own, Vec::new(), false)?)
    } else {
        let none = io::ErrorKind::InvalidFilename;
        let root = program_data.ok_or(none)?;
        let shared = shared_folder(root);
        let way = ascii(&shared).ok_or(none)?;
        let held = hold_shared(root).map_err(plain_error)?;
        (way, StartFolder::make(&shared, held, true)?)
    };
    Ok((format!(r"{way}\{}", folder.name()), folder))
}

/// How a server in `dir` names `folder` with nothing but ASCII: elsewhere the recorder
/// of Java writes nothing, and does not say so. From inside a user's folder their
/// name can be left out. `None` if there is no such way.
fn way_to(folder: &Path, dir: &Path) -> Option<String> {
    if let Some(folder) = ascii(folder) {
        return Some(folder);
    }
    let dir = simplified(std::path::absolute(dir).ok()?);
    let same = |a: &Component, b: &Component| {
        let [a, b] = [a, b].map(|part| part.as_os_str().to_string_lossy().to_lowercase());
        a == b
    };
    let common = folder.components().zip(dir.components());
    let common = common.take_while(|(a, b)| same(a, b)).count();
    // The drive and its root at least.
    if common < 2 {
        return None;
    }
    let up = dir.components().skip(common).map(|_| Component::ParentDir);
    let way: PathBuf = up.chain(folder.components().skip(common)).collect();
    if way.as_os_str().is_empty() {
        return Some(".".to_string());
    }
    ascii(&way)
}

fn ascii(path: &Path) -> Option<String> {
    let text = path.to_str().filter(|text| text.is_ascii())?;
    Some(text.to_string())
}

/// Without the path, which can hold the user's name.
fn plain_error(error: Error) -> io::Error {
    match error {
        Error::Io { source, .. } => source,
        Error::UnsafeFolder(_) => io::ErrorKind::PermissionDenied.into(),
        Error::Link { .. } => io::ErrorKind::NotADirectory.into(),
        Error::InUse { .. } => io::ErrorKind::ResourceBusy.into(),
        other => io::Error::other(other),
    }
}

/// Opens the jar, which is written if it is not there as it should be. What is
/// opened stays as it is until it is closed.
fn provide(jar: &Path) -> io::Result<File> {
    let open = || -> io::Result<Option<File>> {
        let mut file = File::options()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .open(jar)?;
        let mut found = Vec::with_capacity(JAR.len() + 1);
        let limit = JAR.len() as u64 + 1;
        (&mut file).take(limit).read_to_end(&mut found)?;
        // All of it, which tells more than a hash of it.
        Ok((found == JAR).then_some(file))
    };
    if let Ok(Some(file)) = open() {
        return Ok(file);
    }
    write_atomic(jar, JAR).map_err(plain_error)?;
    open()?.ok_or_else(|| io::ErrorKind::InvalidData.into())
}

/// Whether every Java from 8 on opens an agent at this path. Up to 17 they read their
/// command line in the code page of Windows. An option ends its path at the first
/// `=`, and a class path at a `;`.
fn opens_everywhere(jar: &Path) -> bool {
    let on_a_drive = matches!(jar.components().next(),
        Some(Component::Prefix(prefix)) if matches!(prefix.kind(), Prefix::Disk(_)));
    let Some(text) = jar.to_str() else {
        return false;
    };
    on_a_drive
        && text.encode_utf16().count() <= MAX_PATH
        && !text.contains(['=', ';'])
        && is_in_code_page(text)
}

fn is_in_code_page(text: &str) -> bool {
    // SAFETY: takes nothing.
    if text.is_ascii() || unsafe { GetACP() } == CP_UTF8 {
        return true;
    }
    let units: Vec<u16> = text.encode_utf16().collect();
    let mut replaced = 0;
    // SAFETY: the text is as long as is said, nothing is written but `replaced`, which
    // outlives the call, and the default character may be missing.
    let length = unsafe {
        WideCharToMultiByte(
            CP_ACP,
            WC_NO_BEST_FIT_CHARS,
            units.as_ptr(),
            units.len() as i32,
            std::ptr::null_mut(),
            0,
            std::ptr::null(),
            &mut replaced,
        )
    };
    length > 0 && replaced == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn net(up: u64, down: u64) -> Net {
        Net { up, down }
    }

    fn after(seconds: f64) -> Duration {
        Duration::from_secs_f64(seconds)
    }

    fn next(last: Option<Counted>, at: Instant, up: u64, gaps: u64) -> Option<Counted> {
        Counted::next(last, at, net(up, 0), gaps)
    }

    #[test]
    fn rate_from_totals() {
        let start = Instant::now();
        let first = Counted::next(None, start, net(500, 0), 0);
        let counted = first.unwrap();
        assert_eq!(
            (counted.total, counted.rate),
            (net(500, 0), Some(net(0, 0)))
        );
        let later = start + after(10.0);
        let next = Counted::next(first, later, net(500, 6_400_000), 0);
        assert_eq!(next.unwrap().rate, Some(net(0, 640_000)));
        let mut told = first;
        assert_eq!(rate_since(&mut told, next, later), Some(net(0, 640_000)));
    }

    #[test]
    fn reports_that_come_at_once_make_no_rate() {
        let start = Instant::now();
        let first = next(None, start, 0, 0);
        let mut last = next(first, start + after(2.0), 2000, 0);
        let mut told = last;
        // Held up for ten seconds, and then there together.
        for (at, up) in [(12.0, 3000), (12.0, 9000), (12.001, 12_000)] {
            last = next(last, start + after(at), up, 0);
            assert_eq!(last.unwrap().rate, Some(net(100, 0)));
            assert_eq!(last.unwrap().total, net(up, 0));
        }
        // None of the bytes is left out for that.
        last = next(last, start + after(14.0), 12_000, 0);
        assert_eq!(last.unwrap().rate, Some(net(4500, 0)));

        // Nor by someone who looks in between.
        let soon = next(told, start + after(2.1), 3000, 0);
        assert_eq!(rate_since(&mut told, soon, start + after(2.1)), None);
        let now = start + after(14.0);
        assert_eq!(rate_since(&mut told, last, now), Some(net(833, 0)));
    }

    #[test]
    fn a_lower_total_is_not_taken() {
        let start = Instant::now();
        let last = Counted::next(None, start, net(10, 10), 1);
        let later = start + after(2.0);
        for (lower, gaps) in [
            (net(9, 20), 1),
            (net(20, 9), 1),
            (net(0, 0), 2),
            (net(20, 20), 0),
        ] {
            assert_eq!(Counted::next(last, later, lower, gaps), None);
        }
        assert!(Counted::next(last, later, net(10, 10), 1).is_some());
        // The largest there are.
        let most = Counted::next(last, start + after(1.0), net(u64::MAX, u64::MAX), 1);
        assert!(most.unwrap().rate.unwrap().up > u64::MAX / 2);
    }

    #[test]
    fn silence_is_not_zero() {
        let start = Instant::now();
        let first = next(None, start, 0, 0);
        let last = next(first, start + after(2.0), 2000, 0);
        let at = |seconds| rate_since(&mut first.clone(), last, start + after(seconds));
        assert_eq!(at(26.9), Some(net(1000, 0)));
        assert_eq!(at(27.0), None);
        assert_eq!(rate_since(&mut first.clone(), None, start), None);
        // One that has nothing to do says so.
        let idle = next(last, start + after(4.0), 2000, 0);
        let now = start + after(5.0);
        assert_eq!(rate_since(&mut last.clone(), idle, now), Some(net(0, 0)));
    }

    #[test]
    fn no_traffic_is_told_of_twice() {
        let start = Instant::now();
        let first = next(None, start, 0, 0);
        let mut told = None;
        // The first look finds nothing to compare with.
        assert_eq!(rate_since(&mut told, first, start), None);
        let burst = next(first, start + after(10.0), 8000, 0);
        assert_eq!(burst.unwrap().rate, Some(net(800, 0)));
        let look = |told: &mut _, counted, at| rate_since(told, counted, start + after(at));
        assert_eq!(look(&mut told, burst, 10.5), Some(net(800, 0)));
        // Nothing new by the next look, though the last rate is not zero.
        assert_eq!(look(&mut told, burst, 20.4), None);
        // All of the time between the two counts then.
        let late = next(burst, start + after(20.5), 8000, 0);
        let later = next(late, start + after(30.5), 28_500, 0);
        assert_eq!(look(&mut told, later, 30.6), Some(net(1000, 0)));
    }

    #[test]
    fn a_rate_is_not_told_over_a_gap() {
        let start = Instant::now();
        let first = next(None, start, 0, 0);
        let whole = next(first, start + after(2.0), 2000, 0);
        let gap = next(whole, start + after(4.0), 2100, 1);
        assert_eq!(gap.unwrap().rate, None);
        let mut told = whole;
        assert_eq!(rate_since(&mut told, gap, start + after(4.0)), None);
        // The next interval is whole again, even though the sums never are.
        let next_one = next(gap, start + after(6.0), 6100, 1);
        assert_eq!(next_one.unwrap().rate, Some(net(2000, 0)));
        let now = start + after(6.0);
        assert_eq!(rate_since(&mut told, next_one, now), Some(net(2000, 0)));
        // Also a second gap, and one that is there in the first report.
        let again = next(next_one, start + after(8.0), 6200, 2);
        assert_eq!(again.unwrap().rate, None);
        assert_eq!(next(None, start, 5, 3).unwrap().rate, None);
    }

    #[test]
    fn an_agent_that_falls_silent_is_waited_for() {
        let agent = NetAgent::with_limits(Limits {
            silence: MIN_TIME,
            give_up: 2 * MIN_TIME,
        })
        .unwrap();
        let mut state = agent.state();
        let other = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let send = |text: String| {
            let to = (Ipv4Addr::LOCALHOST, agent.port);
            other.send_to(text.as_bytes(), to).unwrap();
        };
        let start = Instant::now();
        let token = &agent.listener.token;
        let failed = NetState::Unsupported(NoNet::Failed);
        let mut until = |wanted: &dyn Fn(NetState) -> bool, chatter: bool| {
            while !wanted(*state.borrow_and_update()) {
                assert!(start.elapsed() < Duration::from_secs(60));
                // Others who send do not hide it.
                if chatter {
                    send("x 1 1".to_string());
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        // One that never says anything.
        until(&|state| state == failed, false);
        assert!(start.elapsed() >= 2 * MIN_TIME);
        for (n, chatter) in [(1, false), (2, true)] {
            // A report brings it back.
            send(format!("{token} {n} {n}"));
            until(&|state| matches!(state, NetState::Measuring { .. }), false);
            until(&|state| state == NetState::Waiting, chatter);
            until(&|state| state == failed, chatter);
        }
        // What the agent said itself stays.
        send(format!("{token} unsupported java"));
        let java = NetState::Unsupported(NoNet::Java);
        until(&|state| state == java, false);
        std::thread::sleep(4 * MIN_TIME);
        until(&|state| state == java, false);
    }

    #[test]
    fn the_way_to_a_folder_that_is_all_ascii() {
        let app = Path::new(r"C:\Users\홍 길동\AppData\tmp");
        for (server, way) in [
            (r"C:\Users\홍 길동\a", Some(r"..\AppData\tmp")),
            (r"c:\users\홍 길동\내 서버\a", Some(r"..\..\AppData\tmp")),
            (r"\\?\C:\Users\홍 길동\a", Some(r"..\AppData\tmp")),
            (r"C:\Users\홍 길동\AppData\tmp", Some(".")),
            (r"C:\servers\a", None),
            (r"D:\servers\a", None),
            (r"\\nas\C\Users\홍 길동\a", None),
        ] {
            let found = way_to(app, Path::new(server));
            assert_eq!(found.as_deref(), way, "{server}");
        }
        let plain = r"C:\Users\a b\tmp";
        let found = way_to(Path::new(plain), Path::new(r"D:\a"));
        assert_eq!(found.as_deref(), Some(plain));
    }

    #[test]
    fn only_paths_that_every_java_opens() {
        for (path, opens) in [
            (r"C:\Users\a b\net.jar", true),
            (r"C:\100% #1!+&^,'~\net.jar", true),
            (r"C:\a=b\net.jar", false),
            (r"C:\a;b\net.jar", false),
            (r"\\nas\home\net.jar", false),
            (r"\\?\C:\a\net.jar", false),
            (r"a\net.jar", false),
        ] {
            assert_eq!(opens_everywhere(Path::new(path)), opens, "{path}");
        }
        let of_length = |length: usize| PathBuf::from(format!(r"C:\{}", "a".repeat(length - 3)));
        assert!(opens_everywhere(&of_length(259)));
        assert!(!opens_everywhere(&of_length(260)));
    }
}
