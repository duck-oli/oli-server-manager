use std::rc::Rc;

use gpui_kit::{
    AccessibleAction, App, Bounds, InteractiveElement as _, IntoElement, ParentElement as _,
    Pixels, Role, SharedString, Size, StatefulInteractiveElement as _, Styled as _,
    TestSupportExt as _, Window, WindowBounds, WindowControlArea, WindowOptions,
    component::TitleBar, div, prelude::FluentBuilder as _,
};

use crate::{
    icons::{WINDOW_CLOSE, WINDOW_MAXIMIZE, WINDOW_MINIMIZE, WINDOW_RESTORE, svg_icon},
    tokens::{StyledText as _, color, size, text},
};

const GROUP: &str = "window-button";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowButtons {
    All,
    /// For a window of fixed size.
    NoMaximize,
}

/// Options for a window that draws [`title_bar`] itself.
pub fn window_options(bounds: Bounds<Pixels>, min_size: Option<Size<Pixels>>) -> WindowOptions {
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        window_min_size: min_size,
        ..TitleBar::window_options()
    }
}

/// The app's own title bar. It has no background: put it on the color that
/// it should continue.
pub fn title_bar(
    title: SharedString,
    controls: WindowButtons,
    window: &Window,
) -> impl IntoElement + use<> {
    title_bar_in(title, controls, state_of(window))
}

/// What the title bar has to know about its window.
#[doc(hidden)]
#[derive(Clone, Copy, Debug)]
pub struct WindowState {
    pub maximized: bool,
    pub active: bool,
    pub minimizable: bool,
    pub resizable: bool,
}

/// What the app does itself for the two buttons GPUI 0.3.0 has no call for,
/// so that assistive technology can press them too.
pub struct TitleActions {
    /// The same as the close button under the mouse does.
    pub close: Action,
    /// Brings a maximized window back to its size. `None` leaves it to the
    /// mouse.
    pub restore: Option<Action>,
}

pub type Action = Rc<dyn Fn(&mut Window, &mut App)>;

/// [`title_bar`] with [`TitleActions`].
pub fn title_bar_with_actions(
    title: SharedString,
    controls: WindowButtons,
    window: &Window,
    actions: TitleActions,
) -> impl IntoElement + use<> {
    bar(title, controls, state_of(window), Some(actions))
}

fn state_of(window: &Window) -> WindowState {
    WindowState {
        maximized: window.is_maximized(),
        active: window.is_window_active(),
        minimizable: window.is_minimizable(),
        resizable: window.is_resizable(),
    }
}

/// [`title_bar`] for a window in a given state.
///
/// Windows itself moves the window, answers a double click and shows the
/// snap layouts, because every part names its control area. As in other
/// Windows apps, the buttons are not on the way of the Tab key; the keyboard
/// has Alt+F4, Alt+Space and Win+arrow.
///
/// Those areas answer only the mouse, so assistive technology gets actions of
/// its own, unless the window does not allow it; GPUI checks that only for the
/// mouse. GPUI 0.3.0 has no call for two of them, so those buttons offer one
/// only where the app gives its own ([`title_bar_with_actions`]):
///
/// - Restore: `Window::zoom_window` always sends `SW_MAXIMIZE`
///   (`gpui_platform_windows-0.3.0/src/window.rs:971`). Only the mouse area
///   restores (`src/events.rs:1158`).
/// - Close: only the mouse area posts `WM_CLOSE` (`src/events.rs:1167`),
///   which asks `on_window_should_close`. `Window::remove_window` closes
///   without asking, so a server could be left running.
#[doc(hidden)]
pub fn title_bar_in(
    title: SharedString,
    controls: WindowButtons,
    state: WindowState,
) -> impl IntoElement + use<> {
    bar(title, controls, state, None)
}

fn bar(
    title: SharedString,
    controls: WindowButtons,
    state: WindowState,
    actions: Option<TitleActions>,
) -> impl IntoElement + use<> {
    let (close, restore) = match actions {
        Some(actions) => (Some(actions.close), actions.restore),
        None => (None, None),
    };
    let button = |id: &'static str, name: &'static str, icon, area, action: Option<Action>| {
        let close = area == WindowControlArea::Close;
        let (hover, mark) = if close {
            (color::CLOSE, color::ON_ACCENT)
        } else {
            (color::OVER, color::TEXT)
        };
        div()
            .id(id)
            .test_support()
            .role(Role::Button)
            .aria_label(name)
            .group(GROUP)
            .window_control_area(area)
            .when_some(action, |this, action| {
                this.on_a11y_action(AccessibleAction::Click, move |_, window, cx| {
                    action(window, cx)
                })
            })
            .w(size::WINDOW_BUTTON)
            .h_full()
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .hover(move |style| style.bg(hover))
            .child(
                svg_icon(
                    icon,
                    size::WINDOW_ICON,
                    if state.active {
                        color::TEXT
                    } else {
                        color::FAINT
                    },
                )
                .id("icon")
                .group_hover(GROUP, move |style| style.text_color(mark)),
            )
    };
    let call = |run: fn(&Window)| -> Action { Rc::new(move |window, _| run(window)) };
    let (zoom_name, zoom_icon, zoom) = if state.maximized {
        ("이전 크기로 복원", WINDOW_RESTORE, restore)
    } else {
        (
            "최대화",
            WINDOW_MAXIMIZE,
            state.resizable.then(|| call(Window::zoom_window)),
        )
    };

    div()
        .id("title-bar")
        .test_support()
        .w_full()
        .h(size::TITLE_BAR)
        .flex_none()
        .flex()
        .child(
            div()
                .flex_1()
                .min_w_0()
                .h_full()
                .pl(size::TITLE_BAR_PAD)
                .flex()
                .items_center()
                .window_control_area(WindowControlArea::Drag)
                .text(text::CAPTION)
                .text_color(if state.active {
                    color::DIM
                } else {
                    color::FAINT
                })
                .child(div().truncate().child(title)),
        )
        .child(button(
            "window-minimize",
            "최소화",
            WINDOW_MINIMIZE,
            WindowControlArea::Min,
            state.minimizable.then(|| call(Window::minimize_window)),
        ))
        .when(controls == WindowButtons::All, |bar| {
            bar.child(button(
                "window-maximize",
                zoom_name,
                zoom_icon,
                WindowControlArea::Max,
                zoom,
            ))
        })
        .child(button(
            "window-close",
            "닫기",
            WINDOW_CLOSE,
            WindowControlArea::Close,
            close,
        ))
}
