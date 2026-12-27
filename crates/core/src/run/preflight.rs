//! What is looked at before a server is started.

use std::io::{self, Read};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, ToSocketAddrs};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::AsRawSocket;
use std::path::{Path, PathBuf};

use tokio::net::TcpSocket;
use windows_sys::Win32::Networking::WinSock::{SO_EXCLUSIVEADDRUSE, SOL_SOCKET, setsockopt};
use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};

use super::args::{SOURCE, arg_files, split_args};
use crate::config::{Properties, level_name, load};
use crate::files::handles::open_plain;
use crate::http::Artifact;
use crate::install::{Log4jFix, inside, launch_files, pings};
use crate::model::{JavaChoice, LaunchSpec, Server};
use crate::store::read_up_to;
use crate::{Error, Result};

/// The largest `eula.txt` that is read, as when a folder is added.
const MAX_EULA: u64 = 64 * 1024;
const DEFAULT_PORT: u16 = 25565;
const DEFAULT_MAX_PLAYERS: u32 = 20;
/// The largest file against the hole in Log4j. Mojang's have some 1,200 bytes.
pub(super) const MAX_LOG4J_FILE: usize = 64 * 1024;
/// Longest folder Windows starts a process in, in UTF-16 units, whatever else it
/// allows long paths for.
const MAX_FOLDER: usize = 258;
/// Longest path of a file that Java's launcher opens, in UTF-16 units: the jar and
/// the files of arguments. That is so too where Windows allows programs more.
const MAX_LAUNCH_FILE: usize = 259;

/// Why a server was not started.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Problem {
    /// Another program uses the port.
    PortBusy {
        port: u16,
    },
    /// Another server of ours, called `server`, uses the port or is about to.
    PortUsedBy {
        port: u16,
        server: String,
    },
    /// The PC has less memory left than the server may take: what it is given and
    /// what Java needs beside that.
    LowMemory {
        need_mb: u32,
        free_mb: u32,
    },
    /// The Java the user chose is not there. Any other one is downloaded.
    JavaMissing {
        path: PathBuf,
    },
    /// A file the server is started from, or that the user's own options name with
    /// `@`, is not in its folder.
    FilesMissing {
        file: String,
    },
    /// The file that closes the hole in the server's Log4j is not in its folder as
    /// Mojang made it, and could not be put there.
    Log4jFile {
        file: String,
    },
    EulaNotAccepted,
}

/// What the server's own files say.
pub(super) struct Inspected {
    pub(super) problems: Vec<Problem>,
    pub(super) settings: AtStart,
}

/// What `server.properties` says when a server is started, which counts until it
/// ends.
#[derive(Debug, Clone)]
pub(super) struct AtStart {
    /// Where the server will listen. `None` if that cannot be told.
    pub(super) address: Option<SocketAddr>,
    /// The port it was told to listen at. With 0 Windows picks one.
    pub(super) port: u16,
    /// Whether it answers who wants to know how it stands, once it is ready.
    pub(super) answers: bool,
    /// Its `level-name`, as it is written there.
    pub(super) world: String,
    pub(super) max_players: u32,
}

/// Whether Java can be started in `dir`, a full path, with what is there: Windows
/// has to take the folder, and Java's launcher the path of each of its files.
pub(crate) fn can_start_in(dir: &Path, launch: &LaunchSpec) -> bool {
    length(dir) <= MAX_FOLDER && launch_files(launch).iter().all(|file| opens(dir, file))
}

/// Whether Java's launcher can open `file`, a path from `dir`.
fn opens(dir: &Path, file: &str) -> bool {
    length(dir) + 1 + file.encode_utf16().count() <= MAX_LAUNCH_FILE
}

/// How long a full path is, in UTF-16 units. The long prefix some are spelled with
/// does not count.
fn length(dir: &Path) -> usize {
    let units: Vec<u16> = dir.as_os_str().encode_wide().collect();
    let starts = |prefix: &str| {
        units
            .iter()
            .copied()
            .take(prefix.len())
            .eq(prefix.encode_utf16())
    };
    let prefix = if starts(r"\\?\UNC\") {
        // It stands for `\\`.
        6
    } else if starts(r"\\?\") {
        4
    } else {
        0
    };
    units.len() - prefix
}

/// Whether `artifact`, a file against the hole in Log4j, is in `dir` as it was made.
/// By its bytes: a folder can come from someone else, with a file that only has the
/// name.
fn has_log4j_file(dir: &Path, artifact: &Artifact) -> bool {
    let limit = MAX_LOG4J_FILE as u64;
    artifact.hash.as_ref().is_some_and(|hash| {
        open_plain(&dir.join(&artifact.file_name))
            .and_then(|file| hash.matches(file.take(limit)))
            .unwrap_or(false)
    })
}

/// Reads the server's files, and changes none. `fix` is what the server needs against
/// the hole in Log4j: without it the server would run with that open. May have to look up the name of an
/// address, which takes time.
pub(super) fn inspect(server: &Server, fix: Option<&Log4jFix>) -> Result<Inspected> {
    let Server { dir, config } = server;
    let mut problems = Vec::new();
    let mut files = launch_files(&config.launch).to_vec();
    // Java ends at once if one of these is missing.
    for file in arg_files(&split_args(&config.jvm_args)?) {
        if !opens(dir, file) {
            return Err(Error::PathTooLong(dir.clone()));
        }
        files.push(file.to_string());
    }
    for file in files {
        if !dir.join(inside(dir, &file, SOURCE)?).is_file() {
            problems.push(Problem::FilesMissing { file });
        }
    }
    if let Some(Log4jFix::ConfigFile { artifact }) = fix
        && !has_log4j_file(dir, artifact)
    {
        problems.push(Problem::Log4jFile {
            file: artifact.file_name.clone(),
        });
    }

    let eula = dir.join("eula.txt");
    let accepted = match read_up_to(&eula, MAX_EULA) {
        Ok(text) => Properties::parse(&text)
            .get("eula")
            .is_some_and(|value| value.eq_ignore_ascii_case("true")),
        Err(error) if error.kind() == io::ErrorKind::NotFound => false,
        Err(source) => return Err(Error::Io { path: eula, source }),
    };
    if !accepted {
        problems.push(Problem::EulaNotAccepted);
    }

    if let JavaChoice::Custom { path } = &config.java {
        // Another path would be looked for elsewhere on the PC.
        if !(path.is_absolute() && path.is_file()) {
            problems.push(Problem::JavaMissing { path: path.clone() });
        } else if !path
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("exe"))
        {
            // A script would be handed to another program.
            return Err(Error::NotJava(path.clone()));
        }
    }
    let settings = load(dir)?;
    let max_players = settings.get("max-players");
    Ok(Inspected {
        problems,
        settings: AtStart {
            address: address(&settings),
            port: port(&settings),
            answers: answers(&config.game, &settings),
            world: level_name(&settings).to_string(),
            max_players: max_players
                .and_then(|max| max.parse().ok())
                .unwrap_or(DEFAULT_MAX_PLAYERS),
        },
    })
}

/// Whether a server of this version, with these settings, answers a ping.
fn answers(game: &str, settings: &Properties) -> bool {
    // Minecraft takes all but `true` for no.
    let off = |value: &str| !value.eq_ignore_ascii_case("true");
    pings(game) && !settings.get("enable-status").is_some_and(off)
}

/// Where the server in `dir` is told to listen when it is started next: the port,
/// and the address as `AtStart` has it, but `None` for a name. That is not looked up
/// before the user starts the server: who made the folder could learn of it.
pub(super) fn next_listening(dir: &Path) -> Result<(u16, Option<IpAddr>)> {
    let settings = load(dir)?;
    let ip = numeric_address(&settings).map(|address| address.ip());
    Ok((port(&settings), ip))
}

fn port(settings: &Properties) -> u16 {
    // Minecraft takes the default for what is no number.
    let port = settings.get("server-port");
    port.and_then(|port| port.parse().ok())
        .unwrap_or(DEFAULT_PORT)
}

/// The address a server is told to listen at if that is one of numbers, or every one.
fn numeric_address(settings: &Properties) -> Option<SocketAddr> {
    let port = port(settings);
    // With 0 Windows picks a free one.
    if port == 0 {
        return None;
    }
    let ip = settings.get("server-ip").unwrap_or_default();
    if ip.is_empty() {
        return Some((Ipv4Addr::UNSPECIFIED, port).into());
    }
    if let Ok(ip) = ip.parse::<IpAddr>() {
        return Some((ip, port).into());
    }
    // With the interface it counts on.
    format!("[{ip}]:{port}").parse().ok()
}

/// The address a server is told to listen at. Looks a name up.
fn address(settings: &Properties) -> Option<SocketAddr> {
    let port = port(settings);
    let numeric = numeric_address(settings);
    if numeric.is_some() || port == 0 {
        return numeric;
    }
    let ip = settings.get("server-ip").unwrap_or_default();
    let found: Vec<SocketAddr> = match (ip, port).to_socket_addrs() {
        Ok(found) => found.collect(),
        // The server will say so itself.
        Err(_) => return None,
    };
    // Java prefers those.
    let old = found.iter().find(|address| address.is_ipv4());
    old.or(found.first()).copied()
}

/// Whether a server could listen at `address`. Nothing listens there meanwhile, so
/// the firewall asks no one.
pub(super) fn is_free(address: SocketAddr) -> bool {
    match try_bind(address) {
        Ok(()) => true,
        // Denied if someone has it for themselves, Windows included.
        Err(error) => {
            let taken = [io::ErrorKind::AddrInUse, io::ErrorKind::PermissionDenied];
            if taken.contains(&error.kind()) {
                return false;
            }
            // Such as an address this PC does not have. The server will say so.
            tracing::warn!(kind = %error.kind(), "cannot check the port");
            true
        }
    }
}

fn try_bind(address: SocketAddr) -> io::Result<()> {
    let socket = match address {
        SocketAddr::V4(_) => TcpSocket::new_v4()?,
        SocketAddr::V6(_) => TcpSocket::new_v6()?,
    };
    // As Java does. Without it Windows lets two programs share a port when only one
    // of them names an address.
    let on = 1i32;
    // SAFETY: the socket is open, and `on` is as large as is said.
    let set = unsafe {
        setsockopt(
            socket.as_raw_socket() as usize,
            SOL_SOCKET,
            SO_EXCLUSIVEADDRUSE,
            (&raw const on).cast(),
            size_of_val(&on) as i32,
        )
    };
    if set != 0 {
        return Err(io::Error::last_os_error());
    }
    socket.bind(address)
}

/// The memory of the PC no one uses, in MB. `None` if Windows does not say.
pub(super) fn free_memory_mb() -> Option<u32> {
    let mut status = MEMORYSTATUSEX {
        dwLength: size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    // SAFETY: `status` says how large it is.
    if unsafe { GlobalMemoryStatusEx(&mut status) } == 0 {
        return None;
    }
    u32::try_from(status.ullAvailPhys / (1024 * 1024)).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_address_is_the_one_the_server_takes() {
        let of = |text: &str| address(&Properties::parse(text.as_bytes()));
        let at = |text: &str| Some(text.parse::<SocketAddr>().unwrap());
        assert_eq!(of(""), at("0.0.0.0:25565"));
        assert_eq!(of("server-port=25570\nserver-ip="), at("0.0.0.0:25570"));
        assert_eq!(of("server-port=x"), at("0.0.0.0:25565"));
        assert_eq!(of("server-port=1\nserver-ip=127.0.0.2"), at("127.0.0.2:1"));
        assert_eq!(of("server-port=1\nserver-ip=\\:\\:1"), at("[::1]:1"));
        assert_eq!(of("server-port=1\nserver-ip=localhost"), at("127.0.0.1:1"));
        // Also with the interface it counts on named.
        let scoped = of("server-port=1\nserver-ip=fe80\\:\\:1%1").map(|at| at.ip());
        assert_eq!(scoped, Some("fe80::1".parse().unwrap()));
        assert_eq!(of("server-port=0"), None);
    }

    #[test]
    fn which_servers_answer() {
        let with = |game: &str, text: &str| answers(game, &Properties::parse(text.as_bytes()));
        for game in ["1.7", "1.7.10", "13w41a", "14w02a", "26.4.1", "", "mine"] {
            assert!(with(game, ""), "{game}");
            assert!(with(game, "enable-status=TRUE"), "{game}");
            assert!(!with(game, "enable-status=false"), "{game}");
        }
        for game in ["1.2.5", "1.6.4", "13w40b", "12w30a"] {
            assert!(!with(game, ""), "{game}");
        }
    }

    #[test]
    fn the_long_prefix_does_not_count() {
        for (prefix, plain) in [("", 0), (r"\\?\", 0), (r"\\?\UNC\", 2)] {
            let dir =
                |units: usize| PathBuf::from(format!("{prefix}{}", "가".repeat(units - plain)));
            assert_eq!(length(&dir(258)), 258, "{prefix}");
        }
    }

    #[test]
    fn java_has_to_open_what_it_starts() {
        let dir = |units: usize| PathBuf::from("가".repeat(units));
        let jar = |file: &str| LaunchSpec::Jar { file: file.into() };
        let files = |files: [&str; 2]| LaunchSpec::ArgFiles {
            files: files.map(String::from).to_vec(),
        };
        // With the separator before it.
        for (longest, launch) in [
            (248, jar("server.jar")),
            (251, jar("서버의.jar")),
            (236, files(["a.txt", "libraries/win_args.txt"])),
        ] {
            assert!(can_start_in(&dir(longest), &launch), "{launch:?}");
            assert!(!can_start_in(&dir(longest + 1), &launch), "{launch:?}");
        }
    }

    #[test]
    fn windows_tells_the_free_memory() {
        assert!(free_memory_mb().is_some_and(|free| free > 0));
    }
}
