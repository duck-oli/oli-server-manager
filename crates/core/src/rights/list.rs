//! The list of who may do what with a folder, as the disk keeps it: read, given
//! one entry more, and written, through a handle on the folder.

use std::ffi::c_void;
use std::fs::File;
use std::io;
use std::os::windows::io::AsRawHandle;
use std::ptr::null_mut;

use windows_sys::Win32::Security::{
    ACCESS_ALLOWED_ACE, ACL, ACL_REVISION, ACL_SIZE_INFORMATION, AclSizeInformation,
    AddAccessAllowedAceEx, AddAce, DACL_SECURITY_INFORMATION, EqualSid, GetAce, GetAclInformation,
    GetKernelObjectSecurity, GetLengthSid, GetSecurityDescriptorControl, GetSecurityDescriptorDacl,
    InitializeAcl, InitializeSecurityDescriptor, OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR,
    PSID, SE_DACL_AUTO_INHERIT_REQ, SE_DACL_AUTO_INHERITED, SE_DACL_DEFAULTED, SE_DACL_PROTECTED,
    SECURITY_DESCRIPTOR, SetKernelObjectSecurity, SetSecurityDescriptorControl,
    SetSecurityDescriptorDacl,
};

use crate::install::private::check;

/// Reading, writing and deleting, and nothing about the rights themselves: what
/// Windows calls "Modify".
pub(super) const MODIFY: u32 = 0x0013_01BF;
/// How an entry is marked that the files in a folder take over, the folders in
/// it, and one that was taken over.
const TO_FILES: u8 = 0x01;
const TO_FOLDERS: u8 = 0x02;
const TAKEN_OVER: u8 = 0x10;
/// The kind of an entry that allows.
const ALLOWS: u8 = 0;

/// The owner and the rights of a file or folder, as the disk keeps them.
///
/// Not as `GetSecurityInfo` tells them: that guesses which entries were taken over
/// from the folder above, and what it guessed would be written back as if it had
/// been so.
pub(super) struct Kept(Vec<u32>);

impl Kept {
    pub(super) fn of(file: &File) -> io::Result<Kept> {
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

    pub(super) fn get(&self) -> PSECURITY_DESCRIPTOR {
        self.0.as_ptr().cast_mut().cast()
    }
}

/// The list of who may do what in a descriptor, and the marks of the descriptor.
pub(super) fn list_of(access: PSECURITY_DESCRIPTOR) -> io::Result<(*mut ACL, u16)> {
    let (mut list, mut present, mut defaulted) = (null_mut(), 0, 0);
    let (mut control, mut revision) = (0, 0);
    // SAFETY: the descriptor is valid and the rest outlives the calls.
    unsafe {
        check(GetSecurityDescriptorDacl(
            access,
            &mut present,
            &mut list,
            &mut defaulted,
        ))?;
        check(GetSecurityDescriptorControl(
            access,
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

/// How many bytes of a list are in use, and how many entries it has.
fn sizes_of(list: *const ACL) -> io::Result<ACL_SIZE_INFORMATION> {
    // SAFETY: a structure of numbers, for which zeroes are values.
    let mut sizes: ACL_SIZE_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: the list is valid, and `sizes` has the size that is given.
    check(unsafe {
        GetAclInformation(
            list,
            (&raw mut sizes).cast(),
            size_of::<ACL_SIZE_INFORMATION>() as u32,
            AclSizeInformation,
        )
    })?;
    Ok(sizes)
}

/// Whether the list a descriptor keeps is `list`, entry for entry.
pub(super) fn same_list(access: PSECURITY_DESCRIPTOR, list: *const ACL) -> io::Result<bool> {
    let (kept, _) = list_of(access)?;
    let entries = |list: *const ACL| {
        let sizes = sizes_of(list)?;
        let length = sizes.AclBytesInUse as usize - size_of::<ACL>();
        // SAFETY: the entries lie one after the other behind the header of the
        // list, as many bytes as are in use.
        io::Result::Ok(unsafe { std::slice::from_raw_parts(list.add(1).cast::<u8>(), length) })
    };
    Ok(entries(kept)? == entries(list)?)
}

/// Whether one of the folder's own entries allows `sid` to modify the folder and all
/// that is made in it, or more than that.
pub(super) fn has_entry(list: *const ACL, sid: PSID) -> io::Result<bool> {
    // SAFETY: the list is valid.
    let count = unsafe { u32::from((*list).AceCount) };
    for index in 0..count {
        let mut entry: *mut c_void = null_mut();
        // SAFETY: the list has an entry at `index`, and every entry begins with
        // this header. One that allows has a mask and then a SID.
        unsafe {
            check(GetAce(list, index, &mut entry))?;
            let entry = entry.cast::<ACCESS_ALLOWED_ACE>();
            let header = (*entry).Header;
            if header.AceType == ALLOWS
                && header.AceFlags == TO_FILES | TO_FOLDERS
                && (*entry).Mask & MODIFY == MODIFY
                && EqualSid((&raw mut (*entry).SidStart).cast(), sid) != 0
            {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// `old` with one entry more that allows `sid` to modify the folder and what is
/// made in it. Every entry that was there is in it as it was, in its place. The new one comes after the folder's
/// own entries and before those it has taken over from above. `None` if the
/// very entry is there.
pub(super) fn with_entry(old: *const ACL, sid: PSID) -> io::Result<Option<Vec<u32>>> {
    let sizes = sizes_of(old)?;
    // SAFETY: the list is valid.
    let (count, revision) = unsafe { (u32::from((*old).AceCount), u32::from((*old).AclRevision)) };
    let marks = TO_FILES | TO_FOLDERS;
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
            if header.AceFlags & TAKEN_OVER != 0 {
                at = at.min(index);
            }
        }
    }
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

/// Writes `list` as the rights of the folder `file` is a handle on. The marks of
/// the list stay as `control` says, so that the folder takes over from the one
/// above as before, and nothing in it is touched: Windows hands nothing down on
/// this way.
pub(super) fn write(file: &File, list: *const ACL, control: u16) -> io::Result<()> {
    let kept = control & (SE_DACL_PROTECTED | SE_DACL_AUTO_INHERITED);
    // Windows keeps the second mark only where it is asked for.
    let asked = if kept & SE_DACL_AUTO_INHERITED != 0 {
        kept | SE_DACL_AUTO_INHERIT_REQ
    } else {
        kept
    };
    let defaulted = i32::from(control & SE_DACL_DEFAULTED != 0);
    // SAFETY: a structure of numbers and pointers, for which zeroes are values.
    let mut access: SECURITY_DESCRIPTOR = unsafe { std::mem::zeroed() };
    let access = (&raw mut access).cast::<c_void>();
    // SAFETY: the descriptor is this function's own and the list outlives the
    // calls. The handle is open and may change the rights.
    unsafe {
        check(InitializeSecurityDescriptor(access, 1))?;
        check(SetSecurityDescriptorDacl(access, 1, list, defaulted))?;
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
