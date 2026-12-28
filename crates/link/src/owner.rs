//! Which program of this PC has a port.

use std::{
    ffi::OsString,
    net::{IpAddr, Ipv4Addr, SocketAddr},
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
        MIB_UDP6ROW_OWNER_PID, MIB_UDPROW_OWNER_PID, TCP_TABLE_OWNER_PID_LISTENER,
        UDP_TABLE_OWNER_PID,
    },
    Networking::WinSock::{AF_INET, AF_INET6},
    System::Threading::{
        OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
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
    find(listed(port.proto, AF_INET), port.number)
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

fn listed(proto: Proto, family: u16) -> Listed {
    const TCP4: usize = size_of::<MIB_TCPROW_OWNER_PID>() / 4;
    const TCP6: usize = size_of::<MIB_TCP6ROW_OWNER_PID>() / 4;
    const UDP4: usize = size_of::<MIB_UDPROW_OWNER_PID>() / 4;
    const UDP6: usize = size_of::<MIB_UDP6ROW_OWNER_PID>() / 4;
    // The rows are made of numbers of four bytes: here are the places of the address
    // and the port, and the process is the last.
    match (proto, family) {
        (Proto::Tcp, AF_INET6) => rows::<TCP6>(proto, family, 0, 5),
        (Proto::Udp, AF_INET6) => rows::<UDP6>(proto, family, 0, 5),
        (Proto::Tcp, _) => rows::<TCP4>(proto, family, 1, 2),
        (Proto::Udp, _) => rows::<UDP4>(proto, family, 0, 1),
    }
}

fn rows<const N: usize>(proto: Proto, family: u16, address: usize, port: usize) -> Listed {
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
                    let kind = TCP_TABLE_OWNER_PID_LISTENER;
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
    let listed = |family| listed(Proto::Udp, family);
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
