//! What the trials with the real services share.

use std::os::windows::ffi::OsStrExt as _;
use std::path::Path;
use std::{ffi::OsStr, fs, io, ptr};

use url::Url;
use windows_sys::Win32::System::Com::{
    COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize,
};
use windows_sys::Win32::UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL};

pub fn yes(is: bool) -> &'static str {
    if is { "yes" } else { "no" }
}

pub fn remove(folder: &Path) -> io::Result<()> {
    match fs::remove_dir_all(folder) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

/// Hands the address to the user's browser.
pub fn browse(url: &Url) -> bool {
    let wide = |text: &str| -> Vec<u16> { OsStr::new(text).encode_wide().chain([0]).collect() };
    let (verb, address) = (wide("open"), wide(url.as_str()));
    // SAFETY: both strings end in a zero and outlive the call, and a start of COM that
    // worked is ended once, on the same thread.
    unsafe {
        let com = CoInitializeEx(
            ptr::null(),
            (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32,
        );
        let opened = ShellExecuteW(
            ptr::null_mut(),
            verb.as_ptr(),
            address.as_ptr(),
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
