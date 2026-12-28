//! What both apps ask of Windows about their screen and before they have one.

use windows_sys::Win32::UI::WindowsAndMessaging::{
    MB_ICONWARNING, MB_OK, MessageBoxW, SPI_GETCLIENTAREAANIMATION, SystemParametersInfoW,
};
use windows_sys::core::BOOL;

/// Whether the user has animations in windows on, which they are unless
/// turned off.
pub fn animations_enabled() -> bool {
    let mut on: BOOL = 1;
    // SAFETY: `on` outlives the call, which writes a BOOL to it.
    let answered =
        unsafe { SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, (&raw mut on).cast(), 0) };
    answered == 0 || on != 0
}

/// Says something before there is a window to say it in.
pub fn message_box(title: &str, text: &str) {
    let wide = |text: &str| -> Vec<u16> { text.encode_utf16().chain([0]).collect() };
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
