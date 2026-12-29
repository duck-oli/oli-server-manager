//! Small things asked of Windows that GPUI has no call for.

use windows_sys::{
    Win32::{
        Foundation::{FALSE, HWND, LPARAM, TRUE},
        Globalization::{GetUserDefaultUILanguage, LCIDToLocaleName},
        System::{
            SystemInformation::{
                GetPhysicallyInstalledSystemMemory, GlobalMemoryStatusEx, MEMORYSTATUSEX,
            },
            Threading::GetCurrentThreadId,
        },
        UI::WindowsAndMessaging::{
            EnumThreadWindows, IsWindowVisible, IsZoomed, SW_RESTORE, ShowWindow,
        },
    },
    core::BOOL,
};

/// `text` as Windows wants it, with its closing zero.
pub(crate) fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

/// Brings the maximized window of this thread back to its size. GPUI 0.3.0 can only
/// maximize.
pub(crate) fn restore_window() {
    unsafe extern "system" fn restore(window: HWND, _: LPARAM) -> BOOL {
        // SAFETY: Windows passes a window of this thread.
        unsafe {
            if IsWindowVisible(window) != 0 && IsZoomed(window) != 0 {
                ShowWindow(window, SW_RESTORE);
                return FALSE;
            }
        }
        TRUE
    }
    // SAFETY: the function lives as long as the program.
    unsafe {
        EnumThreadWindows(GetCurrentThreadId(), Some(restore), 0);
    }
}

/// The language Windows shows itself in, such as `ko-KR`.
pub fn language() -> Option<String> {
    let mut name = [0u16; 85];
    // SAFETY: the call takes nothing.
    let of = u32::from(unsafe { GetUserDefaultUILanguage() });
    // SAFETY: `name` outlives the call, which is told how long it is.
    let long = unsafe { LCIDToLocaleName(of, name.as_mut_ptr(), name.len() as i32, 0) };
    // Its closing zero is counted.
    let long = usize::try_from(long).ok()?.checked_sub(1)?;
    String::from_utf16(&name[..long]).ok()
}

/// The memory of this PC in MB: what is built in, else what Windows can use. 0 if
/// Windows says neither.
pub fn memory_mb() -> u32 {
    let mut kilobytes = 0u64;
    // SAFETY: `kilobytes` outlives the call, which writes one u64 to it.
    if unsafe { GetPhysicallyInstalledSystemMemory(&mut kilobytes) } != 0 {
        return u32::try_from(kilobytes / 1024).unwrap_or(u32::MAX);
    }
    let mut status = MEMORYSTATUSEX {
        dwLength: size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    // SAFETY: `status` says its own size and outlives the call.
    if unsafe { GlobalMemoryStatusEx(&mut status) } == 0 {
        return 0;
    }
    u32::try_from(status.ullTotalPhys / (1024 * 1024)).unwrap_or(u32::MAX)
}
