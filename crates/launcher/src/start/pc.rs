//! What is asked of Windows: which official launcher there is, what runs, and to
//! open the launcher. Processes are only looked at.

use std::ffi::OsString;
use std::io;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::PathBuf;
use std::ptr;

use windows_sys::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::Packaging::Appx::GetPackagesByPackageFamily;
use windows_sys::Win32::System::Com::{
    COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize,
};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows_sys::Win32::System::Threading::{
    OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows_sys::Win32::UI::Shell::ShellExecuteW;
use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

/// The launcher of the Store, as Windows calls it.
const FAMILY: &str = "Microsoft.4297127D64EC6_8wekyb3d8bbwe";
/// How the launcher in it is opened.
const STORE_APP: &str = r"shell:AppsFolder\Microsoft.4297127D64EC6_8wekyb3d8bbwe!Minecraft";
/// The longest path Windows has, in units of UTF-16.
const MAX_PATH: usize = 32 * 1024;

/// An official launcher.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Installed {
    /// The one of the Store.
    Store,
    /// The one from before, with its program.
    Old(PathBuf),
}

/// A process of the user who is signed in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Running {
    pub name: String,
    /// `None` if Windows does not tell.
    pub program: Option<PathBuf>,
}

/// The PC, which tests put another in place of.
pub trait Pc: Send + Sync {
    fn installed(&self) -> Vec<Installed>;
    fn running(&self) -> io::Result<Vec<Running>>;
    /// Whether Windows took it to open.
    fn open(&self, launcher: &Installed) -> bool;
}

/// The one the app runs on.
#[derive(Debug, Clone, Copy, Default)]
pub struct ThisPc;

impl Pc for ThisPc {
    fn installed(&self) -> Vec<Installed> {
        let store = has_package(FAMILY).then_some(Installed::Store);
        let old = ["ProgramFiles(x86)", "ProgramFiles"]
            .into_iter()
            .filter_map(std::env::var_os)
            .map(|folder| PathBuf::from(folder).join(r"Minecraft Launcher\MinecraftLauncher.exe"))
            .find(|program| program.is_file())
            .map(Installed::Old);
        store.into_iter().chain(old).collect()
    }

    fn running(&self) -> io::Result<Vec<Running>> {
        // SAFETY: takes no pointers.
        let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
        if snapshot == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the handle is new and belongs to no one else.
        let snapshot = unsafe { OwnedHandle::from_raw_handle(snapshot) };
        let mut entry = PROCESSENTRY32W {
            dwSize: size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        // Someone else who is signed in has another launcher with a list of their
        // own.
        let ours = session(std::process::id());
        let mut running = Vec::new();
        // SAFETY: the snapshot is open, and `entry` says how large it is.
        let mut more = unsafe { Process32FirstW(snapshot.as_raw_handle(), &mut entry) } != 0;
        while more {
            let pid = entry.th32ProcessID;
            if ours.is_none() || session(pid) == ours {
                let name = &entry.szExeFile;
                let end = name.iter().position(|&unit| unit == 0);
                running.push(Running {
                    name: String::from_utf16_lossy(&name[..end.unwrap_or(name.len())]),
                    program: program(pid),
                });
            }
            // SAFETY: as above.
            more = unsafe { Process32NextW(snapshot.as_raw_handle(), &mut entry) } != 0;
        }
        Ok(running)
    }

    fn open(&self, launcher: &Installed) -> bool {
        let target = match launcher {
            Installed::Store => STORE_APP.into(),
            Installed::Old(program) => program.clone().into_os_string(),
        };
        let target: Vec<u16> = target.encode_wide().chain([0]).collect();
        let verb: Vec<u16> = "open".encode_utf16().chain([0]).collect();
        // SAFETY: both strings end in a zero and outlive the call, and a start of COM
        // that worked is ended once, on the same thread.
        unsafe {
            let com = CoInitializeEx(
                ptr::null(),
                (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32,
            );
            let opened = ShellExecuteW(
                ptr::null_mut(),
                verb.as_ptr(),
                target.as_ptr(),
                ptr::null(),
                ptr::null(),
                SW_SHOWNORMAL,
            );
            if com >= 0 {
                CoUninitialize();
            }
            // Above 32 is what worked, for reasons of history.
            opened as usize > 32
        }
    }
}

/// Whether the user has something of this family from the Store.
fn has_package(family: &str) -> bool {
    let family: Vec<u16> = family.encode_utf16().chain([0]).collect();
    let (mut count, mut length) = (0, 0);
    // SAFETY: the name ends in a zero, and without room for them Windows only counts
    // the packages.
    let result = unsafe {
        GetPackagesByPackageFamily(
            family.as_ptr(),
            &mut count,
            ptr::null_mut(),
            &mut length,
            ptr::null_mut(),
        )
    };
    result == ERROR_INSUFFICIENT_BUFFER && count > 0
}

fn session(pid: u32) -> Option<u32> {
    let mut session = 0;
    // SAFETY: `session` outlives the call.
    let done = unsafe { ProcessIdToSessionId(pid, &mut session) };
    (done != 0).then_some(session)
}

fn program(pid: u32) -> Option<PathBuf> {
    // SAFETY: takes no pointers.
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if process.is_null() {
        return None;
    }
    // SAFETY: the handle is new and belongs to no one else.
    let process = unsafe { OwnedHandle::from_raw_handle(process) };
    let mut path = vec![0; MAX_PATH];
    let mut length = path.len() as u32;
    // SAFETY: the process is open, and `path` is as long as `length` says.
    let done = unsafe {
        QueryFullProcessImageNameW(
            process.as_raw_handle(),
            PROCESS_NAME_WIN32,
            path.as_mut_ptr(),
            &mut length,
        )
    };
    (done != 0).then(|| OsString::from_wide(&path[..length as usize]).into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn this_very_program_is_among_what_runs() {
        let own = std::env::current_exe().unwrap();
        let running = ThisPc.running().unwrap();
        assert!(running.iter().any(|it| it.program.as_ref() == Some(&own)
            && own.file_name().unwrap().to_str() == Some(&it.name)));
    }

    #[test]
    fn what_was_never_installed_is_not_there() {
        assert!(!has_package("Nobody.MadeThis_8wekyb3d8bbwe"));
    }
}
