//! Which program of this PC has a port.

use std::{
    ffi::{OsString, c_void},
    io,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    os::windows::{
        ffi::OsStringExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::Path,
    sync::Arc,
};

use tokio::sync::Notify;

use windows_sys::Win32::{
    Foundation::{ERROR_INSUFFICIENT_BUFFER, FILETIME, HANDLE, INVALID_HANDLE_VALUE, NO_ERROR},
    NetworkManagement::IpHelper::{
        GetExtendedTcpTable, GetExtendedUdpTable, MIB_TCP6ROW_OWNER_PID, MIB_TCPROW_OWNER_PID,
        MIB_UDP6ROW_OWNER_MODULE, MIB_UDP6ROW_OWNER_PID, MIB_UDPROW_OWNER_MODULE,
        MIB_UDPROW_OWNER_PID, TCP_TABLE_OWNER_PID_CONNECTIONS, TCP_TABLE_OWNER_PID_LISTENER,
        UDP_TABLE_OWNER_MODULE, UDP_TABLE_OWNER_PID,
    },
    Networking::WinSock::{AF_INET, AF_INET6},
    Security::{GetTokenInformation, TOKEN_QUERY, TOKEN_USER, TokenUser},
    System::Threading::{
        GetCurrentProcess, GetProcessTimes, INFINITE, OpenProcess, OpenProcessToken,
        PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, QueryFullProcessImageNameW,
        RegisterWaitForSingleObject, UnregisterWaitEx, WT_EXECUTEONLYONCE,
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

/// Whether the program that came from its port `from` of this PC to the port `to` of
/// the launcher runs as the Windows user the launcher runs as. Another account of
/// the PC gets into 127.0.0.1 as well, and would go on to the friend's server with
/// what this user was let in for. `false` also where Windows does not tell whose
/// the port is.
///
/// Only a socket that can be the one counts: for TCP the one connection between
/// these two, for UDP one of the family the datagram came by. A socket of somebody
/// else that only has the same number must not keep the user's game out.
pub(crate) fn is_ours(from: SocketAddr, to: SocketAddr, proto: Proto) -> bool {
    let owners = match proto {
        // A program that speaks both families, as Java does, is listed with the new
        // one.
        Proto::Tcp => connected(from, to, connections(AF_INET), connections(AF_INET6)),
        Proto::Udp => return sender(from).is_some(),
    };
    same_user(owners, user_of)
}

/// The UDP sockets that a datagram can have come from, all of them the user's.
/// A flow is let in for these and for no others: one that is opened anew at the same
/// address is another, and so is one of a process that came after.
#[derive(Debug)]
pub(crate) struct Sender {
    /// Of each: the process that has it and when it was opened, as Windows counts.
    sockets: Vec<(u32, u64)>,
    /// Tells when one of those processes ends.
    watch: Watch,
}

/// The sockets that a datagram from `from` can have come from, if there is one and
/// all of them are of processes of the user of this one. `None` also where Windows
/// does not tell.
pub(crate) fn sender(from: SocketAddr) -> Option<Sender> {
    let sockets = senders(from, opened(family(from)))?;
    let own = user_of(std::process::id())?;
    let mut processes = Vec::new();
    for (pid, since) in &sockets {
        if *pid == std::process::id() || processes.iter().any(|(known, _)| known == pid) {
            continue;
        }
        let process = open(*pid)?;
        // A process that began after the socket was opened only has the number of
        // the one that opened it.
        let began = began(&process)?;
        if began > *since || user_of_process(process.as_raw_handle())? != own {
            return None;
        }
        processes.push((*pid, process));
    }
    let processes = processes.into_iter().map(|(_, process)| process).collect();
    Sender::of(sockets, processes).ok()
}

impl Sender {
    /// Of these sockets, which are of these processes.
    pub(crate) fn of(sockets: Vec<(u32, u64)>, processes: Vec<OwnedHandle>) -> io::Result<Sender> {
        if sockets.is_empty() {
            return Err(io::ErrorKind::NotFound.into());
        }
        let watch = Watch::of(processes)?;
        Ok(Sender { sockets, watch })
    }

    /// Whether what can have sent from `from` is still these very sockets and no
    /// other. Their processes need no second look: each is held, so its number is
    /// nobody else's, and a process does not change whose it is.
    pub(crate) fn still(&self, from: SocketAddr) -> bool {
        senders(from, opened(family(from))).is_some_and(|now| now == self.sockets)
    }

    /// Ends once one of the processes has ended. Never for sockets of this process
    /// alone.
    pub(crate) async fn ended(&self) {
        self.watch.ended().await;
    }
}

/// Tells when one of some processes ends, for as long as it is kept.
#[derive(Debug)]
struct Watch {
    /// What Windows waits with for each process.
    waits: Vec<HANDLE>,
    /// Told by Windows, on a thread of its own. Shared with it until the waits are
    /// taken back.
    told: *const Notify,
    /// Open as long as they are waited for.
    _processes: Vec<OwnedHandle>,
}

// SAFETY: the handles are used only to take the waits back, which any thread may
// do, and what `told` points to is shared between threads as it is.
unsafe impl Send for Watch {}
// SAFETY: as above.
unsafe impl Sync for Watch {}

impl Watch {
    fn of(processes: Vec<OwnedHandle>) -> io::Result<Watch> {
        let mut watch = Watch {
            waits: Vec::new(),
            told: Arc::into_raw(Arc::new(Notify::new())),
            _processes: processes,
        };
        for process in &watch._processes {
            let mut wait = std::ptr::null_mut();
            // SAFETY: the process is open as long as `watch` lives, which takes the
            // wait back before it closes it, and `told` is valid until then.
            let waits = unsafe {
                RegisterWaitForSingleObject(
                    &mut wait,
                    process.as_raw_handle(),
                    Some(ended),
                    watch.told.cast(),
                    INFINITE,
                    WT_EXECUTEONLYONCE,
                )
            };
            if waits == 0 {
                return Err(io::Error::last_os_error());
            }
            watch.waits.push(wait);
        }
        Ok(watch)
    }

    async fn ended(&self) {
        // SAFETY: it is valid as long as this value lives.
        unsafe { &*self.told }.notified().await;
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        for wait in &self.waits {
            // SAFETY: the wait is this value's own. With this handle Windows returns
            // only once it calls `ended` no more.
            unsafe { UnregisterWaitEx(*wait, INVALID_HANDLE_VALUE) };
        }
        // SAFETY: it was made by `Arc::into_raw`, and nobody else has it any more.
        drop(unsafe { Arc::from_raw(self.told) });
    }
}

/// Called by Windows when a process has ended.
unsafe extern "system" fn ended(told: *mut c_void, _: bool) {
    // SAFETY: it is the `Notify` of a `Watch`, which lives until its waits are
    // taken back.
    unsafe { (*told.cast::<Notify>()).notify_one() };
}

/// The process `pid`, to ask whose it is and to see it end.
fn open(pid: u32) -> Option<OwnedHandle> {
    let access = PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE;
    // SAFETY: takes no pointers.
    let process = unsafe { OpenProcess(access, 0, pid) };
    // SAFETY: the handle is new and belongs to no one else.
    (!process.is_null()).then(|| unsafe { OwnedHandle::from_raw_handle(process) })
}

/// When a process began, as Windows counts time.
fn began(process: &OwnedHandle) -> Option<u64> {
    let mut times = [FILETIME::default(); 4];
    let [began, ended, kernel, user] = &mut times;
    // SAFETY: the process is open, and what is filled in outlives the call.
    let told = unsafe { GetProcessTimes(process.as_raw_handle(), began, ended, kernel, user) };
    (told != 0)
        .then(|| u64::from(times[0].dwHighDateTime) << 32 | u64::from(times[0].dwLowDateTime))
}

/// The SID of the user of a process, as bytes. `None` if Windows does not tell.
type UserOf = fn(u32) -> Option<Vec<u8>>;

/// A TCP connection of this PC, from the side of the process `pid`.
#[derive(Debug, Clone, Copy)]
struct Connection {
    from: SocketAddr,
    to: SocketAddr,
    /// It is there and not yet over: also one of which one side has said all.
    stands: bool,
    pid: u32,
}

/// `None` if Windows does not tell.
type Connections = Option<Vec<Connection>>;

/// An address as it is compared: Windows writes an old one that a socket for both
/// families has as a new one.
fn plain(at: SocketAddr) -> SocketAddr {
    SocketAddr::new(at.ip().to_canonical(), at.port())
}

/// The processes that can have the connection from `from` to `to`. `None` if
/// Windows does not tell of one of the families.
fn connected(
    from: SocketAddr,
    to: SocketAddr,
    old: Connections,
    new: Connections,
) -> Option<Vec<u32>> {
    let (from, to) = (plain(from), plain(to));
    let both = old?.into_iter().chain(new?);
    let its = both.filter(|one| one.stands && plain(one.from) == from && plain(one.to) == to);
    Some(its.map(|one| one.pid).collect())
}

/// The family that a datagram from `from` came by. Windows lists a socket for both
/// families, as Java has, with the old ones too, and one of the new family alone
/// cannot send from an old address: so only the sockets of that family count.
fn family(from: SocketAddr) -> u16 {
    if plain(from).is_ipv4() {
        AF_INET
    } else {
        AF_INET6
    }
}

/// Where the UDP sockets of a family are, with the process that has each and when
/// it was opened. `None` if Windows does not tell.
type Opened = Option<Vec<(SocketAddr, u32, u64)>>;

/// The sockets that can have sent a datagram that came from `from`, among `opened`
/// of its family: those at that address or at every one. Each with its process and
/// when it was opened, in order. `None` if Windows does not tell.
fn senders(from: SocketAddr, opened: Opened) -> Option<Vec<(u32, u64)>> {
    let from = plain(from);
    let there = |ip: IpAddr| ip.is_unspecified() || ip == from.ip();
    let its = opened?.into_iter();
    let its = its.filter(|(at, _, _)| at.port() == from.port() && there(at.ip()));
    let mut its: Vec<(u32, u64)> = its.map(|(_, pid, since)| (pid, since)).collect();
    its.sort_unstable();
    Some(its)
}

/// Whether all of `owners` run as the user of this process, and there is one.
fn same_user(owners: Option<Vec<u32>>, user_of: UserOf) -> bool {
    let (Some(owners), Some(own)) = (owners, user_of(std::process::id())) else {
        return false;
    };
    // Each that could be it: where two have it, both are to be the user's.
    let ours = |pid: &u32| *pid == std::process::id() || user_of(*pid).as_ref() == Some(&own);
    !owners.is_empty() && owners.iter().all(ours)
}

/// The SID of the user that the process `pid` runs as.
fn user_of(pid: u32) -> Option<Vec<u8>> {
    if pid == std::process::id() {
        // SAFETY: takes no pointers. The handle of this process itself needs no
        // closing: it is a number that means it.
        return user_of_process(unsafe { GetCurrentProcess() });
    }
    user_of_process(open(pid)?.as_raw_handle())
}

/// The SID of the user that a process runs as, which is open to be asked.
fn user_of_process(process: HANDLE) -> Option<Vec<u8>> {
    let mut token = std::ptr::null_mut();
    // SAFETY: the process is open, and `token` outlives the call.
    let opened = unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) };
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
    let owner = |row: [u32; N]| (at(family, &row[address..], row[port]), row[N - 1]);
    let kind = match (proto, connected) {
        (Proto::Tcp, true) => TCP_TABLE_OWNER_PID_CONNECTIONS,
        (Proto::Tcp, false) => TCP_TABLE_OWNER_PID_LISTENER,
        (Proto::Udp, _) => UDP_TABLE_OWNER_PID,
    };
    Some(
        table::<N>(proto, family, kind, 1)?
            .into_iter()
            .map(owner)
            .collect(),
    )
}

/// An address of a row: the numbers of the IP, and the port, which is in the byte
/// order of the network, in the lower half.
fn at(family: u16, ip: &[u32], port: u32) -> SocketAddr {
    let ip = if family == AF_INET6 {
        let mut bytes = [0; 16];
        for (bytes, number) in bytes.chunks_mut(4).zip(ip) {
            bytes.copy_from_slice(&number.to_ne_bytes());
        }
        IpAddr::from(bytes)
    } else {
        IpAddr::from(ip[0].to_ne_bytes())
    };
    SocketAddr::new(ip, u16::from_be(port as u16))
}

/// The UDP sockets of a family, each with when it was opened.
fn opened(family: u16) -> Opened {
    const UDP4: usize = size_of::<MIB_UDPROW_OWNER_MODULE>() / 4;
    const UDP6: usize = size_of::<MIB_UDP6ROW_OWNER_MODULE>() / 4;
    // The time is a number of eight bytes, after the process and a gap; the new rows
    // have a number for the network card after the address.
    let since = |low: u32, high: u32| u64::from(high) << 32 | u64::from(low);
    Some(if family == AF_INET6 {
        let rows = table::<UDP6>(Proto::Udp, family, UDP_TABLE_OWNER_MODULE, 2)?;
        let one = |row: [u32; UDP6]| (at(family, &row[0..], row[5]), row[6], since(row[8], row[9]));
        rows.into_iter().map(one).collect()
    } else {
        let rows = table::<UDP4>(Proto::Udp, family, UDP_TABLE_OWNER_MODULE, 2)?;
        let one = |row: [u32; UDP4]| (at(family, &row[0..], row[1]), row[2], since(row[4], row[5]));
        rows.into_iter().map(one).collect()
    })
}

/// The TCP connections of a family, each with both of its ends.
fn connections(family: u16) -> Connections {
    const TCP4: usize = size_of::<MIB_TCPROW_OWNER_PID>() / 4;
    const TCP6: usize = size_of::<MIB_TCP6ROW_OWNER_PID>() / 4;
    // `MIB_TCP_STATE`: from established to waiting for the other side to close.
    let stands = |state: u32| (5..=8).contains(&state);
    // The old rows begin with the state; the new ones have it before the process,
    // and a number for the network card after each address.
    Some(if family == AF_INET6 {
        let rows = table::<TCP6>(Proto::Tcp, family, TCP_TABLE_OWNER_PID_CONNECTIONS, 1)?;
        let one = |row: [u32; TCP6]| Connection {
            from: at(family, &row[0..], row[5]),
            to: at(family, &row[6..], row[11]),
            stands: stands(row[12]),
            pid: row[13],
        };
        rows.into_iter().map(one).collect()
    } else {
        let rows = table::<TCP4>(Proto::Tcp, family, TCP_TABLE_OWNER_PID_CONNECTIONS, 1)?;
        let one = |row: [u32; TCP4]| Connection {
            from: at(family, &row[1..], row[2]),
            to: at(family, &row[3..], row[4]),
            stands: stands(row[0]),
            pid: row[5],
        };
        rows.into_iter().map(one).collect()
    })
}

/// The rows of a table of Windows, which are made of numbers of four bytes.
///
/// `kind` is which table of the protocol, and `first` where its first row begins:
/// the number of rows comes first, and rows with a number of eight bytes begin at
/// the next place that such a number can have.
fn table<const N: usize>(
    proto: Proto,
    family: u16,
    kind: i32,
    first: usize,
) -> Option<Vec<[u32; N]>> {
    let mut table: Vec<u32> = vec![0; 4096];
    // It can grow between two calls.
    for _ in 0..10 {
        let mut size = (table.len() * 4) as u32;
        let (to, family) = (table.as_mut_ptr().cast(), u32::from(family));
        // SAFETY: the table is as large as `size` says, and both outlive the call.
        let result = unsafe {
            match proto {
                Proto::Tcp => GetExtendedTcpTable(to, &mut size, 0, family, kind, 0),
                Proto::Udp => GetExtendedUdpTable(to, &mut size, 0, family, kind, 0),
            }
        };
        match result {
            NO_ERROR => {
                let (all, _) = table[first..].as_chunks::<N>();
                return Some(all.iter().take(table[0] as usize).copied().collect());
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
    use std::net::Ipv6Addr;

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

    /// The process 7 is another account's, 8 is this user's, and of 9 nothing is told.
    const USER_OF: UserOf = |pid| match pid {
        7 => Some(vec![1, 1, 7]),
        9 => None,
        _ => Some(vec![1, 1, 8]),
    };

    fn at(text: &str) -> SocketAddr {
        text.parse().unwrap()
    }

    #[test]
    fn only_a_program_of_the_same_user_is_let_in() {
        let me = std::process::id();
        let let_in = |owners: &[u32]| same_user(Some(owners.to_vec()), USER_OF);
        assert!(let_in(&[me]));
        assert!(let_in(&[8]));
        assert!(let_in(&[8, me]));
        // It could be either.
        assert!(!let_in(&[8, 7]));
        assert!(!let_in(&[7]));
        assert!(!let_in(&[9]));
        // Nobody has it, or Windows does not tell.
        assert!(!let_in(&[]));
        assert!(!same_user(None, USER_OF));
    }

    #[test]
    fn only_the_connection_between_the_two_counts_for_tcp() {
        let (from, to) = (at("127.0.0.1:5"), at("127.0.0.1:25565"));
        const STANDS: bool = true;
        let found = |old: &[(&str, &str, bool, u32)], new: &[(&str, &str, bool, u32)]| {
            let rows = |rows: &[(&str, &str, bool, u32)]| {
                let one = |(from, to, stands, pid): &(&str, &str, bool, u32)| Connection {
                    from: at(from),
                    to: at(to),
                    stands: *stands,
                    pid: *pid,
                };
                Some(rows.iter().map(one).collect())
            };
            connected(from, to, rows(old), rows(new)).unwrap()
        };
        assert_eq!(
            found(&[("127.0.0.1:5", "127.0.0.1:25565", STANDS, 8)], &[]),
            [8]
        );
        // As Java has its sockets.
        let java = (
            "[::ffff:127.0.0.1]:5",
            "[::ffff:127.0.0.1]:25565",
            STANDS,
            8,
        );
        assert_eq!(found(&[], &[java]), [8]);
        // What only shares the port it came from is another connection: one of the
        // new family, one to another port or address, the launcher's own end of it,
        // and one that is over.
        let others = [
            ("127.0.0.1:5", "127.0.0.1:80", STANDS, 7),
            ("127.0.0.1:5", "127.0.0.2:25565", STANDS, 7),
            ("127.0.0.2:5", "127.0.0.1:25565", STANDS, 7),
            ("127.0.0.1:25565", "127.0.0.1:5", STANDS, 7),
            ("127.0.0.1:5", "127.0.0.1:25565", !STANDS, 7),
        ];
        let new = [
            ("[::1]:5", "[::1]:25565", STANDS, 7),
            ("[::1]:5", "[::1]:80", STANDS, 7),
        ];
        assert_eq!(found(&others, &new), [0u32; 0]);
        let mut all = others.to_vec();
        all.push(("127.0.0.1:5", "127.0.0.1:25565", STANDS, 8));
        assert_eq!(found(&all, &new), [8]);
        // Windows does not tell.
        assert_eq!(connected(from, to, None, Some(vec![])), None);
        assert_eq!(connected(from, to, Some(vec![]), None), None);
    }

    #[test]
    fn only_a_socket_that_can_have_sent_it_counts_for_udp() {
        let rows = |rows: &[(&str, u32, u64)]| -> Opened {
            let one = |(text, pid, since): &(&str, u32, u64)| (at(text), *pid, *since);
            Some(rows.iter().map(one).collect())
        };
        let sent =
            |from: &str, opened: &[(&str, u32, u64)]| senders(at(from), rows(opened)).unwrap();
        let old = "127.0.0.1:5";
        assert_eq!(sent(old, &[("127.0.0.1:5", 8, 1)]), [(8, 1)]);
        assert_eq!(sent(old, &[("0.0.0.0:5", 8, 1)]), [(8, 1)]);
        // Another port, or another address of this PC, is not what came.
        let others = [("127.0.0.1:6", 7, 1), ("127.0.0.2:5", 7, 1)];
        assert_eq!(sent(old, &others), [(0u32, 0u64); 0]);
        // Two that could be it are both told, in an order that is always the same.
        let two = [("127.0.0.1:5", 8, 2), ("0.0.0.0:5", 7, 1)];
        assert_eq!(sent(old, &two), [(7, 1), (8, 2)]);
        assert_eq!(
            sent(
                "[::1]:5",
                &[("[::1]:5", 8, 1), ("[::]:5", 8, 2), ("[::2]:5", 7, 3)]
            ),
            [(8, 1), (8, 2)]
        );
        // Windows does not tell.
        assert_eq!(senders(at(old), None), None);
        // What came by the old family is looked for among the old sockets, where
        // Windows lists one for both families too: one of the new family alone, of
        // whomever, cannot have sent it. And the other way round.
        assert_eq!(family(at(old)), AF_INET);
        assert_eq!(family(at("[::ffff:127.0.0.1]:5")), AF_INET);
        assert_eq!(family(at("[::1]:5")), AF_INET6);
    }

    #[test]
    fn a_socket_that_is_opened_anew_is_not_the_one_that_was_let_in() {
        let bind = |at: SocketAddr| {
            let socket = socket2::Socket::new(socket2::Domain::IPV4, socket2::Type::DGRAM, None);
            let socket = socket.unwrap();
            socket.bind(&at.into()).unwrap();
            socket
        };
        let first = bind(at("127.0.0.1:0"));
        let from = first.local_addr().unwrap().as_socket().unwrap();
        let let_in = sender(from).unwrap();
        assert_eq!(let_in.sockets.len(), 1);
        assert_eq!(let_in.sockets[0].0, std::process::id());
        assert!(let_in.still(from));
        // Closed, and then nobody's.
        drop(first);
        assert!(!let_in.still(from));
        assert!(sender(from).is_none());
        // The same program opens the port again, as another could.
        std::thread::sleep(std::time::Duration::from_millis(20));
        let _second = bind(from);
        assert!(!let_in.still(from));
        let anew = sender(from).unwrap();
        assert!(anew.still(from));
        assert_ne!(anew.sockets, let_in.sockets);
    }

    #[tokio::test]
    async fn it_is_told_at_once_when_the_program_ends() {
        use std::os::windows::process::CommandExt;
        // Without a window, and for longer than this test.
        let mut program = std::process::Command::new("ping")
            .args(["-n", "60", "127.0.0.1"])
            .stdout(std::process::Stdio::null())
            .creation_flags(0x0800_0000)
            .spawn()
            .unwrap();
        let process = open(program.id()).unwrap();
        // It began before now, and is this user's.
        assert!(began(&process).unwrap() > 0);
        assert_eq!(
            user_of_process(process.as_raw_handle()),
            user_of(std::process::id())
        );
        let let_in = Sender::of(vec![(program.id(), 1)], vec![process]).unwrap();
        let ended =
            |limit| tokio::time::timeout(std::time::Duration::from_millis(limit), let_in.ended());
        assert!(ended(200).await.is_err());
        program.kill().unwrap();
        assert!(ended(2000).await.is_ok());
        program.wait().unwrap();
        // One of this program alone never ends before the program.
        let own = Sender::of(vec![(std::process::id(), 1)], Vec::new()).unwrap();
        let ended = tokio::time::timeout(std::time::Duration::from_millis(100), own.ended());
        assert!(ended.await.is_err());
        assert!(Sender::of(Vec::new(), Vec::new()).is_err());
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
        let (kept, from) = listener.accept().unwrap();
        assert!(is_ours(from, to, Proto::Tcp));
        // Not to another port.
        assert!(!is_ours(from, SocketAddr::new(to.ip(), 1), Proto::Tcp));
        // To such a socket the old addresses are written as new ones.
        let mapped = |at: SocketAddr| match at.ip() {
            IpAddr::V4(ip) => SocketAddr::from((ip.to_ipv6_mapped(), at.port())).into(),
            IpAddr::V6(_) => socket2::SockAddr::from(at),
        };
        let game = both(socket2::Type::STREAM);
        game.connect(&mapped(to)).unwrap();
        let (_kept, from) = listener.accept().unwrap();
        assert!(is_ours(from, to, Proto::Tcp), "{from}");
        // One side has said all: the connection is still there.
        let gone = plain.local_addr().unwrap();
        drop(plain);
        assert!(is_ours(gone, to, Proto::Tcp));
        // It is over, and nobody has the port any more.
        drop((kept, listener));
        assert!(!is_ours(gone, to, Proto::Tcp));

        let socket = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let to = socket.local_addr().unwrap();
        let voice = both(socket2::Type::DGRAM);
        voice.bind(&at_any()).unwrap();
        voice.send_to(b"x", &mapped(to)).unwrap();
        let (_, from) = socket.recv_from(&mut [0; 1]).unwrap();
        assert!(is_ours(from, to, Proto::Udp), "{from}");
        assert!(is_ours(to, from, Proto::Udp));
        // The socket for both families is told by the old one, with when it was opened.
        let java = sender(from).unwrap();
        assert_eq!(java.sockets.len(), 1);
        assert!(java.sockets[0].1 > 0);
        // A socket of the new family alone with the same number changes nothing.
        let other = both(socket2::Type::DGRAM);
        other.set_only_v6(true).unwrap();
        let same = SocketAddr::from((Ipv6Addr::LOCALHOST, to.port()));
        if other.bind(&same.into()).is_ok() {
            assert!(is_ours(to, from, Proto::Udp));
            assert!(is_ours(same, from, Proto::Udp));
        }
        assert_eq!(user_of(std::process::id()).unwrap().len() % 4, 0);
        // The process that is none.
        assert_eq!(user_of(0), None);
    }

    /// What it costs to ask Windows whose a UDP socket is: the first time, with the
    /// process and its user, and each time after, by the table alone. Prints every
    /// time in microseconds, for the record of the measurement.
    #[test]
    #[ignore = "measures, and says nothing of right or wrong"]
    fn how_long_windows_takes_to_tell_whose_a_udp_socket_is() {
        let voice = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let from = voice.local_addr().unwrap();
        let let_in = sender(from).unwrap();
        let rows = opened(AF_INET).unwrap().len();
        println!("UDP sockets of the old family on this PC: {rows}");
        let first = || assert!(sender(from).is_some());
        let again = || assert!(let_in.still(from));
        let looks: [(&str, &dyn Fn()); 2] = [("first", &first), ("again", &again)];
        for (name, look) in looks {
            let mut took = Vec::new();
            for _ in 0..2000 {
                let since = std::time::Instant::now();
                look();
                took.push(since.elapsed().as_nanos() / 100);
            }
            let tenths: Vec<String> = took
                .iter()
                .map(|it| format!("{:.1}", *it as f64 / 10.0))
                .collect();
            println!("{name} us: {}", tenths.join(" "));
            took.sort_unstable();
            let at =
                |part: usize| took[(took.len() * part / 100).min(took.len() - 1)] as f64 / 10.0;
            let mean = took.iter().sum::<u128>() as f64 / took.len() as f64 / 10.0;
            println!(
                "{name} us: mean {mean:.1}, median {}, P95 {}, P99 {}, highest {}",
                at(50),
                at(95),
                at(99),
                at(100)
            );
        }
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
