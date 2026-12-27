//! A child process that takes everything it started with it when it goes, by
//! means of a Windows job.

use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::PathBuf;
use std::process::ExitStatus;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use tokio::process::{Child, ChildStderr, ChildStdout, Command};
use windows_sys::Win32::Foundation::{INVALID_HANDLE_VALUE, WAIT_OBJECT_0};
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

/// How long ending a job waits for killed processes to be gone. They go at once,
/// unless a driver holds one up.
const END_LIMIT: Duration = Duration::from_secs(5);
const END_POLL: Duration = Duration::from_millis(2);
const MAX_LISTED: usize = 256;

#[cfg(test)]
thread_local! {
    /// Makes every job that ends on this thread one that cannot be shown to be
    /// over.
    pub(crate) static UNSURE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Marked when a job could not be shown to be over. What its processes worked
/// in may then still be written to, and is to be left as it is.
#[derive(Debug, Clone, Default)]
pub(crate) struct Stragglers(Arc<AtomicBool>);

impl Stragglers {
    pub(crate) fn may_be_left(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }

    pub(crate) fn mark(&self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

/// A running program without a window. Dropping it kills the program and all the
/// processes that came from it, and waits for them to be gone. They also go if
/// this app dies.
///
/// What Windows starts for the program outside its job, such as through a
/// service, the task scheduler or COM, is not held by it: it is neither ended
/// nor waited for.
#[derive(Debug)]
pub struct JobChild {
    // Dropped in this order: the job ends the process that `child` watches.
    job: Job,
    child: Child,
}

impl JobChild {
    /// Starts `cmd`, whose creation flags are replaced.
    pub fn spawn(cmd: Command) -> Result<JobChild> {
        JobChild::spawn_watched(cmd, &Stragglers::default())
    }

    /// `spawn` that marks `stragglers` if the processes cannot be shown to be
    /// gone later.
    pub(crate) fn spawn_watched(cmd: Command, stragglers: &Stragglers) -> Result<JobChild> {
        JobChild::start(cmd, stragglers.clone(), |job, child| {
            job.add(child)?;
            resume(child)
        })
    }

    /// `admit` gets the suspended process into the job and lets it run. If it
    /// fails, the process is ended and waited for.
    fn start(
        mut cmd: Command,
        stragglers: Stragglers,
        admit: impl FnOnce(&Job, &Child) -> io::Result<()>,
    ) -> Result<JobChild> {
        // The name only: the folders can hold the user's name.
        let name = PathBuf::from(cmd.as_std().get_program())
            .file_name()
            .map(PathBuf::from)
            .unwrap_or_default();
        let failed = |source| Error::Io {
            path: name.clone(),
            source,
        };
        let job = Job::new(stragglers).map_err(failed)?;
        // It is in the job before it runs anything, so nothing it starts can be
        // outside. A crash of this app between the start and the assignment
        // leaves a suspended process that never runs: the standard library of
        // our toolchain cannot name the job when the process is made
        // (`windows_process_extensions_raw_attribute` is not stable).
        let mut child = cmd
            .creation_flags(CREATE_NO_WINDOW | CREATE_SUSPENDED)
            .kill_on_drop(true)
            .spawn()
            .map_err(failed)?;
        if let Err(error) = admit(&job, &child) {
            abandon(&mut child, &job);
            return Err(failed(error));
        }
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

    /// Ends the program and all that came from it. Says whether they are surely
    /// gone, which they are not if Windows cannot be asked or does not get them
    /// ended in time.
    pub fn end(&mut self) -> bool {
        self.job.end()
    }
}

#[cfg(test)]
impl JobChild {
    /// Leaves the job's handle no right to end it, as if ending it had failed.
    pub(crate) fn cannot_be_ended(&mut self) {
        self.job.allow_only(tests::QUERY);
    }
}

/// Ends a process that did not get as far as running in the job, and waits for
/// it: nothing is left of it when the error is reported.
fn abandon(child: &mut Child, job: &Job) {
    if let Err(error) = child.start_kill() {
        tracing::warn!(kind = %error.kind(), "cannot stop a process that did not start");
    }
    // None if it has ended and was waited for already.
    let Some(process) = child.raw_handle() else {
        return;
    };
    let limit = job.limit.as_millis() as u32;
    // Should even this fail, what it was to work in is kept, and the error that
    // led here is still the one reported.
    // SAFETY: the handle is open while `child` is borrowed.
    if unsafe { WaitForSingleObject(process, limit) } != WAIT_OBJECT_0 {
        tracing::warn!("a process that did not start is still there");
        job.stragglers.mark();
    }
}

#[derive(Debug)]
struct Job {
    handle: OwnedHandle,
    /// How long `end` waits.
    limit: Duration,
    stragglers: Stragglers,
    /// What `end` found. Nothing is started in the job after it ran.
    gone: Option<bool>,
}

impl Job {
    fn new(stragglers: Stragglers) -> io::Result<Job> {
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
            limit: END_LIMIT,
            stragglers,
            gone: None,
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

    /// Kills every process in the job and waits until they are gone. Says
    /// whether that is certain, and marks `stragglers` if not. Once is enough.
    fn end(&mut self) -> bool {
        if let Some(gone) = self.gone {
            return gone;
        }
        let gone = self.kill();
        #[cfg(test)]
        let gone = gone && !UNSURE.get();
        if !gone {
            tracing::warn!("processes of an installer may still be running");
            self.stragglers.mark();
        }
        self.gone = Some(gone);
        gone
    }

    fn kill(&self) -> bool {
        let start = Instant::now();
        // The job stops counting a process before the files that one has open are
        // closed. A process that can be waited for is really gone.
        let mut processes = self.processes();
        // SAFETY: the handle is open.
        if let Err(error) = check(unsafe { TerminateJobObject(self.handle.as_raw_handle(), 1) }) {
            tracing::warn!(kind = %error.kind(), "cannot stop the processes of an installer");
        }
        let mut waited = true;
        loop {
            for process in processes {
                let left = self.limit.saturating_sub(start.elapsed()).as_millis() as u32;
                // SAFETY: the handle is open.
                let ended = unsafe { WaitForSingleObject(process.as_raw_handle(), left) };
                waited &= ended == WAIT_OBJECT_0;
            }
            // A question that fails is no yes. Once the job counts none, what is
            // left is files being closed, which removing their folder waits for;
            // whatever would still be left dies with this app.
            if self.running().is_ok_and(|running| running == 0) {
                return waited;
            }
            if start.elapsed() >= self.limit {
                return false;
            }
            std::thread::sleep(END_POLL);
            // Those that were started since the list was made.
            processes = self.processes();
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
    // the thread is looked up in a snapshot. Its entries are taken as Windows
    // gives them, and an end of the list that is an error finds no thread.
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
            match unsafe { ResumeThread(thread.as_raw_handle()) } {
                // Suspended once, as it was made, and so running now.
                1 => resumed = true,
                u32::MAX => return Err(io::Error::last_os_error()),
                count => {
                    let other = format!("a thread had a suspend count of {count}");
                    return Err(io::Error::other(other));
                }
            }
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

#[cfg(test)]
mod tests {
    use std::process::Stdio;

    use windows_sys::Win32::Foundation::{DuplicateHandle, WAIT_OBJECT_0};
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, SuspendThread};

    use super::*;

    /// A suspended `cmd` that would end at once.
    fn suspended() -> Child {
        Command::new("cmd")
            .args(["/C", "exit"])
            .stdin(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW | CREATE_SUSPENDED)
            .kill_on_drop(true)
            .spawn()
            .unwrap()
    }

    /// Suspends every thread of the process once more.
    fn suspend_again(process: u32) {
        // SAFETY: takes no pointers.
        let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) };
        // SAFETY: the handle is new and belongs to no one else.
        let snapshot = unsafe { OwnedHandle::from_raw_handle(snapshot) };
        let mut entry = THREADENTRY32 {
            dwSize: size_of::<THREADENTRY32>() as u32,
            ..Default::default()
        };
        // SAFETY: the snapshot is open and `entry` says how large it is.
        let mut more = unsafe { Thread32First(snapshot.as_raw_handle(), &mut entry) } != 0;
        while more {
            if entry.th32OwnerProcessID == process {
                // SAFETY: takes no pointers.
                let thread = unsafe { OpenThread(THREAD_SUSPEND_RESUME, 0, entry.th32ThreadID) };
                // SAFETY: the handle is new and belongs to no one else.
                let thread = unsafe { OwnedHandle::from_raw_handle(thread) };
                // SAFETY: the handle is open.
                assert_ne!(unsafe { SuspendThread(thread.as_raw_handle()) }, u32::MAX);
            }
            // SAFETY: as above.
            more = unsafe { Thread32Next(snapshot.as_raw_handle(), &mut entry) } != 0;
        }
    }

    impl Job {
        /// Lets the job's handle do only this, as if the rest had failed.
        pub(super) fn allow_only(&mut self, access: u32) {
            let mut less = std::ptr::null_mut();
            // SAFETY: the handle is open, and `less` outlives the call.
            check(unsafe {
                DuplicateHandle(
                    GetCurrentProcess(),
                    self.handle.as_raw_handle(),
                    GetCurrentProcess(),
                    &mut less,
                    access,
                    0,
                    0,
                )
            })
            .unwrap();
            // SAFETY: the handle is new and belongs to no one else. The job
            // stays open through it, and is closed, killing all, when dropped.
            self.handle = unsafe { OwnedHandle::from_raw_handle(less) };
            self.limit = Duration::from_millis(100);
        }
    }

    /// A program that runs for half a minute.
    fn long_running() -> Command {
        let mut command = Command::new("ping");
        command
            .args(["-n", "30", "127.0.0.1"])
            .stdin(Stdio::null())
            .stdout(Stdio::null());
        command
    }

    /// `JOB_OBJECT_QUERY` of the access rights.
    pub(super) const QUERY: u32 = 4;
    /// `SYNCHRONIZE`: neither asking nor ending.
    const NEITHER: u32 = 0x0010_0000;

    #[tokio::test]
    async fn a_job_that_cannot_be_shown_to_be_over_says_so() {
        // Ending it fails; then also the question how many are left.
        for access in [QUERY, NEITHER] {
            let stragglers = Stragglers::default();
            let mut child = JobChild::start(long_running(), stragglers.clone(), |job, child| {
                job.add(child)?;
                resume(child)
            })
            .unwrap();
            child.job.allow_only(access);

            assert!(!child.end(), "{access}");
            assert!(!child.end(), "asked again, it does not know better");
            assert!(stragglers.may_be_left());
        }

        let mut child = JobChild::spawn(long_running()).unwrap();
        assert!(child.end());
    }

    #[tokio::test]
    async fn a_start_that_fails_after_the_process_was_made_leaves_none() {
        let mut process = None;
        let result = JobChild::start(long_running(), Stragglers::default(), |_, child| {
            let id = child.id().unwrap();
            // SAFETY: takes no pointers.
            let handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, id) };
            // SAFETY: the handle is new and belongs to no one else.
            process = Some(unsafe { OwnedHandle::from_raw_handle(handle) });
            Err(io::Error::other("no"))
        });
        assert!(result.is_err());
        let process = process.unwrap();
        // SAFETY: the handle is open.
        let ended = unsafe { WaitForSingleObject(process.as_raw_handle(), 0) };
        assert_eq!(ended, WAIT_OBJECT_0);
    }

    #[tokio::test]
    async fn a_thread_that_was_suspended_twice_is_a_failure() {
        let child = suspended();
        suspend_again(child.id().unwrap());
        assert!(resume(&child).is_err());

        let child = suspended();
        resume(&child).unwrap();
    }
}
