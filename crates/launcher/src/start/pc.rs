//! What is asked of Windows: a process by its number and its start, and the memory of
//! the PC. Processes are only looked at: none is ended but one that was never let run.

use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};

use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;
use windows_sys::Win32::Foundation::{
    ERROR_INVALID_PARAMETER, FILETIME, HWND, INVALID_HANDLE_VALUE, LPARAM, STILL_ACTIVE,
    WAIT_OBJECT_0,
};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT, JOB_OBJECT_LIMIT_BREAKAWAY_OK,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JobObjectExtendedLimitInformation, SetInformationJobObject,
};
use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows_sys::Win32::System::Threading::{
    GetExitCodeProcess, GetProcessTimes, INFINITE, OpenProcess, OpenThread,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, ResumeThread, THREAD_SUSPEND_RESUME,
    TerminateProcess, WaitForSingleObject,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetWindowThreadProcessId, IsWindowVisible,
};
use windows_sys::core::BOOL;

/// A process among all there ever are: Windows gives a number again.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Id {
    pub number: u32,
    /// When it was started, as Windows counts. `None` if it does not tell.
    pub started: Option<u64>,
}

/// Ends a process with the launcher, however that ends, until it is let go: Windows does
/// it when the last handle of the job is closed.
pub(super) struct Tie(OwnedHandle);

impl Tie {
    /// From here on the process, and all it starts, may outlive the launcher.
    pub fn let_go(self) -> io::Result<()> {
        self.limit(0)
    }

    fn limit(&self, more: JOB_OBJECT_LIMIT) -> io::Result<()> {
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        // What the game starts may leave the job, as if there were none.
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_BREAKAWAY_OK | more;
        // SAFETY: the job is open, and `limits` is the structure of this class, with its
        // size.
        let done = unsafe {
            SetInformationJobObject(
                self.0.as_raw_handle(),
                JobObjectExtendedLimitInformation,
                (&raw const limits).cast(),
                size_of_val(&limits) as u32,
            )
        };
        match done {
            0 => Err(io::Error::last_os_error()),
            _ => Ok(()),
        }
    }
}

/// A process that is held, so that its number stays its own and its end can be seen.
pub(super) struct Process(OwnedHandle);

impl Process {
    /// One that was just started, with what it is known by.
    pub fn new(handle: OwnedHandle, number: u32) -> (Process, Id) {
        let started = started_of(&handle);
        (Process(handle), Id { number, started })
    }

    /// The process that is `id`, if it still runs. One whose start is not told is not
    /// taken for it.
    pub fn find(id: Id) -> Option<Process> {
        let access = PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE;
        // SAFETY: takes no pointers.
        let process = unsafe { OpenProcess(access, 0, id.number) };
        if process.is_null() {
            return None;
        }
        // SAFETY: the handle is new and belongs to no one else.
        let process = Process(unsafe { OwnedHandle::from_raw_handle(process) });
        let same = id.started.is_some() && started_of(&process.0) == id.started;
        (same && process.ended().is_none()).then_some(process)
    }

    /// Ties one that was started held back to the launcher.
    pub fn tie(&self) -> io::Result<Tie> {
        // SAFETY: both may be null: no name, and a handle that no process inherits.
        let job = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if job.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the handle is new and belongs to no one else.
        let tie = Tie(unsafe { OwnedHandle::from_raw_handle(job) });
        tie.limit(JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE)?;
        // SAFETY: the job and the process are open.
        match unsafe { AssignProcessToJobObject(tie.0.as_raw_handle(), self.0.as_raw_handle()) } {
            0 => Err(io::Error::last_os_error()),
            _ => Ok(tie),
        }
    }

    /// Lets one run that was started held back, whose number is `number`. Windows
    /// tells the threads of all processes at once: a new one has a single thread.
    pub fn resume(&self, number: u32) -> io::Result<()> {
        // SAFETY: takes no pointers.
        let all = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) };
        if all == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the handle is new and belongs to no one else.
        let all = unsafe { OwnedHandle::from_raw_handle(all) };
        let mut thread = THREADENTRY32 {
            dwSize: size_of::<THREADENTRY32>() as u32,
            ..Default::default()
        };
        let mut resumed = false;
        // SAFETY: the list is open, and `thread` says how large it is.
        let mut more = unsafe { Thread32First(all.as_raw_handle(), &mut thread) } != 0;
        while more {
            if thread.th32OwnerProcessID == number {
                // SAFETY: takes no pointers.
                let held = unsafe { OpenThread(THREAD_SUSPEND_RESUME, 0, thread.th32ThreadID) };
                if !held.is_null() {
                    // SAFETY: the handle is new and belongs to no one else.
                    let held = unsafe { OwnedHandle::from_raw_handle(held) };
                    // SAFETY: the thread is open.
                    resumed |= unsafe { ResumeThread(held.as_raw_handle()) } != u32::MAX;
                }
            }
            // SAFETY: as above.
            more = unsafe { Thread32Next(all.as_raw_handle(), &mut thread) } != 0;
        }
        match resumed {
            true => Ok(()),
            false => Err(io::Error::other("the game has no thread to run")),
        }
    }

    /// Ends one that was started held back and never let run.
    pub fn end(&self) {
        // SAFETY: the process is open. Whether it ended is not for this to tell.
        unsafe { TerminateProcess(self.0.as_raw_handle(), 1) };
    }

    /// A token that is cancelled once the process has ended. A thread of its own waits
    /// for that, which costs nothing and holds up nothing at the end of the launcher.
    pub fn watch(&self) -> io::Result<CancellationToken> {
        let process = self.0.try_clone()?;
        let over = CancellationToken::new();
        let told = over.clone();
        std::thread::Builder::new()
            .name("game-end".into())
            .stack_size(64 * 1024)
            .spawn(move || {
                // SAFETY: the process is open as long as this thread has it.
                unsafe { WaitForSingleObject(process.as_raw_handle(), INFINITE) };
                told.cancel();
            })?;
        Ok(over)
    }

    /// The code it ended with, `None` while it runs.
    pub fn ended(&self) -> Option<u32> {
        let handle = self.0.as_raw_handle();
        // SAFETY: the process is open, and this does not wait.
        if unsafe { WaitForSingleObject(handle, 0) } != WAIT_OBJECT_0 {
            return None;
        }
        let mut code = 0;
        // SAFETY: the process is open, and `code` outlives the call.
        let told = unsafe { GetExitCodeProcess(handle, &mut code) };
        // One that does not tell has not ended well.
        Some(if told == 0 { u32::MAX } else { code })
    }
}

/// Whether a process shows a window that can be seen.
pub(super) fn has_window(number: u32) -> bool {
    struct Looked {
        number: u32,
        found: bool,
    }
    unsafe extern "system" fn look(window: HWND, to: LPARAM) -> BOOL {
        // SAFETY: it is the `Looked` below, which outlives the call and is no one
        // else's meanwhile.
        let looked = unsafe { &mut *(to as *mut Looked) };
        let mut owner = 0;
        // SAFETY: Windows gave the window, and `owner` outlives the call.
        unsafe { GetWindowThreadProcessId(window, &mut owner) };
        // SAFETY: as above.
        looked.found |= owner == looked.number && unsafe { IsWindowVisible(window) } != 0;
        BOOL::from(!looked.found)
    }
    let mut looked = Looked {
        number,
        found: false,
    };
    // SAFETY: `look` is as Windows wants it, and gets the address of `looked`, which it
    // uses only during the call.
    unsafe { EnumWindows(Some(look), &raw mut looked as isize) };
    looked.found
}

/// The memory the PC has.
pub(crate) fn memory_mb() -> Option<u32> {
    let mut status = MEMORYSTATUSEX {
        dwLength: size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    // SAFETY: `status` says how large it is.
    if unsafe { GlobalMemoryStatusEx(&mut status) } == 0 {
        return None;
    }
    u32::try_from(status.ullTotalPhys / (1024 * 1024)).ok()
}

/// When a process was started, as Windows counts.
pub(crate) fn started(pid: u32) -> Option<u64> {
    // SAFETY: takes no pointers.
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if process.is_null() {
        return None;
    }
    // SAFETY: the handle is new and belongs to no one else.
    let process = unsafe { OwnedHandle::from_raw_handle(process) };
    started_of(&process)
}

fn started_of(process: &OwnedHandle) -> Option<u64> {
    let mut times = [FILETIME::default(); 4];
    let [started, ended, kernel, user] = &mut times;
    // SAFETY: the process is open, and the times outlive the call.
    let done = unsafe { GetProcessTimes(process.as_raw_handle(), started, ended, kernel, user) };
    let [started, ..] = times;
    (done != 0).then(|| u64::from(started.dwHighDateTime) << 32 | u64::from(started.dwLowDateTime))
}

/// Whether the process that was `id` is surely gone: none has its number, it has
/// ended, or the number is another's by now. What Windows does not tell is not taken
/// for gone.
pub(crate) fn is_gone(id: Id) -> bool {
    // SAFETY: takes no pointers.
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, id.number) };
    if process.is_null() {
        // What it says of a number that no process has.
        return io::Error::last_os_error().raw_os_error() == Some(ERROR_INVALID_PARAMETER as i32);
    }
    // SAFETY: the handle is new and belongs to no one else.
    let process = unsafe { OwnedHandle::from_raw_handle(process) };
    let mut code = 0;
    // SAFETY: the process is open, and `code` outlives the call.
    let told = unsafe { GetExitCodeProcess(process.as_raw_handle(), &mut code) };
    if told != 0 && code != STILL_ACTIVE as u32 {
        return true;
    }
    matches!((id.started, started_of(&process)), (Some(then), Some(now)) if then != now)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_process_is_known_by_its_start_too() {
        let number = std::process::id();
        let own = Id {
            number,
            started: started(number),
        };
        assert!(own.started.is_some());
        assert!(Process::find(own).is_some());
        assert!(!is_gone(own));
        let other = Id {
            number,
            started: own.started.map(|it| it + 1),
        };
        assert!(Process::find(other).is_none());
        assert!(is_gone(other));
    }

    #[test]
    fn the_pc_has_memory() {
        assert!(memory_mb().unwrap() > 512);
    }
}
