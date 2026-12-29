//! The accounts of this PC: whether somebody else can sign in on it, and who is an
//! administrator. Asked of this PC itself, which answers a user without rights.

use std::io;
use std::ptr::{null, null_mut};

use windows_sys::Win32::NetworkManagement::NetManagement::{
    DSREG_DEVICE_JOIN, DSREG_JOIN_TYPE, DSREG_WORKPLACE_JOIN, FILTER_NORMAL_ACCOUNT,
    LOCALGROUP_MEMBERS_INFO_0, MAX_PREFERRED_LENGTH, NERR_Success, NetApiBufferFree,
    NetFreeAadJoinInformation, NetGetAadJoinInformation, NetGetJoinInformation,
    NetLocalGroupGetMembers, NetSetupUnjoined, NetSetupWorkgroupName, NetUserEnum,
    UF_ACCOUNTDISABLE, USER_INFO_20,
};
use windows_sys::Win32::Security::{EqualSid, LookupAccountSidW, PSID};

use super::grant::{Sid, own_sid};

/// The group of the administrators, whatever it is called on this PC.
const ADMINISTRATORS: &str = "S-1-5-32-544";

/// What Windows handed out and takes back.
struct Buffer(*mut u8);

impl Drop for Buffer {
    fn drop(&mut self) {
        // SAFETY: Windows allocated it, or it is null, and it is freed once.
        unsafe { NetApiBufferFree(self.0.cast()) };
    }
}

/// Whether another account than that of the user can sign in on this PC. Also if that
/// cannot be told, as on a PC of a company, where anybody of the company may.
pub(super) fn others_sign_in() -> bool {
    let told = || -> Option<bool> {
        let own = own_sid()?;
        // The account of a PC that belongs to nobody else is one of the PC itself, and
        // the last number tells it from the others there.
        let own: u32 = own
            .strip_prefix("S-1-5-21-")?
            .rsplit('-')
            .next()?
            .parse()
            .ok()?;
        let others = |(id, flags)| is_another(id, flags, own);
        Some(is_of_a_company()? || accounts()?.into_iter().any(others))
    };
    told().unwrap_or(true)
}

/// Whether an account with this number and these flags is not the user's own, and is
/// not switched off, as most that Windows brings along are.
fn is_another(id: u32, flags: u32, own: u32) -> bool {
    id != own && flags & UF_ACCOUNTDISABLE == 0
}

/// Whether the PC is in a domain, or in the directory of a company.
fn is_of_a_company() -> Option<bool> {
    let (mut name, mut status) = (null_mut(), 0);
    // SAFETY: asked of this PC itself, and both outlive the call.
    let told = unsafe { NetGetJoinInformation(null(), &mut name, &mut status) };
    let _name = Buffer(name.cast());
    if told != NERR_Success {
        return None;
    }
    if status != NetSetupUnjoined && status != NetSetupWorkgroupName {
        return Some(true);
    }
    let mut joined = null_mut();
    // SAFETY: as above.
    if unsafe { NetGetAadJoinInformation(null(), &mut joined) } < 0 {
        return None;
    }
    if joined.is_null() {
        return Some(false);
    }
    // SAFETY: Windows made it, and it is freed once.
    let kind = unsafe {
        let kind = (*joined).joinType;
        NetFreeAadJoinInformation(joined);
        kind
    };
    by_join(kind)
}

/// Whether a PC joined to a directory in this way is one of a company.
fn by_join(kind: DSREG_JOIN_TYPE) -> Option<bool> {
    match kind {
        DSREG_DEVICE_JOIN => Some(true),
        // Only an account of a company was added to the user's own.
        DSREG_WORKPLACE_JOIN => Some(false),
        // Of an unknown kind.
        _ => None,
    }
}

/// The number and the flags of every account that is kept on this PC.
fn accounts() -> Option<Vec<(u32, u32)>> {
    let mut buffer = null_mut();
    let (mut count, mut all) = (0, 0);
    // SAFETY: asked of this PC itself, for all at once, and the rest outlives the call.
    let told = unsafe {
        NetUserEnum(
            null(),
            20,
            FILTER_NORMAL_ACCOUNT,
            &mut buffer,
            MAX_PREFERRED_LENGTH,
            &mut count,
            &mut all,
            null_mut(),
        )
    };
    let buffer = Buffer(buffer);
    if told != NERR_Success || buffer.0.is_null() {
        return None;
    }
    // SAFETY: Windows made as many of these as it says.
    let found =
        unsafe { std::slice::from_raw_parts(buffer.0.cast::<USER_INFO_20>(), count as usize) };
    let of = |account: &USER_INFO_20| (account.usri20_user_id, account.usri20_flags);
    Some(found.iter().map(of).collect())
}

/// Whether an account is itself among the administrators of this PC. Not if it is so
/// only by a group that is among them, or if it cannot be told.
///
/// # Safety
///
/// `sid` must be a valid SID.
pub(super) unsafe fn is_administrator(sid: PSID) -> bool {
    let Some(group) = Sid::parse(ADMINISTRATORS).and_then(|group| name_of(&group).ok()) else {
        return false;
    };
    let mut buffer = null_mut();
    let (mut count, mut all) = (0, 0);
    // SAFETY: the name ends in a zero, and the rest is as in `accounts`.
    let told = unsafe {
        NetLocalGroupGetMembers(
            null(),
            group.as_ptr(),
            0,
            &mut buffer,
            MAX_PREFERRED_LENGTH,
            &mut count,
            &mut all,
            null_mut(),
        )
    };
    let buffer = Buffer(buffer);
    if told != NERR_Success || buffer.0.is_null() {
        return false;
    }
    // SAFETY: Windows made as many of these as it says, each with a SID, and the
    // caller promises the other.
    unsafe {
        std::slice::from_raw_parts(buffer.0.cast::<LOCALGROUP_MEMBERS_INFO_0>(), count as usize)
            .iter()
            .any(|member| EqualSid(member.lgrmi0_sid, sid) != 0)
    }
}

/// The name of a group of this PC, with the zero at its end.
fn name_of(sid: &Sid) -> io::Result<Vec<u16>> {
    // The longest name is 256 long.
    let (mut name, mut domain) = ([0u16; 257], [0u16; 257]);
    let (mut length, mut domain_length) = (name.len() as u32, domain.len() as u32);
    let mut kind = 0;
    // SAFETY: the SID is valid, and the buffers have the lengths given.
    crate::install::private::check(unsafe {
        LookupAccountSidW(
            null(),
            sid.0,
            name.as_mut_ptr(),
            &mut length,
            domain.as_mut_ptr(),
            &mut domain_length,
            &mut kind,
        )
    })?;
    Ok(name[..=length as usize].to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_account_that_can_sign_in_and_is_not_the_users_counts() {
        const NORMAL: u32 = 0x200;
        assert!(is_another(1002, NORMAL, 1001));
        assert!(!is_another(1001, NORMAL, 1001));
        // As Windows has the guest and the administrator it brings along.
        assert!(!is_another(501, NORMAL | UF_ACCOUNTDISABLE, 1001));
        assert!(is_another(500, NORMAL, 1001));
    }

    #[test]
    fn how_a_pc_is_joined_that_is_not_known_cannot_be_told() {
        use windows_sys::Win32::NetworkManagement::NetManagement::DSREG_UNKNOWN_JOIN;

        assert_eq!(by_join(DSREG_DEVICE_JOIN), Some(true));
        assert_eq!(by_join(DSREG_WORKPLACE_JOIN), Some(false));
        assert_eq!(by_join(DSREG_UNKNOWN_JOIN), None);
    }

    #[test]
    fn this_pc_tells_its_accounts_and_its_administrators() {
        let found = accounts().unwrap();
        // The two that every Windows has.
        for id in [500, 501] {
            assert!(found.iter().any(|(known, _)| *known == id), "{found:?}");
        }
        assert!(is_of_a_company().is_some());
        others_sign_in();
        let nobody = Sid::parse("S-1-5-21-1-2-3-1001").unwrap();
        // SAFETY: the SID is valid.
        assert!(!unsafe { is_administrator(nobody.0) });
        assert!(name_of(&Sid::parse(ADMINISTRATORS).unwrap()).unwrap().len() > 1);
    }
}
