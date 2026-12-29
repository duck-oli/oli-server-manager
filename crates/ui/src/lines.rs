//! Lines of text and what goes with them, as every page of both apps has them.

use std::rc::Rc;

use gpui_kit::{
    App, Div, ElementId, Entity, InteractiveElement as _, IntoElement, MouseButton, MouseMoveEvent,
    ParentElement as _, PlatformInput, Role, SharedString, StatefulInteractiveElement as _,
    Styled as _, TestSupportExt as _, Window, div, prelude::FluentBuilder as _,
};

use crate::{
    BtnStyle, InputState, button,
    tokens::{color, size},
    whole_words,
};

/// A line of text that assistive technology and tests can read.
pub fn line(id: impl Into<ElementId>, text: impl Into<SharedString>) -> impl IntoElement {
    let text: SharedString = text.into();
    div()
        .id(id)
        .test_support()
        .role(Role::Label)
        .aria_label(text.clone())
        // Read as it is written, and wrapped between its words.
        .child(whole_words(text))
}

/// Nothing found: the words below what was searched with, and with them the way
/// out of the search while there is one.
pub fn nothing_found(
    id: &'static str,
    words: impl Into<SharedString>,
    clear: Option<Clear>,
) -> Div {
    div()
        .w_full()
        .py(size::FOUND_NONE_PAD_Y)
        .flex()
        .flex_col()
        .items_center()
        .gap(size::CONTROL_GAP)
        .child(div().text_color(color::DIM).child(line(id, words)))
        .when_some(clear, |this, clear| {
            this.child(
                button("found-none-clear", "검색어 지우기", BtnStyle::Secondary)
                    .on_click(move |_, window, cx| clear(window, cx)),
            )
        })
}

/// Takes the words of a search away.
pub type Clear = Rc<dyn Fn(&mut Window, &mut App)>;

/// Clears `input` as typing does, so that who filters hears of it, and leaves
/// the cursor in it. `None` while it holds nothing.
pub fn clearing(input: &Entity<InputState>, cx: &App) -> Option<Clear> {
    let input = input.clone();
    (!input.read(cx).value().is_empty()).then(|| {
        Rc::new(move |window: &mut Window, cx: &mut App| {
            input.update(cx, |input, cx| {
                input.clean(window, cx);
                input.focus(window, cx);
            });
        }) as Clear
    })
}

/// While files are dragged in from another window, nothing tells this one that
/// the pointer is what is used now: after a key it takes nothing as hovered,
/// and would let the drop pass. A move of the pointer says it.
pub fn pointer_is_back(window: &mut Window, cx: &mut App) {
    if !window.last_input_was_keyboard() {
        return;
    }
    window.defer(cx, |window, cx| {
        let moved = MouseMoveEvent {
            position: window.mouse_position(),
            pressed_button: Some(MouseButton::Left),
            modifiers: window.modifiers(),
        };
        window.dispatch_event(PlatformInput::MouseMove(moved), cx);
    });
}
