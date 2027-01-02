//! Processes that are known by their number and their start time, and the record
//! of the ones that belong to servers.

use std::cell::LazyCell;
use std::collections::HashMap;
use std::ffi::{OsString, c_void};
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV6};
use std::os::windows::ffi::OsStringExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::process::Child;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use windows_sys::Win32::Foundation::{
    ERROR_INSUFFICIENT_BUFFER, ERROR_INVALID_PARAMETER, FILETIME, INVALID_HANDLE_VALUE, NO_ERROR,
    WAIT_EVENT, WAIT_OBJECT_0,
};
use windows_sys::Win32::NetworkManagement::IpHelper::{
    GetExtendedTcpTable, GetExtendedUdpTable, MIB_TCP6ROW_OWNER_PID, MIB_TCPROW_OWNER_PID,
    MIB_UDP6ROW_OWNER_PID, MIB_UDPROW_OWNER_PID, TCP_TABLE_CLASS, TCP_TABLE_OWNER_PID_CONNECTIONS,
    TCP_TABLE_OWNER_PID_LISTENER, UDP_TABLE_OWNER_PID,
};
use windows_sys::Win32::Networking::WinSock::{AF_INET, AF_INET6};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows_sys::Win32::System::Threading::{
    ALL_PROCESSOR_GROUPS, CreateEventW, GetActiveProcessorCount, GetExitCodeProcess,
    GetProcessTimes, INFINITE, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    PROCESS_SYNCHRONIZE, PROCESS_TERMINATE, QueryFullProcessImageNameW, SetEvent, TerminateProcess,
    WaitForMultipleObjects, WaitForSingleObject,
};
use windows_sys::Win32::System::WindowsProgramming::QueryUnbiasedInterruptTime;

use crate::paths::simplified;
use crate::reach::Proto;
use crate::store::{find_related, read_json, write_json};
use crate::{Error, Result};

/// From 1601, where Windows starts counting, to 1970, in its unit of 100 ns.
const EPOCH: u64 = 116_444_736_000_000_000;
const TICKS: u64 = 10_000_000;
/// How long a process that may not be ended is given to turn out to be ending.
const ENDING_WAIT: Duration = Duration::from_millis(500);
/// How often it is looked whether a process still runs, where Windows does not let it be
/// waited for.
const LOOK: Duration = Duration::from_millis(500);

/// Tells those who wait for a process that nobody wants to know any more.
pub(super) struct GiveUp(OwnedHandle);

impl GiveUp {
    pub(super) fn new() -> io::Result<GiveUp> {
        // SAFETY: it takes no pointers but those that may be null.
        let event = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
        if event.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the handle is new and belongs to no one else.
        Ok(GiveUp(unsafe { OwnedHandle::from_raw_handle(event) }))
    }

    /// From here on nobody waits.
    pub(super) fn tell(&self) {
        // SAFETY: the handle is open.
        unsafe { SetEvent(self.0.as_raw_handle()) };
    }
}

/// How a wait for a process has ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Waited {
    Ended,
    GivenUp,
    /// Windows does not let it be waited for: nothing is known of the process.
    Failed,
}

/// Whose an answer is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Whose {
    /// Of the process, or of one it started.
    Own,
    Other,
    /// Windows did not say, or not in time.
    Unknown,
}

/// An open process. Its number cannot go to another one meanwhile. Dropping this
/// leaves the process alone.
#[derive(Debug)]
pub(crate) struct Process {
    handle: OwnedHandle,
    pid: u32,
    /// Had by the one look at its connections that waits for Windows.
    pub(super) looks: Arc<tokio::sync::Mutex<()>>,
}

impl From<Child> for Process {
    fn from(child: Child) -> Process {
        Process {
            pid: child.id(),
            handle: child.into(),
            looks: Arc::default(),
        }
    }
}

impl Process {
    /// `None` if there is no such process.
    pub(crate) fn open(pid: u32, to_end: bool) -> io::Result<Option<Process>> {
        let mut access = PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE;
        if to_end {
            access |= PROCESS_TERMINATE;
        }
        // SAFETY: takes no pointers.
        let handle = unsafe { OpenProcess(access, 0, pid) };
        if handle.is_null() {
            let error = io::Error::last_os_error();
            return if error.raw_os_error() == Some(ERROR_INVALID_PARAMETER as i32) {
                Ok(None)
            } else {
                Err(error)
            };
        }
        // SAFETY: the handle is new and belongs to no one else.
        let handle = unsafe { OwnedHandle::from_raw_handle(handle) };
        Ok(Some(Process {
            handle,
            pid,
            looks: Arc::default(),
        }))
    }

    pub(crate) fn pid(&self) -> u32 {
        self.pid
    }

    /// When it was started, as Windows counts.
    pub(crate) fn started(&self) -> io::Result<u64> {
        self.times().map(|[started, ..]| started)
    }

    /// For how long it has computed, in units of 100 ns, on all processors taken
    /// together.
    pub(super) fn computed(&self) -> io::Result<u64> {
        self.times().map(|[_, _, kernel, user]| kernel + user)
    }

    /// The memory of the PC it takes, in bytes.
    pub(super) fn memory(&self) -> io::Result<u64> {
        let mut counters = PROCESS_MEMORY_COUNTERS::default();
        let size = size_of_val(&counters) as u32;
        // SAFETY: the handle is open, and the counters are as large as is said.
        let done =
            unsafe { GetProcessMemoryInfo(self.handle.as_raw_handle(), &mut counters, size) };
        if done == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(counters.WorkingSetSize as u64)
    }

    /// When it was started and ended, and how long it computed for Windows and for
    /// itself.
    fn times(&self) -> io::Result<[u64; 4]> {
        let mut times = [FILETIME::default(); 4];
        let [started, ended, kernel, user] = &mut times;
        // SAFETY: the handle is open, and the times outlive the call.
        let done =
            unsafe { GetProcessTimes(self.handle.as_raw_handle(), started, ended, kernel, user) };
        if done == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(times.map(|time| u64::from(time.dwHighDateTime) << 32 | u64::from(time.dwLowDateTime)))
    }

    /// Waits until it has ended, for good or as long as `limit`. `false` if it has
    /// not.
    pub(super) fn wait(&self, limit: Option<Duration>) -> bool {
        let limit = limit.map_or(INFINITE, |limit| limit.as_millis() as u32);
        // SAFETY: the handle is open.
        unsafe { WaitForSingleObject(self.handle.as_raw_handle(), limit) == WAIT_OBJECT_0 }
    }

    /// Waits until it has ended or it is given up, however long that takes.
    fn wait_or(&self, give_up: &GiveUp) -> Waited {
        const ENDED: WAIT_EVENT = WAIT_OBJECT_0;
        const GIVEN_UP: WAIT_EVENT = WAIT_OBJECT_0 + 1;
        let handles = [self.handle.as_raw_handle(), give_up.0.as_raw_handle()];
        // SAFETY: both handles are open, and there are as many as is said.
        match unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, INFINITE) } {
            ENDED => Waited::Ended,
            GIVEN_UP => Waited::GivenUp,
            _ => Waited::Failed,
        }
    }

    pub(crate) fn has_ended(&self) -> bool {
        self.wait(Some(Duration::ZERO))
    }

    /// Whether this process, or one it started, listens so that `address` reaches it.
    /// Some installations of Java start another one, which is the real server.
    pub(super) fn listens_at(&self, address: SocketAddr) -> bool {
        listeners().iter().any(|(listener, pid)| {
            gets(*listener, address) && (*pid == self.pid || self.is_above(*pid))
        })
    }

    /// Whose the end `theirs` of a connection from `ours` on this PC is. To be asked while
    /// the connection is open.
    pub(super) fn whose(&self, theirs: SocketAddr, ours: Option<SocketAddr>) -> Whose {
        // Seldom needed: a server is mostly the process itself.
        let parents = LazyCell::new(parents);
        let whose = |pid: u32| match pid == self.pid || self.has_started(pid, &parents)? {
            true => Some(Whose::Own),
            false => Some(Whose::Other),
        };
        let whose = |pid| whose(pid).unwrap_or(Whose::Unknown);
        let connections = connection_tables().into_iter().flatten().flatten();
        let mut there = connections.filter(|&(at, from, pid)| {
            // One that is closed is nobody's.
            pid != 0 && same_end(at, theirs) && ours.is_some_and(|ours| same_end(from, ours))
        });
        if let Some((.., pid)) = there.next() {
            return whose(pid);
        }
        // It is closed already: whoever listens could have been it, and nothing says that
        // it was. One that listened before can be gone by now.
        let listeners = listeners().into_iter();
        let could = listeners.filter(|&(listener, _)| gets(listener, theirs));
        match could
            .map(|(_, pid)| whose(pid))
            .any(|of| of == Whose::Other)
        {
            true => Whose::Other,
            false => Whose::Unknown,
        }
    }

    /// Whether this process started the one with this number, itself or by way of
    /// others. `None` if that cannot be told: one of those is gone, or Windows does not
    /// say when it was started.
    fn has_started(&self, pid: u32, parents: &HashMap<u32, u32>) -> Option<bool> {
        let started = |pid| Process::open(pid, false).ok()??.started().ok();
        let own = self.started().ok()?;
        let (mut below, mut since) = (pid, started(pid)?);
        // No more steps than there are processes: numbers are given anew.
        for _ in 0..parents.len() {
            if since < own {
                return Some(false);
            }
            let parent = *parents.get(&below)?;
            if parent == self.pid {
                return Some(true);
            }
            let older = started(parent)?;
            // One that is younger only has the number of the parent, which is gone.
            if older > since {
                return None;
            }
            (below, since) = (parent, older);
        }
        None
    }

    /// Whether this process started the one with this number, itself or by way of
    /// others that still run.
    fn is_above(&self, pid: u32) -> bool {
        self.is_above_in(pid, &parents())
    }

    /// [`Self::is_above`], by what Windows said of who started which.
    fn is_above_in(&self, pid: u32, parents: &HashMap<u32, u32>) -> bool {
        let started = |pid| Process::open(pid, false).ok()??.started().ok();
        let mut below = pid;
        // No more steps than there are processes: numbers are given anew.
        for _ in 0..parents.len() {
            let Some(&parent) = parents.get(&below) else {
                return false;
            };
            // One that is younger only has the number of the parent, which is gone.
            let (Some(older), Some(younger)) = (started(parent), started(below)) else {
                return false;
            };
            if older > younger {
                return false;
            }
            if parent == self.pid {
                return true;
            }
            below = parent;
        }
        false
    }

    /// The code it ended with.
    pub(super) fn exit_code(&self) -> Option<i32> {
        let mut code = 0;
        // SAFETY: the handle is open, and `code` outlives the call.
        let done = unsafe { GetExitCodeProcess(self.handle.as_raw_handle(), &mut code) };
        (done != 0).then_some(code as i32)
    }

    /// Ends it from outside. `false` if it had ended already.
    pub(super) fn kill(&self) -> io::Result<bool> {
        if self.has_ended() {
            return Ok(false);
        }
        // SAFETY: the handle is open.
        if unsafe { TerminateProcess(self.handle.as_raw_handle(), 1) } != 0 {
            return Ok(true);
        }
        let error = io::Error::last_os_error();
        // Windows refuses this for a process that is just ending, some time before
        // it says that it has ended.
        if self.wait(Some(ENDING_WAIT)) {
            Ok(false)
        } else {
            Err(error)
        }
    }
}

/// For how long the PC has run without sleeping, in units of 100 ns.
pub(super) fn awake() -> Option<u64> {
    let mut time = 0;
    // SAFETY: `time` outlives the call.
    let done = unsafe { QueryUnbiasedInterruptTime(&mut time) };
    (done != 0).then_some(time)
}

/// How many processors the PC has.
pub(super) fn processors() -> u32 {
    // SAFETY: takes no pointers.
    unsafe { GetActiveProcessorCount(ALL_PROCESSOR_GROUPS) }
}

/// Whether what comes to `address` can reach someone who listens at `listener`.
fn gets(listener: SocketAddr, address: SocketAddr) -> bool {
    listener.port() == address.port()
        && can_be_one_scope(listener, address)
        && serves(listener.ip(), address.ip())
}

/// Whether both can be on one interface. The same address of IPv6 can be there on
/// several, which the number of the interface tells apart; 0 is none.
fn can_be_one_scope(a: SocketAddr, b: SocketAddr) -> bool {
    let scope = |address| match address {
        SocketAddr::V4(_) => 0,
        SocketAddr::V6(address) => address.scope_id(),
    };
    let (a, b) = (scope(a), scope(b));
    a == b || a == 0 || b == 0
}

/// Whether someone who listens at `listener` serves a server's address `wanted`.
fn serves(listener: IpAddr, wanted: IpAddr) -> bool {
    // An address of the old family can be written as one of the new.
    let (listener, wanted) = (listener.to_canonical(), wanted.to_canonical());
    // Windows lists one that listens for both families, as Java does, for each of
    // them. So one that is listed as `::` only does not serve IPv4.
    listener == wanted || (listener.is_unspecified() && listener.is_ipv4() == wanted.is_ipv4())
}

/// A process by its number and by when it was made: the number alone goes to
/// another one later.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProcessId {
    pub pid: u32,
    /// As Windows counts.
    pub started: u64,
}

impl ProcessId {
    /// The process that has this number now.
    pub fn of(pid: u32) -> Option<ProcessId> {
        let process = Process::open(pid, false).ok()??;
        let started = process.started().ok()?;
        Some(ProcessId { pid, started })
    }

    /// It, if it still runs. While that is open its number is nobody else's.
    fn open(self) -> Option<Process> {
        let process = Process::open(self.pid, false).ok()??;
        let is_it = process.started().ok()? == self.started && !process.has_ended();
        is_it.then_some(process)
    }
}

/// What Windows says at one moment of who listens, who takes packets and who is
/// connected, and which process started which. A table that it does not give,
/// of either family, is not known, and nothing is anybody's by it.
pub struct Holders {
    listeners: Option<Vec<(SocketAddr, u32)>>,
    udp: Option<Vec<(SocketAddr, u32)>>,
    /// The address at this end, that at the other, and the process of this end.
    connections: Option<Vec<(SocketAddr, SocketAddr, u32)>>,
    parents: HashMap<u32, u32>,
}

impl Holders {
    /// Asks Windows: not for a thread that draws.
    pub fn read() -> Holders {
        let [old, new] = listener_tables();
        let [old_udp, new_udp] = udp_tables();
        let [old_connections, new_connections] = connection_tables();
        Holders {
            listeners: both(old, new),
            udp: both(old_udp, new_udp),
            connections: both(old_connections, new_connections),
            parents: parents(),
        }
    }

    /// Whether what comes to `address` over `proto` gets to `process`, or to one
    /// it started, and no other program is there too. `false` where that cannot
    /// be told.
    pub fn takes(&self, process: ProcessId, address: SocketAddr, proto: Proto) -> bool {
        let bound = match proto {
            Proto::Tcp => &self.listeners,
            Proto::Udp => &self.udp,
        };
        let (Some(server), Some(bound)) = (process.open(), bound) else {
            return false;
        };
        alone(address, bound, |pid| self.is_of(&server, pid))
    }

    /// Whether the server's end of the connection from `ours` to `theirs` is
    /// held by `process`, or by one it started: the program that has this very
    /// connection, whoever listens there by now. `false` where that cannot be
    /// told.
    pub fn serves(&self, process: ProcessId, theirs: SocketAddr, ours: SocketAddr) -> bool {
        let (Some(server), Some(connections)) = (process.open(), &self.connections) else {
            return false;
        };
        let mut there = connections
            .iter()
            .filter(|&&(at, from, _)| same_end(at, theirs) && same_end(from, ours))
            .peekable();
        there.peek().is_some() && there.all(|&(_, _, pid)| self.is_of(&server, pid))
    }

    /// The far ends of what is connected to `process` at `port` and is not of this PC.
    /// `None` where that cannot be told.
    pub fn come_to(&self, process: ProcessId, port: u16) -> Option<Vec<SocketAddr>> {
        let (server, connections) = (process.open()?, self.connections.as_ref()?);
        let of_port = connections.iter().filter(|(at, from, _)| {
            let ip = from.ip().to_canonical();
            at.port() == port && !ip.is_loopback() && ip != at.ip().to_canonical()
        });
        let of_server = of_port.filter(|&&(_, _, pid)| self.is_of(&server, pid));
        Some(of_server.map(|&(_, from, _)| from).collect())
    }

    /// Whether `pid` is `server`, or was started by it.
    fn is_of(&self, server: &Process, pid: u32) -> bool {
        pid == server.pid || server.is_above_in(pid, &self.parents)
    }
}

/// Whether both are the same end of a connection, however its address is written.
fn same_end(a: SocketAddr, b: SocketAddr) -> bool {
    a.port() == b.port() && can_be_one_scope(a, b) && a.ip().to_canonical() == b.ip().to_canonical()
}

/// Whether what comes to `address` reaches what `bound` says is there, and all
/// of that is the server's.
fn alone(address: SocketAddr, bound: &[(SocketAddr, u32)], ours: impl Fn(u32) -> bool) -> bool {
    // All that could get it: Windows is not relied on to pick the one of ours.
    let mut there = bound
        .iter()
        .filter(|&&(at, _)| gets(at, address))
        .peekable();
    there.peek().is_some() && there.all(|&(_, pid)| ours(pid))
}

/// The rows of the two families, where Windows gives both.
fn both<T>(old: Option<Vec<T>>, new: Option<Vec<T>>) -> Option<Vec<T>> {
    Some(old?.into_iter().chain(new?).collect())
}

/// The number of the process that started each, which may be gone.
fn parents() -> HashMap<u32, u32> {
    // SAFETY: takes no pointers.
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snapshot == INVALID_HANDLE_VALUE {
        tracing::warn!("cannot see which process started which");
        return HashMap::new();
    }
    // SAFETY: the handle is new and belongs to no one else.
    let snapshot = unsafe { OwnedHandle::from_raw_handle(snapshot) };
    let mut entry = PROCESSENTRY32W {
        dwSize: size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    let mut parents = HashMap::new();
    // SAFETY: the snapshot is open, and `entry` says how large it is.
    let mut more = unsafe { Process32FirstW(snapshot.as_raw_handle(), &mut entry) } != 0;
    while more {
        parents.insert(entry.th32ProcessID, entry.th32ParentProcessID);
        // SAFETY: as above.
        more = unsafe { Process32NextW(snapshot.as_raw_handle(), &mut entry) } != 0;
    }
    parents
}

/// Where something listens for TCP, with the process that does. What Windows
/// does not give is left out.
pub(crate) fn listeners() -> Vec<(SocketAddr, u32)> {
    listener_tables().into_iter().flatten().flatten().collect()
}

/// [`listeners`], of each family.
fn listener_tables() -> [Option<Vec<(SocketAddr, u32)>>; 2] {
    // The rows are made of numbers of four bytes: here are the places of the
    // address, the port and the process among them.
    let old = tcp_rows::<TCP_V4>(AF_INET, TCP_TABLE_OWNER_PID_LISTENER).map(|rows| {
        let rows = rows.into_iter();
        rows.map(|row| (at_v4(row[1], row[2]), row[5])).collect()
    });
    let new = tcp_rows::<TCP_V6>(AF_INET6, TCP_TABLE_OWNER_PID_LISTENER).map(|rows| {
        let rows = rows.into_iter();
        rows.map(|row| (at_v6(&row[..4], row[4], row[5]), row[13]))
            .collect()
    });
    [old, new]
}

/// The connections over TCP, of each family: this end, the other, and the
/// process that has this one.
fn connection_tables() -> [Option<Vec<(SocketAddr, SocketAddr, u32)>>; 2] {
    let old = tcp_rows::<TCP_V4>(AF_INET, TCP_TABLE_OWNER_PID_CONNECTIONS).map(|rows| {
        let rows = rows.into_iter();
        rows.map(|row| (at_v4(row[1], row[2]), at_v4(row[3], row[4]), row[5]))
            .collect()
    });
    let new = tcp_rows::<TCP_V6>(AF_INET6, TCP_TABLE_OWNER_PID_CONNECTIONS).map(|rows| {
        let rows = rows.into_iter();
        rows.map(|row| {
            let here = at_v6(&row[..4], row[4], row[5]);
            let there = at_v6(&row[6..10], row[10], row[11]);
            (here, there, row[13])
        })
        .collect()
    });
    [old, new]
}

/// How many numbers a row of a table of TCP is, of each family.
const TCP_V4: usize = size_of::<MIB_TCPROW_OWNER_PID>() / 4;
const TCP_V6: usize = size_of::<MIB_TCP6ROW_OWNER_PID>() / 4;

/// An address of a row. The port is in the byte order of the network, in the
/// lower half.
fn at_v4(ip: u32, port: u32) -> SocketAddr {
    (Ipv4Addr::from(ip.to_ne_bytes()), u16::from_be(port as u16)).into()
}

/// The number of the interface is in the byte order of the PC.
fn at_v6(numbers: &[u32], scope: u32, port: u32) -> SocketAddr {
    let mut ip = [0; 16];
    for (bytes, number) in ip.chunks_mut(4).zip(numbers) {
        bytes.copy_from_slice(&number.to_ne_bytes());
    }
    SocketAddrV6::new(ip.into(), u16::from_be(port as u16), 0, scope).into()
}

/// A table of TCP, each row as `N` numbers. `None` if Windows does not give it.
fn tcp_rows<const N: usize>(family: u16, class: TCP_TABLE_CLASS) -> Option<Vec<[u32; N]>> {
    table_rows(|table, size| {
        // SAFETY: the table is as large as `size` says, and both outlive the call.
        unsafe { GetExtendedTcpTable(table, size, 0, u32::from(family), class, 0) }
    })
}

/// Where something takes UDP packets, with the process that does. What Windows
/// does not give is left out.
pub(crate) fn udp_sockets() -> Vec<(SocketAddr, u32)> {
    udp_tables().into_iter().flatten().flatten().collect()
}

/// [`udp_sockets`], of each family.
fn udp_tables() -> [Option<Vec<(SocketAddr, u32)>>; 2] {
    const V4: usize = size_of::<MIB_UDPROW_OWNER_PID>() / 4;
    const V6: usize = size_of::<MIB_UDP6ROW_OWNER_PID>() / 4;
    // As with the listeners.
    let old = udp_rows::<V4>(AF_INET).map(|rows| {
        let rows = rows.into_iter();
        rows.map(|row| (at_v4(row[0], row[1]), row[2])).collect()
    });
    let new = udp_rows::<V6>(AF_INET6).map(|rows| {
        let rows = rows.into_iter();
        rows.map(|row| (at_v6(&row[..4], row[4], row[5]), row[6]))
            .collect()
    });
    [old, new]
}

fn udp_rows<const N: usize>(family: u16) -> Option<Vec<[u32; N]>> {
    table_rows(|table, size| {
        // SAFETY: the table is as large as `size` says, and both outlive the call.
        unsafe { GetExtendedUdpTable(table, size, 0, u32::from(family), UDP_TABLE_OWNER_PID, 0) }
    })
}

/// The rows of a table of Windows, which `read` fills: it is told the room there
/// is in bytes, and says what there would have to be.
fn table_rows<const N: usize>(
    read: impl Fn(*mut c_void, *mut u32) -> u32,
) -> Option<Vec<[u32; N]>> {
    let mut table: Vec<u32> = vec![0; 1024];
    // It can grow between two calls.
    for _ in 0..10 {
        let mut size = (table.len() * 4) as u32;
        match read(table.as_mut_ptr().cast(), &mut size) {
            NO_ERROR => {
                // The number of rows comes first.
                let (rows, _) = table[1..].as_chunks::<N>();
                return Some(rows.iter().take(table[0] as usize).copied().collect());
            }
            ERROR_INSUFFICIENT_BUFFER => table.resize(size as usize / 4 + 256, 0),
            code => {
                tracing::warn!(code, "cannot see which programs listen");
                break;
            }
        }
    }
    None
}

/// The name of the file a process runs, without the folders above it. `None` if
/// Windows does not tell, as of its own processes.
pub(crate) fn program_name(pid: u32) -> Option<String> {
    let path = program_path(pid)?;
    Some(path.file_name()?.to_string_lossy().into_owned())
}

/// The file a process runs. `None` if Windows does not tell.
pub(crate) fn program_path(pid: u32) -> Option<PathBuf> {
    let process = Process::open(pid, false).ok()??;
    let mut path = [0u16; 1024];
    let mut length = path.len() as u32;
    // SAFETY: the handle is open, and `length` says how much room `path` has.
    let done = unsafe {
        QueryFullProcessImageNameW(
            process.handle.as_raw_handle(),
            PROCESS_NAME_WIN32,
            path.as_mut_ptr(),
            &mut length,
        )
    };
    if done == 0 {
        return None;
    }
    Some(OsString::from_wide(path.get(..length as usize)?).into())
}

/// A time as Windows counts, for the rest of the app. Nothing of it is lost.
pub(super) fn time(ticks: u64) -> SystemTime {
    let ticks = ticks.saturating_sub(EPOCH);
    UNIX_EPOCH + Duration::new(ticks / TICKS, (ticks % TICKS) as u32 * 100)
}

/// A server's process, by which a later start of the app knows it again.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Record {
    pub(super) server_id: String,
    pub(super) pid: u32,
    /// As Windows counts.
    pub(super) started: u64,
    /// The resolved folder the server is in.
    #[serde(default)]
    dir: PathBuf,
    /// The `level-name` it was started with. The settings can say another one while
    /// it runs.
    #[serde(default)]
    pub(super) world: Option<String>,
}

impl Record {
    pub(super) fn of(
        server_id: &str,
        dir: &Path,
        world: &str,
        process: &Process,
    ) -> io::Result<Record> {
        let resolved = std::fs::canonicalize(dir).map(simplified);
        Ok(Record {
            server_id: server_id.to_string(),
            pid: process.pid,
            started: process.started()?,
            dir: resolved.unwrap_or_else(|_| dir.to_path_buf()),
            world: Some(world.to_string()),
        })
    }

    pub(super) fn is_process(&self, pid: u32, started: u64) -> bool {
        (self.pid, self.started) == (pid, started)
    }

    pub(super) fn is_alive(&self) -> bool {
        self.open().is_some_and(|process| !process.has_ended())
    }

    /// Its process, which may have ended.
    fn open(&self) -> Option<Process> {
        // One that may not be opened is not a server of ours: its number went to
        // another program.
        let process = Process::open(self.pid, false).ok()??;
        let started = process.started().ok()?;
        (started == self.started).then_some(process)
    }

    /// Waits until the process has ended, which gives `true`, or until it is given up.
    /// Where Windows does not let it be waited for, or there is no `give_up`, it is looked
    /// at now and then, as long as someone is `waiting`.
    pub(super) fn ends(&self, give_up: Option<&GiveUp>, waiting: impl Fn() -> bool) -> bool {
        while let Some(process) = self.open() {
            if process.has_ended() {
                return true;
            }
            match give_up.map_or(Waited::Failed, |give_up| process.wait_or(give_up)) {
                Waited::Ended => return true,
                Waited::GivenUp => return false,
                Waited::Failed => {}
            }
            drop(process);
            std::thread::sleep(LOOK);
            if !waiting() {
                return false;
            }
        }
        true
    }
}

/// `run.json`, which names the processes of the servers that run.
pub(crate) struct Records {
    file: PathBuf,
    /// The processes this run of the app started, which every write puts into the
    /// file. Held while the file is read and written again.
    mine: Mutex<Vec<Record>>,
}

impl Records {
    pub(crate) fn new(file: PathBuf) -> Records {
        Records {
            file,
            mine: Mutex::default(),
        }
    }

    /// Whether a process that still runs is recorded for this server, or in a
    /// folder that is, holds or lies in `dir`. An error if that cannot be told.
    pub(crate) fn hold(&self, id: &str, dir: &Path) -> Result<bool> {
        let alive = self.alive()?;
        let folders: Vec<&Path> = alive
            .iter()
            .map(|record| record.dir.as_path())
            .filter(|folder| !folder.as_os_str().is_empty())
            .collect();
        Ok(alive.iter().any(|record| record.server_id == id)
            || find_related(dir, &folders, 1, |_, _| true).is_some())
    }

    /// The recorded processes that still run.
    pub(super) fn alive(&self) -> Result<Vec<Record>> {
        let _mine = self.lock();
        let mut records = self.read()?;
        records.retain(Record::is_alive);
        Ok(records)
    }

    /// The servers whose processes still run.
    pub(crate) fn alive_ids(&self) -> Result<Vec<String>> {
        let alive = self.alive()?;
        Ok(alive.into_iter().map(|record| record.server_id).collect())
    }

    /// Writes the file with what it holds and the processes started now. Fails if
    /// it cannot be written.
    pub(super) fn save(&self) -> Result<()> {
        let mine = self.lock();
        write_json(&self.file, &self.merged(&mine)?)
    }

    /// Records a process. If this fails, `save` is to be tried until it works.
    pub(super) fn add(&self, record: Record) -> Result<()> {
        let mut mine = self.lock();
        mine.push(record);
        write_json(&self.file, &self.merged(&mine)?)
    }

    /// Takes out a process that has ended.
    pub(super) fn remove(&self, record: &Record) {
        let mut mine = self.lock();
        mine.retain(|other| other != record);
        let removed = self.merged(&mine).and_then(|mut records| {
            records.retain(|other| other != record);
            if records.is_empty() {
                self.delete()
            } else {
                write_json(&self.file, &records)
            }
        });
        if let Err(error) = removed {
            // It does no harm there: the process is known to have ended.
            warn(&error, "cannot take a server that ended out of run.json");
        }
    }

    /// What the file names and still runs, and the processes started now.
    fn merged(&self, mine: &[Record]) -> Result<Vec<Record>> {
        let mut records = self.read()?;
        records.retain(|record| !mine.contains(record) && record.is_alive());
        records.extend_from_slice(mine);
        Ok(records)
    }

    /// Nothing if the file cannot be understood, which is then kept under another
    /// name. The lock has to be held.
    fn read(&self) -> Result<Vec<Record>> {
        match read_json(&self.file) {
            Ok(records) => Ok(records.unwrap_or_default()),
            Err(Error::Json { .. }) => {
                let aside = (1..)
                    .map(|n| self.file.with_extension(format!("damaged-{n}.json")))
                    .find(|aside| !aside.exists())
                    .unwrap_or_default();
                std::fs::rename(&self.file, aside).map_err(|source| self.failed(source))?;
                tracing::warn!("run.json is damaged and was kept aside");
                Ok(Vec::new())
            }
            Err(error) => Err(error),
        }
    }

    fn delete(&self) -> Result<()> {
        match std::fs::remove_file(&self.file) {
            Err(source) if source.kind() != io::ErrorKind::NotFound => Err(self.failed(source)),
            _ => Ok(()),
        }
    }

    fn failed(&self, source: io::Error) -> Error {
        Error::Io {
            path: self.file.clone(),
            source,
        }
    }

    fn lock(&self) -> MutexGuard<'_, Vec<Record>> {
        // Whole whatever a panic interrupts.
        self.mine.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Logs an error without the path in it, which can hold the user's name.
pub(super) fn warn(error: &Error, what: &str) {
    match error {
        Error::Io { source, .. } => tracing::warn!(kind = %source.kind(), "{what}"),
        _ => tracing::warn!("{what}"),
    }
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader, Read};
    use std::net::{TcpListener, TcpStream};
    use std::os::windows::io::AsRawSocket;
    use std::process::{Command, Stdio};

    use windows_sys::Win32::Networking::WinSock::{IPPROTO_IPV6, IPV6_V6ONLY, setsockopt};

    use super::*;

    #[test]
    fn times_are_exact() {
        assert_eq!(time(EPOCH), UNIX_EPOCH);
        let later = time(EPOCH + 3 * TICKS + 7);
        assert_eq!(later, UNIX_EPOCH + Duration::new(3, 700));
        assert_ne!(later, time(EPOCH + 3 * TICKS + 8));
    }

    #[test]
    fn a_process_tells_what_it_uses() {
        let process = Process::open(std::process::id(), false).unwrap().unwrap();
        let before = process.computed().unwrap();
        let start = std::time::Instant::now();
        // Windows counts in steps of about 16 ms.
        while process.computed().unwrap() < before + TICKS / 10 {
            assert!(start.elapsed() < Duration::from_secs(30));
        }
        let memory = process.memory().unwrap();
        assert!((1 << 20..1 << 40).contains(&memory), "{memory}");
    }

    /// One that runs until it is ended.
    fn sleeper() -> Child {
        let mut ping = Command::new("ping");
        ping.args(["-n", "600", "127.0.0.1"]).stdout(Stdio::null());
        ping.spawn().unwrap()
    }

    #[test]
    fn a_wait_ends_with_the_process_or_when_it_is_given_up_and_can_fail() {
        let mut child = sleeper();
        let process = Process::open(child.id(), false).unwrap().unwrap();
        let record = Record::of("a", Path::new("a"), "world", &process).unwrap();
        // Told before and during the wait.
        let give_up = GiveUp::new().unwrap();
        std::thread::scope(|scope| {
            let waits = scope.spawn(|| record.ends(Some(&give_up), || panic!("it looks")));
            std::thread::sleep(Duration::from_millis(200));
            assert!(!waits.is_finished());
            give_up.tell();
            assert!(!waits.join().unwrap());
        });
        assert_eq!(process.wait_or(&give_up), Waited::GivenUp);

        // Without the right to wait for it that fails, which says nothing of the process.
        // SAFETY: takes no pointers.
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, child.id()) };
        let blind = Process {
            // SAFETY: the handle is new and belongs to no one else.
            handle: unsafe { OwnedHandle::from_raw_handle(handle) },
            pid: child.id(),
            looks: Arc::default(),
        };
        let nobody = GiveUp::new().unwrap();
        assert_eq!(blind.wait_or(&nobody), Waited::Failed);

        // It is then looked at, while someone wants to know.
        let looks = std::cell::Cell::new(0);
        let waiting = || {
            looks.set(looks.get() + 1);
            looks.get() < 3
        };
        assert!(!record.ends(None, waiting));
        std::thread::scope(|scope| {
            let looks = scope.spawn(|| record.ends(None, || true));
            let waits = scope.spawn(|| record.ends(Some(&nobody), || panic!("it looks")));
            std::thread::sleep(Duration::from_millis(200));
            assert!(!looks.is_finished() && !waits.is_finished());
            child.kill().unwrap();
            assert!(waits.join().unwrap());
            assert!(looks.join().unwrap());
        });
        child.wait().unwrap();
    }

    #[test]
    fn a_process_is_known_by_its_start_time() {
        let process = Process::open(std::process::id(), false).unwrap().unwrap();
        let mine = Record::of("a", Path::new("a"), "world", &process).unwrap();
        assert!(mine.is_alive());
        let started = time(mine.started);
        assert!(started <= SystemTime::now());
        let other = Record {
            started: mine.started + 1,
            ..mine
        };
        assert!(!other.is_alive());
    }

    #[test]
    fn a_listener_is_known_by_its_process() {
        let process = Process::open(std::process::id(), false).unwrap().unwrap();
        for address in ["127.0.0.1:0", "[::1]:0"] {
            let listener = TcpListener::bind(address).unwrap();
            let mut address = listener.local_addr().unwrap();
            assert!(process.listens_at(address), "{address}");
            address.set_ip("127.0.0.2".parse().unwrap());
            assert!(!process.listens_at(address), "{address}");
        }

        // This program again, for the test below only.
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "run::process::tests::listens_for_another_test"])
            .arg("--nocapture")
            .env(LISTEN, "127.0.0.1:0")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        // It ends when this is dropped, also when this test fails.
        let stdin = child.stdin.take();
        let mut printed = BufReader::new(child.stdout.take().unwrap()).lines();
        let address: SocketAddr = printed
            .by_ref()
            .map(|line| line.unwrap())
            .find_map(|line| Some(line.split_once("listens at ")?.1.parse().unwrap()))
            .unwrap();
        let other = Process::open(child.id(), false).unwrap().unwrap();
        assert!(other.listens_at(address));
        // This program started that one, which did not start this one.
        assert!(process.listens_at(address));
        let own = TcpListener::bind("127.0.0.1:0").unwrap();
        assert!(!other.listens_at(own.local_addr().unwrap()));
        drop(stdin);
        // To the end: it cannot finish if no one takes what it still prints.
        printed.for_each(drop);
        child.wait().unwrap();
    }

    /// Two can listen at one address, and Windows gives what comes to one of them.
    #[tokio::test]
    async fn who_answers_is_told_by_the_connection_and_not_by_who_listens() {
        let at = |address: SocketAddr| {
            let socket = tokio::net::TcpSocket::new_v4().unwrap();
            socket.set_reuseaddr(true).unwrap();
            socket.bind(address).unwrap();
            socket.listen(5).unwrap()
        };
        let ours = at("127.0.0.1:0".parse().unwrap());
        let address = ours.local_addr().unwrap();
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "run::process::tests::listens_for_another_test"])
            .arg("--nocapture")
            .env(LISTEN, address.to_string())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        // It ends when this is dropped, also when this test fails.
        let stdin = child.stdin.take();
        let mut printed = BufReader::new(child.stdout.take().unwrap()).lines();
        let there = printed.by_ref().map(|line| line.unwrap());
        assert!(there.into_iter().any(|line| line.contains("listens at ")));
        let this = Process::open(std::process::id(), false).unwrap().unwrap();
        let server = Process::open(child.id(), false).unwrap().unwrap();
        let connect = || tokio::net::TcpStream::connect(address);

        // The first gets it, though the server listens there as well.
        let stream = connect().await.unwrap();
        let from = stream.local_addr().unwrap();
        let limit = Duration::from_secs(10);
        let taken = tokio::time::timeout(limit, ours.accept()).await;
        let (taken, _) = taken.unwrap().unwrap();
        assert!(server.listens_at(address));
        assert_eq!(server.whose(address, Some(from)), Whose::Other);
        assert_eq!(this.whose(address, Some(from)), Whose::Own);
        // Once the connection is gone, one of the two is not the server.
        assert_eq!(server.whose(address, None), Whose::Other);
        drop((stream, taken, ours));

        // Then it is the server that is there alone, which this one has started.
        let stream = connect().await.unwrap();
        let from = stream.local_addr().unwrap();
        assert_eq!(server.whose(address, Some(from)), Whose::Own);
        assert_eq!(this.whose(address, Some(from)), Whose::Own);
        // Once that is gone nothing says that it was not another one before.
        assert_eq!(server.whose(address, None), Whose::Unknown);
        drop(stream);
        drop(stdin);
        // To the end: it cannot finish if no one takes what it still prints.
        printed.for_each(drop);
        child.wait().unwrap();
        // Nobody is there any more: nothing speaks for it or against it.
        assert_eq!(this.whose(address, None), Whose::Unknown);
    }

    const LISTEN: &str = "MCSM_TEST_LISTEN";

    /// The other process of the tests above. By itself this does nothing.
    #[test]
    fn listens_for_another_test() {
        let Ok(address) = std::env::var(LISTEN) else {
            return;
        };
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let _inside = runtime.enter();
        let socket = tokio::net::TcpSocket::new_v4().unwrap();
        // Also where another one listens already.
        socket.set_reuseaddr(true).unwrap();
        socket.bind(address.parse().unwrap()).unwrap();
        let listener = socket.listen(5).unwrap();
        println!("listens at {}", listener.local_addr().unwrap());
        let _ = std::io::stdin().read(&mut [0]);
    }

    /// How Windows lists a socket for both families, as Java opens it, and one for
    /// IPv6 alone.
    #[tokio::test]
    #[ignore = "listens on every address, so the Windows firewall may ask the user"]
    async fn a_listener_for_both_families_is_listed_for_each() {
        let process = Process::open(std::process::id(), false).unwrap().unwrap();
        for both in [true, false] {
            let socket = tokio::net::TcpSocket::new_v6().unwrap();
            let only_new = i32::from(!both);
            // SAFETY: the socket is open, and the value is as large as is said.
            let set = unsafe {
                setsockopt(
                    socket.as_raw_socket() as usize,
                    IPPROTO_IPV6,
                    IPV6_V6ONLY,
                    (&raw const only_new).cast(),
                    size_of_val(&only_new) as i32,
                )
            };
            assert_eq!(set, 0);
            socket.bind("[::]:0".parse().unwrap()).unwrap();
            let listener = socket.listen(1).unwrap();
            let port = listener.local_addr().unwrap().port();

            let mut listed: Vec<String> = listeners()
                .into_iter()
                .filter(|(address, pid)| address.port() == port && *pid == process.pid)
                .map(|(address, _)| address.ip().to_string())
                .collect();
            listed.sort();
            let expected: &[&str] = if both { &["0.0.0.0", "::"] } else { &["::"] };
            assert_eq!(listed, expected);
            for (ip, serves) in [
                ("0.0.0.0", both),
                ("127.0.0.1", both),
                ("::", true),
                ("::1", true),
            ] {
                let address = SocketAddr::new(ip.parse().unwrap(), port);
                assert_eq!(process.listens_at(address), serves, "{address}, {both}");
            }
        }
    }

    #[test]
    fn a_port_is_a_servers_only_if_no_other_program_is_there_too() {
        let at = |text: &str| -> SocketAddr { text.parse().unwrap() };
        let is_alone = |bound: &[(&str, u32)]| {
            let bound: Vec<_> = bound.iter().map(|&(ip, pid)| (at(ip), pid)).collect();
            alone(at("127.0.0.1:7000"), &bound, |pid| pid == 1 || pid == 2)
        };
        assert!(is_alone(&[("127.0.0.1:7000", 1)]));
        let each = [("0.0.0.0:7000", 1), ("[::]:7000", 1), ("127.0.0.1:7001", 9)];
        assert!(is_alone(&each));
        // One it started counts as it does.
        assert!(is_alone(&[("0.0.0.0:7000", 2)]));
        // Nothing there, or only where that address does not lead.
        assert!(!is_alone(&[]));
        assert!(!is_alone(&[("127.0.0.2:7000", 1), ("[::]:7000", 1)]));
        // Another program, alone or beside it.
        assert!(!is_alone(&[("127.0.0.1:7000", 9)]));
        assert!(!is_alone(&[("0.0.0.0:7000", 1), ("127.0.0.1:7000", 9)]));
    }

    /// This test, which holds a listener and a connection to it.
    fn connected() -> (ProcessId, TcpListener, TcpStream, SocketAddr, SocketAddr) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let ours = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (to, from) = (ours.peer_addr().unwrap(), ours.local_addr().unwrap());
        let me = ProcessId::of(std::process::id()).unwrap();
        (me, listener, ours, to, from)
    }

    /// A program that this one started, which so did not start this one.
    fn another() -> std::process::Child {
        Command::new("cmd")
            .args(["/c", "pause"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .unwrap()
    }

    #[test]
    fn a_port_is_asked_of_with_the_process_that_is_to_have_it() {
        let (me, listener, _ours, to, _) = connected();
        let udp = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let at = udp.local_addr().unwrap();
        let mut other = another();
        let theirs = ProcessId::of(other.id()).unwrap();
        let holders = Holders::read();
        other.kill().unwrap();
        other.wait().unwrap();

        assert!(holders.takes(me, to, Proto::Tcp));
        assert!(!holders.takes(theirs, to, Proto::Tcp), "another program");
        assert!(holders.takes(me, at, Proto::Udp));
        assert!(!holders.takes(theirs, at, Proto::Udp), "another program");
        drop(listener);
    }

    #[test]
    fn who_comes_to_a_port_from_outside_is_told_apart_by_the_process() {
        let (me, server) = (
            ProcessId::of(std::process::id()).unwrap(),
            std::process::id(),
        );
        let mut other = another();
        let theirs = ProcessId::of(other.id()).unwrap();
        let at = |text: &str| -> SocketAddr { text.parse().unwrap() };
        let (here, far) = (at("192.168.0.10:25565"), at("203.0.113.9:50000"));
        let holders = Holders {
            connections: Some(vec![
                (here, far, server),
                (
                    at("[::ffff:192.168.0.10]:25565"),
                    at("[::ffff:203.0.113.8]:1"),
                    server,
                ),
                (at("127.0.0.1:25565"), at("127.0.0.1:50001"), server),
                (here, at("192.168.0.10:50002"), server),
                (at("192.168.0.10:25575"), at("203.0.113.7:3"), server),
                // Windows itself, which the server has not started.
                (here, at("203.0.113.6:4"), 4),
                (at("192.168.0.10:25566"), at("203.0.113.5:5"), other.id()),
            ]),
            ..Holders::read()
        };
        let come = holders.come_to(me, 25565).unwrap();
        assert_eq!(come, [far, at("[::ffff:203.0.113.8]:1")]);
        assert_eq!(
            holders.come_to(theirs, 25566).unwrap(),
            [at("203.0.113.5:5")]
        );
        let none = Holders {
            connections: None,
            ..holders
        };
        assert!(none.come_to(me, 25565).is_none());
        other.kill().unwrap();
        other.wait().unwrap();
    }

    #[test]
    fn the_server_end_of_a_connection_is_known_by_its_process() {
        // Also before the listener has taken it.
        let (me, listener, _ours, to, from) = connected();
        assert!(Holders::read().serves(me, to, from));
        let _taken = listener.accept().unwrap();
        let mut other = another();
        let theirs = ProcessId::of(other.id()).unwrap();
        let holders = Holders::read();
        other.kill().unwrap();
        other.wait().unwrap();

        assert!(holders.serves(me, to, from));
        assert!(!holders.serves(theirs, to, from), "another program");
        let no = SocketAddr::new(from.ip(), from.port() ^ 1);
        assert!(!holders.serves(me, to, no), "no such connection");
    }

    #[test]
    fn a_process_is_known_by_its_number_and_when_it_was_made() {
        let (me, _listener, _ours, to, from) = connected();
        let holders = Holders::read();
        assert!(holders.takes(me, to, Proto::Tcp) && holders.serves(me, to, from));
        // The number has gone to another since.
        let before = ProcessId {
            started: me.started - 1,
            ..me
        };
        assert!(!holders.takes(before, to, Proto::Tcp));
        assert!(!holders.serves(before, to, from));
    }

    #[test]
    fn a_table_that_windows_does_not_give_is_not_taken_for_an_empty_one() {
        // "Access is denied."
        assert_eq!(table_rows::<2>(|_, _| 5), None);
        assert_eq!(both(Some(vec![1]), None), None);
        assert_eq!(both(None, Some(vec![1])), None);
        assert_eq!(both(Some(vec![1]), Some(vec![2])), Some(vec![1, 2]));
        let (me, _listener, _ours, to, from) = connected();
        let mut holders = Holders::read();
        (holders.listeners, holders.connections) = (None, None);
        assert!(!holders.takes(me, to, Proto::Tcp));
        assert!(!holders.serves(me, to, from));
    }

    #[test]
    fn a_listener_has_to_serve_the_address() {
        for (listener, wanted, expected) in [
            ("127.0.0.1", "127.0.0.1", true),
            ("127.0.0.1", "127.0.0.2", false),
            ("127.0.0.1", "0.0.0.0", false),
            ("0.0.0.0", "0.0.0.0", true),
            ("0.0.0.0", "127.0.0.1", true),
            ("0.0.0.0", "::1", false),
            ("0.0.0.0", "::", false),
            // Listening there for both families shows as `0.0.0.0` too.
            ("::", "0.0.0.0", false),
            ("::", "127.0.0.1", false),
            ("::", "::", true),
            ("::", "::1", true),
            ("::ffff:127.0.0.1", "127.0.0.1", true),
            ("::1", "::", false),
            ("::1", "0.0.0.0", false),
        ] {
            let served = serves(listener.parse().unwrap(), wanted.parse().unwrap());
            assert_eq!(served, expected, "{listener} for {wanted}");
        }
    }

    /// The same address on two interfaces is two places. One of which the interface is
    /// not known can be either.
    #[test]
    fn an_address_of_one_interface_is_not_that_of_another() {
        let at =
            |scope| SocketAddr::from(SocketAddrV6::new("fe80::1".parse().unwrap(), 7, 0, scope));
        for (a, b, expected) in [(4, 4, true), (4, 5, false), (4, 0, true), (0, 5, true)] {
            assert_eq!(same_end(at(a), at(b)), expected, "{a} and {b}");
            assert_eq!(gets(at(a), at(b)), expected, "{a} for {b}");
        }
        // One for every address is on each interface.
        assert!(gets("[::]:7".parse().unwrap(), at(4)));
        // As Windows writes it.
        let mut row = [0; 4];
        row[0] = u32::from_ne_bytes([0xfe, 0x80, 0, 0]);
        row[3] = u32::from_ne_bytes([0, 0, 0, 1]);
        assert_eq!(at_v6(&row, 4, u32::from(7u16.to_be())), at(4));
    }

    #[test]
    fn the_record_keeps_only_what_runs() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("run.json");
        let records = Records::new(file.clone());
        let process = Process::open(std::process::id(), false).unwrap().unwrap();
        let mine = Record::of("a", dir.path(), "world", &process).unwrap();
        let gone = Record {
            started: mine.started - 1,
            ..mine.clone()
        };
        write_json(&file, &[&gone]).unwrap();
        records.add(mine.clone()).unwrap();
        assert_eq!(records.read().unwrap(), std::slice::from_ref(&mine));
        // Its folder is held, with those around it and in it, and no other.
        assert!(records.hold("a", Path::new("C:/elsewhere")).unwrap());
        for held in [
            dir.path(),
            dir.path().parent().unwrap(),
            &dir.path().join("x"),
        ] {
            assert!(records.hold("b", held).unwrap());
        }
        assert!(!records.hold("b", Path::new("C:/elsewhere")).unwrap());
        // A damaged file does not stay in the way, and loses nothing of ours.
        std::fs::write(&file, "{").unwrap();
        assert_eq!(records.alive().unwrap(), []);
        records.save().unwrap();
        assert_eq!(records.alive().unwrap(), std::slice::from_ref(&mine));
        records.remove(&mine);
        assert!(!file.exists());
        // One that cannot be read says nothing, and is not empty for that.
        std::fs::create_dir(&file).unwrap();
        let unknown = records.hold("a", dir.path());
        assert!(matches!(unknown, Err(Error::Io { .. })), "{unknown:?}");
    }
}
