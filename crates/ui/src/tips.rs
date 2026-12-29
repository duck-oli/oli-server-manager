//! When the tooltip of a control shows, and where. None comes while a menu or
//! the list of the control is open, and none after a use of it, by the pointer
//! or a key, until the pointer has left it: it would lie over what that opened.

use gpui_kit::{
    Anchor, App, Bounds, ElementId, Entity, IntoElement, MouseMoveEvent, ParentElement, Pixels,
    SharedString, StatefulInteractiveElement, Styled as _, Task, Window, anchored, canvas,
    deferred, div, relative,
};

use crate::{
    controls::tip,
    overlay::menu_shown,
    tokens::{motion, size},
};

#[derive(Default)]
struct State {
    /// Used, and the pointer has not left since.
    hushed: bool,
    /// The pointer has rested on it: the tooltip beside it is to be seen.
    rested: bool,
    wait: Option<Task<()>>,
}

pub(crate) struct Tip {
    pub(crate) name: SharedString,
    /// To the right of the control, at its middle, instead of at the pointer:
    /// for the rail, where it would cover the next tile.
    pub(crate) beside: bool,
    /// Its list is open, or something is dragged: nothing shows.
    pub(crate) quiet: bool,
}

/// `control`, which is `relative`, with its tooltip.
pub(crate) fn tipped<E>(
    control: E,
    id: &ElementId,
    wanted: Tip,
    window: &mut Window,
    cx: &mut App,
) -> E
where
    E: StatefulInteractiveElement + ParentElement + 'static,
{
    let Tip {
        name,
        beside,
        quiet,
    } = wanted;
    let state = window.use_keyed_state((id.clone(), "tip"), cx, |_, _| State::default());
    let (hushed, rested) = {
        let state = state.read(cx);
        (state.hushed, state.rested)
    };
    let shows = !quiet && !hushed && !menu_shown(window, cx);

    let (pressed, keyed) = (state.clone(), state.clone());
    let mut control = control
        .on_any_mouse_down(move |_, _, cx| hush(&pressed, cx))
        .on_key_down(move |event, _, cx| {
            if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                hush(&keyed, cx);
            }
        });
    if hushed {
        control = control.child(until_left(state.clone()));
    }
    if !beside {
        return match shows {
            true => control.tooltip(move |window, cx| tip(name.clone(), window, cx)),
            false => control,
        };
    }
    control = control.on_hover(move |hovered, _, cx| {
        let hovered = *hovered;
        state.update(cx, |state, cx| {
            state.wait = hovered.then(|| {
                cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(motion::TIP).await;
                    let _ = this.update(cx, |state, cx| {
                        state.rested = true;
                        cx.notify();
                    });
                })
            });
            if !hovered && std::mem::take(&mut state.rested) {
                cx.notify();
            }
        });
    });
    if shows && rested {
        control = control.child(
            div()
                .absolute()
                .left(relative(1.))
                .top(relative(0.5))
                .child(
                    deferred(
                        anchored()
                            .anchor(Anchor::LeftCenter)
                            .snap_to_window_with_margin(size::CONTEXT_MARGIN)
                            .child(tip(name, window, cx)),
                    )
                    .with_priority(1),
                ),
        );
    }
    control
}

/// Keeps the tooltip away until the pointer has left.
fn hush(state: &Entity<State>, cx: &mut App) {
    state.update(cx, |state, cx| {
        state.hushed = true;
        state.rested = false;
        state.wait = None;
        cx.notify();
    });
}

/// Lets the control speak again once the pointer is outside of it. A menu or a
/// list that lies over it does not take the pointer off it.
fn until_left(state: Entity<State>) -> impl IntoElement {
    canvas(
        |_, _, _| {},
        move |bounds: Bounds<Pixels>, _, window, _| {
            window.on_mouse_event(move |event: &MouseMoveEvent, _, _, cx| {
                if bounds.contains(&event.position) {
                    return;
                }
                state.update(cx, |state, cx| {
                    if std::mem::take(&mut state.hushed) {
                        cx.notify();
                    }
                });
            });
        },
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full()
}
