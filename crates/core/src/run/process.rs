//! Processes that are known by their number and their start time, and the record
//! of the ones that belong to servers.

use std::collections::HashMap;
use std::ffi::{OsString, c_void};
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::os::windows::ffi::OsStringExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::process::Child;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use windows_sys::Win32::Foundation::{
    ERROR_INSUFFICIENT_BUFFER, ERROR_INVALID_PARAMETER, FILETIME, INVALID_HANDLE_VALUE, NO_ERROR,
    WAIT_OBJECT_0,
};
use windows_sys::Win32::NetworkManagement::IpHelper::{
    GetExtendedTcpTable, GetExtendedUdpTable, MIB_TCP6ROW_OWNER_PID, MIB_TCPROW_OWNER_PID,
    MIB_UDP6ROW_OWNER_PID, MIB_UDPROW_OWNER_PID, TCP_TABLE_OWNER_PID_LISTENER, UDP_TABLE_OWNER_PID,
};
use windows_sys::Win32::Networking::WinSock::{AF_INET, AF_INET6};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows_sys::Win32::System::Threading::{
    ALL_PROCESSOR_GROUPS, GetActiveProcessorCount, GetExitCodeProcess, GetProcessTimes, INFINITE,
    OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
    PROCESS_TERMINATE, QueryFullProcessImageNameW, TerminateProcess, WaitForSingleObject,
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

/// An open process. Its number cannot go to another one meanwhile. Dropping this
/// leaves the process alone.
#[derive(Debug)]
pub(crate) struct Process {
    handle: OwnedHandle,
    pid: u32,
}

impl From<Child> for Process {
    fn from(child: Child) -> Process {
        Process {
            pid: child.id(),
            handle: child.into(),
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
        Ok(Some(Process { handle, pid }))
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

    pub(crate) fn has_ended(&self) -> bool {
        self.wait(Some(Duration::ZERO))
    }

    /// Whether this process, or one it started, listens so that `address` reaches it.
    /// Some installations of Java start another one, which is the real server.
    pub(super) fn listens_at(&self, address: SocketAddr) -> bool {
        listeners().iter().any(|(listener, pid)| {
            listener.port() == address.port()
                && serves(listener.ip(), address.ip())
                && (*pid == self.pid || self.is_above(*pid))
        })
    }

    /// Whether this process started the one with this number, itself or by way of
    /// others that still run.
    fn is_above(&self, pid: u32) -> bool {
        let parents = parents();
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

/// Whether someone who listens at `listener` serves a server's address `wanted`.
fn serves(listener: IpAddr, wanted: IpAddr) -> bool {
    // An address of the old family can be written as one of the new.
    let (listener, wanted) = (listener.to_canonical(), wanted.to_canonical());
    // Windows lists one that listens for both families, as Java does, for each of
    // them. So one that is listed as `::` only does not serve IPv4.
    listener == wanted || (listener.is_unspecified() && listener.is_ipv4() == wanted.is_ipv4())
}

/// Whether what comes to `address` over `proto` gets to the process `pid`, or to
/// one it started, and no other program is there too. `false` where that cannot
/// be told.
///
/// Asks Windows: not for a thread that draws.
pub fn listens_alone(pid: u32, address: SocketAddr, proto: Proto) -> bool {
    let Ok(Some(process)) = Process::open(pid, false) else {
        return false;
    };
    let bound = match proto {
        Proto::Tcp => listeners(),
        Proto::Udp => udp_sockets(),
    };
    // While `process` is open its number is nobody else's.
    let ours = |other| other == pid || process.is_above(other);
    !process.has_ended() && alone(address, &bound, ours)
}

/// [`listens_alone`], with what Windows said is bound, and whose processes are
/// the server's.
fn alone(address: SocketAddr, bound: &[(SocketAddr, u32)], ours: impl Fn(u32) -> bool) -> bool {
    // All that could get it: Windows is not relied on to pick the one of ours.
    let mut there = bound
        .iter()
        .filter(|(at, _)| at.port() == address.port() && serves(at.ip(), address.ip()))
        .peekable();
    there.peek().is_some() && there.all(|&(_, pid)| ours(pid))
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

/// Where something listens for TCP, with the process that does.
pub(crate) fn listeners() -> Vec<(SocketAddr, u32)> {
    const V4: usize = size_of::<MIB_TCPROW_OWNER_PID>() / 4;
    const V6: usize = size_of::<MIB_TCP6ROW_OWNER_PID>() / 4;
    // The rows are made of numbers of four bytes: here are the places of the
    // address, the port and the process among them.
    let v4 = listener_rows::<V4>(AF_INET).into_iter().map(|row| {
        let ip = Ipv4Addr::from(row[1].to_ne_bytes());
        (IpAddr::from(ip), row[2], row[5])
    });
    let v6 = listener_rows::<V6>(AF_INET6).into_iter().map(|row| {
        let mut ip = [0; 16];
        for (bytes, number) in ip.chunks_mut(4).zip(row) {
            bytes.copy_from_slice(&number.to_ne_bytes());
        }
        (IpAddr::from(ip), row[5], row[13])
    });
    v4.chain(v6)
        // The port is in the byte order of the network, in the lower half.
        .map(|(ip, port, pid)| ((ip, u16::from_be(port as u16)).into(), pid))
        .collect()
}

/// The table of listeners, each row as `N` numbers. Empty if Windows does not give
/// it.
fn listener_rows<const N: usize>(family: u16) -> Vec<[u32; N]> {
    table_rows(|table, size| {
        // SAFETY: the table is as large as `size` says, and both outlive the call.
        unsafe {
            GetExtendedTcpTable(
                table,
                size,
                0,
                u32::from(family),
                TCP_TABLE_OWNER_PID_LISTENER,
                0,
            )
        }
    })
}

/// Where something takes UDP packets, with the process that does.
pub(crate) fn udp_sockets() -> Vec<(SocketAddr, u32)> {
    const V4: usize = size_of::<MIB_UDPROW_OWNER_PID>() / 4;
    const V6: usize = size_of::<MIB_UDP6ROW_OWNER_PID>() / 4;
    // As with `listeners`.
    let v4 = udp_rows::<V4>(AF_INET).into_iter().map(|row| {
        let ip = Ipv4Addr::from(row[0].to_ne_bytes());
        (IpAddr::from(ip), row[1], row[2])
    });
    let v6 = udp_rows::<V6>(AF_INET6).into_iter().map(|row| {
        let mut ip = [0; 16];
        for (bytes, number) in ip.chunks_mut(4).zip(row) {
            bytes.copy_from_slice(&number.to_ne_bytes());
        }
        (IpAddr::from(ip), row[5], row[6])
    });
    v4.chain(v6)
        .map(|(ip, port, pid)| ((ip, u16::from_be(port as u16)).into(), pid))
        .collect()
}

fn udp_rows<const N: usize>(family: u16) -> Vec<[u32; N]> {
    table_rows(|table, size| {
        // SAFETY: the table is as large as `size` says, and both outlive the call.
        unsafe { GetExtendedUdpTable(table, size, 0, u32::from(family), UDP_TABLE_OWNER_PID, 0) }
    })
}

/// The rows of a table of Windows, which `read` fills: it is told the room there
/// is in bytes, and says what there would have to be.
fn table_rows<const N: usize>(read: impl Fn(*mut c_void, *mut u32) -> u32) -> Vec<[u32; N]> {
    let mut table: Vec<u32> = vec![0; 1024];
    // It can grow between two calls.
    for _ in 0..10 {
        let mut size = (table.len() * 4) as u32;
        match read(table.as_mut_ptr().cast(), &mut size) {
            NO_ERROR => {
                // The number of rows comes first.
                let (rows, _) = table[1..].as_chunks::<N>();
                return rows.iter().take(table[0] as usize).copied().collect();
            }
            ERROR_INSUFFICIENT_BUFFER => table.resize(size as usize / 4 + 256, 0),
            code => {
                tracing::warn!(code, "cannot see which programs listen");
                break;
            }
        }
    }
    Vec::new()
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

    fn is_alive(&self) -> bool {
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

    /// Waits until the process has ended, or until no one is `waiting` any more, which
    /// is asked each time `poll` is over. `true` if the process goes on.
    pub(super) fn outlasts(&self, poll: Duration, waiting: impl Fn() -> bool) -> bool {
        let Some(process) = self.open() else {
            return false;
        };
        while !process.wait(Some(poll)) {
            if !waiting() {
                return true;
            }
        }
        false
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
    use std::net::TcpListener;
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
            .env(LISTEN, "1")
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

    const LISTEN: &str = "MCSM_TEST_LISTEN";

    /// The other process of the test above. By itself this does nothing.
    #[test]
    fn listens_for_another_test() {
        if std::env::var_os(LISTEN).is_none() {
            return;
        }
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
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

    #[test]
    fn a_port_is_asked_of_with_the_number_of_a_process() {
        let tcp = TcpListener::bind("127.0.0.1:0").unwrap();
        let udp = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let (tcp, udp) = (tcp.local_addr().unwrap(), udp.local_addr().unwrap());
        let me = std::process::id();
        let holder = TcpListener::bind("127.0.0.1:0").unwrap();
        assert!(listens_alone(me, holder.local_addr().unwrap(), Proto::Tcp));
        assert!(listens_alone(me, udp, Proto::Udp));
        // Nothing listens for TCP where only packets are taken.
        assert!(!listens_alone(me, udp, Proto::Tcp) || tcp.port() == udp.port());
        // Another program, which did not start this one.
        let mut other = Command::new("cmd")
            .args(["/c", "pause"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let held = listens_alone(other.id(), holder.local_addr().unwrap(), Proto::Tcp);
        other.kill().unwrap();
        other.wait().unwrap();
        assert!(!held);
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
