//! What is kept of the account from one start to the next: the refresh token and
//! who it is. Windows encrypts it for this user, and it lies in a folder of its own
//! that no other account of the PC gets into.

use std::ffi::c_void;
use std::fs;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};

use mcsm_core::rights::{keep_closed, make_private};
use mcsm_core::store::{read_up_to, write_atomic};
use serde::{Deserialize, Serialize};
use windows_sys::Win32::Foundation::LocalFree;
use windows_sys::Win32::Security::Cryptography::{
    CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
};
use zeroize::{Zeroize as _, Zeroizing};

use super::{MAX_TOKEN, Out, Player, Token};

/// The name of the folder, and of the file in it.
const NAME: &str = "account";
/// What the names of the files begin with that a write makes first.
const UNFINISHED: &str = ".tmp";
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

/// The folder of the account.
pub(super) struct Place(PathBuf);

impl Place {
    pub fn new(state: &Path) -> Place {
        Place(state.join(NAME))
    }

    /// `None` for what this user of Windows did not keep, or what was changed since:
    /// then nobody is signed in. Clears away what a write left that was broken off.
    pub fn read(&self) -> Option<Kept> {
        self.make().ok()?;
        if self.sweep().is_err() {
            tracing::warn!("what is left of the account cannot be cleared away");
        }
        let plain = unprotect(&read_up_to(&self.file(), MAX_FILE).ok()?)?;
        let read: Read = serde_json::from_slice(&plain).ok()?;
        let player = Player::new(read.name, &read.id)?;
        (read.version == SHAPE).then_some(Kept {
            refresh: read.refresh,
            player,
        })
    }

    /// Does not wait on anything that could be given up half way: once a token has
    /// come, it is written.
    pub fn write(&self, kept: &Kept) -> Result<(), Out> {
        self.make()
            .and_then(|()| write_atomic(&self.file(), &closed(kept)?).map_err(|_| Out::Broken))
            // Not the error, which names the path.
            .inspect_err(|_| tracing::warn!("the account cannot be kept"))
    }

    /// Removes the account. It fails only while the file stays, as then the account
    /// is signed in: what else cannot be tidied stands in nobody's way.
    pub fn clear(&self) -> Result<(), Out> {
        // Closed to others before anything in it is touched, where that can be done. A
        // folder that is a link is another's, and nothing is removed through it.
        let is_own = || fs::symlink_metadata(&self.0).is_ok_and(|found| found.is_dir());
        if self.make().is_err() && !is_own() {
            tracing::warn!("the account cannot be removed");
            return Err(Out::Broken);
        }
        let removed = gone(fs::remove_file(self.file()));
        // The next start tries what is left once more.
        if self.sweep().is_err() {
            tracing::warn!("what is left of the account cannot be cleared away");
        }
        removed
            .map_err(|_| Out::Broken)
            .inspect_err(|_| tracing::warn!("the account cannot be removed"))
    }

    fn file(&self) -> PathBuf {
        self.0.join(NAME)
    }

    /// Makes the folder, before anything in it is touched. What is there already is
    /// closed to other accounts, the folder first and then the file; a link, or a file
    /// that has a second name, is refused.
    fn make(&self) -> Result<(), Out> {
        match make_private(&self.0) {
            Ok(()) | Err(mcsm_core::Error::Exists { .. }) => {}
            Err(_) => return Err(Out::Broken),
        }
        keep_closed(&self.0).map_err(|_| Out::Broken)?;
        if !self.0.is_dir() {
            return Err(Out::Broken);
        }
        keep_closed(&self.file()).map_err(|_| Out::Broken)
    }

    /// Removes what writes that broke off have left, each as far as it can be.
    fn sweep(&self) -> io::Result<()> {
        let mut swept = Ok(());
        for entry in fs::read_dir(&self.0)? {
            let entry = entry?;
            if entry.file_name().to_string_lossy().starts_with(UNFINISHED) {
                swept = swept.and(gone(fs::remove_file(entry.path())));
            }
        }
        swept
    }
}

/// What was not there is gone too.
fn gone(removed: io::Result<()>) -> io::Result<()> {
    match removed {
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        done => done,
    }
}

/// The file as it is written.
fn closed(kept: &Kept) -> Result<Vec<u8>, Out> {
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
    protect(&plain).ok_or(Out::Broken)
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
