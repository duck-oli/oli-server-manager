//! Looking at a folder that is asked for, and giving it: what the run with
//! administrator rights does on the disk.
//!
//! Every folder above the one that is asked for is held open, from the drive
//! down, so that none can be exchanged or made a link behind the look. Rights are
//! written through the handle that was looked at, never by a path, and only by
//! the call that changes that one file or folder: Windows hands nothing down by
//! itself here. What is in a folder already is gone through piece by piece, each
//! checked to be where its name says, so that no link is followed.

use std::ffi::{OsString, c_void};
use std::fs::File;
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::ptr::null_mut;

use windows_sys::Win32::Foundation::{
    ERROR_FILE_NOT_FOUND, ERROR_NO_MORE_ITEMS, ERROR_SUCCESS, LocalFree,
};
use windows_sys::Win32::Security::Authorization::ConvertStringSidToSidW;
use windows_sys::Win32::Security::{
    ACCESS_ALLOWED_ACE, ACL, ACL_REVISION, ACL_SIZE_INFORMATION, AclSizeInformation,
    AddAccessAllowedAceEx, AddAce, DACL_SECURITY_INFORMATION, EqualSid, GetAce, GetAclInformation,
    GetKernelObjectSecurity, GetLengthSid, GetSecurityDescriptorControl, GetSecurityDescriptorDacl,
    GetSecurityDescriptorOwner, InitializeAcl, InitializeSecurityDescriptor, IsWellKnownSid,
    LookupAccountSidW, OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID,
    SE_DACL_AUTO_INHERIT_REQ, SE_DACL_AUTO_INHERITED, SE_DACL_PROTECTED, SECURITY_DESCRIPTOR,
    SetKernelObjectSecurity, SetSecurityDescriptorControl, SetSecurityDescriptorDacl, SidTypeUser,
    WinBuiltinAdministratorsSid, WinLocalSystemSid,
};
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_LIST_DIRECTORY,
    FILE_READ_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE, GetFileInformationByHandle,
    READ_CONTROL, WRITE_DAC,
};
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_64KEY, RRF_NOEXPAND, RRF_RT_REG_EXPAND_SZ,
    RRF_RT_REG_SZ, RegCloseKey, RegEnumKeyExW, RegGetValueW, RegOpenKeyExW,
};
use windows_sys::Win32::UI::Shell::{
    FOLDERID_ProgramData, FOLDERID_ProgramFiles, FOLDERID_ProgramFilesX86, FOLDERID_UserProfiles,
    FOLDERID_Windows,
};

use super::policy::{self, Entry, Inside, Pc, Place};
use super::{Never, Use};
use crate::Error;
use crate::elevated::place::{is_plain_path, on_local_drive};
use crate::elevated::wide;
use crate::files::handles::{Identity, id_of, is_at, is_link, open_held, open_to_delete, remove};
use crate::install::private::{Descriptor, User, check, create};
use crate::paths::known_folder;

/// Reading, writing and deleting, and nothing about the rights themselves: what
/// Windows calls "Modify".
const MODIFY: u32 = 0x0013_01BF;
/// How an entry is marked that the files in a folder take over, the folders in
/// it, and one that was taken over.
const TO_FILES: u8 = 0x01;
const TO_FOLDERS: u8 = 0x02;
const ONLY_HANDED_ON: u8 = 0x08;
const TAKEN_OVER: u8 = 0x10;
/// The kind of an entry that allows.
const ALLOWS: u8 = 0;
/// Who installs Windows itself, and owns most of what is among the programs.
const INSTALLER: &str = "S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464";
/// Where Windows keeps which folder is whose.
const PROFILES: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\ProfileList";

/// What is asked for.
pub(super) struct Ask<'a> {
    /// The folder, a full path in the plain spelling.
    pub(super) path: &'a Path,
    pub(super) what: Use,
    /// Of the user who is to have it.
    pub(super) sid: &'a str,
}

/// Why nothing was given.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Stop {
    Never(Never),
    /// It cannot be told what is there, something changed meanwhile, or Windows
    /// refused.
    Failed,
}

/// Where the giving stands, for the tests to step in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Step {
    /// All was looked at and is held, and nothing is changed yet.
    Held,
    /// The folder was made.
    Made,
    /// A file or folder in it is next.
    Piece,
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

    /// Whether Windows knows it as a user, and not as a group or anything else.
    fn is_user(&self) -> bool {
        let (mut name, mut domain) = ([0u16; 512], [0u16; 512]);
        let (mut name_length, mut domain_length) = (name.len() as u32, domain.len() as u32);
        let mut kind = 0;
        // SAFETY: the SID is valid, and the buffers have the lengths that are given.
        let known = unsafe {
            LookupAccountSidW(
                std::ptr::null(),
                self.0,
                name.as_mut_ptr(),
                &mut name_length,
                domain.as_mut_ptr(),
                &mut domain_length,
                &mut kind,
            )
        };
        known != 0 && kind == SidTypeUser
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

/// What Windows says about this PC. `None` if a part of it is not to be had: then
/// it cannot be told what is never given.
fn this_pc() -> Option<Pc> {
    let folder = |id| known_folder(id)?.to_str().map(String::from);
    let windows = folder(&FOLDERID_Windows)?;
    Some(Pc {
        programs: vec![
            folder(&FOLDERID_ProgramFiles)?,
            folder(&FOLDERID_ProgramFilesX86)?,
            folder(&FOLDERID_ProgramData)?,
        ],
        users: folder(&FOLDERID_UserProfiles)?,
        profiles: profiles(&windows)?,
        windows,
    })
}

/// The folder of every user of this PC with the SID of that user, as Windows
/// keeps them for all to read and for administrators to write.
fn profiles(windows: &str) -> Option<Vec<(String, String)>> {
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
        let mut sid = [0u16; 256];
        let mut length = sid.len() as u32;
        // SAFETY: the buffer has the length that is given, and nothing else is
        // asked for.
        let next = unsafe {
            RegEnumKeyExW(
                key.0,
                index,
                sid.as_mut_ptr(),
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
        let mut path = [0u16; 1024];
        let mut bytes = size_of_val(&path) as u32;
        // SAFETY: `sid` ends in a zero, as does the name of the value, and the
        // buffer has the size that is given.
        let read = unsafe {
            RegGetValueW(
                key.0,
                sid.as_ptr(),
                value.as_ptr(),
                RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ | RRF_NOEXPAND,
                null_mut(),
                path.as_mut_ptr().cast(),
                &mut bytes,
            )
        };
        match read {
            ERROR_SUCCESS => {}
            ERROR_FILE_NOT_FOUND => continue,
            _ => return None,
        }
        let text = |units: &[u16]| {
            let end = units.iter().position(|unit| *unit == 0)?;
            String::from_utf16(&units[..end]).ok()
        };
        found.push((profile_path(&text(&path)?, windows)?, text(&sid)?));
    }
    Some(found)
}

/// The path of a user's folder as it is kept, with the two names Windows writes
/// into it replaced. The environment is not asked: it is whatever the one who
/// started this process made it. `None` for any other name in it.
fn profile_path(kept: &str, windows: &str) -> Option<String> {
    let mut path = kept.to_string();
    for (name, folder) in [
        ("%systemroot%", windows),
        ("%systemdrive%", windows.get(..2)?),
    ] {
        while let Some(at) = path.to_ascii_lowercase().find(name) {
            path.replace_range(at..at + name.len(), folder);
        }
    }
    (!path.contains('%')).then(|| path.trim_end_matches('\\').to_string())
}

/// Where the folder is, or why it is never given, told from its path alone.
pub(super) fn place(ask: &Ask) -> Result<Place, Stop> {
    place_on(ask, &this_pc().ok_or(Stop::Failed)?)
}

fn place_on(ask: &Ask, pc: &Pc) -> Result<Place, Stop> {
    let text = ask.path.to_str().ok_or(Stop::Never(Never::NotThisPc))?;
    if !on_local_drive(ask.path) {
        return Err(Stop::Never(Never::NotThisPc));
    }
    // A drive itself has no name, so it is no plain path.
    if ask.path.parent().is_some() && !is_plain_path(ask.path) {
        return Err(Stop::Never(Never::NotThisPc));
    }
    policy::place(text, pc, ask.sid).map_err(Stop::Never)
}

/// What was found of a folder that may be given, held as it was looked at.
pub(super) struct Seen {
    /// The folder, if it is there.
    folder: Option<File>,
    /// Whether the rights have to go down into what is in it.
    spread: bool,
    asker: Sid,
    /// Every folder above it.
    _above: Vec<File>,
}

/// Looks at the folder that is asked for, and holds it with every folder above it
/// if it may be given. Changes nothing, and is what the app asks beforehand too.
pub(super) fn look(ask: &Ask) -> Result<Seen, Stop> {
    let pc = this_pc().ok_or(Stop::Failed)?;
    // A real user of this PC who has a folder here: not a group, not everyone, not
    // a service.
    let asker = Sid::parse(ask.sid)
        .filter(|sid| policy::is_user_sid(ask.sid) && sid.is_user())
        .ok_or(Stop::Failed)?;
    if !pc.profiles.iter().any(|(_, sid)| sid == ask.sid) {
        return Err(Stop::Failed);
    }
    let place = place_on(ask, &pc)?;
    // Before anything is opened: what follows would be for nothing.
    policy::may_give(place, &Inside::Missing, ask.what).or_else(|why| match ask.what {
        Use::Import => Ok(false),
        _ => Err(Stop::Never(why)),
    })?;

    let stop = |error| match error {
        Error::Link { .. } => Stop::Never(Never::Link),
        _ => Stop::Failed,
    };
    let folders = ask.path.ancestors().skip(1);
    let mut folders: Vec<&Path> = folders.filter(|part| part.file_name().is_some()).collect();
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

    let folder = match open_held(ask.path) {
        Ok((file, meta)) if meta.is_dir() => Some(file),
        // A file is in the way.
        Ok(_) => return Err(Stop::Never(Never::OthersFiles)),
        Err(Error::Io { source, .. }) if source.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(stop(error)),
    };
    let inside = match &folder {
        None => Inside::Missing,
        Some(file) => {
            if !is_at(file, ask.path).map_err(|_| Stop::Failed)? {
                return Err(Stop::Never(Never::Link));
            }
            entries(ask.path).map_err(|_| Stop::Failed)?
        }
    };
    let spread = policy::may_give(place, &inside, ask.what).map_err(Stop::Never)?;
    if let Some(file) = &folder
        && !has_trusted_owner(file, &asker, inside == Inside::Empty).map_err(|_| Stop::Failed)?
    {
        return Err(Stop::Never(Never::OtherUser));
    }
    Ok(Seen {
        folder,
        spread,
        asker,
        _above: above,
    })
}

/// What is in the folder at `path`.
fn entries(path: &Path) -> io::Result<Inside> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(path)? {
        let entry = entry?;
        found.push(Entry {
            name: entry.file_name().to_string_lossy().into_owned(),
            file: entry.file_type()?.is_file(),
        });
    }
    Ok(if found.is_empty() {
        Inside::Empty
    } else {
        Inside::Entries(found)
    })
}

/// Whether the folder was made by someone who could do anything with it anyway:
/// the user, Windows or an administrator. Another user of the PC who made it
/// stays its owner, and could put programs in beside those of the user. An empty
/// one may also be that of the account that agreed to this run.
fn has_trusted_owner(folder: &File, asker: &Sid, empty: bool) -> io::Result<bool> {
    let access = Kept::of(folder)?;
    let (mut owner, mut defaulted) = (null_mut(), 0);
    // SAFETY: the descriptor is valid and the rest outlives the call.
    check(unsafe { GetSecurityDescriptorOwner(access.get(), &mut owner, &mut defaulted) })?;
    Ok(!owner.is_null() && is_trusted(owner, asker, empty))
}

fn is_trusted(owner: PSID, asker: &Sid, empty: bool) -> bool {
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
        || of_windows
        || Sid::parse(INSTALLER).is_some_and(|installer| same(installer.0))
        || (empty && User::current().is_ok_and(|user| same(user.sid())))
}

/// The owner and the rights of a file or folder, as the disk keeps them.
///
/// Not as `GetSecurityInfo` tells them: that guesses which entries were taken over
/// from the folder above, and what it guessed would be written back as if it had
/// been so.
struct Kept(Vec<u32>);

impl Kept {
    fn of(file: &File) -> io::Result<Kept> {
        const PARTS: u32 = OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION;
        let mut size = 0;
        // SAFETY: nothing is written to a buffer of no length; the size is asked for.
        unsafe { GetKernelObjectSecurity(file.as_raw_handle(), PARTS, null_mut(), 0, &mut size) };
        // Of `u32` to be aligned.
        let mut kept = vec![0u32; size.div_ceil(4) as usize];
        // SAFETY: the buffer is at least as large as is said.
        check(unsafe {
            GetKernelObjectSecurity(
                file.as_raw_handle(),
                PARTS,
                kept.as_mut_ptr().cast(),
                size,
                &mut size,
            )
        })?;
        Ok(Kept(kept))
    }

    fn get(&self) -> PSECURITY_DESCRIPTOR {
        self.0.as_ptr().cast_mut().cast()
    }
}

/// A file or folder whose rights were changed, and what they were.
struct Changed {
    path: PathBuf,
    id: Identity,
    was: Kept,
}

/// Makes the folder that is asked for, if it is not there, and lets the user write
/// and delete in it. If that fails, the rights are as they were, and a folder
/// that was made is gone again.
///
/// `late` says that the time is over. `step` is told where this stands, and ends
/// it by saying no.
pub(super) fn give(
    ask: &Ask,
    late: &dyn Fn() -> bool,
    step: &mut dyn FnMut(Step, &Path) -> bool,
) -> Result<(), Stop> {
    let seen = look(ask)?;
    if !step(Step::Held, ask.path) {
        return Err(Stop::Failed);
    }
    let Some(folder) = &seen.folder else {
        return make(ask, &seen, step);
    };
    let mut changed = Vec::new();
    let went = add_to_all(ask.path, folder, &seen, late, step, &mut changed);
    if went.is_err() {
        put_back(&changed);
    }
    went.map_err(|_| Stop::Failed)
}

/// Makes the folder, for the user, administrators and SYSTEM only: nothing is
/// taken over from the folder above, which others may be able to write to.
fn make(ask: &Ask, seen: &Seen, step: &mut dyn FnMut(Step, &Path) -> bool) -> Result<(), Stop> {
    let rights = format!(
        "D:P(A;OICI;{MODIFY:#x};;;{})(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)",
        ask.sid
    );
    let rights = Descriptor::parse(&rights).map_err(|_| Stop::Failed)?;
    // Fails if something is there by now: that is not taken for ours.
    create(ask.path, &rights).map_err(|_| Stop::Failed)?;
    let Ok(made) = open_to_delete(ask.path) else {
        let _ = std::fs::remove_dir(ask.path);
        return Err(Stop::Failed);
    };
    // It is looked at like one that was there: the user may have put another in
    // its place already, and some drives keep no rights at all.
    let good = made
        .metadata()
        .is_ok_and(|meta| meta.is_dir() && !is_link(&meta))
        && is_at(&made, ask.path).unwrap_or(false)
        && entries(ask.path).is_ok_and(|inside| inside == Inside::Empty)
        && has_trusted_owner(&made, &seen.asker, true).unwrap_or(false)
        && step(Step::Made, ask.path)
        && hand_on_marked(ask.path, &made).is_ok();
    if good {
        Ok(())
    } else {
        // Only an empty folder goes this way.
        let _ = remove(made, ask.path);
        Err(Stop::Failed)
    }
}

/// Has what is made in a new folder from now on carry its entries as taken over
/// from the folder, as in any folder Windows makes. Windows does that only for a
/// folder that is marked so, and takes the mark from no folder as it is made.
fn hand_on_marked(path: &Path, made: &File) -> io::Result<()> {
    // `made` holds it, and can delete it: no second handle may keep that from it.
    let folder = open_for_rights(path, false)?;
    if id_of(&folder)? != id_of(made)? {
        return Err(io::Error::other("another folder"));
    }
    let kept = Kept::of(&folder)?;
    let (list, control) = list_of(&kept)?;
    write(&folder, list, control | SE_DACL_AUTO_INHERITED)
}

/// Adds the entry for the user to the folder and, if the rights have to go down,
/// to what is in it. All that was changed is noted in `changed` first.
fn add_to_all(
    path: &Path,
    looked: &File,
    seen: &Seen,
    late: &dyn Fn() -> bool,
    step: &mut dyn FnMut(Step, &Path) -> bool,
    changed: &mut Vec<Changed>,
) -> io::Result<()> {
    let stopped = || io::Error::other("stopped");
    let sid = seen.asker.0;
    let root = open_for_rights(path, true)?;
    if id_of(&root)? != id_of(looked)? {
        return Err(stopped());
    }
    add(&root, path, TO_FILES | TO_FOLDERS, sid, changed)?;
    if !seen.spread {
        return Ok(());
    }
    // The folders being gone through, each held so that it stays the folder it
    // is, with the names still to go.
    let mut open = vec![(root, path.to_path_buf(), names_in(path)?)];
    while let Some((_, folder, names)) = open.last_mut() {
        let Some((name, listed_as_folder)) = names.pop() else {
            open.pop();
            continue;
        };
        let at = folder.join(name);
        if late() || !step(Step::Piece, &at) {
            return Err(stopped());
        }
        let file = open_for_rights(&at, listed_as_folder)?;
        let found = Found::of(&file)?;
        // A link is neither followed nor changed.
        if found.link {
            continue;
        }
        // The folder it is in was no link when it was opened, but an empty one can
        // be made one since, and then this is a file of somewhere else. And a
        // folder is held as one, or not gone into.
        if !is_at(&file, &at)? || found.folder != listed_as_folder {
            return Err(stopped());
        }
        if found.folder {
            add(&file, &at, TO_FILES | TO_FOLDERS | TAKEN_OVER, sid, changed)?;
            let names = names_in(&at)?;
            open.push((file, at, names));
        } else if found.names == 1 {
            add(&file, &at, TAKEN_OVER, sid, changed)?;
        }
        // A file with a second name can be one of another folder too, and its
        // rights are the same there: it is left as it is.
    }
    Ok(())
}

/// What a handle is on.
struct Found {
    link: bool,
    folder: bool,
    /// How many names the file has.
    names: u32,
}

impl Found {
    fn of(file: &File) -> io::Result<Found> {
        // SAFETY: a structure of numbers, for which zeroes are values.
        let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: the handle stays open for the call, which fills `info`.
        check(unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) })?;
        Ok(Found {
            link: info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0,
            folder: info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY != 0,
            names: info.nNumberOfLinks,
        })
    }
}

/// The names in a folder, and which of them are folders.
fn names_in(folder: &Path) -> io::Result<Vec<(OsString, bool)>> {
    std::fs::read_dir(folder)?
        .map(|entry| {
            let entry = entry?;
            Ok((entry.file_name(), entry.file_type()?.is_dir()))
        })
        .collect()
}

/// Opens what is at `path`, a link itself, to read and write its rights.
///
/// A folder is opened to be listed as well: only so does Windows keep everyone
/// from renaming or deleting it until the handle is closed. A file is not held
/// that way, so that it is reached also while a program has it open for itself
/// alone; it is changed through this handle wherever it goes.
fn open_for_rights(path: &Path, folder: bool) -> io::Result<File> {
    let listing = if folder { FILE_LIST_DIRECTORY } else { 0 };
    std::fs::OpenOptions::new()
        .access_mode(READ_CONTROL | WRITE_DAC | FILE_READ_ATTRIBUTES | listing)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
}

/// Adds the entry for `sid`, marked with `marks`, to the rights of `file`, unless
/// the very entry is there.
fn add(
    file: &File,
    path: &Path,
    marks: u8,
    sid: PSID,
    changed: &mut Vec<Changed>,
) -> io::Result<()> {
    let was = Kept::of(file)?;
    let Some(list) = with_entry(&was, marks, sid)? else {
        return Ok(());
    };
    let (_, control) = list_of(&was)?;
    changed.push(Changed {
        path: path.to_path_buf(),
        id: id_of(file)?,
        was,
    });
    write(file, list.as_ptr().cast(), control)
}

/// The list of who may do what in a descriptor, and the marks of the descriptor.
fn list_of(access: &Kept) -> io::Result<(*mut ACL, u16)> {
    let (mut list, mut present, mut defaulted) = (null_mut(), 0, 0);
    let (mut control, mut revision) = (0, 0);
    // SAFETY: the descriptor is valid and the rest outlives the calls.
    unsafe {
        check(GetSecurityDescriptorDacl(
            access.get(),
            &mut present,
            &mut list,
            &mut defaulted,
        ))?;
        check(GetSecurityDescriptorControl(
            access.get(),
            &mut control,
            &mut revision,
        ))?;
    }
    // Without a list everyone may do everything: rights are not what is missing.
    if present == 0 || list.is_null() {
        return Err(io::Error::other("no list"));
    }
    Ok((list, control))
}

/// The list of `was` with one entry more that allows `sid` to modify. Every entry
/// that was there is in it as it was, in its place. The new one comes after the
/// thing's own entries and before those it has taken over from above, or last if
/// it is marked as taken over itself. `None` if the very entry is there.
fn with_entry(was: &Kept, marks: u8, sid: PSID) -> io::Result<Option<Vec<u32>>> {
    let (old, _) = list_of(was)?;
    // SAFETY: a structure of numbers, for which zeroes are values.
    let mut sizes: ACL_SIZE_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: the list is part of the descriptor, and `sizes` has the size that is
    // given.
    let (count, revision) = unsafe {
        check(GetAclInformation(
            old,
            (&raw mut sizes).cast(),
            size_of::<ACL_SIZE_INFORMATION>() as u32,
            AclSizeInformation,
        ))?;
        (u32::from((*old).AceCount), u32::from((*old).AclRevision))
    };
    let mut at = count;
    for index in 0..count {
        let mut entry: *mut c_void = null_mut();
        // SAFETY: the list has an entry at `index`, and every entry begins with
        // this header. One that allows has a mask and then a SID.
        unsafe {
            check(GetAce(old, index, &mut entry))?;
            let entry = entry.cast::<ACCESS_ALLOWED_ACE>();
            let header = (*entry).Header;
            if header.AceType == ALLOWS
                && header.AceFlags == marks
                && (*entry).Mask == MODIFY
                && EqualSid((&raw mut (*entry).SidStart).cast(), sid) != 0
            {
                return Ok(None);
            }
            if marks & TAKEN_OVER == 0 && header.AceFlags & TAKEN_OVER != 0 {
                at = at.min(index);
            }
        }
    }
    debug_assert!(marks & ONLY_HANDED_ON == 0);
    // SAFETY: the SID is valid.
    let entry_size = unsafe { GetLengthSid(sid) } + size_of::<ACCESS_ALLOWED_ACE>() as u32
        - size_of::<u32>() as u32;
    let list = |size: u32, revision: u32| {
        // Of `u32` to be aligned.
        let mut list = vec![0u32; size.div_ceil(4) as usize];
        // SAFETY: the buffer is as large as is said, which is a multiple of four.
        check(unsafe {
            InitializeAcl(list.as_mut_ptr().cast(), size.next_multiple_of(4), revision)
        })?;
        io::Result::Ok(list)
    };
    let mut one = list(size_of::<ACL>() as u32 + entry_size, ACL_REVISION)?;
    let mut new = list(sizes.AclBytesInUse + entry_size, revision)?;
    // SAFETY: both lists are large enough for what is added: the new one for all
    // entries of the old, which lie one after the other behind its header, and
    // for the one more.
    unsafe {
        check(AddAccessAllowedAceEx(
            one.as_mut_ptr().cast(),
            ACL_REVISION,
            marks.into(),
            MODIFY,
            sid,
        ))?;
        let mut entry: *mut c_void = null_mut();
        if count > 0 {
            check(GetAce(old, 0, &mut entry))?;
            let all = sizes.AclBytesInUse - size_of::<ACL>() as u32;
            check(AddAce(new.as_mut_ptr().cast(), revision, 0, entry, all))?;
        }
        check(GetAce(one.as_mut_ptr().cast(), 0, &mut entry))?;
        check(AddAce(
            new.as_mut_ptr().cast(),
            revision,
            at,
            entry,
            entry_size,
        ))?;
    }
    Ok(Some(new))
}

/// Writes `list` as the rights of `file` itself. Whether the thing takes over
/// rights from the folder above stays as `control` says, and nothing in it is
/// touched: Windows hands nothing down on this way.
fn write(file: &File, list: *const ACL, control: u16) -> io::Result<()> {
    let kept = control & (SE_DACL_PROTECTED | SE_DACL_AUTO_INHERITED);
    // Windows keeps the second mark only where it is asked for.
    let asked = if kept & SE_DACL_AUTO_INHERITED != 0 {
        kept | SE_DACL_AUTO_INHERIT_REQ
    } else {
        kept
    };
    // SAFETY: a structure of numbers and pointers, for which zeroes are values.
    let mut access: SECURITY_DESCRIPTOR = unsafe { std::mem::zeroed() };
    let access = (&raw mut access).cast::<c_void>();
    // SAFETY: the descriptor is this function's own and the list outlives the
    // calls. The handle is open and may change the rights.
    unsafe {
        check(InitializeSecurityDescriptor(access, 1))?;
        check(SetSecurityDescriptorDacl(access, 1, list, 0))?;
        check(SetSecurityDescriptorControl(
            access,
            SE_DACL_PROTECTED | SE_DACL_AUTO_INHERITED | SE_DACL_AUTO_INHERIT_REQ,
            asked,
        ))?;
        check(SetKernelObjectSecurity(
            file.as_raw_handle(),
            DACL_SECURITY_INFORMATION,
            access,
        ))
    }
}

/// Gives each thing the rights it had, the last that was changed first. Goes on
/// where one cannot be put back, and leaves alone what is another thing by now.
fn put_back(changed: &[Changed]) {
    for thing in changed.iter().rev() {
        let _ = open_for_rights(&thing.path, false).and_then(|file| {
            if id_of(&file)? != thing.id {
                return Ok(());
            }
            let (list, control) = list_of(&thing.was)?;
            write(&file, list, control)
        });
    }
}

#[cfg(test)]
mod tests;
