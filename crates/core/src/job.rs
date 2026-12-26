//! A child process that takes everything it started with it when it goes, by
//! means of a Windows job.

use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::PathBuf;
use std::process::ExitStatus;
use std::time::{Duration, Instant};

use tokio::process::{Child, ChildStderr, ChildStdout, Command};
use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, IsProcessInJob, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_BASIC_ACCOUNTING_INFORMATION, JOBOBJECT_BASIC_PROCESS_ID_LIST,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectBasicAccountingInformation,
    JobObjectBasicProcessIdList, JobObjectExtendedLimitInformation, QueryInformationJobObject,
    SetInformationJobObject, TerminateJobObject,
};
use windows_sys::Win32::System::Threading::{
    CREATE_NO_WINDOW, CREATE_SUSPENDED, OpenProcess, OpenThread, PROCESS_QUERY_LIMITED_INFORMATION,
    PROCESS_SYNCHRONIZE, ResumeThread, THREAD_SUSPEND_RESUME, WaitForSingleObject,
};

use crate::{Error, Result};

/// How long a drop waits for killed processes to be gone. They go at once,
/// unless a driver holds one up.
const END_LIMIT: Duration = Duration::from_secs(5);
const END_POLL: Duration = Duration::from_millis(2);
const MAX_LISTED: usize = 256;

/// A running program without a window. Dropping it kills the program and all the
/// processes that came from it, and returns once they are gone. They also go if
/// this app dies.
#[derive(Debug)]
pub struct JobChild {
    // Dropped in this order: the job ends the process that `child` watches.
    job: Job,
    child: Child,
}

impl JobChild {
    /// Starts `cmd`, whose creation flags are replaced.
    pub fn spawn(mut cmd: Command) -> Result<JobChild> {
        // The name only: the folders can hold the user's name.
        let name = PathBuf::from(cmd.as_std().get_program())
            .file_name()
            .map(PathBuf::from)
            .unwrap_or_default();
        let failed = |source| Error::Io {
            path: name.clone(),
            source,
        };
        let job = Job::new().map_err(failed)?;
        // It is in the job before it runs anything, so nothing it starts can be
        // outside. If it cannot get there it is killed, still suspended.
        let child = cmd
            .creation_flags(CREATE_NO_WINDOW | CREATE_SUSPENDED)
            .kill_on_drop(true)
            .spawn()
            .map_err(failed)?;
        job.add(&child).map_err(failed)?;
        resume(&child).map_err(failed)?;
        Ok(JobChild { job, child })
    }

    /// What it prints, if `cmd` had it piped. Can be taken once.
    pub fn output(&mut self) -> (Option<ChildStdout>, Option<ChildStderr>) {
        (self.child.stdout.take(), self.child.stderr.take())
    }

    /// Waits for the program itself to end, and then ends what it left running.
    pub async fn wait(&mut self) -> Result<ExitStatus> {
        let status = self.child.wait().await;
        self.job.end();
        status.map_err(|source| Error::Io {
            path: PathBuf::new(),
            source,
        })
    }
}

#[derive(Debug)]
struct Job {
    handle: OwnedHandle,
    /// Whether `end` ran. Nothing is started in the job after that.
    ended: bool,
}

impl Job {
    fn new() -> io::Result<Job> {
        // SAFETY: both arguments may be null: no name, and a handle that is not
        // inherited.
        let handle = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the handle is new and belongs to no one else.
        let handle = unsafe { OwnedHandle::from_raw_handle(handle) };
        let job = Job {
            handle,
            ended: false,
        };
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        // SAFETY: the structure this class takes, with its own size.
        let set = unsafe {
            SetInformationJobObject(
                job.handle.as_raw_handle(),
                JobObjectExtendedLimitInformation,
                (&raw const limits).cast(),
                size_of_val(&limits) as u32,
            )
        };
        check(set)?;
        Ok(job)
    }

    fn add(&self, child: &Child) -> io::Result<()> {
        let process = child
            .raw_handle()
            .ok_or_else(|| io::Error::other("the process has ended"))?;
        // SAFETY: both handles are open while their owners are borrowed.
        check(unsafe { AssignProcessToJobObject(self.handle.as_raw_handle(), process) })
    }

    /// Kills every process in the job and waits until they are gone. Once is
    /// enough.
    fn end(&mut self) {
        if std::mem::replace(&mut self.ended, true) {
            return;
        }
        let start = Instant::now();
        // The job stops counting a process before the files that one has open are
        // closed. A process that can be waited for is really gone.
        let processes = self.processes();
        // SAFETY: the handle is open.
        if let Err(error) = check(unsafe { TerminateJobObject(self.handle.as_raw_handle(), 1) }) {
            tracing::warn!(%error, "cannot stop the processes of an installer");
        }
        for process in processes {
            let left = END_LIMIT.saturating_sub(start.elapsed()).as_millis() as u32;
            // SAFETY: the handle is open.
            unsafe { WaitForSingleObject(process.as_raw_handle(), left) };
        }
        // Those that were started since the list was made.
        while self.running().is_ok_and(|running| running > 0) {
            if start.elapsed() > END_LIMIT {
                tracing::warn!("processes of an installer are still running");
                break;
            }
            std::thread::sleep(END_POLL);
        }
    }

    /// The processes in the job, open to be waited for. The first `MAX_LISTED`
    /// will do: this only makes the wait more exact.
    fn processes(&self) -> Vec<OwnedHandle> {
        #[repr(C)]
        struct List {
            head: JOBOBJECT_BASIC_PROCESS_ID_LIST,
            // The structure ends in an array of one, from which the list runs on.
            rest: [usize; MAX_LISTED],
        }
        let mut list = List {
            head: JOBOBJECT_BASIC_PROCESS_ID_LIST::default(),
            rest: [0; MAX_LISTED],
        };
        // SAFETY: the structure this class fills in and the room behind it, with
        // the size of both. It fails if there are more, but fills in what fits.
        unsafe {
            QueryInformationJobObject(
                self.handle.as_raw_handle(),
                JobObjectBasicProcessIdList,
                (&raw mut list).cast(),
                size_of::<List>() as u32,
                std::ptr::null_mut(),
            )
        };
        let count = list.head.NumberOfProcessIdsInList as usize;
        let ids = list.head.ProcessIdList.into_iter().chain(list.rest);
        ids.take(count)
            .filter_map(|id| {
                let access = PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION;
                // SAFETY: takes no pointers.
                let process = unsafe { OpenProcess(access, 0, id as u32) };
                if process.is_null() {
                    return None;
                }
                // SAFETY: the handle is new and belongs to no one else.
                let process = unsafe { OwnedHandle::from_raw_handle(process) };
                // The id may have gone to another program by now.
                let mut ours = 0;
                // SAFETY: both handles are open, and `ours` outlives the call.
                unsafe {
                    IsProcessInJob(
                        process.as_raw_handle(),
                        self.handle.as_raw_handle(),
                        &mut ours,
                    )
                };
                (ours != 0).then_some(process)
            })
            .collect()
    }

    fn running(&self) -> io::Result<u32> {
        let mut info = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
        // SAFETY: the structure this class fills in, with its own size.
        check(unsafe {
            QueryInformationJobObject(
                self.handle.as_raw_handle(),
                JobObjectBasicAccountingInformation,
                (&raw mut info).cast(),
                size_of_val(&info) as u32,
                std::ptr::null_mut(),
            )
        })?;
        Ok(info.ActiveProcesses)
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        self.end();
    }
}

/// Lets a process that was created suspended run.
fn resume(child: &Child) -> io::Result<()> {
    let process = child
        .id()
        .ok_or_else(|| io::Error::other("the process has ended"))?;
    // The standard library keeps the handle of the first thread to itself, so
    // the thread is looked up.
    // SAFETY: takes no pointers.
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) };
    if snapshot == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the handle is new and belongs to no one else.
    let snapshot = unsafe { OwnedHandle::from_raw_handle(snapshot) };
    let mut entry = THREADENTRY32 {
        dwSize: size_of::<THREADENTRY32>() as u32,
        ..Default::default()
    };
    let mut resumed = false;
    // SAFETY: the snapshot is open and `entry` says how large it is.
    let mut more = unsafe { Thread32First(snapshot.as_raw_handle(), &mut entry) } != 0;
    while more {
        if entry.th32OwnerProcessID == process {
            // SAFETY: takes no pointers.
            let thread = unsafe { OpenThread(THREAD_SUSPEND_RESUME, 0, entry.th32ThreadID) };
            if thread.is_null() {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: the handle is new and belongs to no one else.
            let thread = unsafe { OwnedHandle::from_raw_handle(thread) };
            // SAFETY: the handle is open.
            if unsafe { ResumeThread(thread.as_raw_handle()) } == u32::MAX {
                return Err(io::Error::last_os_error());
            }
            resumed = true;
        }
        // SAFETY: as above.
        more = unsafe { Thread32Next(snapshot.as_raw_handle(), &mut entry) } != 0;
    }
    if resumed {
        Ok(())
    } else {
        Err(io::Error::other("the process has no thread to resume"))
    }
}

fn check(done: windows_sys::core::BOOL) -> io::Result<()> {
    if done == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}
