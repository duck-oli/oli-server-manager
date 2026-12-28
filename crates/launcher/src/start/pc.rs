//! What is asked of Windows: which official launcher there is, what runs, and to
//! open the launcher. Processes are only looked at.

use std::ffi::OsString;
use std::io;
use std::mem::offset_of;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::PathBuf;
use std::ptr;

use windows_sys::Wdk::System::Threading::{NtQueryInformationProcess, ProcessBasicInformation};
use windows_sys::Win32::Foundation::{
    ERROR_INSUFFICIENT_BUFFER, ERROR_INVALID_PARAMETER, ERROR_SUCCESS, FILETIME,
    INVALID_HANDLE_VALUE, STILL_ACTIVE, UNICODE_STRING,
};
use windows_sys::Win32::Storage::Packaging::Appx::GetPackagesByPackageFamily;
use windows_sys::Win32::System::Com::{
    COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize,
};
use windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory;
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::Environment::ExpandEnvironmentStringsW;
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_32KEY, KEY_WOW64_64KEY,
    RRF_RT_REG_SZ, RegCloseKey, RegEnumKeyExW, RegGetValueW, RegOpenKeyExW,
};
use windows_sys::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows_sys::Win32::System::Threading::{
    GetExitCodeProcess, GetProcessTimes, IsWow64Process, OpenProcess, PEB,
    PROCESS_BASIC_INFORMATION, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    PROCESS_VM_READ, QueryFullProcessImageNameW,
};
use windows_sys::Win32::UI::Shell::ShellExecuteW;
use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

/// The launcher of the Store, as Windows calls it.
const FAMILY: &str = "Microsoft.4297127D64EC6_8wekyb3d8bbwe";
/// How the launcher in it is opened.
const STORE_APP: &str = r"shell:AppsFolder\Microsoft.4297127D64EC6_8wekyb3d8bbwe!Minecraft";
/// The program of the old launcher.
pub(super) const LAUNCHER: &str = "MinecraftLauncher.exe";
/// Where Windows lists what is installed.
const APPS: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall";
/// What the old launcher is called there.
const LISTED_AS: &str = "Minecraft Launcher";
/// Where the folder a process works in stands in its `RTL_USER_PROCESS_PARAMETERS`.
/// It has been there since the first 64-bit Windows, but is not in its headers.
const CURRENT_DIRECTORY: usize = 0x38;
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

/// A process among all there ever are: Windows gives a number again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Id {
    pub number: u32,
    /// When it was started, as Windows counts. `None` if it does not tell.
    pub started: Option<u64>,
}

impl Id {
    /// Whether both are one process, as far as Windows tells.
    pub(super) fn is(&self, other: &Id) -> bool {
        self.number == other.number
            && (self.started == other.started || self.started.is_none() || other.started.is_none())
    }
}

/// A process of the user who is signed in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Running {
    pub id: Id,
    pub name: String,
    /// `None` if Windows does not tell.
    pub program: Option<PathBuf>,
    /// The folder it works in. Only asked for Java, and `None` if Windows does not
    /// tell.
    pub folder: Option<PathBuf>,
}

/// The PC, which tests put another in place of.
pub trait Pc: Send + Sync {
    fn installed(&self) -> Vec<Installed>;
    fn running(&self) -> io::Result<Vec<Running>>;
    /// Whether Windows took it to open.
    fn open(&self, launcher: &Installed) -> bool;
    /// The memory the PC has.
    fn memory_mb(&self) -> Option<u32>;
}

/// The one the app runs on.
#[derive(Debug, Clone, Copy, Default)]
pub struct ThisPc;

impl Pc for ThisPc {
    fn memory_mb(&self) -> Option<u32> {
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

    fn installed(&self) -> Vec<Installed> {
        let store = has_package(FAMILY).then_some(Installed::Store);
        let old = ["ProgramFiles(x86)", "ProgramFiles"]
            .into_iter()
            .filter_map(std::env::var_os)
            .map(|folder| PathBuf::from(folder).join("Minecraft Launcher"))
            .chain(registered())
            .map(|folder| folder.join(LAUNCHER))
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
                let name = String::from_utf16_lossy(&name[..end.unwrap_or(name.len())]);
                running.push(Running {
                    id: Id {
                        number: pid,
                        started: started(pid),
                    },
                    program: program(pid),
                    folder: is_java(&name).then(|| working_folder(pid)).flatten(),
                    name,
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

/// Whether a process of this name can be a game.
pub(super) fn is_java(name: &str) -> bool {
    ["javaw.exe", "java.exe"]
        .iter()
        .any(|java| name.eq_ignore_ascii_case(java))
}

struct Key(HKEY);

impl Drop for Key {
    fn drop(&mut self) {
        // SAFETY: the key is this value's own and closed only here.
        unsafe {
            RegCloseKey(self.0);
        }
    }
}

impl Key {
    fn open(above: HKEY, name: &str, view: u32) -> Option<Key> {
        let name: Vec<u16> = name.encode_utf16().chain([0]).collect();
        let mut key = ptr::null_mut();
        // SAFETY: the name ends in a zero, and `key` outlives the call.
        let opened = unsafe { RegOpenKeyExW(above, name.as_ptr(), 0, KEY_READ | view, &mut key) };
        (opened == ERROR_SUCCESS).then_some(Key(key))
    }

    fn names(&self) -> Vec<String> {
        (0..)
            .map_while(|at| {
                // No key has a longer name.
                let mut name = [0u16; 256];
                let mut length = name.len() as u32;
                // SAFETY: the name has the length that is given, and nothing else is
                // asked for.
                let found = unsafe {
                    RegEnumKeyExW(
                        self.0,
                        at,
                        name.as_mut_ptr(),
                        &mut length,
                        ptr::null(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                    )
                };
                (found == ERROR_SUCCESS).then(|| String::from_utf16_lossy(&name[..length as usize]))
            })
            .collect()
    }

    fn text(&self, value: &str) -> Option<String> {
        let value: Vec<u16> = value.encode_utf16().chain([0]).collect();
        let mut text = vec![0u16; 1024];
        let mut size = size_of_val(text.as_slice()) as u32;
        // SAFETY: the name ends in a zero, and the text has the size that is given.
        // Windows ends it with a zero.
        let read = unsafe {
            RegGetValueW(
                self.0,
                ptr::null(),
                value.as_ptr(),
                RRF_RT_REG_SZ,
                ptr::null_mut(),
                text.as_mut_ptr().cast(),
                &mut size,
            )
        };
        let length = text.iter().position(|unit| *unit == 0)?;
        (read == ERROR_SUCCESS).then(|| String::from_utf16_lossy(&text[..length]))
    }
}

/// The folders in which Windows says the old launcher was installed.
fn registered() -> Vec<PathBuf> {
    [
        (HKEY_CURRENT_USER, 0),
        (HKEY_LOCAL_MACHINE, KEY_WOW64_32KEY),
        (HKEY_LOCAL_MACHINE, KEY_WOW64_64KEY),
    ]
    .into_iter()
    .flat_map(|(root, view)| registered_in(root, APPS, view))
    .collect()
}

fn registered_in(root: HKEY, apps: &str, view: u32) -> Vec<PathBuf> {
    let Some(all) = Key::open(root, apps, view) else {
        return Vec::new();
    };
    all.names()
        .iter()
        .filter_map(|name| Key::open(all.0, name, view))
        .filter(|app| app.text("DisplayName").as_deref() == Some(LISTED_AS))
        .filter_map(|app| app.text("InstallLocation"))
        .filter_map(expanded)
        .map(PathBuf::from)
        .filter(|folder| folder.is_absolute())
        .collect()
}

/// A text of the registry with its variables, such as `%ProgramFiles%`, filled in.
fn expanded(text: String) -> Option<String> {
    let text: Vec<u16> = text.encode_utf16().chain([0]).collect();
    let mut whole = vec![0; MAX_PATH];
    // SAFETY: the text ends in a zero, and `whole` is as long as is said.
    let length =
        unsafe { ExpandEnvironmentStringsW(text.as_ptr(), whole.as_mut_ptr(), whole.len() as u32) }
            as usize;
    // With the zero at its end.
    let whole = whole.get(..length.checked_sub(1)?)?;
    String::from_utf16(whole).ok()
}

/// What was read of a process as a path, if it can be one: whole, and from its drive.
fn folder_of(text: &[u16]) -> Option<PathBuf> {
    let text = String::from_utf16(text).ok()?;
    let folder = PathBuf::from(&text);
    (folder.is_absolute() && !text.contains(char::is_control)).then_some(folder)
}

/// The folder a process works in, `None` if Windows does not let us see it. No more
/// than that is read of the process: beside it stands its command, and in that of a
/// game the token of the account. `None` also for one that is not of 64 bits, which
/// has it elsewhere.
fn working_folder(pid: u32) -> Option<PathBuf> {
    let access = PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_VM_READ;
    // SAFETY: takes no pointers.
    let process = unsafe { OpenProcess(access, 0, pid) };
    if process.is_null() {
        return None;
    }
    // SAFETY: the handle is new and belongs to no one else.
    let process = unsafe { OwnedHandle::from_raw_handle(process) };
    let mut narrow = 1;
    // SAFETY: the process is open, and `narrow` outlives the call.
    let told = unsafe { IsWow64Process(process.as_raw_handle(), &mut narrow) };
    if told == 0 || narrow != 0 || cfg!(not(target_pointer_width = "64")) {
        return None;
    }
    let mut basic = PROCESS_BASIC_INFORMATION::default();
    // SAFETY: the process is open, and `basic` is as large as is said.
    let status = unsafe {
        NtQueryInformationProcess(
            process.as_raw_handle(),
            ProcessBasicInformation,
            (&raw mut basic).cast(),
            size_of_val(&basic) as u32,
            ptr::null_mut(),
        )
    };
    if status != 0 || basic.PebBaseAddress.is_null() {
        return None;
    }
    let block = basic.PebBaseAddress as usize + offset_of!(PEB, ProcessParameters);
    let parameters = usize::from_ne_bytes(read_of(&process, block)?);
    // A text of Windows: its length in bytes, and where it is.
    let text = parameters.checked_add(CURRENT_DIRECTORY)?;
    let [low, high] = read_of(&process, text)?;
    let length = usize::from(u16::from_ne_bytes([low, high]));
    let at = usize::from_ne_bytes(read_of(
        &process,
        text + offset_of!(UNICODE_STRING, Buffer),
    )?);
    let mut folder = vec![0u16; length / 2];
    if folder.is_empty() || !read_into(&process, at, &mut folder) {
        return None;
    }
    folder_of(&folder)
}

fn read_of<const N: usize>(process: &OwnedHandle, at: usize) -> Option<[u8; N]> {
    let mut bytes = [0; N];
    read_into(process, at, &mut bytes).then_some(bytes)
}

/// Fills `into`, plain numbers, with what stands at `at` in a process.
fn read_into<T: Copy>(process: &OwnedHandle, at: usize, into: &mut [T]) -> bool {
    let size = size_of_val(into);
    let mut read = 0;
    // SAFETY: `into` is as large as is said and any bytes are numbers. That there is
    // something at `at` is for Windows to find out.
    let done = unsafe {
        ReadProcessMemory(
            process.as_raw_handle(),
            at as *const _,
            into.as_mut_ptr().cast(),
            size,
            &mut read,
        )
    };
    done != 0 && read == size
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
    fn the_folder_a_process_works_in_is_seen() {
        let folder = tempfile::Builder::new()
            .prefix("한글 폴더")
            .tempdir()
            .unwrap();
        let folder = std::fs::canonicalize(folder.path())
            .map(|it| (folder, it))
            .unwrap();
        // It waits for its input to end.
        let mut other = std::process::Command::new("cmd")
            .args(["/c", "set /p x="])
            .current_dir(folder.0.path())
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let seen = working_folder(other.id());
        drop(other.stdin.take());
        other.wait().unwrap();
        assert_eq!(std::fs::canonicalize(seen.unwrap()).unwrap(), folder.1);
        // That of the system is not ours to see.
        assert_eq!(working_folder(4), None);
    }

    #[test]
    fn a_process_of_another_width_does_not_tell_its_folder() {
        let windows = PathBuf::from(std::env::var_os("SystemRoot").unwrap());
        let mut other = std::process::Command::new(windows.join(r"SysWOW64\cmd.exe"))
            .args(["/c", "set /p x="])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let seen = working_folder(other.id());
        drop(other.stdin.take());
        other.wait().unwrap();
        assert_eq!(seen, None);
    }

    #[test]
    fn what_cannot_be_a_folder_is_not_one() {
        let of = |text: &str| folder_of(&text.encode_utf16().collect::<Vec<_>>());
        assert_eq!(of(r"C:\한글 a\"), Some(r"C:\한글 a\".into()));
        for text in ["", "games", r"\games", "C:\\a\0b", "C:\\a\u{1}"] {
            assert_eq!(of(text), None, "{text:?}");
        }
        assert_eq!(folder_of(&[0x43, 0x3a, 0x5c, 0xd800]), None);
    }

    #[test]
    fn a_path_in_the_registry_can_hold_variables() {
        let windows = std::env::var("SystemRoot").unwrap();
        let expected = Some(format!(r"{windows}\한글"));
        assert_eq!(expanded(r"%SystemRoot%\한글".into()), expected);
        assert_eq!(expanded(r"C:\plain".into()), Some(r"C:\plain".into()));
        // Written there as one that holds some.
        let key = r"SYSTEM\CurrentControlSet\Control\Session Manager\Environment";
        let shell = Key::open(HKEY_LOCAL_MACHINE, key, 0)
            .unwrap()
            .text("ComSpec");
        let shell = shell.and_then(expanded).unwrap();
        assert!(PathBuf::from(shell).is_absolute());
    }

    #[test]
    fn a_process_is_known_by_its_start_too() {
        let own = std::process::id();
        let id = |running: Vec<Running>| {
            let found = running.into_iter().find(|it| it.id.number == own);
            found.unwrap().id
        };
        let first = id(ThisPc.running().unwrap());
        assert!(first.started.is_some());
        assert_eq!(id(ThisPc.running().unwrap()), first);
    }

    #[test]
    fn the_pc_has_memory() {
        assert!(ThisPc.memory_mb().unwrap() > 512);
    }

    #[test]
    fn what_was_never_installed_is_not_there() {
        assert!(!has_package("Nobody.MadeThis_8wekyb3d8bbwe"));
    }
}
