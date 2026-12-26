//! What a server sends and receives, told by a small agent in its Java.
//!
//! The agent, whose sources are in `agent/`, only counts, and sends the sums since
//! the start to a port of 127.0.0.1. Anyone on this PC can send there, so only what
//! has the token of this one start counts.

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
use crate::metrics::Net;
use crate::paths::{Paths, simplified};
use crate::store::write_atomic;
use crate::{APP_ID, Error, Result};

const JAR: &[u8] = include_bytes!("../assets/net-agent.jar");
/// The longest packet there is: the token and two numbers.
const MAX_PACKET: usize = 32 + 2 * 21;
/// After how long without a report nothing is known any more. One comes every two
/// seconds, or every ten where Java is older than 14.
const SILENCE: Duration = Duration::from_secs(25);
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
        /// In bytes a second, lately.
        rate: Net,
        /// In bytes, since the server started.
        total: Net,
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
    /// In bytes, since the server started.
    Total(Net),
    Unsupported(NoNet),
}

/// Reads a packet: `<token> <up> <down>`, or `<token> unsupported` and `java`,
/// `options` or `failed`. `None` if it is anything else.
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
    let (up, down) = said.split_once(' ')?;
    Some(AgentReport::Total(Net {
        up: number(up)?,
        down: number(down)?,
    }))
}

/// The last report of an agent.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Counted {
    at: Instant,
    total: Net,
    rate: Net,
    /// The report the rate was last told at.
    rated: (Instant, Net),
}

impl Counted {
    /// Takes the next sums. They never get less.
    fn next(last: Option<Counted>, at: Instant, total: Net) -> Option<Counted> {
        let Some(last) = last else {
            return Some(Counted {
                at,
                total,
                rate: Net::default(),
                rated: (at, total),
            });
        };
        if total.up < last.total.up || total.down < last.total.down {
            return None;
        }
        let next = Counted { at, total, ..last };
        Some(match rate(last.rated, (at, total)) {
            Some(rate) => Counted {
                rate,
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

/// The average rate between two looks at what was counted. `None` if there was no
/// report for a while.
pub(crate) fn rate_between(
    before: Option<Counted>,
    last: Option<Counted>,
    now: Instant,
) -> Option<Net> {
    let last = last.filter(|last| now.saturating_duration_since(last.at) < SILENCE)?;
    let average = before.and_then(|before| rate((before.at, before.total), (last.at, last.total)));
    Some(average.unwrap_or(last.rate))
}

/// Listens to the agent of one server, from its start to its end. Dropping it ends
/// the thread that does.
pub struct NetAgent {
    port: u16,
    listener: Arc<Listener>,
    state: watch::Receiver<NetState>,
    /// The jar Java is to open, which no one can change or remove meanwhile: without
    /// it Java would not start. Also the folders all users of the PC share, if Java
    /// writes there.
    held: OnceLock<Vec<File>>,
}

struct Listener {
    socket: UdpSocket,
    /// Of this start alone. Never to be shown or logged.
    token: String,
    over: AtomicBool,
    last: Mutex<Option<Counted>>,
    /// After how long without a report nothing is known any more.
    silence: Duration,
}

impl NetAgent {
    /// Begins to listen on a port of 127.0.0.1 that Windows picks.
    pub fn listen() -> Result<NetAgent> {
        NetAgent::with_silence(SILENCE)
    }

    fn with_silence(silence: Duration) -> Result<NetAgent> {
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
            silence,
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
                let (folder, mut held) = provide_folder(paths, dir, program_data)?;
                held.push(jar);
                Ok((folder, held))
            });
        match provided {
            Ok((folder, held)) => {
                // The first ones are as good.
                let _ = self.held.set(held);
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
        loop {
            let known = self.last().map(|last| last.at.elapsed());
            // A moment later, so that it is over then.
            let left = known.map_or(self.silence, |known| self.silence.saturating_sub(known));
            let _ = self.socket.set_read_timeout(Some(left + MIN_TIME));
            let read = self.socket.recv(&mut packet);
            if self.over.load(Ordering::SeqCst) {
                return;
            }
            match read {
                Ok(length) => {
                    if let Some(report) = parse_packet(&self.token, &packet[..length]) {
                        self.take(report, state);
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
            let is_silent = |last: Counted| last.at.elapsed() >= self.silence;
            if self.last().is_some_and(is_silent) {
                tell(state, NetState::Waiting);
            }
        }
    }

    fn take(&self, report: AgentReport, state: &watch::Sender<NetState>) {
        let total = match report {
            AgentReport::Total(total) => total,
            AgentReport::Unsupported(why) => {
                *self.last() = None;
                tell(state, NetState::Unsupported(why));
                return;
            }
        };
        let mut last = self.last();
        if let Some(next) = Counted::next(*last, Instant::now(), total) {
            *last = Some(next);
            drop(last);
            let rate = next.rate;
            tell(state, NetState::Measuring { rate, total });
        }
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

/// Makes the folder for the files of Java, whose server runs in `dir`. Gives how Java
/// is to be told of it, and what is to be held meanwhile.
fn provide_folder(
    paths: &Paths,
    dir: &Path,
    program_data: Option<&Path>,
) -> io::Result<(String, Vec<File>)> {
    let own = std::path::absolute(agent_folder(paths))?;
    if let Some(way) = way_to(&own, dir) {
        std::fs::create_dir_all(own)?;
        return Ok((way, Vec::new()));
    }
    let shared = program_data
        .and_then(|root| Some((root, ascii(&shared_folder(root))?)))
        .ok_or(io::ErrorKind::InvalidFilename)?;
    let held = hold_shared(shared.0).map_err(plain_error)?;
    Ok((shared.1, held))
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

    #[test]
    fn rate_from_totals() {
        let start = Instant::now();
        let first = Counted::next(None, start, net(500, 0)).unwrap();
        assert_eq!((first.total, first.rate), (net(500, 0), net(0, 0)));
        let later = start + after(10.0);
        let next = Counted::next(Some(first), later, net(500, 6_400_000)).unwrap();
        assert_eq!(next.rate, net(0, 640_000));
        assert_eq!(
            rate_between(Some(first), Some(next), later),
            Some(net(0, 640_000))
        );
    }

    #[test]
    fn reports_that_come_at_once_make_no_rate() {
        let start = Instant::now();
        let mut last = Counted::next(None, start, net(0, 0));
        last = Counted::next(last, start + after(2.0), net(2000, 0));
        // Held up for ten seconds, and then there together.
        for (at, up) in [(12.0, 3000), (12.0, 9000), (12.001, 12_000)] {
            last = Counted::next(last, start + after(at), net(up, 0));
            assert_eq!(last.unwrap().rate, net(100, 0));
            assert_eq!(last.unwrap().total, net(up, 0));
        }
        // None of the bytes is left out for that.
        last = Counted::next(last, start + after(14.0), net(12_000, 0));
        assert_eq!(last.unwrap().rate, net(4500, 0));
    }

    #[test]
    fn a_lower_total_is_not_taken() {
        let start = Instant::now();
        let last = Counted::next(None, start, net(10, 10));
        for lower in [net(9, 20), net(20, 9), net(0, 0)] {
            assert_eq!(Counted::next(last, start + after(2.0), lower), None);
        }
        assert!(Counted::next(last, start + after(2.0), net(10, 10)).is_some());
        // The largest there are.
        let most = Counted::next(last, start + after(1.0), net(u64::MAX, u64::MAX));
        assert!(most.unwrap().rate.up > u64::MAX / 2);
    }

    #[test]
    fn silence_is_not_zero() {
        let start = Instant::now();
        let first = Counted::next(None, start, net(0, 0));
        let last = Counted::next(first, start + after(2.0), net(2000, 0));
        let at = |seconds| rate_between(first, last, start + after(seconds));
        assert_eq!(at(26.9), Some(net(1000, 0)));
        assert_eq!(at(27.0), None);
        assert_eq!(rate_between(first, None, start), None);
        // One that has nothing to do says so.
        let idle = Counted::next(last, start + after(4.0), net(2000, 0));
        let now = start + after(5.0);
        assert_eq!(rate_between(last, idle, now), Some(net(0, 0)));
    }

    #[test]
    fn the_rate_is_the_average_since_the_last_look() {
        let start = Instant::now();
        let first = Counted::next(None, start, net(0, 0));
        let mut last = first;
        for (at, up) in [(2.0, 8000), (4.0, 8000), (6.0, 8000), (8.0, 8000)] {
            last = Counted::next(last, start + after(at), net(up, 0));
        }
        let now = start + after(8.5);
        assert_eq!(last.unwrap().rate, net(0, 0));
        assert_eq!(rate_between(first, last, now), Some(net(1000, 0)));
        // Without a look before, or a report since, the last rate is all there is.
        assert_eq!(rate_between(None, last, now), Some(net(0, 0)));
        assert_eq!(rate_between(last, last, now), Some(net(0, 0)));
    }

    #[test]
    fn an_agent_that_falls_silent_is_waited_for() {
        let agent = NetAgent::with_silence(MIN_TIME).unwrap();
        let mut state = agent.state();
        let other = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let send = |text: String| {
            let to = (Ipv4Addr::LOCALHOST, agent.port);
            other.send_to(text.as_bytes(), to).unwrap();
        };
        let start = Instant::now();
        let token = &agent.listener.token;
        for (n, chatter) in [(1, false), (2, true)] {
            send(format!("{token} {n} {n}"));
            let mut until = |is_waiting: bool| {
                while (*state.borrow_and_update() == NetState::Waiting) != is_waiting {
                    assert!(start.elapsed() < Duration::from_secs(30));
                    // Others who send do not hide it.
                    if chatter && is_waiting {
                        send("x 1 1".to_string());
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
            };
            until(false);
            until(true);
        }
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
