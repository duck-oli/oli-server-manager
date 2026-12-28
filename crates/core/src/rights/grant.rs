//! Looking at the one folder that is asked for, and giving it: what the run with
//! administrator rights does on the disk.
//!
//! Every folder above it is held open, from the drive itself down, so that none
//! can be exchanged behind the look. The folder is opened once, as itself and
//! never through a link, and all that is asked or changed of it goes through that
//! handle: whether it is the one the app saw, whether anything is in it, its
//! rights. Rights are read and written as the disk keeps them, by the calls that
//! change that one folder: Windows hands nothing down into it, and there is
//! nothing in it.

use std::ffi::OsStr;
use std::fs::File;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;
use std::ptr::null_mut;

use windows_sys::Wdk::Foundation::OBJECT_ATTRIBUTES;
use windows_sys::Wdk::Storage::FileSystem::{
    FILE_CREATE, FILE_DIRECTORY_FILE, FILE_OPEN_FOR_BACKUP_INTENT, FILE_OPEN_REPARSE_POINT,
    FILE_SYNCHRONOUS_IO_NONALERT, NtCreateFile,
};
use windows_sys::Win32::Foundation::{
    ERROR_FILE_NOT_FOUND, ERROR_NO_MORE_FILES, ERROR_NO_MORE_ITEMS, ERROR_SUCCESS, LocalFree,
    OBJ_CASE_INSENSITIVE, UNICODE_STRING,
};
use windows_sys::Win32::Security::Authorization::{ConvertSidToStringSidW, ConvertStringSidToSidW};
use windows_sys::Win32::Security::{
    ACL, EqualSid, GetSecurityDescriptorOwner, GetTokenInformation, IsWellKnownSid,
    LookupAccountNameW, PSID, SE_DACL_AUTO_INHERITED, SE_DACL_PROTECTED, SidTypeUser,
    TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation, WinBuiltinAdministratorsSid, WinLocalSystemSid,
};
use windows_sys::Win32::Storage::FileSystem::{
    DELETE, FILE_ATTRIBUTE_NORMAL, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
    FILE_ID_BOTH_DIR_INFO, FILE_LIST_DIRECTORY, FILE_READ_ATTRIBUTES, FILE_SHARE_READ,
    FILE_SHARE_WRITE, FileIdBothDirectoryInfo, FileIdBothDirectoryRestartInfo,
    GetFileInformationByHandleEx, GetVolumeInformationByHandleW, READ_CONTROL, SYNCHRONIZE,
    WRITE_DAC,
};
use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_64KEY, REG_EXPAND_SZ, RRF_NOEXPAND,
    RRF_RT_REG_EXPAND_SZ, RRF_RT_REG_SZ, RegCloseKey, RegEnumKeyExW, RegGetValueW, RegOpenKeyExW,
};
use windows_sys::Win32::System::RemoteDesktop::{
    ProcessIdToSessionId, WTSDomainName, WTSFreeMemory, WTSQuerySessionInformationW, WTSUserName,
};
use windows_sys::Win32::System::SystemInformation::GetSystemWindowsDirectoryW;
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentProcessId, OpenProcessToken,
};
use windows_sys::Win32::UI::Shell::{
    FOLDERID_ProgramData, FOLDERID_ProgramFiles, FOLDERID_ProgramFilesX86, FOLDERID_UserProfiles,
    FOLDERID_Windows,
};

use super::list::{Kept, MODIFY, list_of, same_list, with_entry, write};
use super::policy::{self, Inside, MAKING, Pc, Seen};
use super::{Elevation, Never, Use};
use crate::Error;
use crate::elevated::place::{is_plain_path, on_local_drive};
use crate::elevated::wide;
use crate::files::handles::{id_of, is_at, is_link, open_held};
use crate::http::handle;
use crate::install::private::{Descriptor, User, check, taken_text};
use crate::paths::known_folder;

/// Who installs Windows itself, and owns most of what is among the programs.
const INSTALLER: &str = "S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464";
/// Where Windows keeps which folder is whose.
const PROFILES: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\ProfileList";
/// What a volume says that keeps rights.
const FILE_PERSISTENT_ACLS: u32 = 0x8;
/// What is needed of a folder to look at it, to give it, and to remove one that
/// was made.
const LOOK: u32 = READ_CONTROL | FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES;
const GIVE: u32 = LOOK | WRITE_DAC;
const UNMAKE: u32 = GIVE | DELETE;

/// What is asked for.
pub(super) struct Ask<'a> {
    /// The folder, a full path in the plain spelling.
    pub(super) path: &'a Path,
    pub(super) what: Use,
    /// Of the user who is to have it.
    pub(super) sid: &'a str,
    /// What the app saw of it. `None` while it is the app that looks.
    pub(super) seen: Option<Seen>,
}

/// Why nothing was given.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Stop {
    Never(Never),
    /// It cannot be told what is there, something changed meanwhile, or Windows
    /// refused. Nothing is changed.
    Failed,
    /// As `Failed`, but what was begun could not be taken back, so that
    /// something may be left: a folder that was made is still there, with the
    /// user in its list if not even that could be taken out, or a folder that
    /// was there has the entry.
    NotPutBack,
}

/// Where the giving stands, for the tests to step in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Step {
    /// All was looked at and is held, and nothing is changed yet.
    Held,
    /// The folder was made, and the user is not in it yet.
    Made,
    /// The entry for the user was written.
    Written,
}

/// A SID that Windows made of its text.
struct Sid(PSID);

impl Sid {
    fn parse(text: &str) -> Option<Sid> {
        let text = wide(text.as_ref());
        let mut sid = null_mut();
        // SAFETY: the text ends in a zero and `sid` outlives the call.
        (unsafe { ConvertStringSidToSidW(text.as_ptr(), &mut sid) } != 0).then_some(Sid(sid))
    }
}

impl Drop for Sid {
    fn drop(&mut self) {
        // SAFETY: Windows allocated it this way and it is freed once.
        unsafe { LocalFree(self.0) };
    }
}

/// The SID of the user this process runs as.
pub(super) fn own_sid() -> Option<String> {
    User::current().ok()?.text().ok()
}

/// The SID of the user who is logged on in the session this process runs in:
/// the one who sits at the app, also where another account agreed to this run as
/// the administrator. Asked of Windows, so that nobody else is handed a folder.
fn session_user() -> Option<String> {
    let mut session = 0;
    // SAFETY: `session` outlives the call.
    check(unsafe { ProcessIdToSessionId(GetCurrentProcessId(), &mut session) }).ok()?;
    let told = |what| {
        let (mut text, mut bytes) = (null_mut(), 0);
        // SAFETY: asked of this PC itself. Windows makes the text, which ends in
        // a zero and is freed once.
        unsafe {
            check(WTSQuerySessionInformationW(
                null_mut(),
                session,
                what,
                &mut text,
                &mut bytes,
            ))
            .ok()?;
            let length = (0..).take_while(|&at| *text.add(at) != 0).count();
            let copy = String::from_utf16(std::slice::from_raw_parts(text, length));
            WTSFreeMemory(text.cast());
            copy.ok().filter(|text| !text.is_empty())
        }
    };
    let name = wide(format!("{}\\{}", told(WTSDomainName)?, told(WTSUserName)?).as_ref());
    // A SID has at most 68 bytes. Of `u64` to be aligned.
    let mut sid = [0u64; 16];
    let mut domain = [0u16; 512];
    let (mut sid_size, mut domain_length) = (size_of_val(&sid) as u32, domain.len() as u32);
    let mut kind = 0;
    // SAFETY: the name ends in a zero, and the buffers have the sizes given.
    check(unsafe {
        LookupAccountNameW(
            std::ptr::null(),
            name.as_ptr(),
            sid.as_mut_ptr().cast(),
            &mut sid_size,
            domain.as_mut_ptr(),
            &mut domain_length,
            &mut kind,
        )
    })
    .ok()?;
    if kind != SidTypeUser {
        return None;
    }
    let mut text = null_mut();
    // SAFETY: the SID is valid. Windows makes the text, which ends in a zero and
    // is freed by `taken_text`.
    unsafe {
        check(ConvertSidToStringSidW(sid.as_mut_ptr().cast(), &mut text)).ok()?;
        Some(taken_text(text))
    }
}

/// Whether this process has administrator rights, and whose they are then.
pub(super) fn elevation() -> Elevation {
    if !has_administrator_rights() {
        Elevation::AsUsual
    } else if session_user().is_some_and(|logged_on| Some(logged_on) == own_sid()) {
        Elevation::Elevated
    } else {
        Elevation::ByAnother
    }
}

fn has_administrator_rights() -> bool {
    let mut token = null_mut();
    // SAFETY: the handle of this process needs no closing, and `token` outlives
    // the call.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return false;
    }
    // SAFETY: the handle is new and belongs to no one else.
    let token = unsafe { OwnedHandle::from_raw_handle(token) };
    let mut elevation = TOKEN_ELEVATION { TokenIsElevated: 0 };
    let mut size = 0;
    // SAFETY: `elevation` has the size that is given.
    let told = unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenElevation,
            (&raw mut elevation).cast(),
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut size,
        )
    };
    told != 0 && elevation.TokenIsElevated != 0
}

/// Whether the folder has the entry that the run writes for the user of this
/// process: it has been given, and is theirs also without administrator rights.
pub(super) fn is_given(folder: &Path) -> bool {
    let has = || -> Option<bool> {
        let sid = Sid::parse(&own_sid()?)?;
        let folder = open_as_itself(folder, READ_CONTROL).ok()?;
        let kept = Kept::of(&folder).ok()?;
        let (list, _) = list_of(kept.get()).ok()?;
        // Nothing to add: the very entry is there.
        Some(with_entry(list, sid.0).ok()?.is_none())
    };
    has() == Some(true)
}

/// What Windows says about the PC, for a folder at `path`. `None` if a part of it
/// is not to be had: then it cannot be told what is never given.
pub(super) fn this_pc(path: &Path) -> Option<Pc> {
    if !on_local_drive(path) {
        return None;
    }
    let folder = |id| known_folder(id)?.to_str().map(String::from);
    let programs = [
        folder(&FOLDERID_ProgramFiles)?,
        folder(&FOLDERID_ProgramFilesX86)?,
    ];
    let drive = path.to_str()?.trim_start_matches(r"\\?\").get(..3)?;
    let [first, second] = programs.clone();
    Some(Pc {
        windows: folder(&FOLDERID_Windows)?,
        own: vec![
            first,
            second,
            folder(&FOLDERID_ProgramData)?,
            folder(&FOLDERID_UserProfiles)?,
        ],
        parents: [drive.to_string()].into_iter().chain(programs).collect(),
        profiles: profiles(),
        making: MAKING.to_string(),
    })
}

/// The folder of every user of this PC, as Windows keeps them. `None` if they
/// cannot be read. One whose place cannot be told is left out: see [`filled`].
fn profiles() -> Option<Vec<String>> {
    let windows = windows_folder()?;
    struct Key(HKEY);
    impl Drop for Key {
        fn drop(&mut self) {
            // SAFETY: the key is open and closed once.
            unsafe { RegCloseKey(self.0) };
        }
    }
    let mut key = null_mut();
    // SAFETY: the name ends in a zero and `key` outlives the call.
    let opened = unsafe {
        RegOpenKeyExW(
            HKEY_LOCAL_MACHINE,
            wide(PROFILES.as_ref()).as_ptr(),
            0,
            KEY_READ | KEY_WOW64_64KEY,
            &mut key,
        )
    };
    if opened != ERROR_SUCCESS {
        return None;
    }
    let key = Key(key);
    let value = wide("ProfileImagePath".as_ref());
    let mut found = Vec::new();
    for index in 0.. {
        let mut user = [0u16; 256];
        let mut length = user.len() as u32;
        // SAFETY: the buffer has the length that is given, and nothing else is
        // asked for.
        let next = unsafe {
            RegEnumKeyExW(
                key.0,
                index,
                user.as_mut_ptr(),
                &mut length,
                std::ptr::null(),
                null_mut(),
                null_mut(),
                null_mut(),
            )
        };
        match next {
            ERROR_SUCCESS => {}
            ERROR_NO_MORE_ITEMS => break,
            _ => return None,
        }
        let mut path = [0u16; 2048];
        let mut bytes = size_of_val(&path) as u32;
        let mut kind = 0;
        // SAFETY: `user` ends in a zero, as does the name of the value, and the
        // buffer has the size that is given.
        let read = unsafe {
            RegGetValueW(
                key.0,
                user.as_ptr(),
                value.as_ptr(),
                // As it is kept: what the run would fill in is its starter's.
                RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ | RRF_NOEXPAND,
                &mut kind,
                path.as_mut_ptr().cast(),
                &mut bytes,
            )
        };
        match read {
            ERROR_SUCCESS => {}
            // An account without a folder.
            ERROR_FILE_NOT_FOUND => continue,
            _ => return None,
        }
        let end = path.iter().position(|unit| *unit == 0)?;
        let kept = String::from_utf16(&path[..end]).ok()?;
        if kind != REG_EXPAND_SZ {
            found.push(kept);
        } else if let Some(place) = filled(&kept, &windows) {
            found.push(place);
        }
    }
    Some(found)
}

/// What is kept as the place of a profile, with the folder of Windows and its
/// drive filled in.
///
/// Only these two, and from what Windows says: the environment of the run is of
/// who started it. With any other name in it the place is not known, `None`.
fn filled(kept: &str, windows: &str) -> Option<String> {
    let mut parts = kept.split('%');
    let mut place = parts.next()?.to_string();
    while let Some(name) = parts.next() {
        if name.eq_ignore_ascii_case("SystemRoot") {
            place.push_str(windows);
        } else if name.eq_ignore_ascii_case("SystemDrive") {
            place.push_str(windows.get(..2)?);
        } else {
            return None;
        }
        // What follows the sign that closes the name.
        place.push_str(parts.next()?);
    }
    Some(place)
}

/// Whether a folder that can be given can be at this place of a profile: the
/// folder that is asked for has to be written so itself. Opens nothing.
fn on_this_pc(profile: &str) -> bool {
    let profile = Path::new(profile);
    is_plain_path(profile) && on_local_drive(profile)
}

/// The folder of Windows, as Windows says and not the environment.
fn windows_folder() -> Option<String> {
    let mut folder = [0u16; 260];
    // SAFETY: the buffer has the length that is given.
    let length = unsafe { GetSystemWindowsDirectoryW(folder.as_mut_ptr(), folder.len() as u32) };
    let folder = folder
        .get(..length as usize)
        .filter(|folder| !folder.is_empty())?;
    String::from_utf16(folder).ok()
}

/// Whether `folder` is the place of a user's folder, by the folder itself and not
/// by how its path is written. Such a place is that user's, whoever owns it and
/// although nothing is in it yet.
fn is_profile(folder: &File, profiles: &[String]) -> io::Result<bool> {
    let id = id_of(folder)?;
    // Only where a folder that can be given can be: not a share, which would
    // be asked with the rights of the run.
    for profile in profiles.iter().filter(|profile| on_this_pc(profile)) {
        // Access to nothing: only to ask which folder it is, wherever it leads.
        let there = std::fs::OpenOptions::new()
            .access_mode(0)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(profile);
        match there {
            Ok(there) if id_of(&there)? == id => return Ok(true),
            Ok(_) => {}
            // No folder is there, so it is none that could be given.
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::InvalidFilename
                ) => {}
            Err(error) => return Err(error),
        }
    }
    Ok(false)
}

/// Whether a folder there can be given at all, told from its path alone.
pub(super) fn place(ask: &Ask, pc: &Pc) -> Result<(), Stop> {
    let text = ask.path.to_str().ok_or(Stop::Never(Never::NotThisPc))?;
    if !on_local_drive(ask.path) {
        return Err(Stop::Never(Never::NotThisPc));
    }
    // A drive itself has no name, so it is no plain path.
    if ask.path.parent().is_some() && !is_plain_path(ask.path) {
        return Err(Stop::Never(Never::NotThisPc));
    }
    policy::place(text, pc).map_err(Stop::Never)
}

/// A folder that may be given, as it was found.
struct Found {
    /// The folder, if it is there: no link, at its path, with nothing in it.
    folder: Option<File>,
    /// The folder it is in.
    parent: File,
    /// Every folder above that, the drive itself first.
    _above: Vec<File>,
}

/// Looks at the folder that is asked for, and holds it with every folder above
/// it if it may be given. `access` is what the folder is opened for.
fn find(ask: &Ask, pc: &Pc, access: u32) -> Result<Found, Stop> {
    place(ask, pc)?;
    let stop = |error| match error {
        Error::Link { .. } => Stop::Never(Never::Link),
        _ => Stop::Failed,
    };
    let mut folders: Vec<&Path> = ask.path.ancestors().skip(1).collect();
    // From the drive down: nothing is opened below a folder that is not held yet.
    folders.reverse();
    let mut above = Vec::with_capacity(folders.len());
    for folder in &folders {
        let (file, meta) = open_held(folder).map_err(stop)?;
        if !meta.is_dir() {
            return Err(Stop::Failed);
        }
        above.push(file);
    }
    // By the names the folders have, and by no other way to them.
    if let (Some(held), Some(folder)) = (above.last(), folders.last())
        && !is_at(held, folder).map_err(|_| Stop::Failed)?
    {
        return Err(Stop::Never(Never::Link));
    }
    let parent = above.pop().ok_or(Stop::Failed)?;
    // Where no rights are kept there is none to give, and none is missing.
    if !keeps_rights(&parent).map_err(|_| Stop::Failed)? {
        return Err(Stop::Never(Never::NotThisPc));
    }
    let folder = match open_as_itself(ask.path, access) {
        Ok(folder) => Some(folder),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(_) => return Err(Stop::Failed),
    };
    let inside = match &folder {
        None => Inside::Missing,
        Some(folder) => what_is(folder, ask.path)?,
    };
    policy::may_give(inside, ask.what).map_err(Stop::Never)?;
    Ok(Found {
        folder,
        parent,
        _above: above,
    })
}

/// Opens what is at `path`, a link itself. Nobody can rename or delete it until
/// the handle is closed: Windows keeps to that for a handle that may list.
fn open_as_itself(path: &Path, access: u32) -> io::Result<File> {
    std::fs::OpenOptions::new()
        .access_mode(access)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
}

/// Whether anything is in what `file` is a handle on, if that is a folder at
/// `path` itself.
fn what_is(file: &File, path: &Path) -> Result<Inside, Stop> {
    let meta = file.metadata().map_err(|_| Stop::Failed)?;
    if is_link(&meta) {
        return Err(Stop::Never(Never::Link));
    }
    // A file is in the way.
    if !meta.is_dir() {
        return Err(Stop::Never(Never::OthersFiles));
    }
    if !is_at(file, path).map_err(|_| Stop::Failed)? {
        return Err(Stop::Never(Never::Link));
    }
    match is_empty(file) {
        Ok(true) => Ok(Inside::Empty),
        Ok(false) => Ok(Inside::Filled),
        Err(_) => Err(Stop::Failed),
    }
}

/// Whether nothing is in the folder, asked of the handle and not of its name.
fn is_empty(folder: &File) -> io::Result<bool> {
    // Of `u64` to be aligned.
    let mut entries = [0u64; 512];
    let mut class = FileIdBothDirectoryRestartInfo;
    loop {
        // SAFETY: the handle may list, and the buffer has the size that is given.
        let read = check(unsafe {
            GetFileInformationByHandleEx(
                folder.as_raw_handle(),
                class,
                entries.as_mut_ptr().cast(),
                size_of_val(&entries) as u32,
            )
        });
        match read {
            Ok(()) => {}
            Err(error) if error.raw_os_error() == Some(ERROR_NO_MORE_FILES as i32) => {
                return Ok(true);
            }
            Err(error) => return Err(error),
        }
        class = FileIdBothDirectoryInfo;
        let mut at = entries.as_ptr().cast::<u8>();
        loop {
            // SAFETY: Windows filled the buffer with entries, each aligned and
            // saying where the next one begins and how long its name is.
            let (name, next) = unsafe {
                let entry = at.cast::<FILE_ID_BOTH_DIR_INFO>();
                let name = (&raw const (*entry).FileName).cast::<u16>();
                let length = (*entry).FileNameLength as usize / size_of::<u16>();
                (
                    std::slice::from_raw_parts(name, length),
                    (*entry).NextEntryOffset as usize,
                )
            };
            // The folder itself and the one above it.
            let dot = u16::from(b'.');
            if name != [dot] && name != [dot, dot] {
                return Ok(false);
            }
            if next == 0 {
                break;
            }
            // SAFETY: the next entry is in the buffer, as Windows says.
            at = unsafe { at.add(next) };
        }
    }
}

/// Whether the drive `file` is on keeps rights at all. Many USB sticks do not.
fn keeps_rights(file: &File) -> io::Result<bool> {
    let mut flags = 0;
    // SAFETY: the handle is open, `flags` outlives the call, and nothing else is
    // asked for.
    check(unsafe {
        GetVolumeInformationByHandleW(
            file.as_raw_handle(),
            null_mut(),
            0,
            null_mut(),
            null_mut(),
            &mut flags,
            null_mut(),
            0,
        )
    })?;
    Ok(flags & FILE_PERSISTENT_ACLS != 0)
}

/// Looks at the folder that is asked for, as the app does before it asks the
/// user: whether it may be given, and what there is of it. Changes nothing.
///
/// Who owns a folder that is there is not looked at: the account that will agree
/// is not known yet, and its own folder is one it may give. A folder the app
/// cannot look into is refused by it, and another one is to be chosen.
pub(super) fn look(ask: &Ask, pc: &Pc) -> Result<Seen, Stop> {
    let found = find(ask, pc, LOOK)?;
    seen_of(found.folder.as_ref())
}

fn seen_of(folder: Option<&File>) -> Result<Seen, Stop> {
    let Some(folder) = folder else {
        return Ok(Seen::New);
    };
    let (volume, file, _) = id_of(folder).map_err(|_| Stop::Failed)?;
    Ok(Seen::There(volume, file))
}

/// Makes the folder that is asked for, if the app saw none, or adds the entry for
/// the user to the one the app saw. If that fails, nothing is changed.
///
/// `late` says that the time is over. `step` is told where this stands, and ends
/// it by saying no.
pub(super) fn give(
    ask: &Ask,
    pc: &Pc,
    late: &dyn Fn() -> bool,
    step: &mut dyn FnMut(Step, &Path) -> bool,
) -> Result<(), Stop> {
    // Only to who sits at the app: anyone can start this run with any SID. Who
    // that is, Windows says by a name; a name it cannot resolve is refused.
    if !policy::is_user_sid(ask.sid) || session_user().as_deref() != Some(ask.sid) {
        return Err(Stop::Failed);
    }
    // Whose folders are whose has to be known.
    let profiles = pc.profiles.as_ref().ok_or(Stop::Failed)?;
    let asker = Sid::parse(ask.sid).ok_or(Stop::Failed)?;
    let agreed = User::current().map_err(|_| Stop::Failed)?;
    let saw = ask.seen.ok_or(Stop::Failed)?;
    let found = find(ask, pc, GIVE)?;
    // What the user was asked about, and nothing that took its place since.
    if seen_of(found.folder.as_ref())? != saw {
        return Err(Stop::Failed);
    }
    if let Some(folder) = &found.folder
        && (is_profile(folder, profiles).map_err(|_| Stop::Failed)?
            || !has_trusted_owner(folder, &asker, &agreed).map_err(|_| Stop::Failed)?)
    {
        return Err(Stop::Never(Never::OtherUser));
    }
    if !step(Step::Held, ask.path) {
        return Err(Stop::Failed);
    }
    match &found.folder {
        Some(folder) => add(folder, ask, &asker, late, step),
        None => make(&found.parent, ask, pc, &asker, &agreed, late, step),
    }
}

/// Whether the folder was made by someone who could do anything with it anyway:
/// the user, Windows, an administrator, or the account that agreed to this run.
/// Another user of the PC who made it stays its owner, and could put programs in
/// beside those of the user.
fn has_trusted_owner(folder: &File, asker: &Sid, agreed: &User) -> io::Result<bool> {
    let access = Kept::of(folder)?;
    let (mut owner, mut defaulted) = (null_mut(), 0);
    // SAFETY: the descriptor is valid and the rest outlives the call.
    check(unsafe { GetSecurityDescriptorOwner(access.get(), &mut owner, &mut defaulted) })?;
    Ok(!owner.is_null() && is_trusted(owner, asker, agreed.sid()))
}

fn is_trusted(owner: PSID, asker: &Sid, agreed: PSID) -> bool {
    let same = |sid: PSID| {
        // SAFETY: both SIDs are valid.
        unsafe { EqualSid(owner, sid) != 0 }
    };
    // SAFETY: the SID is valid.
    let of_windows = unsafe {
        IsWellKnownSid(owner, WinLocalSystemSid) != 0
            || IsWellKnownSid(owner, WinBuiltinAdministratorsSid) != 0
    };
    same(asker.0)
        || same(agreed)
        || of_windows
        || Sid::parse(INSTALLER).is_some_and(|installer| same(installer.0))
}

/// Makes the folder and then lets the user in. It is made in the folder that is
/// held, by the one call that also hands back the handle on it: nothing is opened
/// by a name a second time, and all that follows goes through that handle. It is
/// made without the user, who is let in once it is known to be a folder at its
/// path with nothing in it. If anything fails it is removed through the handle.
fn make(
    parent: &File,
    ask: &Ask,
    pc: &Pc,
    asker: &Sid,
    agreed: &User,
    late: &dyn Fn() -> bool,
    step: &mut dyn FnMut(Step, &Path) -> bool,
) -> Result<(), Stop> {
    let parsed = |rights: &str| Descriptor::parse(rights).map_err(|_| Stop::Failed);
    let first = parsed(&pc.making)?;
    let last = parsed(&format!(
        "D:P(A;OICI;{MODIFY:#x};;;{})(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)",
        ask.sid
    ))?;
    let (made_with, made_marks) = list_of(first.0).map_err(|_| Stop::Failed)?;
    let (list, marks) = list_of(last.0).map_err(|_| Stop::Failed)?;
    // What is made in it later carries its entries as taken over from it, as in
    // any folder Windows makes: only a folder marked so does that.
    let marks = marks | SE_DACL_AUTO_INHERITED;
    let name = ask.path.file_name().ok_or(Stop::Failed)?;
    if late() {
        return Err(Stop::Failed);
    }
    // Fails if something is there by now: that is not taken for the new one.
    let made = make_in(parent, name, &first).map_err(|_| Stop::Failed)?;
    let mut written = false;
    let mut given = || -> Result<(), Stop> {
        if what_is(&made, ask.path)? != Inside::Empty
            || !has_trusted_owner(&made, asker, agreed).map_err(|_| Stop::Failed)?
            || !step(Step::Made, ask.path)
            || late()
        {
            return Err(Stop::Failed);
        }
        written = true;
        write(&made, list, marks).map_err(|_| Stop::Failed)?;
        if kept_as(&made, list, marks) && step(Step::Written, ask.path) {
            Ok(())
        } else {
            Err(Stop::Failed)
        }
    };
    given().map_err(|stop| match handle::delete(&made) {
        Ok(()) => stop,
        // Something is in it by now, so it stays: without the user in its
        // list, if that is kept as it was made. Told the same either way: that
        // something may be left.
        Err(_) => {
            let _taken_out = !written
                || (write(&made, made_with, made_marks).is_ok()
                    && kept_as(&made, made_with, made_marks));
            Stop::NotPutBack
        }
    })
}

/// Makes a folder of this name in `parent` and opens it, in one: it is the one
/// that was made, or the call fails. A link is not followed, and a name that is
/// there in other case is the same name, as everywhere in Windows.
fn make_in(parent: &File, name: &OsStr, rights: &Descriptor) -> io::Result<File> {
    let name: Vec<u16> = name.encode_wide().collect();
    let bytes = u16::try_from(size_of_val(name.as_slice())).map_err(io::Error::other)?;
    let name = UNICODE_STRING {
        Length: bytes,
        MaximumLength: bytes,
        Buffer: name.as_ptr().cast_mut(),
    };
    let named = OBJECT_ATTRIBUTES {
        Length: size_of::<OBJECT_ATTRIBUTES>() as u32,
        RootDirectory: parent.as_raw_handle(),
        ObjectName: &name,
        Attributes: OBJ_CASE_INSENSITIVE,
        SecurityDescriptor: rights.0.cast(),
        SecurityQualityOfService: std::ptr::null(),
    };
    let mut made = null_mut();
    // SAFETY: a structure of numbers and pointers, for which zeroes are values.
    let mut done: IO_STATUS_BLOCK = unsafe { std::mem::zeroed() };
    // SAFETY: the name, the descriptor and the handle of the parent outlive the
    // call, and `named` says its own size. Nothing more is handed in.
    let status = unsafe {
        NtCreateFile(
            &mut made,
            UNMAKE | SYNCHRONIZE,
            &named,
            &mut done,
            std::ptr::null(),
            FILE_ATTRIBUTE_NORMAL,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            FILE_CREATE,
            FILE_DIRECTORY_FILE
                | FILE_OPEN_REPARSE_POINT
                | FILE_SYNCHRONOUS_IO_NONALERT
                | FILE_OPEN_FOR_BACKUP_INTENT,
            std::ptr::null(),
            0,
        )
    };
    if status < 0 {
        return Err(io::Error::other("not made"));
    }
    // SAFETY: the handle is new and belongs to no one else.
    Ok(unsafe { File::from_raw_handle(made) })
}

/// Whether the folder keeps `list` with the marks of `control`: the two that say
/// what it takes over from the folder above. Windows keeps no other mark of a
/// list that is written through a handle.
fn kept_as(folder: &File, list: *const ACL, control: u16) -> bool {
    Kept::of(folder).is_ok_and(|kept| {
        let marks = SE_DACL_PROTECTED | SE_DACL_AUTO_INHERITED;
        list_of(kept.get()).is_ok_and(|(_, now)| now & marks == control & marks)
            && same_list(kept.get(), list).unwrap_or(false)
    })
}

/// Adds the entry for the user to a folder that is there, through the handle it
/// was looked at with. Its list is put back the same way if it is not kept as it
/// was written.
///
/// The handle keeps the folder where it is, not what is in it or in its list:
/// who may write there can put something in meanwhile, which gets nothing of the
/// entry, and who may change the list is an administrator.
fn add(
    folder: &File,
    ask: &Ask,
    asker: &Sid,
    late: &dyn Fn() -> bool,
    step: &mut dyn FnMut(Step, &Path) -> bool,
) -> Result<(), Stop> {
    let was = Kept::of(folder).map_err(|_| Stop::Failed)?;
    let (old, control) = list_of(was.get()).map_err(|_| Stop::Failed)?;
    let new = with_entry(old, asker.0).map_err(|_| Stop::Failed)?;
    let Some(new) = new else {
        // The very entry is there.
        return Ok(());
    };
    let new = new.as_ptr().cast::<ACL>();
    // Right before the write: reading the list can have taken long.
    if late() {
        return Err(Stop::Failed);
    }
    let written = write(folder, new, control).is_ok() && kept_as(folder, new, control);
    if written && step(Step::Written, ask.path) {
        return Ok(());
    }
    if write(folder, old, control).is_ok() && kept_as(folder, old, control) {
        Err(Stop::Failed)
    } else {
        Err(Stop::NotPutBack)
    }
}

#[cfg(test)]
mod tests;
