//! The icon in the notification area, with its menu and notices, and the hidden
//! window behind it. That window also hears when Windows shuts down or the user
//! signs out, and holds it up while servers are saving.
//!
//! Its procedure runs on the thread of the screen, between GPUI's own messages,
//! so it only passes on what happened and never calls into GPUI.

use std::{cell::Cell, io, mem::size_of, ptr::null, ptr::null_mut, rc::Rc};

use mcsm_core::APP_NAME;
use mcsm_ui::tokens::color;
use tokio::sync::mpsc::UnboundedSender;
use windows_sys::Win32::{
    Foundation::{ERROR_CLASS_ALREADY_EXISTS, GetLastError, HWND, LPARAM, LRESULT, POINT, WPARAM},
    System::{
        LibraryLoader::GetModuleHandleW,
        Shutdown::{ShutdownBlockReasonCreate, ShutdownBlockReasonDestroy},
    },
    UI::{
        Shell::{
            NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_SHOWTIP, NIF_TIP, NIIF_INFO, NIM_ADD, NIM_DELETE,
            NIM_MODIFY, NIM_SETVERSION, NIN_SELECT, NOTIFYICON_VERSION_4, NOTIFYICONDATAW,
            Shell_NotifyIconW,
        },
        WindowsAndMessaging::{
            AppendMenuW, CreateIcon, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyIcon,
            DestroyMenu, DestroyWindow, GWLP_USERDATA, GetCursorPos, GetWindowLongPtrW, HICON,
            MF_STRING, PostMessageW, RegisterClassW, RegisterWindowMessageW, SW_HIDE, SW_SHOWNA,
            SetForegroundWindow, SetWindowLongPtrW, ShowWindow, TPM_BOTTOMALIGN, TPM_NONOTIFY,
            TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenu, WM_APP, WM_CONTEXTMENU, WM_ENDSESSION,
            WM_LBUTTONDBLCLK, WM_NULL, WM_QUERYENDSESSION, WM_SETTINGCHANGE, WNDCLASSW, WS_POPUP,
        },
    },
};

use crate::{session::SessionStop, win::wide};

/// What happened at the icon or to the session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayEvent {
    Open,
    Quit,
    /// Windows shuts down or the user signs out, and was held up.
    SessionEnding,
    /// It was called off.
    SessionCancelled,
    /// Windows' own settings changed, such as whether windows may animate.
    SettingsChanged,
}

/// The message the icon sends about itself.
const ICON_MESSAGE: u32 = WM_APP + 1;
/// What `lParam` says for the keyboard's Enter or Space on the icon.
const NIN_KEYSELECT: u32 = NIN_SELECT + 1;
const ICON_ID: u32 = 1;
const OPEN: usize = 1;
const QUIT: usize = 2;
const CLASS: &str = "mcsm-tray";
/// Far outside any screen, for the moment the window has to be a visible one.
const AWAY: i32 = -32000;

struct State {
    events: UnboundedSender<TrayEvent>,
    /// How many servers run.
    live: Cell<usize>,
    /// The one stop of all servers for the end of the session.
    session: Rc<SessionStop>,
    /// Puts the icon into the notification area. Tests replace it.
    add: Cell<fn(HWND, HICON) -> io::Result<()>>,
    icon: Cell<HICON>,
    /// Whether the notification area has the icon.
    shown: Cell<bool>,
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

/// A rounded square in the accent color with two bars, as a server is drawn.
fn draw_icon() -> Vec<u8> {
    const SIDE: i32 = 32;
    const CORNER: i32 = 7;
    let pixel = |rgba: gpui_kit::Rgba| {
        let byte = |part: f32| (part * 255.).round() as u8;
        [byte(rgba.b), byte(rgba.g), byte(rgba.r), byte(rgba.a)]
    };
    let (ground, mark) = (pixel(color::ACCENT), pixel(color::ON_ACCENT));
    let mut pixels = Vec::with_capacity((SIDE * SIDE * 4) as usize);
    for y in 0..SIDE {
        for x in 0..SIDE {
            let dx = (CORNER - x).max(x - (SIDE - 1 - CORNER)).max(0);
            let dy = (CORNER - y).max(y - (SIDE - 1 - CORNER)).max(0);
            let outside = dx * dx + dy * dy > CORNER * CORNER;
            let bar = (7..25).contains(&x) && ((8..14).contains(&y) || (18..24).contains(&y));
            let lamp = (10..13).contains(&x) && ((10..12).contains(&y) || (20..22).contains(&y));
            pixels.extend_from_slice(&if outside {
                [0; 4]
            } else if bar && !lamp {
                mark
            } else {
                ground
            });
        }
    }
    pixels
}

fn make_icon() -> io::Result<HICON> {
    let pixels = draw_icon();
    // Every bit of the mask is clear: the alpha of the pixels says it all.
    let mask = [0u8; 4 * 32];
    // SAFETY: the two buffers hold what a 32 by 32 icon of 32 bits takes, and
    // outlive the call.
    let icon = unsafe {
        CreateIcon(
            GetModuleHandleW(null()),
            32,
            32,
            1,
            32,
            mask.as_ptr(),
            pixels.as_ptr(),
        )
    };
    if icon.is_null() {
        Err(io::Error::last_os_error())
    } else {
        Ok(icon)
    }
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
    let (open, quit) = (wide("창 열기"), wide("완전히 끝내기"));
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

fn add_icon(window: HWND, icon: HICON) -> io::Result<()> {
    let mut data = data(window);
    data.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP;
    data.uCallbackMessage = ICON_MESSAGE;
    data.hIcon = icon;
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

unsafe extern "system" fn procedure(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // SAFETY: the pointer is zero or that of the `State` of the `Tray`, which
    // clears it before the state goes away.
    let state = unsafe { (GetWindowLongPtrW(window, GWLP_USERDATA) as *const State).as_ref() };
    let Some(state) = state else {
        // SAFETY: the message is passed on as it came.
        return unsafe { DefWindowProcW(window, message, wparam, lparam) };
    };
    let tell = |event| {
        let _ = state.events.send(event);
    };
    match message {
        ICON_MESSAGE => {
            match lparam as u32 & 0xffff {
                WM_CONTEXTMENU => {
                    if let Some(event) = menu(window) {
                        tell(event);
                    }
                }
                NIN_SELECT | NIN_KEYSELECT | WM_LBUTTONDBLCLK => tell(TrayEvent::Open),
                _ => {}
            }
            0
        }
        WM_QUERYENDSESSION => {
            let live = state.live.get();
            if live == 0 {
                return 1;
            }
            let reason = wide(&format!(
                "마인크래프트 서버 {live}개를 저장하고 끄는 중입니다."
            ));
            // SAFETY: the window is open and the reason ends in a zero. Only a
            // window that can be seen holds up the end of a session.
            unsafe {
                ShutdownBlockReasonCreate(window, reason.as_ptr());
                ShowWindow(window, SW_SHOWNA);
            }
            // Now, while there is time and the screen still shows how it goes.
            state.session.begin();
            tell(TrayEvent::SessionEnding);
            0
        }
        WM_ENDSESSION => {
            if wparam != 0 {
                // Windows ends the process when this returns, or once it has
                // waited as long as it does. So the thread of the screen waits
                // here, and nothing is drawn by then. What the servers are
                // waited for began with the question above.
                state.session.wait();
            } else {
                state.session.cancel();
                // SAFETY: the window is open.
                unsafe {
                    ShutdownBlockReasonDestroy(window);
                    ShowWindow(window, SW_HIDE);
                }
                tell(TrayEvent::SessionCancelled);
            }
            0
        }
        WM_SETTINGCHANGE => {
            tell(TrayEvent::SettingsChanged);
            0
        }
        _ => {
            if message == state.taskbar_created && !state.icon.get().is_null() {
                let added = (state.add.get())(window, state.icon.get());
                state.shown.set(added.is_ok());
                return 0;
            }
            // SAFETY: the message is passed on as it came.
            unsafe { DefWindowProcW(window, message, wparam, lparam) }
        }
    }
}

impl Tray {
    /// The hidden window, without an icon yet.
    pub fn new(events: UnboundedSender<TrayEvent>, session: Rc<SessionStop>) -> io::Result<Tray> {
        let (class, title) = (wide(CLASS), wide(APP_NAME));
        let restarted = wide("TaskbarCreated");
        // SAFETY: the strings end in a zero and outlive the calls, and the class
        // outlives its windows.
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
                AWAY,
                AWAY,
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
            live: Cell::new(0),
            session,
            add: Cell::new(add_icon),
            icon: Cell::new(null_mut()),
            shown: Cell::new(false),
            taskbar_created,
        });
        // SAFETY: the state stays where it is until `drop` takes it back.
        unsafe {
            SetWindowLongPtrW(window, GWLP_USERDATA, &raw const *state as isize);
        }
        Ok(Tray { window, state })
    }

    /// Shows the icon.
    pub fn show(&self) -> io::Result<()> {
        let icon = make_icon()?;
        self.state.icon.set(icon);
        let added = (self.state.add.get())(self.window, icon);
        self.state.shown.set(added.is_ok());
        added
    }

    /// Whether the notification area has the icon, which it may refuse at
    /// first and take when Explorer starts again.
    pub fn has_icon(&self) -> bool {
        self.state.shown.get()
    }

    /// A notice beside the icon.
    pub fn notify(&self, text: &str) {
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

    pub fn set_live(&self, servers: usize) {
        self.state.live.set(servers);
    }

    /// Takes the icon away, which would otherwise stay until the pointer
    /// passes over it.
    pub fn remove(&self) {
        self.state.shown.set(false);
        let icon = self.state.icon.replace(null_mut());
        if icon.is_null() {
            return;
        }
        let data = data(self.window);
        // SAFETY: the data names the icon, which is ours to destroy.
        unsafe {
            Shell_NotifyIconW(NIM_DELETE, &data);
            DestroyIcon(icon);
        }
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        self.remove();
        // SAFETY: the window is ours and open. The procedure sees no state from
        // here on.
        unsafe {
            SetWindowLongPtrW(self.window, GWLP_USERDATA, 0);
            ShutdownBlockReasonDestroy(self.window);
            DestroyWindow(self.window);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{rc::Rc, time::Duration};

    use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
    use windows_sys::Win32::{
        System::Shutdown::ShutdownBlockReasonQuery, UI::WindowsAndMessaging::SendMessageW,
    };

    use super::*;
    use crate::demo::{Call, DemoBackend};

    fn hidden() -> (Tray, UnboundedReceiver<TrayEvent>, Rc<DemoBackend>) {
        let (events, heard) = unbounded_channel();
        let backend = Rc::new(DemoBackend::new());
        let session = SessionStop::new(backend.clone(), Duration::from_secs(1));
        // No icon: a test must not put one in the user's notification area.
        let tray = Tray::new(events, Rc::new(session)).unwrap();
        (tray, heard, backend)
    }

    /// How many times all servers were told to stop.
    fn stops(backend: &DemoBackend) -> usize {
        let calls = backend.calls();
        calls.iter().filter(|call| **call == Call::StopAll).count()
    }

    fn send(tray: &Tray, message: u32, wparam: usize, lparam: u32) -> isize {
        // SAFETY: the window is the tray's own and open.
        unsafe { SendMessageW(tray.window, message, wparam, lparam as isize) }
    }

    fn reason(tray: &Tray) -> Option<String> {
        let mut text = [0u16; 200];
        let mut length = text.len() as u32;
        // SAFETY: the buffer holds `length` characters.
        let found =
            unsafe { ShutdownBlockReasonQuery(tray.window, text.as_mut_ptr(), &mut length) };
        let end = text.iter().position(|&c| c == 0).unwrap_or(0);
        (found != 0).then(|| String::from_utf16_lossy(&text[..end]))
    }

    #[test]
    fn a_session_with_servers_running_is_held_up_with_a_reason() {
        let (tray, mut heard, backend) = hidden();
        assert_eq!(send(&tray, WM_QUERYENDSESSION, 0, 0), 1, "nothing runs");
        assert_eq!(reason(&tray), None);
        assert!(heard.try_recv().is_err());

        tray.set_live(2);
        assert_eq!(send(&tray, WM_QUERYENDSESSION, 0, 0), 0);
        assert_eq!(
            reason(&tray).as_deref(),
            Some("마인크래프트 서버 2개를 저장하고 끄는 중입니다.")
        );
        assert_eq!(heard.try_recv(), Ok(TrayEvent::SessionEnding));
        assert_eq!(stops(&backend), 1, "the stop begins with the question");

        send(&tray, WM_ENDSESSION, 0, 0);
        assert_eq!(heard.try_recv(), Ok(TrayEvent::SessionCancelled));
        assert_eq!(reason(&tray), None);

        send(&tray, WM_QUERYENDSESSION, 0, 0);
        send(&tray, WM_ENDSESSION, 1, 0);
        assert_eq!(stops(&backend), 2, "the end waits for the stop that began");
    }

    #[test]
    fn a_click_on_the_icon_and_the_menu_say_what_was_meant() {
        let (tray, mut heard, _) = hidden();
        for said in [NIN_SELECT, NIN_KEYSELECT, WM_LBUTTONDBLCLK] {
            send(&tray, ICON_MESSAGE, 0, said);
            assert_eq!(heard.try_recv(), Ok(TrayEvent::Open), "{said}");
        }
        assert_eq!(chosen(OPEN), Some(TrayEvent::Open));
        assert_eq!(chosen(QUIT), Some(TrayEvent::Quit));
        assert_eq!(chosen(0), None, "the menu was dismissed");
        send(&tray, WM_SETTINGCHANGE, 0, 0);
        assert_eq!(heard.try_recv(), Ok(TrayEvent::SettingsChanged));
    }

    #[test]
    fn an_icon_the_notification_area_refused_is_known_and_made_up_for() {
        fn refuses(_: HWND, _: HICON) -> io::Result<()> {
            Err(io::Error::other("no"))
        }
        fn takes(_: HWND, _: HICON) -> io::Result<()> {
            Ok(())
        }
        let (tray, _, _) = hidden();
        assert!(!tray.has_icon());
        tray.state.add.set(refuses);
        assert!(tray.show().is_err());
        assert!(!tray.has_icon());
        // Explorer starts again.
        tray.state.add.set(takes);
        send(&tray, tray.state.taskbar_created, 0, 0);
        assert!(tray.has_icon());
        tray.state.add.set(refuses);
        send(&tray, tray.state.taskbar_created, 0, 0);
        assert!(!tray.has_icon());
    }

    #[test]
    fn the_icon_is_square_and_opaque_in_the_middle() {
        let pixels = draw_icon();
        assert_eq!(pixels.len(), 32 * 32 * 4);
        assert_eq!(pixels[3], 0, "the corner is clear");
        assert_eq!(pixels[(16 * 32 + 16) * 4 + 3], 255);
    }
}
