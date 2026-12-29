//! Which program of this PC has a port.

use std::{
    ffi::OsString,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    os::windows::{
        ffi::OsStringExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::Path,
};

use windows_sys::Win32::{
    Foundation::{ERROR_INSUFFICIENT_BUFFER, NO_ERROR},
    NetworkManagement::IpHelper::{
        GetExtendedTcpTable, GetExtendedUdpTable, MIB_TCP6ROW_OWNER_PID, MIB_TCPROW_OWNER_PID,
        MIB_UDP6ROW_OWNER_PID, MIB_UDPROW_OWNER_PID, TCP_TABLE_OWNER_PID_CONNECTIONS,
        TCP_TABLE_OWNER_PID_LISTENER, UDP_TABLE_OWNER_PID,
    },
    Networking::WinSock::{AF_INET, AF_INET6},
    Security::{GetTokenInformation, TOKEN_QUERY, TOKEN_USER, TokenUser},
    System::Threading::{
        GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
        QueryFullProcessImageNameW,
    },
};

use crate::words::{Port, Proto};

/// The number of a process.
#[derive(Debug, PartialEq)]
pub(crate) struct Owner(u32);

/// Windows does not tell who has which port.
#[derive(Debug, PartialEq)]
pub(crate) struct Unknown;

/// Who has this port where 127.0.0.1 comes to. Windows would let two programs have
/// it when one of them listens at every address, and what goes to 127.0.0.1 would no
/// longer come to that one.
pub(crate) fn of(port: Port) -> Result<Option<Owner>, Unknown> {
    // One that listens for both families is listed for each of them, so the old one is
    // enough.
    find(listed(port.proto, AF_INET, false), port.number)
}

/// Whether the program that has the port `from` of this PC, and came from there to a
/// port of the launcher, runs as the Windows user the launcher runs as. Another
/// account of the PC gets into 127.0.0.1 as well, and would go on to the friend's
/// server with what this user was let in for. `false` also where Windows does not
/// tell whose the port is.
pub(crate) fn is_ours(from: SocketAddr, proto: Proto) -> bool {
    // A program that speaks both families, as Java does, is listed with the new one.
    let listed = |family| listed(proto, family, true);
    same_user(from, listed(AF_INET), listed(AF_INET6), user_of)
}

/// The SID of the user of a process, as bytes. `None` if Windows does not tell.
type UserOf = fn(u32) -> Option<Vec<u8>>;

fn same_user(from: SocketAddr, old: Listed, new: Listed, user_of: UserOf) -> bool {
    let (Some(old), Some(new)) = (old, new) else {
        return false;
    };
    let there = |ip: IpAddr| match ip {
        IpAddr::V4(ip) => ip.is_unspecified() || IpAddr::V4(ip) == from.ip(),
        IpAddr::V6(ip) => {
            let mapped = ip.to_ipv4_mapped().map(IpAddr::V4);
            ip.is_unspecified() || ip == Ipv6Addr::LOCALHOST || mapped == Some(from.ip())
        }
    };
    let owners = old.into_iter().chain(new);
    let mut owners = owners.filter(|(at, _)| at.port() == from.port() && there(at.ip()));
    let Some(own) = user_of(std::process::id()) else {
        return false;
    };
    // Each that could be it: where two have the number, both are to be the user's.
    let mut any = false;
    let all = owners.all(|(_, pid)| {
        any = true;
        pid == std::process::id() || user_of(pid).as_ref() == Some(&own)
    });
    any && all
}

/// The SID of the user that the process `pid` runs as.
fn user_of(pid: u32) -> Option<Vec<u8>> {
    // SAFETY: takes no pointers. The handle of this process itself needs no closing,
    // and is not closed: it is a number that means it.
    let process = unsafe {
        if pid == std::process::id() {
            GetCurrentProcess()
        } else {
            OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid)
        }
    };
    if process.is_null() {
        return None;
    }
    let mut token = std::ptr::null_mut();
    // SAFETY: the process is open, and `token` outlives the call.
    let opened = unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) };
    if pid != std::process::id() {
        // SAFETY: the handle is new and belongs to no one else.
        drop(unsafe { OwnedHandle::from_raw_handle(process) });
    }
    if opened == 0 {
        return None;
    }
    // SAFETY: as above.
    let token = unsafe { OwnedHandle::from_raw_handle(token) };
    // A SID has at most 68 bytes. Of `u64` to be aligned.
    let mut user = [0u64; 32];
    let mut size = 0;
    // SAFETY: the room is as large as is said. What is filled in is a `TOKEN_USER`
    // whose SID lies in the same room, and is valid.
    unsafe {
        let told = GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            user.as_mut_ptr().cast(),
            size_of_val(&user) as u32,
            &mut size,
        );
        if told == 0 {
            return None;
        }
        let sid = (*user.as_ptr().cast::<TOKEN_USER>()).User.Sid;
        // Its length: eight bytes and four for each of the numbers it counts.
        let length = 8 + 4 * usize::from(*sid.cast::<u8>().add(1));
        Some(std::slice::from_raw_parts(sid.cast::<u8>(), length).to_vec())
    }
}

/// Where something listens, with the number of the process that does. `None` if
/// Windows does not tell.
type Listed = Option<Vec<(SocketAddr, u32)>>;

fn find(owners: Listed, port: u16) -> Result<Option<Owner>, Unknown> {
    let here = |ip: IpAddr| ip.is_unspecified() || ip == Ipv4Addr::LOCALHOST;
    let mut owners = owners.ok_or(Unknown)?.into_iter();
    let owner = owners.find(|(at, _)| at.port() == port && here(at.ip()));
    Ok(owner.map(|(_, pid)| Owner(pid)))
}

/// What listens, or with `connected` the TCP connections there are. For UDP it is
/// the same.
fn listed(proto: Proto, family: u16, connected: bool) -> Listed {
    const TCP4: usize = size_of::<MIB_TCPROW_OWNER_PID>() / 4;
    const TCP6: usize = size_of::<MIB_TCP6ROW_OWNER_PID>() / 4;
    const UDP4: usize = size_of::<MIB_UDPROW_OWNER_PID>() / 4;
    const UDP6: usize = size_of::<MIB_UDP6ROW_OWNER_PID>() / 4;
    // The rows are made of numbers of four bytes: here are the places of the address
    // and the port, and the process is the last.
    match (proto, family) {
        (Proto::Tcp, AF_INET6) => rows::<TCP6>(proto, family, connected, 0, 5),
        (Proto::Udp, AF_INET6) => rows::<UDP6>(proto, family, connected, 0, 5),
        (Proto::Tcp, _) => rows::<TCP4>(proto, family, connected, 1, 2),
        (Proto::Udp, _) => rows::<UDP4>(proto, family, connected, 0, 1),
    }
}

fn rows<const N: usize>(
    proto: Proto,
    family: u16,
    connected: bool,
    address: usize,
    port: usize,
) -> Listed {
    let new = family == AF_INET6;
    let mut table: Vec<u32> = vec![0; 4096];
    // It can grow between two calls.
    for _ in 0..10 {
        let mut size = (table.len() * 4) as u32;
        let (to, family) = (table.as_mut_ptr().cast(), u32::from(family));
        // SAFETY: the table is as large as `size` says, and both outlive the call.
        let result = unsafe {
            match proto {
                Proto::Tcp => {
                    let kind = if connected {
                        TCP_TABLE_OWNER_PID_CONNECTIONS
                    } else {
                        TCP_TABLE_OWNER_PID_LISTENER
                    };
                    GetExtendedTcpTable(to, &mut size, 0, family, kind, 0)
                }
                Proto::Udp => GetExtendedUdpTable(to, &mut size, 0, family, UDP_TABLE_OWNER_PID, 0),
            }
        };
        match result {
            NO_ERROR => {
                // The number of rows comes first.
                let (all, _) = table[1..].as_chunks::<N>();
                let all = all.iter().take(table[0] as usize);
                // The port is in the byte order of the network, in the lower half.
                let owner = |row: &[u32; N]| {
                    let ip = if new {
                        let mut ip = [0; 16];
                        for (bytes, number) in ip.chunks_mut(4).zip(&row[address..]) {
                            bytes.copy_from_slice(&number.to_ne_bytes());
                        }
                        IpAddr::from(ip)
                    } else {
                        IpAddr::from(row[address].to_ne_bytes())
                    };
                    let port = u16::from_be(row[port] as u16);
                    (SocketAddr::new(ip, port), row[N - 1])
                };
                return Some(all.map(owner).collect());
            }
            ERROR_INSUFFICIENT_BUFFER => table.resize(size as usize / 4 + 256, 0),
            _ => break,
        }
    }
    None
}

/// Whether this program still has any of these UDP ports. `Unknown` also where another
/// program has one by now.
pub(crate) fn has_any(sockets: &[SocketAddr]) -> Result<bool, Unknown> {
    let listed = |family| listed(Proto::Udp, family, false);
    any(sockets, std::process::id(), listed)
}

fn any(sockets: &[SocketAddr], this: u32, listed: impl Fn(u16) -> Listed) -> Result<bool, Unknown> {
    let mut owners = Vec::new();
    for (family, bound) in [
        (AF_INET, sockets.iter().any(SocketAddr::is_ipv4)),
        (AF_INET6, sockets.iter().any(SocketAddr::is_ipv6)),
    ] {
        if bound {
            owners.extend(listed(family).ok_or(Unknown)?);
        }
    }
    let meets = |one: &SocketAddr, other: &SocketAddr| {
        let (ip, others) = (one.ip(), other.ip());
        let same = ip == others || ip.is_unspecified() || others.is_unspecified();
        one.port() == other.port() && one.is_ipv4() == other.is_ipv4() && same
    };
    owners.retain(|(at, _)| sockets.iter().any(|socket| meets(at, socket)));
    if owners.iter().any(|(_, pid)| *pid == this) {
        Ok(true)
    } else if owners.is_empty() && !sockets.is_empty() {
        Ok(false)
    } else {
        Err(Unknown)
    }
}

impl Owner {
    /// The file name of the program, or `None` if Windows does not tell it.
    pub fn program(&self) -> Option<String> {
        // SAFETY: takes no pointers.
        let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, self.0) };
        if process.is_null() {
            return None;
        }
        // SAFETY: the handle is new and belongs to no one else.
        let process = unsafe { OwnedHandle::from_raw_handle(process) };
        let mut path = vec![0u16; 32768];
        let mut length = path.len() as u32;
        // SAFETY: the process is open, and `path` is as long as `length` says.
        let done = unsafe {
            QueryFullProcessImageNameW(process.as_raw_handle(), 0, path.as_mut_ptr(), &mut length)
        };
        if done == 0 {
            return None;
        }
        let path = OsString::from_wide(&path[..length as usize]);
        let name = Path::new(&path).file_name()?;
        Some(name.to_string_lossy().into_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_port_is_taken_by_who_listens_where_127_0_0_1_comes_to() {
        let rows = |ip: [u8; 4]| Some(vec![(SocketAddr::new(ip.into(), 5), 77)]);
        assert_eq!(find(rows([0, 0, 0, 0]), 5), Ok(Some(Owner(77))));
        assert_eq!(find(rows([127, 0, 0, 1]), 5), Ok(Some(Owner(77))));
        assert_eq!(find(rows([127, 0, 0, 2]), 5), Ok(None));
        assert_eq!(find(rows([0, 0, 0, 0]), 6), Ok(None));
        // Not free, but not known.
        assert_eq!(find(None, 5), Err(Unknown));
    }

    #[test]
    fn a_port_is_free_only_if_every_family_was_seen_to_be() {
        let at = |text: &str| text.parse::<SocketAddr>().unwrap();
        let both = [at("0.0.0.0:5"), at("[::]:6")];
        let look = |old: Listed, new: Listed| {
            any(&both, 1, |family| match family {
                AF_INET => old.clone(),
                _ => new.clone(),
            })
        };
        let none = || Some(vec![]);
        let one = |text: &str, pid| Some(vec![(at(text), pid)]);
        assert_eq!(look(none(), none()), Ok(false));
        assert_eq!(look(one("0.0.0.0:7", 1), one("[::]:5", 1)), Ok(false));
        assert_eq!(look(one("0.0.0.0:5", 1), none()), Ok(true));
        assert_eq!(look(none(), one("[::]:6", 1)), Ok(true));
        // Not told, for the one or the other.
        assert_eq!(look(None, none()), Err(Unknown));
        assert_eq!(look(none(), None), Err(Unknown));
        // Another program was faster, at every address or at one.
        assert_eq!(look(one("0.0.0.0:5", 2), none()), Err(Unknown));
        assert_eq!(look(none(), one("[::1]:6", 2)), Err(Unknown));
        // Only what was bound is looked at, and nothing is known of nothing.
        let old = |family| if family == AF_INET { none() } else { None };
        assert_eq!(any(&both[..1], 1, old), Ok(false));
        assert_eq!(any(&[], 1, |_| none()), Err(Unknown));
    }

    #[test]
    fn only_a_program_of_the_same_user_is_let_in() {
        let at = |text: &str| text.parse::<SocketAddr>().unwrap();
        let from = at("127.0.0.1:5");
        let me = std::process::id();
        // The process 7 is another account's, 8 is this user's, and of 9 nothing is told.
        let user_of: UserOf = |pid| match pid {
            7 => Some(vec![1, 1, 7]),
            9 => None,
            _ => Some(vec![1, 1, 8]),
        };
        let let_in = |old: &[(&str, u32)], new: &[(&str, u32)]| {
            let rows = |rows: &[(&str, u32)]| {
                Some(rows.iter().map(|(text, pid)| (at(text), *pid)).collect())
            };
            same_user(from, rows(old), rows(new), user_of)
        };
        assert!(let_in(&[("127.0.0.1:5", me)], &[]));
        assert!(let_in(&[("0.0.0.0:5", 8)], &[]));
        // As Java has its sockets.
        assert!(let_in(&[], &[("[::]:5", 8)]));
        assert!(let_in(&[], &[("[::ffff:127.0.0.1]:5", 8)]));
        // Another port, or another address of this PC, is not what came.
        assert!(let_in(&[("127.0.0.1:6", 7), ("127.0.0.2:5", 7), ("0.0.0.0:5", 8)], &[]));
        for (old, new) in [
            (&[("127.0.0.1:5", 7)][..], &[][..]),
            (&[("0.0.0.0:5", 7)], &[]),
            (&[], &[("[::]:5", 7)]),
            (&[], &[("[::1]:5", 7)]),
            (&[("127.0.0.1:5", 9)], &[]),
            // It could be either.
            (&[("0.0.0.0:5", 8)], &[("[::]:5", 7)]),
            // Nobody has it.
            (&[], &[]),
        ] {
            assert!(!let_in(old, new), "{old:?} {new:?}");
        }
        // Windows does not tell.
        assert!(!same_user(from, None, Some(vec![(from, me)]), user_of));
        assert!(!same_user(from, Some(vec![(from, me)]), None, user_of));
    }

    #[test]
    fn windows_tells_whose_a_port_is_that_something_came_from() {
        // As a game written in Java comes: one socket for both families.
        let both = |kind| {
            let socket = socket2::Socket::new(socket2::Domain::IPV6, kind, None).unwrap();
            socket.set_only_v6(false).unwrap();
            socket
        };
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let to = listener.local_addr().unwrap();
        let plain = std::net::TcpStream::connect(to).unwrap();
        let (_, from) = listener.accept().unwrap();
        assert!(is_ours(from, Proto::Tcp));
        // To such a socket the old addresses are written as new ones.
        let mapped = |at: SocketAddr| match at.ip() {
            IpAddr::V4(ip) => SocketAddr::from((ip.to_ipv6_mapped(), at.port())).into(),
            IpAddr::V6(_) => socket2::SockAddr::from(at),
        };
        let game = both(socket2::Type::STREAM);
        game.connect(&mapped(to)).unwrap();
        let (_, from) = listener.accept().unwrap();
        assert!(is_ours(from, Proto::Tcp), "{from}");
        // Nobody has the port any more.
        let gone = plain.local_addr().unwrap();
        drop((plain, listener));
        assert!(!is_ours(gone, Proto::Tcp));

        let socket = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let to = socket.local_addr().unwrap();
        let voice = both(socket2::Type::DGRAM);
        voice.bind(&at_any()).unwrap();
        voice.send_to(b"x", &mapped(to)).unwrap();
        let (_, from) = socket.recv_from(&mut [0; 1]).unwrap();
        assert!(is_ours(from, Proto::Udp), "{from}");
        assert!(is_ours(to, Proto::Udp));
        assert_eq!(user_of(std::process::id()).unwrap().len() % 4, 0);
        // The process that is none.
        assert_eq!(user_of(0), None);
    }

    fn at_any() -> socket2::SockAddr {
        SocketAddr::from((Ipv6Addr::UNSPECIFIED, 0)).into()
    }

    #[test]
    fn windows_tells_of_both_families() {
        for at in ["127.0.0.1:0", "[::1]:0"] {
            let socket = std::net::UdpSocket::bind(at).unwrap();
            let bound = [socket.local_addr().unwrap()];
            assert_eq!(has_any(&bound), Ok(true), "{at}");
            drop(socket);
            assert_eq!(has_any(&bound), Ok(false), "{at}");
        }
    }
}
