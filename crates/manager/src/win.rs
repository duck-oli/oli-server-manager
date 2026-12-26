//! Small things asked of Windows that GPUI has no call for.

use windows_sys::Win32::{
    Foundation::{FALSE, HWND, LPARAM, TRUE},
    System::Threading::GetCurrentThreadId,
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
