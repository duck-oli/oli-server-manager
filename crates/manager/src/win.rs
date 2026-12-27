//! Small things asked of Windows that GPUI has no call for.

use std::time::{SystemTime, UNIX_EPOCH};

use windows_sys::Win32::{
    Foundation::{FALSE, FILETIME, HWND, LPARAM, SYSTEMTIME, TRUE},
    System::{
        SystemInformation::{
            GetPhysicallyInstalledSystemMemory, GlobalMemoryStatusEx, MEMORYSTATUSEX,
        },
        Threading::GetCurrentThreadId,
        Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime},
    },
    UI::WindowsAndMessaging::{
        EnumThreadWindows, IsWindowVisible, IsZoomed, MB_ICONWARNING, MB_OK, MessageBoxW,
        SPI_GETCLIENTAREAANIMATION, SW_RESTORE, ShowWindow, SystemParametersInfoW,
    },
};
use windows_sys::core::BOOL;

/// `text` as Windows wants it, with its closing zero.
pub(crate) fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

/// Brings the maximized window of this thread back to its size. GPUI 0.3.0
/// can only maximize.
pub fn restore_window() {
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

/// Whether the user has animations in windows on, which they are unless
/// turned off.
pub fn animations_enabled() -> bool {
    let mut on: BOOL = TRUE;
    // SAFETY: `on` outlives the call, which writes a BOOL to it.
    let answered =
        unsafe { SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, (&raw mut on).cast(), 0) };
    answered == 0 || on != 0
}

/// The memory of this PC in MB: what is built in, which is what the user
/// bought, else what Windows can use. 0 if Windows says neither.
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

/// Month, day, hour and minute of `time` where this PC is.
pub fn local_time(time: SystemTime) -> Option<(u16, u16, u16, u16)> {
    // Windows counts 100 ns from 1601.
    const UNIX_AT: u64 = 116_444_736_000_000_000;
    let since = time.duration_since(UNIX_EPOCH).ok()?;
    let ticks = UNIX_AT + u64::try_from(since.as_nanos() / 100).ok()?;
    let file = FILETIME {
        dwLowDateTime: ticks as u32,
        dwHighDateTime: (ticks >> 32) as u32,
    };
    let empty = SYSTEMTIME {
        wYear: 0,
        wMonth: 0,
        wDayOfWeek: 0,
        wDay: 0,
        wHour: 0,
        wMinute: 0,
        wSecond: 0,
        wMilliseconds: 0,
    };
    let (mut utc, mut local) = (empty, empty);
    // SAFETY: all of them outlive the calls; no time zone means this PC's.
    let converted = unsafe {
        FileTimeToSystemTime(&file, &mut utc) != 0
            && SystemTimeToTzSpecificLocalTime(std::ptr::null(), &utc, &mut local) != 0
    };
    converted.then_some((local.wMonth, local.wDay, local.wHour, local.wMinute))
}

/// Says something before there is a window to say it in.
pub fn message_box(title: &str, text: &str) {
    let (title, text) = (wide(title), wide(text));
    // SAFETY: both strings end in a zero and outlive the call.
    unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            text.as_ptr(),
            title.as_ptr(),
            MB_OK | MB_ICONWARNING,
        );
    }
}
