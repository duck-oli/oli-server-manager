//! Processes that are known by their number and their start time, and the record
//! of the ones that belong to servers.

use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::PathBuf;
use std::process::Child;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use windows_sys::Win32::Foundation::{ERROR_INVALID_PARAMETER, FILETIME, WAIT_OBJECT_0};
use windows_sys::Win32::System::Threading::{
    GetExitCodeProcess, GetProcessTimes, INFINITE, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    PROCESS_SYNCHRONIZE, PROCESS_TERMINATE, TerminateProcess, WaitForSingleObject,
};

use crate::store::{read_json, write_json};
use crate::{Error, Result};

/// From 1601, where Windows starts counting, to 1970, in its unit of 100 ns.
const EPOCH: u64 = 116_444_736_000_000_000;
const TICKS: u64 = 10_000_000;

/// An open process. Its number cannot go to another one meanwhile. Dropping this
/// leaves the process alone.
#[derive(Debug)]
pub(super) struct Process {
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
    pub(super) fn open(pid: u32, to_end: bool) -> io::Result<Option<Process>> {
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

    /// When it was started, as Windows counts.
    pub(super) fn started(&self) -> io::Result<u64> {
        let mut started = FILETIME::default();
        let mut others = [FILETIME::default(); 3];
        let [ended, kernel, user] = &mut others;
        // SAFETY: the handle is open, and the times outlive the call.
        let done = unsafe {
            GetProcessTimes(
                self.handle.as_raw_handle(),
                &mut started,
                ended,
                kernel,
                user,
            )
        };
        if done == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(u64::from(started.dwHighDateTime) << 32 | u64::from(started.dwLowDateTime))
    }

    /// Waits until it has ended, for good or as long as `limit`. `false` if it has
    /// not.
    pub(super) fn wait(&self, limit: Option<Duration>) -> bool {
        let limit = limit.map_or(INFINITE, |limit| limit.as_millis() as u32);
        // SAFETY: the handle is open.
        unsafe { WaitForSingleObject(self.handle.as_raw_handle(), limit) == WAIT_OBJECT_0 }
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
        if self.wait(Some(Duration::ZERO)) {
            return Ok(false);
        }
        // SAFETY: the handle is open.
        if unsafe { TerminateProcess(self.handle.as_raw_handle(), 1) } != 0 {
            return Ok(true);
        }
        let error = io::Error::last_os_error();
        // It may have ended just now.
        if self.wait(Some(Duration::ZERO)) {
            Ok(false)
        } else {
            Err(error)
        }
    }
}

/// A time as Windows counts, for the rest of the app. Nothing of it is lost.
pub(super) fn time(ticks: u64) -> SystemTime {
    let ticks = ticks.saturating_sub(EPOCH);
    UNIX_EPOCH + Duration::new(ticks / TICKS, (ticks % TICKS) as u32 * 100)
}

/// A server's process, by which a later start of the app knows it again.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Record {
    pub(super) server_id: String,
    pub(super) pid: u32,
    /// As Windows counts.
    pub(super) started: u64,
}

impl Record {
    pub(super) fn of(server_id: &str, process: &Process) -> io::Result<Record> {
        Ok(Record {
            server_id: server_id.to_string(),
            pid: process.pid,
            started: process.started()?,
        })
    }

    fn is_alive(&self) -> bool {
        // One that may not be opened is not a server of ours.
        matches!(Process::open(self.pid, false), Ok(Some(process))
            if process.started().is_ok_and(|started| started == self.started)
                && !process.wait(Some(Duration::ZERO)))
    }
}

/// `run.json`, which names the processes of the servers that run.
pub(super) struct Records {
    file: PathBuf,
    /// Held while the file is read and written again.
    lock: Mutex<()>,
}

impl Records {
    pub(super) fn new(file: PathBuf) -> Records {
        Records {
            file,
            lock: Mutex::new(()),
        }
    }

    /// The recorded processes that still run.
    pub(super) fn alive(&self) -> Vec<Record> {
        let mut records = self.read().unwrap_or_else(|error| {
            warn(
                &error,
                "cannot read run.json, so no server is known to be left",
            );
            Vec::new()
        });
        records.retain(Record::is_alive);
        records
    }

    pub(super) fn add(&self, record: Record) {
        self.change(|records| {
            records.retain(Record::is_alive);
            records.push(record);
        });
    }

    pub(super) fn remove(&self, record: &Record) {
        self.change(|records| records.retain(|other| other != record));
    }

    /// The server goes on whether this works or not, so an error is only logged.
    fn change(&self, change: impl FnOnce(&mut Vec<Record>)) {
        let _lock = self.lock.lock().unwrap_or_else(PoisonError::into_inner);
        let changed = match self.read() {
            // What it said is lost either way.
            Err(Error::Json { .. }) => Ok(Vec::new()),
            read => read,
        }
        .and_then(|mut records| {
            change(&mut records);
            if records.is_empty() {
                self.delete()
            } else {
                write_json(&self.file, &records)
            }
        });
        if let Err(error) = changed {
            warn(&error, "cannot update run.json");
        }
    }

    fn read(&self) -> Result<Vec<Record>> {
        Ok(read_json(&self.file)?.unwrap_or_default())
    }

    fn delete(&self) -> Result<()> {
        match std::fs::remove_file(&self.file) {
            Err(source) if source.kind() != io::ErrorKind::NotFound => Err(Error::Io {
                path: self.file.clone(),
                source,
            }),
            _ => Ok(()),
        }
    }
}

/// Logs an error without the path in it, which can hold the user's name.
fn warn(error: &Error, what: &str) {
    match error {
        Error::Io { source, .. } => tracing::warn!(kind = %source.kind(), "{what}"),
        _ => tracing::warn!("{what}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_are_exact() {
        assert_eq!(time(EPOCH), UNIX_EPOCH);
        let later = time(EPOCH + 3 * TICKS + 7);
        assert_eq!(later, UNIX_EPOCH + Duration::new(3, 700));
        assert_ne!(later, time(EPOCH + 3 * TICKS + 8));
    }

    #[test]
    fn a_process_is_known_by_its_start_time() {
        let process = Process::open(std::process::id(), false).unwrap().unwrap();
        let mine = Record::of("a", &process).unwrap();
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
    fn the_record_keeps_only_what_runs() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("run.json");
        let records = Records::new(file.clone());
        let process = Process::open(std::process::id(), false).unwrap().unwrap();
        let mine = Record::of("a", &process).unwrap();
        let gone = Record {
            started: mine.started - 1,
            ..mine.clone()
        };
        write_json(&file, &[&gone]).unwrap();
        records.add(mine.clone());
        assert_eq!(records.read().unwrap(), std::slice::from_ref(&mine));
        // A damaged file does not stay in the way.
        std::fs::write(&file, "{").unwrap();
        assert_eq!(records.alive(), []);
        records.add(mine.clone());
        assert_eq!(records.alive(), std::slice::from_ref(&mine));
        records.remove(&mine);
        assert!(!file.exists());
    }
}
