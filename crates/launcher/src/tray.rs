//! The icon in the notification area while the launcher is there without a window, and
//! the hidden window behind it, which hears the mouse on the icon.
//!
//! Its procedure runs on the thread of the screen, between GPUI's own messages, so it
//! only passes on what happened and never calls into GPUI.

use std::{cell::Cell, io, ptr::null, ptr::null_mut};

use tokio::sync::mpsc::UnboundedSender;
use windows_sys::Win32::{
    Foundation::{ERROR_CLASS_ALREADY_EXISTS, GetLastError, HWND, LPARAM, LRESULT, POINT, WPARAM},
    System::LibraryLoader::GetModuleHandleW,
    UI::{
        Shell::{
            NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_SHOWTIP, NIF_TIP, NIIF_INFO, NIM_ADD, NIM_DELETE,
            NIM_MODIFY, NIM_SETVERSION, NIN_SELECT, NOTIFYICON_VERSION_4, NOTIFYICONDATAW,
            Shell_NotifyIconW,
        },
        WindowsAndMessaging::{
            AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu,
            DestroyWindow, GWLP_USERDATA, GetCursorPos, GetWindowLongPtrW, HICON, IDI_APPLICATION,
            LoadIconW, MF_STRING, PostMessageW, RegisterClassW, RegisterWindowMessageW,
            SetForegroundWindow, SetWindowLongPtrW, TPM_BOTTOMALIGN, TPM_NONOTIFY, TPM_RETURNCMD,
            TPM_RIGHTBUTTON, TrackPopupMenu, WM_APP, WM_CONTEXTMENU, WM_LBUTTONDBLCLK, WM_NULL,
            WM_SETTINGCHANGE, WNDCLASSW, WS_POPUP,
        },
    },
};

use crate::{app::Desktop, paths::APP_NAME, win::wide};

/// What the friend asked of the icon.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayEvent {
    Open,
    Quit,
    /// Windows' own settings changed, such as whether windows may animate.
    SettingsChanged,
    /// The icon is gone, and there is no other way back.
    Lost,
}

/// The message the icon sends about itself.
const ICON_MESSAGE: u32 = WM_APP + 1;
/// What `lParam` says for the keyboard's Enter or Space on the icon.
const NIN_KEYSELECT: u32 = NIN_SELECT + 1;
const ICON_ID: u32 = 1;
/// The number of the icon in the exe, as Windows' own build tools give it.
const OWN_ICON: usize = 1;
const OPEN: usize = 1;
const QUIT: usize = 2;
const CLASS: &str = "oli-launcher-tray";

type Add = fn(HWND) -> io::Result<()>;

struct State {
    events: UnboundedSender<TrayEvent>,
    /// Puts the icon into the notification area. Tests replace it.
    add: Cell<Add>,
    /// The icon is wanted there.
    wanted: Cell<bool>,
    /// Sent when Explorer starts again, which forgets all icons.
    taskbar_created: u32,
}

pub struct Tray {
    window: HWND,
    state: Box<State>,
}

/// Puts `text` into a field of fixed length, cut to fit with its closing zero.
fn fill(field: &mut [u16], text: &str) {
    let text = wide(text);
    let length = text.len().min(field.len());
    field[..length].copy_from_slice(&text[..length]);
    if let Some(last) = field.last_mut() {
        *last = 0;
    }
}

fn data(window: HWND) -> NOTIFYICONDATAW {
    // SAFETY: all of it may be zero.
    let mut data: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
    data.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
    data.hWnd = window;
    data.uID = ICON_ID;
    data
}

/// The icon of the exe. Windows keeps it, so it is not destroyed.
fn icon() -> HICON {
    // SAFETY: a number in place of a name is what Windows takes for one in the exe.
    unsafe {
        let own = LoadIconW(GetModuleHandleW(null()), OWN_ICON as *const u16);
        match own.is_null() {
            true => LoadIconW(null_mut(), IDI_APPLICATION),
            false => own,
        }
    }
}

fn add_icon(window: HWND) -> io::Result<()> {
    let mut data = data(window);
    data.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP;
    data.uCallbackMessage = ICON_MESSAGE;
    data.hIcon = icon();
    fill(&mut data.szTip, APP_NAME);
    // SAFETY: the data is whole and outlives the calls.
    unsafe {
        if Shell_NotifyIconW(NIM_ADD, &data) == 0 {
            return Err(io::Error::other("the notification area took no icon"));
        }
        data.Anonymous.uVersion = NOTIFYICON_VERSION_4;
        Shell_NotifyIconW(NIM_SETVERSION, &data);
    }
    Ok(())
}

/// What a line of the menu means.
fn chosen(command: usize) -> Option<TrayEvent> {
    match command {
        OPEN => Some(TrayEvent::Open),
        QUIT => Some(TrayEvent::Quit),
        _ => None,
    }
}

/// Shows the menu at the pointer and waits for a choice.
fn menu(window: HWND) -> Option<TrayEvent> {
    let (open, quit) = (wide("열기"), wide("끝내기"));
    // SAFETY: the window is open, and the strings outlive the calls. The menu is
    // destroyed here.
    let command = unsafe {
        let menu = CreatePopupMenu();
        if menu.is_null() {
            return None;
        }
        AppendMenuW(menu, MF_STRING, OPEN, open.as_ptr());
        AppendMenuW(menu, MF_STRING, QUIT, quit.as_ptr());
        let mut at = POINT { x: 0, y: 0 };
        GetCursorPos(&mut at);
        // Without it the menu stays when the user clicks elsewhere.
        SetForegroundWindow(window);
        let flags = TPM_RETURNCMD | TPM_NONOTIFY | TPM_BOTTOMALIGN | TPM_RIGHTBUTTON;
        let command = TrackPopupMenu(menu, flags, at.x, at.y, 0, window, null());
        PostMessageW(window, WM_NULL, 0, 0);
        DestroyMenu(menu);
        command
    };
    chosen(command as usize)
}

unsafe extern "system" fn procedure(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // SAFETY: the pointer is zero or that of the `State` of the `Tray`, which clears it
    // before the state goes away.
    let state = unsafe { (GetWindowLongPtrW(window, GWLP_USERDATA) as *const State).as_ref() };
    let Some(state) = state else {
        // SAFETY: the message is passed on as it came.
        return unsafe { DefWindowProcW(window, message, wparam, lparam) };
    };
    if message == ICON_MESSAGE {
        let event = match lparam as u32 & 0xffff {
            WM_CONTEXTMENU => menu(window),
            NIN_SELECT | NIN_KEYSELECT | WM_LBUTTONDBLCLK => Some(TrayEvent::Open),
            _ => None,
        };
        if let Some(event) = event {
            let _ = state.events.send(event);
        }
        return 0;
    }
    if message == WM_SETTINGCHANGE {
        let _ = state.events.send(TrayEvent::SettingsChanged);
        return 0;
    }
    if message == state.taskbar_created && state.wanted.get() {
        if (state.add.get())(window).is_err() {
            state.wanted.set(false);
            let _ = state.events.send(TrayEvent::Lost);
        }
        return 0;
    }
    // SAFETY: the message is passed on as it came.
    unsafe { DefWindowProcW(window, message, wparam, lparam) }
}

impl Tray {
    /// The hidden window, without an icon yet.
    pub fn new(events: UnboundedSender<TrayEvent>) -> io::Result<Tray> {
        let (class, title) = (wide(CLASS), wide(APP_NAME));
        let restarted = wide("TaskbarCreated");
        // SAFETY: the strings end in a zero and outlive the calls, and the class outlives
        // its windows.
        let (window, taskbar_created) = unsafe {
            let instance = GetModuleHandleW(null());
            let mut described: WNDCLASSW = std::mem::zeroed();
            described.lpfnWndProc = Some(procedure);
            described.hInstance = instance;
            described.lpszClassName = class.as_ptr();
            if RegisterClassW(&described) == 0 && GetLastError() != ERROR_CLASS_ALREADY_EXISTS {
                return Err(io::Error::last_os_error());
            }
            let window = CreateWindowExW(
                0,
                class.as_ptr(),
                title.as_ptr(),
                WS_POPUP,
                0,
                0,
                0,
                0,
                null_mut(),
                null_mut(),
                instance,
                null(),
            );
            (window, RegisterWindowMessageW(restarted.as_ptr()))
        };
        if window.is_null() {
            return Err(io::Error::last_os_error());
        }
        let state = Box::new(State {
            events,
            add: Cell::new(add_icon),
            wanted: Cell::new(false),
            taskbar_created,
        });
        // SAFETY: the state stays where it is until `drop` takes it back.
        unsafe {
            SetWindowLongPtrW(window, GWLP_USERDATA, &raw const *state as isize);
        }
        Ok(Tray { window, state })
    }
}

impl Desktop for Tray {
    fn stay(&self) -> bool {
        let there = self.state.wanted.get() || (self.state.add.get())(self.window).is_ok();
        self.state.wanted.set(there);
        there
    }

    fn leave(&self) {
        if self.state.wanted.replace(false) {
            // SAFETY: the data names the icon and outlives the call.
            unsafe {
                Shell_NotifyIconW(NIM_DELETE, &data(self.window));
            }
        }
    }

    fn notify(&self, text: &str) {
        let mut data = data(self.window);
        data.uFlags = NIF_INFO;
        data.dwInfoFlags = NIIF_INFO;
        fill(&mut data.szInfoTitle, APP_NAME);
        fill(&mut data.szInfo, text);
        // SAFETY: the data is whole and outlives the call.
        unsafe {
            Shell_NotifyIconW(NIM_MODIFY, &data);
        }
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        // Else the icon stays until the pointer passes over it.
        self.leave();
        // SAFETY: the window is ours and open. The procedure sees no state from here on.
        unsafe {
            SetWindowLongPtrW(self.window, GWLP_USERDATA, 0);
            DestroyWindow(self.window);
        }
    }
}

#[cfg(test)]
mod tests {
    use tokio::sync::mpsc::unbounded_channel;
    use windows_sys::Win32::UI::WindowsAndMessaging::SendMessageW;

    use super::*;

    fn send(tray: &Tray, message: u32, lparam: u32) {
        // SAFETY: the window is the tray's own and open.
        unsafe { SendMessageW(tray.window, message, 0, lparam as isize) };
    }

    // No icon: a test must not put one in the user's notification area.
    fn refuses(_: HWND) -> io::Result<()> {
        Err(io::Error::other("no"))
    }

    #[test]
    fn a_click_on_the_icon_and_the_menu_say_what_was_meant() {
        let (events, mut heard) = unbounded_channel();
        let tray = Tray::new(events).unwrap();
        for said in [NIN_SELECT, NIN_KEYSELECT, WM_LBUTTONDBLCLK] {
            send(&tray, ICON_MESSAGE, said);
            assert_eq!(heard.try_recv(), Ok(TrayEvent::Open), "{said}");
        }
        assert_eq!(chosen(OPEN), Some(TrayEvent::Open));
        assert_eq!(chosen(QUIT), Some(TrayEvent::Quit));
        assert_eq!(chosen(0), None, "the menu was dismissed");
        send(&tray, WM_SETTINGCHANGE, 0);
        assert_eq!(heard.try_recv(), Ok(TrayEvent::SettingsChanged));
    }

    #[test]
    fn where_no_icon_is_taken_the_launcher_does_not_stay() {
        let (events, _heard) = unbounded_channel();
        let tray = Tray::new(events).unwrap();
        tray.state.add.set(refuses);
        assert!(!tray.stay());
        // Explorer starts again: nothing is wanted there.
        send(&tray, tray.state.taskbar_created, 0);
        assert!(!tray.state.wanted.get());
    }

    #[test]
    fn an_icon_that_cannot_be_put_back_is_told() {
        let (events, mut heard) = unbounded_channel();
        let tray = Tray::new(events).unwrap();
        tray.state.add.set(|_| Ok(()));
        assert!(tray.stay());
        send(&tray, tray.state.taskbar_created, 0);
        assert!(heard.try_recv().is_err(), "it is there again");
        tray.state.add.set(refuses);
        send(&tray, tray.state.taskbar_created, 0);
        assert_eq!(heard.try_recv(), Ok(TrayEvent::Lost));
        assert!(!tray.state.wanted.get());
    }
}
