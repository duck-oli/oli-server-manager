//! Folders in a place all accounts of the PC share, which only this user, SYSTEM
//! and administrators can get into. Programs are built and run there, so no one
//! else may be able to put files in.
//!
//! And the folders of the user's own that the app makes wherever the user wants
//! them: others may read those, and no more.

use std::ffi::c_void;
use std::fs::File;
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};
use std::path::Path;
use std::ptr::null_mut;

use windows_sys::Win32::Foundation::{
    ERROR_NONE_MAPPED, ERROR_SUCCESS, GENERIC_ALL, GENERIC_EXECUTE, GENERIC_READ, GetLastError,
    LocalFree,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, GetSecurityInfo,
    SDDL_REVISION_1, SE_FILE_OBJECT, SE_KERNEL_OBJECT,
};
use windows_sys::Win32::Security::{
    ACCESS_ALLOWED_ACE, ACL, CONTAINER_INHERIT_ACE, DACL_SECURITY_INFORMATION, EqualSid, GetAce,
    GetSecurityDescriptorDacl, GetSecurityDescriptorOwner, GetTokenInformation, INHERIT_ONLY_ACE,
    IsWellKnownSid, LookupAccountSidW, NO_PROPAGATE_INHERIT_ACE, OBJECT_INHERIT_ACE,
    OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID, SECURITY_ATTRIBUTES, TOKEN_QUERY,
    TOKEN_USER, TokenUser, WinAuthenticatedUserSid, WinBuiltinAdministratorsSid,
    WinBuiltinUsersSid, WinCreatorOwnerRightsSid, WinCreatorOwnerSid, WinLocalSystemSid,
    WinWorldSid,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateDirectoryW, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
    FILE_GENERIC_EXECUTE, FILE_GENERIC_READ, FILE_READ_ATTRIBUTES, GetVolumeInformationByHandleW,
    READ_CONTROL,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

use super::file_error;
use crate::files::handles::{hold, is_link};
use crate::http::full_name;
use crate::{Error, Result};

/// The kinds of entries that can be told apart here; any other is refused.
const ACE_ALLOWED: u8 = 0;
const ACE_DENIED: u8 = 1;
/// What a volume says that keeps access lists.
const FILE_PERSISTENT_ACLS: u32 = 0x8;
/// What others may be allowed. Everything else changes something.
pub(crate) const READING: u32 =
    FILE_GENERIC_READ | FILE_GENERIC_EXECUTE | GENERIC_READ | GENERIC_EXECUTE;
/// The entry with which every account of the PC may read a folder and all in it.
const OTHERS_READ: &str = "(A;OICI;0x1200a9;;;BU)";
/// Who installs Windows itself, and owns most of what is among the programs.
pub(crate) const INSTALLER: &str = "S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464";

/// Makes `dir` and every folder between `root` and it, each private from the
/// moment it exists. One that is there already has to be private: it is not
/// changed, since others may have files open in it. All of them are returned
/// held open: while they are, none can be renamed or removed, and so none can
/// be swapped for something else.
///
/// `root` itself is shared and not checked but for being a folder, not a link.
pub(super) fn make(root: &Path, dir: &Path) -> Result<Vec<File>> {
    let unsafe_folder = |dir: &Path| Error::UnsafeFolder(dir.to_path_buf());
    let below = dir.strip_prefix(root).map_err(|_| unsafe_folder(dir))?;
    let failed = |source| file_error(root, source);
    // Only an administrator can exchange ProgramData after this look, so it is
    // not held; the folders of the app below it are.
    let found = open_attributes(root)
        .and_then(|folder| folder.metadata())
        .map_err(failed)?;
    if !found.is_dir() || is_link(&found) {
        return Err(unsafe_folder(root));
    }
    let user = User::current().map_err(failed)?;
    let access = private_to(&user)
        .and_then(|text| Descriptor::parse(&text))
        .map_err(failed)?;
    let mut folder = root.to_path_buf();
    let mut held = Vec::new();
    // From the top: once a folder is known to be private, no one else can swap
    // what is inside it.
    for name in below {
        folder.push(name);
        match create(&folder, &access) {
            Err(error) if error.kind() != io::ErrorKind::AlreadyExists => {
                return Err(file_error(&folder, error));
            }
            // Looked at also when it is new: some drives keep no access lists.
            _ => {}
        }
        held.push(checked(&folder, &user)?);
    }
    Ok(held)
}

/// `make` for what other accounts are not even to read, which `dir` may hold then.
/// They may still see its name.
pub(crate) fn make_closed(root: &Path, dir: &Path) -> Result<Vec<File>> {
    let held = make(root, dir)?;
    let failed = |source| file_error(dir, source);
    let user = User::current().map_err(failed)?;
    match held.last() {
        Some(own) if Descriptor::of(own).map_err(failed)?.lets_others(0, &user) => Ok(held),
        _ => Err(Error::UnsafeFolder(dir.to_path_buf())),
    }
}

/// Creates a private folder where nothing is.
pub(crate) fn make_new(dir: &Path) -> io::Result<()> {
    let user = User::current()?;
    let access = Descriptor::parse(&private_to(&user)?)?;
    create(dir, &access)
}

/// Creates a folder of the user's own where nothing is: this user, SYSTEM and
/// administrators may do everything in it, and other accounts of the PC read it and
/// nothing else, whatever the folder above lets them do. So a Windows that is
/// installed anew can still read a backup. Where they could not read what is made
/// there anyway, as in the user's profile, they cannot read this either.
pub(crate) fn make_own(dir: &Path) -> io::Result<()> {
    // Not as a link itself: what is made lies in the folder it leads to.
    let above = dir.parent().map_or_else(
        || Err(io::ErrorKind::InvalidInput.into()),
        |above| {
            std::fs::OpenOptions::new()
                .access_mode(READ_CONTROL | FILE_READ_ATTRIBUTES)
                .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
                .open(above)
        },
    );
    // Where that cannot be asked, nobody else is let in.
    let others = match &above {
        Ok(above) if matches!(keeps_rights(above), Ok(false)) => return std::fs::create_dir(dir),
        Ok(above) => reading_of_others(above),
        Err(_) => "",
    };
    let access = private_to(&User::current()?)? + others;
    create(dir, &Descriptor::parse(&access)?)
}

/// The entry for the other accounts of the PC in the list of a folder that is made in
/// `above`: that they may read, if they could read what takes over from `above`.
fn reading_of_others(above: &File) -> &'static str {
    match Descriptor::of(above) {
        Ok(access) if access.hands_down_reading() => OTHERS_READ,
        _ => "",
    }
}

/// Whether an account other than the user's may change the file or folder without
/// being an administrator, or what is put into the folder. An account that does not
/// exist cannot. On a drive that keeps no rights every account may.
pub(crate) fn others_may_change(file: &File) -> io::Result<bool> {
    Ok(!keeps_rights(file)? || !Descriptor::of(file)?.is_safe(&User::current()?))
}

/// Whether what is at `path`, a link itself, belongs to neither this user, SYSTEM nor
/// the administrators, nor to one of whom `trusts` says that it is one of these. Also
/// if that cannot be told. Not on a drive that keeps no rights. `trusts` is handed a
/// valid SID.
pub(crate) fn is_of_another(path: &Path, trusts: impl FnOnce(PSID) -> bool) -> bool {
    let ours = || -> io::Result<bool> {
        let file = open_attributes(path)?;
        if !keeps_rights(&file)? {
            return Ok(true);
        }
        let (access, user) = (Descriptor::of(&file)?, User::current()?);
        Ok(access
            .owner()
            .is_some_and(|owner| user.trusts(owner) || trusts(owner)))
    };
    !ours().unwrap_or(false)
}

/// Whether the drive `file` is on keeps rights at all. Many USB sticks do not.
pub(crate) fn keeps_rights(file: &File) -> io::Result<bool> {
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

/// `dir`, which `make_new` created, held like those of `make`.
pub(super) fn keep(dir: &Path) -> Result<File> {
    let user = User::current().map_err(|source| file_error(dir, source))?;
    checked(dir, &user)
}

/// Fails if another account can change the folder at `dir`, or if it is a link. A drive
/// that keeps no access lists, such as many USB sticks, cannot tell, and is the user's
/// own choice.
pub(crate) fn check_ours(dir: &Path) -> Result<()> {
    let failed = |source| file_error(dir, source);
    let folder = open_attributes(dir).map_err(failed)?;
    let found = folder.metadata().map_err(failed)?;
    if is_link(&found) || !found.is_dir() {
        return Err(Error::UnsafeFolder(dir.to_path_buf()));
    }
    if !keeps_rights(&folder).map_err(failed)? {
        return Ok(());
    }
    let user = User::current().map_err(failed)?;
    if Descriptor::of(&folder).map_err(failed)?.is_private(&user) {
        Ok(())
    } else {
        Err(Error::UnsafeFolder(dir.to_path_buf()))
    }
}

/// Holds `folder` if it is a folder of ours: no link, and private.
fn checked(folder: &Path, user: &User) -> Result<File> {
    let unsafe_folder = || Error::UnsafeFolder(folder.to_path_buf());
    let held = match hold(folder) {
        Ok(held) => held,
        Err(Error::Link { .. }) => return Err(unsafe_folder()),
        // A file, or another user's own.
        Err(Error::Io { source, .. })
            if matches!(
                source.kind(),
                io::ErrorKind::NotADirectory | io::ErrorKind::PermissionDenied
            ) =>
        {
            return Err(unsafe_folder());
        }
        Err(error) => return Err(error),
    };
    let access = Descriptor::of(&held).map_err(|source| file_error(folder, source))?;
    if access.is_private(user) {
        Ok(held)
    } else {
        Err(unsafe_folder())
    }
}

/// The account this process runs as.
pub(crate) struct User {
    /// A `TOKEN_USER` and the SID it points to. Of `u64` to be aligned.
    token: Vec<u64>,
}

impl User {
    pub(crate) fn current() -> io::Result<User> {
        let mut token = null_mut();
        // SAFETY: the handle of this process needs no closing, and `token`
        // outlives the call.
        check(unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) })?;
        // SAFETY: the handle is new and belongs to no one else.
        let token = unsafe { OwnedHandle::from_raw_handle(token) };
        // A SID has at most 68 bytes.
        let mut buffer = vec![0u64; 32];
        let mut size = 0;
        // SAFETY: the buffer is as large as is said.
        check(unsafe {
            GetTokenInformation(
                token.as_raw_handle(),
                TokenUser,
                buffer.as_mut_ptr().cast(),
                size_of_val(buffer.as_slice()) as u32,
                &mut size,
            )
        })?;
        Ok(User { token: buffer })
    }

    pub(crate) fn sid(&self) -> PSID {
        // SAFETY: `current` had this filled in, and it is aligned.
        unsafe { (*self.token.as_ptr().cast::<TOKEN_USER>()).User.Sid }
    }

    pub(crate) fn text(&self) -> io::Result<String> {
        // SAFETY: the SID is valid.
        unsafe { sid_text(self.sid()) }
    }

    /// Whether what this account may do is no danger: it is the user, or could do
    /// anything anyway.
    fn trusts(&self, sid: PSID) -> bool {
        // SAFETY: both SIDs are valid.
        unsafe {
            EqualSid(sid, self.sid()) != 0
                || IsWellKnownSid(sid, WinLocalSystemSid) != 0
                || IsWellKnownSid(sid, WinBuiltinAdministratorsSid) != 0
        }
    }
}

/// # Safety
///
/// `sid` must be a valid SID.
unsafe fn sid_text(sid: PSID) -> io::Result<String> {
    let mut text = null_mut();
    // SAFETY: as the caller promises, and `text` outlives the call. Windows makes the
    // text, which ends in a zero.
    unsafe {
        check(ConvertSidToStringSidW(sid, &mut text))?;
        Ok(taken_text(text))
    }
}

/// Whether nobody gets in by this SID who is not an administrator or the user: it is
/// of what installs Windows, of an app in a box, which gets in only where its user
/// does too, or of no account at all, such as one of a Windows that was there before.
///
/// # Safety
///
/// `sid` must be a valid SID.
unsafe fn is_nobody(sid: PSID) -> bool {
    // SAFETY: as the caller promises.
    let Ok(text) = (unsafe { sid_text(sid) }) else {
        return false;
    };
    if text == INSTALLER || text.starts_with("S-1-15-") {
        return true;
    }
    if !text.starts_with("S-1-5-21-") {
        return false;
    }
    // The longest name of an account and of a domain is 256 long, with the zero.
    let (mut name, mut domain) = ([0u16; 257], [0u16; 257]);
    let (mut name_length, mut domain_length) = (name.len() as u32, domain.len() as u32);
    let mut kind = 0;
    // SAFETY: the SID is valid as the caller promises, and the buffers have the
    // lengths given.
    unsafe {
        LookupAccountSidW(
            std::ptr::null(),
            sid,
            name.as_mut_ptr(),
            &mut name_length,
            domain.as_mut_ptr(),
            &mut domain_length,
            &mut kind,
        ) == 0
            && GetLastError() == ERROR_NONE_MAPPED
    }
}

/// Full access for the user, SYSTEM and administrators, also to all that is made
/// inside, and nothing taken over from the folder above.
pub(crate) fn private_to(user: &User) -> io::Result<String> {
    let user = user.text()?;
    Ok(format!(
        "O:{user}D:P(A;OICI;FA;;;{user})(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)"
    ))
}

/// Whether the user of this process owns the object of this handle.
pub(crate) fn owned_by_user(handle: RawHandle) -> io::Result<bool> {
    let user = User::current()?;
    let mut owner = null_mut();
    let mut descriptor = null_mut();
    // SAFETY: the handle is open, and the parts asked for are written to what
    // outlives the call.
    let error = unsafe {
        GetSecurityInfo(
            handle,
            SE_KERNEL_OBJECT,
            OWNER_SECURITY_INFORMATION,
            &mut owner,
            null_mut(),
            null_mut(),
            null_mut(),
            &mut descriptor,
        )
    };
    if error != ERROR_SUCCESS {
        return Err(io::Error::from_raw_os_error(error as i32));
    }
    let _freed = Descriptor(descriptor);
    // SAFETY: `owner` is part of the descriptor, which still lives.
    Ok(!owner.is_null() && unsafe { EqualSid(owner, user.sid()) != 0 })
}

/// One entry of a list.
struct Entry {
    kind: u8,
    flags: u32,
    /// Of an entry that allows or refuses. Of another kind neither is known: the SID
    /// is null then.
    mask: u32,
    sid: PSID,
}

impl Entry {
    fn is_of(&self, group: windows_sys::Win32::Security::WELL_KNOWN_SID_TYPE) -> bool {
        // SAFETY: the SID is valid, or null, which is of no group.
        !self.sid.is_null() && unsafe { IsWellKnownSid(self.sid, group) } != 0
    }

    /// Whether it lets every account of the PC read all that is made in the folder.
    fn hands_down_reading(&self) -> bool {
        const ALL: u32 = OBJECT_INHERIT_ACE | CONTAINER_INHERIT_ACE;
        const READ: u32 = FILE_GENERIC_READ | FILE_GENERIC_EXECUTE;
        const READ_AS_ASKED: u32 = GENERIC_READ | GENERIC_EXECUTE;
        self.flags & (ALL | NO_PROPAGATE_INHERIT_ACE) == ALL
            && (self.mask & READ == READ
                || self.mask & READ_AS_ASKED == READ_AS_ASKED
                || self.mask & GENERIC_ALL != 0)
            && [WinBuiltinUsersSid, WinAuthenticatedUserSid, WinWorldSid]
                .into_iter()
                .any(|group| self.is_of(group))
    }
}

/// Who owns something and who may do what with it.
pub(crate) struct Descriptor(pub(crate) PSECURITY_DESCRIPTOR);

impl Descriptor {
    pub(crate) fn parse(text: &str) -> io::Result<Descriptor> {
        let text: Vec<u16> = text.encode_utf16().chain([0]).collect();
        let mut descriptor = null_mut();
        // SAFETY: the text ends in a zero, and the size is not asked for.
        check(unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                text.as_ptr(),
                SDDL_REVISION_1,
                &mut descriptor,
                null_mut(),
            )
        })?;
        Ok(Descriptor(descriptor))
    }

    pub(crate) fn of(file: &File) -> io::Result<Descriptor> {
        let mut descriptor = null_mut();
        // SAFETY: the handle is open, and the parts are read from the descriptor
        // rather than asked for.
        let error = unsafe {
            GetSecurityInfo(
                file.as_raw_handle(),
                SE_FILE_OBJECT,
                OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
                null_mut(),
                null_mut(),
                null_mut(),
                null_mut(),
                &mut descriptor,
            )
        };
        if error == ERROR_SUCCESS {
            Ok(Descriptor(descriptor))
        } else {
            Err(io::Error::from_raw_os_error(error as i32))
        }
    }

    /// Its list of who may do what, which lives as long as it does.
    pub(crate) fn dacl(&self) -> io::Result<*const ACL> {
        let (mut dacl, mut present, mut defaulted) = (null_mut(), 0, 0);
        // SAFETY: the descriptor is valid and the rest outlives the call.
        check(unsafe {
            GetSecurityDescriptorDacl(self.0, &mut present, &mut dacl, &mut defaulted)
        })?;
        Ok(dacl)
    }

    /// Whether an account `user` trusts owns it and no other may write.
    fn is_private(&self, user: &User) -> bool {
        self.lets_others(READING, user)
    }

    /// Whether an account `user` trusts owns it and others may do no more than this.
    pub(crate) fn lets_others(&self, most: u32, user: &User) -> bool {
        self.owner().is_some_and(|owner| user.trusts(owner))
            && self.entries().is_some_and(|entries| {
                entries.iter().all(|entry| match entry.kind {
                    ACE_DENIED => true,
                    ACE_ALLOWED => entry.mask & !most == 0 || user.trusts(entry.sid),
                    _ => false,
                })
            })
    }

    /// Whether no other account may change it without being an administrator. Other
    /// than `is_private` this knows who Windows has among its own programs, and that
    /// nobody gets in by some SIDs.
    fn is_safe(&self, user: &User) -> bool {
        // SAFETY: the SIDs are parts of this descriptor.
        let trusts = |sid| user.trusts(sid) || unsafe { is_nobody(sid) };
        let harmless = |entry: &Entry| match entry.kind {
            ACE_DENIED => true,
            ACE_ALLOWED => {
                entry.mask & !READING == 0
                    // Whoever owns it, which is looked at, and whoever makes
                    // something in it, which no other may.
                    || entry.is_of(WinCreatorOwnerRightsSid)
                    || (entry.flags & INHERIT_ONLY_ACE != 0 && entry.is_of(WinCreatorOwnerSid))
                    || trusts(entry.sid)
            }
            _ => false,
        };
        self.owner().is_some_and(trusts)
            && self
                .entries()
                .is_some_and(|entries| entries.iter().all(harmless))
    }

    /// Whether every account of the PC could read whatever is made in this folder and
    /// takes over its entries. Not if anyone is refused anything there: who that
    /// is would have to be told apart.
    fn hands_down_reading(&self) -> bool {
        let is_handed =
            |entry: &Entry| entry.flags & (OBJECT_INHERIT_ACE | CONTAINER_INHERIT_ACE) != 0;
        self.entries().is_some_and(|mut entries| {
            entries.retain(is_handed);
            entries.iter().all(|entry| entry.kind == ACE_ALLOWED)
                && entries.iter().any(Entry::hands_down_reading)
        })
    }

    fn owner(&self) -> Option<PSID> {
        let (mut owner, mut defaulted) = (null_mut(), 0);
        // SAFETY: the descriptor is valid and the rest outlives the call.
        let read = unsafe { GetSecurityDescriptorOwner(self.0, &mut owner, &mut defaulted) };
        (read != 0 && !owner.is_null()).then_some(owner)
    }

    /// `None` without a list, with which everyone may do everything, or if it cannot
    /// be read. The SIDs are parts of the descriptor.
    fn entries(&self) -> Option<Vec<Entry>> {
        let (mut dacl, mut present, mut defaulted) = (null_mut(), 0, 0);
        // SAFETY: the descriptor is valid and the rest outlives the call.
        let read =
            unsafe { GetSecurityDescriptorDacl(self.0, &mut present, &mut dacl, &mut defaulted) };
        if read == 0 || present == 0 || dacl.is_null() {
            return None;
        }
        // SAFETY: the list is part of the descriptor.
        let count = unsafe { (*dacl).AceCount };
        let entry = |index| {
            let mut entry: *mut c_void = null_mut();
            // SAFETY: the list has an entry at `index`.
            if unsafe { GetAce(dacl, index, &mut entry) } == 0 {
                return None;
            }
            let entry = entry.cast::<ACCESS_ALLOWED_ACE>();
            // SAFETY: every entry begins with this header, and one of these two
            // kinds has a mask and then a SID.
            unsafe {
                let kind = (*entry).Header.AceType;
                let known = matches!(kind, ACE_ALLOWED | ACE_DENIED);
                Some(Entry {
                    kind,
                    flags: (*entry).Header.AceFlags.into(),
                    mask: if known { (*entry).Mask } else { 0 },
                    sid: if known {
                        (&raw mut (*entry).SidStart).cast()
                    } else {
                        null_mut()
                    },
                })
            }
        };
        (0..count.into()).map(entry).collect()
    }
}

impl Drop for Descriptor {
    fn drop(&mut self) {
        // SAFETY: Windows allocated it this way and it is freed once.
        unsafe { LocalFree(self.0) };
    }
}

pub(crate) fn create(dir: &Path, access: &Descriptor) -> io::Result<()> {
    let name = full_name(dir)?;
    let attributes = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: access.0,
        bInheritHandle: 0,
    };
    // SAFETY: the name ends in a zero, and all of it outlives the call.
    check(unsafe { CreateDirectoryW(name.as_ptr(), &attributes) })
}

/// Opens what is at `path`, a link itself, to ask about it only.
fn open_attributes(path: &Path) -> io::Result<File> {
    std::fs::OpenOptions::new()
        .access_mode(READ_CONTROL | FILE_READ_ATTRIBUTES)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)
}

/// # Safety
///
/// `text` must end in a zero and be allocated with `LocalAlloc`. It is freed.
pub(crate) unsafe fn taken_text(text: *mut u16) -> String {
    // SAFETY: as the caller promises.
    unsafe {
        let length = (0..).take_while(|&at| *text.add(at) != 0).count();
        let copy = String::from_utf16_lossy(std::slice::from_raw_parts(text, length));
        LocalFree(text.cast());
        copy
    }
}

pub(crate) fn check(done: windows_sys::core::BOOL) -> io::Result<()> {
    if done == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use windows_sys::Win32::Security::Authorization::ConvertSecurityDescriptorToStringSecurityDescriptorW;

    use super::*;

    fn text_of(descriptor: &Descriptor) -> String {
        let mut text = null_mut();
        // SAFETY: the descriptor is valid and `text` outlives the call.
        check(unsafe {
            ConvertSecurityDescriptorToStringSecurityDescriptorW(
                descriptor.0,
                SDDL_REVISION_1,
                OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
                &mut text,
                null_mut(),
            )
        })
        .unwrap();
        // SAFETY: Windows made the text, which ends in a zero.
        unsafe { taken_text(text) }
    }

    pub(crate) fn access_of(path: &Path) -> String {
        text_of(&Descriptor::of(&open_attributes(path).unwrap()).unwrap())
    }

    /// Whether a folder has exactly the access list a new one gets.
    pub(crate) fn is_as_new(path: &Path) -> bool {
        let wanted = private_to(&User::current().unwrap()).unwrap();
        // Written the way Windows writes it.
        access_of(path) == text_of(&Descriptor::parse(&wanted).unwrap())
    }

    /// Makes a folder of the user's that also has these entries.
    pub(crate) fn folder_with(path: &Path, entries: &str) {
        let access = private_to(&User::current().unwrap()).unwrap() + entries;
        create(path, &Descriptor::parse(&access).unwrap()).unwrap();
    }

    /// What Windows has every signed-in user do on a drive that is not its own, also
    /// in what is made there.
    const AS_ON_A_DRIVE: &str = "(A;OICI;0x1301bf;;;AU)(A;OICI;0x1200a9;;;BU)";

    /// Makes a folder that every account of the PC may change, as one of the user's
    /// on another drive.
    pub(crate) fn folder_for_all(path: &Path) {
        folder_with(path, AS_ON_A_DRIVE);
    }

    /// Whether a folder has exactly the list of its own that lets others read.
    pub(crate) fn others_only_read(path: &Path) -> bool {
        let wanted = private_to(&User::current().unwrap()).unwrap() + OTHERS_READ;
        access_of(path) == text_of(&Descriptor::parse(&wanted).unwrap())
    }

    /// Whether what was made in such a folder took over its entries and no others.
    pub(crate) fn took_over_reading(path: &Path) -> bool {
        let access = access_of(path);
        access.matches("ID;FA;;;").count() == 3
            && access.matches("ID;0x1200a9;;;BU)").count() == 1
            && access.matches('(').count() == 4
    }

    pub(crate) fn junction(link: &Path, to: &Path) {
        let made = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .args([link, to])
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");
    }

    #[test]
    fn new_folders_are_private_from_the_top_down() {
        let root = tempfile::tempdir().unwrap();
        let top = root.path().join("app");
        let dir = top.join("tools").join("1.0");
        // The second time they are there, and fit.
        for _ in 0..2 {
            make(root.path(), &dir).unwrap();
            for folder in [&top, &top.join("tools"), &dir] {
                assert!(is_as_new(folder), "{}", access_of(folder));
            }
        }
        // What is put inside gets the same three entries and no other.
        std::fs::write(dir.join("a"), "a").unwrap();
        let inside = access_of(&dir.join("a"));
        assert_eq!(inside.matches("(A;ID;FA;;;").count(), 3, "{inside}");
        assert_eq!(inside.matches('(').count(), 3, "{inside}");
    }

    #[test]
    fn a_folder_others_may_change_is_refused() {
        for entry in [
            "(A;;0x2;;;WD)",      // add files
            "(A;;0x4;;;BU)",      // add folders
            "(A;OICIIO;GW;;;AU)", // write to what will be inside
            "(A;;0x40;;;BU)",     // delete what is inside
            "(A;;SD;;;BU)",       // delete it
            "(A;;WD;;;BU)",       // change the list
            "(A;;WO;;;BU)",       // become the owner
            "(A;OICI;FA;;;WD)",   // everything
        ] {
            for level in ["app", "app/tools", "app/tools/1.0"] {
                let root = tempfile::tempdir().unwrap();
                let bad: std::path::PathBuf = root.path().join(level).components().collect();
                make(root.path(), bad.parent().unwrap()).unwrap();
                folder_with(&bad, entry);
                let before = access_of(&bad);
                let dir = root.path().join("app").join("tools").join("1.0");

                let result = make(root.path(), &dir);

                let Err(Error::UnsafeFolder(named)) = result else {
                    panic!("{entry} {level}: {result:?}");
                };
                assert_eq!(named, bad);
                assert_eq!(access_of(&bad), before);
                assert_eq!(std::fs::read_dir(&bad).unwrap().count(), 0);
            }
        }
    }

    #[test]
    fn a_folder_others_may_only_read_is_used() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("app");
        folder_with(&dir, "(A;OICI;GRGX;;;BU)(A;;0x1200a9;;;WD)");
        make(root.path(), &dir).unwrap();
    }

    #[test]
    fn a_closed_folder_cannot_even_be_read_by_others() {
        for entry in ["(A;OICI;GR;;;BU)", "(A;;0x1;;;WD)", "(A;OICIIO;GRGX;;;AU)"] {
            let root = tempfile::tempdir().unwrap();
            let app = root.path().join("app");
            // What is above it others may read, but not change.
            folder_with(&app, entry);
            let dir = app.join("net");
            for _ in 0..2 {
                make_closed(root.path(), &dir).unwrap();
                assert!(is_as_new(&dir));
            }
            let open = app.join("open");
            folder_with(&open, entry);
            let result = make_closed(root.path(), &open);
            assert!(
                matches!(&result, Err(Error::UnsafeFolder(named)) if *named == open),
                "{entry}: {result:?}"
            );
        }
    }

    #[test]
    fn the_owner_has_to_be_trusted() {
        let user = User::current().unwrap();
        let me = user.text().unwrap();
        let private = |access: &str| Descriptor::parse(access).unwrap().is_private(&user);
        for owner in [me.as_str(), "SY", "BA"] {
            assert!(private(&format!("O:{owner}D:P(A;;FA;;;{me})")), "{owner}");
        }
        for owner in ["BU", "WD", "S-1-5-21-1-2-3-1001"] {
            assert!(!private(&format!("O:{owner}D:P(A;;FA;;;{me})")), "{owner}");
        }
        assert!(!private(&format!("D:P(A;;FA;;;{me})")), "no owner");
        assert!(!private(&format!("O:{me}")), "no list");
        assert!(!private(&format!("O:{me}D:NO_ACCESS_CONTROL")));
        // An entry with a condition is not understood, so it is not trusted.
        let conditional = format!("O:{me}D:P(XA;;FA;;;WD;(Member_of {{SID(BA)}}))");
        assert!(!private(&conditional));
        assert!(private(&format!("O:{me}D:P(D;;FA;;;AN)")), "a refusal");
    }

    #[test]
    fn a_link_or_a_file_is_refused() {
        let elsewhere = tempfile::tempdir().unwrap();
        for level in ["app", "app/tools", "app/tools/1.0"] {
            let root = tempfile::tempdir().unwrap();
            let bad: std::path::PathBuf = root.path().join(level).components().collect();
            make(root.path(), bad.parent().unwrap()).unwrap();
            let dir = root.path().join("app").join("tools").join("1.0");
            for link in [true, false] {
                if link {
                    junction(&bad, elsewhere.path());
                } else {
                    std::fs::remove_dir(&bad).unwrap();
                    std::fs::write(&bad, "").unwrap();
                }
                let result = make(root.path(), &dir);
                assert!(
                    matches!(&result, Err(Error::UnsafeFolder(named)) if *named == bad),
                    "{level}: {result:?}"
                );
            }
            assert_eq!(std::fs::read_dir(elsewhere.path()).unwrap().count(), 0);
        }
    }

    #[test]
    fn a_link_as_the_shared_root_is_refused() {
        let elsewhere = tempfile::tempdir().unwrap();
        let root = tempfile::tempdir().unwrap();
        let link: std::path::PathBuf = root.path().join("ProgramData");
        junction(&link, elsewhere.path());

        let result = make(&link, &link.join("app"));

        assert!(
            matches!(&result, Err(Error::UnsafeFolder(named)) if *named == link),
            "{:?}",
            result.err()
        );
        assert_eq!(std::fs::read_dir(elsewhere.path()).unwrap().count(), 0);
    }
}
