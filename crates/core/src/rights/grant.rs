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

use std::fs::File;
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::Path;
use std::ptr::null_mut;

use windows_sys::Win32::Foundation::{ERROR_NO_MORE_FILES, LocalFree};
use windows_sys::Win32::Security::Authorization::{ConvertSidToStringSidW, ConvertStringSidToSidW};
use windows_sys::Win32::Security::{
    ACL, DACL_SECURITY_INFORMATION, EqualSid, GetSecurityDescriptorOwner, IsWellKnownSid,
    LookupAccountNameW, PSID, SE_DACL_AUTO_INHERITED, SE_DACL_PROTECTED, SidTypeUser,
    WinBuiltinAdministratorsSid, WinLocalSystemSid,
};
use windows_sys::Win32::Storage::FileSystem::{
    DELETE, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_ID_BOTH_DIR_INFO,
    FILE_LIST_DIRECTORY, FILE_READ_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE,
    FileIdBothDirectoryInfo, FileIdBothDirectoryRestartInfo, GetFileInformationByHandleEx,
    READ_CONTROL, WRITE_DAC,
};
use windows_sys::Win32::System::RemoteDesktop::{
    ProcessIdToSessionId, WTSDomainName, WTSFreeMemory, WTSQuerySessionInformationW, WTSUserName,
};
use windows_sys::Win32::System::Threading::GetCurrentProcessId;
use windows_sys::Win32::UI::Shell::{
    FOLDERID_ProgramData, FOLDERID_ProgramFiles, FOLDERID_ProgramFilesX86, FOLDERID_UserProfiles,
    FOLDERID_Windows,
};

use super::list::{Kept, MODIFY, list_of, same_list, text_of, with_entry, write};
use super::policy::{self, Inside, Pc, Seen};
use super::{Never, Use};
use crate::Error;
use crate::elevated::place::{is_plain_path, on_local_drive};
use crate::elevated::wide;
use crate::files::handles::{id_of, is_at, is_link, open_held};
use crate::http::handle;
use crate::install::private::{Descriptor, User, check, create, taken_text};
use crate::paths::known_folder;

/// Who installs Windows itself, and owns most of what is among the programs.
const INSTALLER: &str = "S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464";
/// What a new folder is made with: for SYSTEM and administrators, and for the
/// account that makes it, which is one of them. The user who asked is not in it
/// yet, and nothing is taken over from the folder above, which others may be able
/// to write to.
const MADE_WITH: &str = "D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;;FA;;;OW)";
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
    /// As `Failed`, but what was begun could not be taken back: a folder that
    /// was made is still there, without the user in it, or a folder that was
    /// there has the entry.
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
    })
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
    /// Every folder above it, the drive itself first.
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

/// Looks at the folder that is asked for, as the app does before it asks the
/// user: whether it may be given, and what there is of it. Changes nothing.
///
/// Who owns a folder that is there is not looked at: the account that will agree
/// is not known yet, and its own folder is one it may give.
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
    // Only to who sits at the app: anyone can start this run with any SID.
    if !policy::is_user_sid(ask.sid) || session_user().as_deref() != Some(ask.sid) {
        return Err(Stop::Failed);
    }
    let asker = Sid::parse(ask.sid).ok_or(Stop::Failed)?;
    let agreed = User::current().map_err(|_| Stop::Failed)?;
    let saw = ask.seen.ok_or(Stop::Failed)?;
    let found = find(ask, pc, GIVE)?;
    // What the user was asked about, and nothing that took its place since.
    if seen_of(found.folder.as_ref())? != saw {
        return Err(Stop::Failed);
    }
    if let Some(folder) = &found.folder
        && !has_trusted_owner(folder, &asker, &agreed).map_err(|_| Stop::Failed)?
    {
        return Err(Stop::Never(Never::OtherUser));
    }
    if !step(Step::Held, ask.path) || late() {
        return Err(Stop::Failed);
    }
    match &found.folder {
        Some(folder) => add(folder, ask, &asker, step),
        None => make(ask, &asker, &agreed, late, step),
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

/// Makes the folder and then lets the user in. It is made without the user, so
/// that nothing is given before the folder is known to be the one that was made:
/// no link, at its path, with nothing in it. If anything fails it is removed
/// through the handle it was looked at with, never by its name.
fn make(
    ask: &Ask,
    asker: &Sid,
    agreed: &User,
    late: &dyn Fn() -> bool,
    step: &mut dyn FnMut(Step, &Path) -> bool,
) -> Result<(), Stop> {
    let parsed = |rights: &str| Descriptor::parse(rights).map_err(|_| Stop::Failed);
    let first = parsed(MADE_WITH)?;
    let last = parsed(&format!(
        "D:P(A;OICI;{MODIFY:#x};;;{})(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)",
        ask.sid
    ))?;
    // Fails if something is there by now: that is not taken for the new one.
    create(ask.path, &first).map_err(|_| Stop::Failed)?;
    // From here on a folder is there that was not. Whatever is at its name now
    // and has not the rights it was made with is another one, and left alone.
    let made = open_as_itself(ask.path, UNMAKE).map_err(|_| Stop::NotPutBack)?;
    let ours = Kept::of(&made).is_ok_and(|kept| {
        let made_with = text_of(first.0, DACL_SECURITY_INFORMATION);
        made_with.is_some() && text_of(kept.get(), DACL_SECURITY_INFORMATION) == made_with
    });
    if !ours {
        return Err(Stop::NotPutBack);
    }
    let mut given = || -> Result<(), Stop> {
        if what_is(&made, ask.path)? != Inside::Empty
            || !has_trusted_owner(&made, asker, agreed).map_err(|_| Stop::Failed)?
            || !step(Step::Made, ask.path)
            || late()
        {
            return Err(Stop::Failed);
        }
        // What is made in it from now on carries its entries as taken over from
        // it, as in any folder Windows makes: only a folder marked so does that.
        let (list, control) = list_of(last.0).map_err(|_| Stop::Failed)?;
        write(&made, list, control | SE_DACL_AUTO_INHERITED).map_err(|_| Stop::Failed)?;
        let kept = Kept::of(&made).map_err(|_| Stop::Failed)?;
        let written = same_list(kept.get(), list).map_err(|_| Stop::Failed)?;
        if written && step(Step::Written, ask.path) {
            Ok(())
        } else {
            Err(Stop::Failed)
        }
    };
    given().map_err(|stop| match handle::delete(&made) {
        Ok(()) => stop,
        // Something is in it by now.
        Err(_) => Stop::NotPutBack,
    })
}

/// Adds the entry for the user to a folder that is there, through the handle it
/// was looked at with. Its list is put back the same way if it is not kept as it
/// was written.
fn add(
    folder: &File,
    ask: &Ask,
    asker: &Sid,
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
    let kept_as = |list: *const ACL| {
        Kept::of(folder).is_ok_and(|kept| {
            let marks = SE_DACL_PROTECTED | SE_DACL_AUTO_INHERITED;
            list_of(kept.get()).is_ok_and(|(_, now)| now & marks == control & marks)
                && same_list(kept.get(), list).unwrap_or(false)
        })
    };
    let written = write(folder, new, control).is_ok() && kept_as(new);
    if written && step(Step::Written, ask.path) {
        return Ok(());
    }
    if write(folder, old, control).is_ok() && kept_as(old) {
        Err(Stop::Failed)
    } else {
        Err(Stop::NotPutBack)
    }
}

#[cfg(test)]
mod tests;
