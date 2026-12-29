//! What is kept of the account from one start to the next: the refresh token and
//! who it is. Windows encrypts it for this user, and it lies in the folder that no
//! other account of the PC gets into.

use std::ffi::c_void;
use std::path::Path;
use std::ptr::{null, null_mut};

use mcsm_core::store::{read_up_to, write_atomic};
use serde::{Deserialize, Serialize};
use windows_sys::Win32::Foundation::LocalFree;
use windows_sys::Win32::Security::Cryptography::{
    CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
};
use zeroize::{Zeroize as _, Zeroizing};

use super::{MAX_TOKEN, Out, Player, Token};

/// The longest the file can be: a token, the player, and what Windows adds.
const MAX_FILE: u64 = 4 * MAX_TOKEN as u64;
/// The shape of the file.
const SHAPE: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Kept {
    pub refresh: Token,
    pub player: Player,
}

/// The file before it is encrypted.
#[derive(Serialize)]
struct Written<'a> {
    version: u32,
    refresh: &'a str,
    name: &'a str,
    id: String,
}

#[derive(Deserialize)]
struct Read {
    version: u32,
    refresh: Token,
    name: String,
    id: String,
}

/// `None` for what this user of Windows did not keep, or what was changed since:
/// then nobody is signed in.
pub(super) fn read(file: &Path) -> Option<Kept> {
    let plain = unprotect(&read_up_to(file, MAX_FILE).ok()?)?;
    let read: Read = serde_json::from_slice(&plain).ok()?;
    let player = Player::new(read.name, &read.id)?;
    (read.version == SHAPE).then_some(Kept {
        refresh: read.refresh,
        player,
    })
}

/// Does not wait on anything that could be given up half way: once a token has come,
/// it is written.
pub(super) fn write(file: &Path, kept: &Kept) -> Result<(), Out> {
    let refresh = kept.refresh.expose();
    // Large enough from the start, as what a buffer leaves when it grows is not wiped.
    let mut plain = Zeroizing::new(Vec::with_capacity(refresh.len() + 1024));
    let written = Written {
        version: SHAPE,
        refresh,
        name: &kept.player.name,
        id: kept.player.id.to_string(),
    };
    serde_json::to_writer(&mut *plain, &written).map_err(|_| Out::Broken)?;
    let closed = protect(&plain).ok_or(Out::Broken)?;
    write_atomic(file, &closed).map_err(|_| {
        // Not the error, which names the path.
        tracing::warn!("the account cannot be kept");
        Out::Broken
    })
}

fn protect(plain: &[u8]) -> Option<Vec<u8>> {
    let given = blob(plain)?;
    let mut made = CRYPT_INTEGER_BLOB::default();
    // SAFETY: `given` lives on and is only read, and what is made is freed by `taken`.
    unsafe {
        let done = CryptProtectData(
            &given,
            null(),
            null(),
            null(),
            null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut made,
        );
        (done != 0).then(|| taken(made).to_vec())
    }
}

fn unprotect(closed: &[u8]) -> Option<Zeroizing<Vec<u8>>> {
    let given = blob(closed)?;
    let mut made = CRYPT_INTEGER_BLOB::default();
    // SAFETY: as in `protect`.
    unsafe {
        let done = CryptUnprotectData(
            &given,
            null_mut(),
            null(),
            null(),
            null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut made,
        );
        (done != 0).then(|| taken(made))
    }
}

fn blob(bytes: &[u8]) -> Option<CRYPT_INTEGER_BLOB> {
    Some(CRYPT_INTEGER_BLOB {
        cbData: bytes.len().try_into().ok()?,
        pbData: bytes.as_ptr().cast_mut(),
    })
}

/// Copies what Windows made, and wipes and frees it.
///
/// # Safety
/// It must be what one of the two calls has made, and is not used again.
unsafe fn taken(made: CRYPT_INTEGER_BLOB) -> Zeroizing<Vec<u8>> {
    if made.pbData.is_null() {
        return Zeroizing::default();
    }
    // SAFETY: Windows made this many bytes there, which are nobody else's.
    unsafe {
        let bytes = std::slice::from_raw_parts_mut(made.pbData, made.cbData as usize);
        let copy = Zeroizing::new(bytes.to_vec());
        bytes.zeroize();
        LocalFree(made.pbData.cast::<c_void>());
        copy
    }
}
