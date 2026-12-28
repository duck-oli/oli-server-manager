//! Which program of this PC has a port.

use std::{
    ffi::OsString,
    net::{Ipv4Addr, SocketAddr, SocketAddrV4},
    os::windows::{
        ffi::OsStringExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::Path,
};

use windows_sys::Win32::{
    Foundation::{ERROR_INSUFFICIENT_BUFFER, NO_ERROR},
    NetworkManagement::IpHelper::{
        GetExtendedTcpTable, GetExtendedUdpTable, MIB_TCPROW_OWNER_PID, MIB_UDPROW_OWNER_PID,
        TCP_TABLE_OWNER_PID_LISTENER, UDP_TABLE_OWNER_PID,
    },
    Networking::WinSock::AF_INET,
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
    // The rows are made of numbers of four bytes: here are the places of the
    // address and the port, and the process is the last. One that listens for both
    // families is listed for each of them, so the old one is enough.
    const TCP: usize = size_of::<MIB_TCPROW_OWNER_PID>() / 4;
    const UDP: usize = size_of::<MIB_UDPROW_OWNER_PID>() / 4;
    let owners = match port.proto {
        Proto::Tcp => rows::<TCP>(port.proto, 1),
        Proto::Udp => rows::<UDP>(port.proto, 0),
    };
    find(owners, port.number)
}

fn find(owners: Option<Vec<(SocketAddrV4, u32)>>, port: u16) -> Result<Option<Owner>, Unknown> {
    let here = |ip: Ipv4Addr| ip.is_unspecified() || ip == Ipv4Addr::LOCALHOST;
    let mut owners = owners.ok_or(Unknown)?.into_iter();
    let owner = owners.find(|(at, _)| at.port() == port && here(*at.ip()));
    Ok(owner.map(|(_, pid)| Owner(pid)))
}

/// Where something listens, with the process that does. `address` is the place of
/// the address in a row, before that of the port.
fn rows<const N: usize>(proto: Proto, address: usize) -> Option<Vec<(SocketAddrV4, u32)>> {
    let mut table: Vec<u32> = vec![0; 4096];
    // It can grow between two calls.
    for _ in 0..10 {
        let mut size = (table.len() * 4) as u32;
        let (to, family) = (table.as_mut_ptr().cast(), u32::from(AF_INET));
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
                    let ip = Ipv4Addr::from(row[address].to_ne_bytes());
                    let port = u16::from_be(row[address + 1] as u16);
                    (SocketAddrV4::new(ip, port), row[N - 1])
                };
                return Some(all.map(owner).collect());
            }
            ERROR_INSUFFICIENT_BUFFER => table.resize(size as usize / 4 + 256, 0),
            _ => break,
        }
    }
    None
}

/// Whether this program still has one of these UDP ports. Those of IPv6 are closed
/// together with the others, and not looked at.
pub(crate) fn has_one_of(sockets: &[SocketAddr]) -> Result<bool, Unknown> {
    let owners = rows::<{ size_of::<MIB_UDPROW_OWNER_PID>() / 4 }>(Proto::Udp, 0);
    let this = std::process::id();
    let mut owners = owners.ok_or(Unknown)?.into_iter();
    Ok(owners.any(|(at, pid)| pid == this && sockets.contains(&at.into())))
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
        let rows = |ip: [u8; 4]| Some(vec![(SocketAddrV4::new(ip.into(), 5), 77)]);
        assert_eq!(find(rows([0, 0, 0, 0]), 5), Ok(Some(Owner(77))));
        assert_eq!(find(rows([127, 0, 0, 1]), 5), Ok(Some(Owner(77))));
        assert_eq!(find(rows([127, 0, 0, 2]), 5), Ok(None));
        assert_eq!(find(rows([0, 0, 0, 0]), 6), Ok(None));
        // Not free, but not known.
        assert_eq!(find(None, 5), Err(Unknown));
    }
}
