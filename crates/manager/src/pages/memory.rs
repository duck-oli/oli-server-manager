//! The field for how much memory a server gets, as the page for adding a
//! server and the settings of one show it.

use std::{cell::Cell, rc::Rc};

use gpui_kit::{
    AppContext as _, Context, Div, Entity, FocusHandle, ParentElement as _, SharedString,
    Styled as _, Subscription, Window, div,
};
use mcsm_core::model::JAVA_OWN_MB;
use mcsm_ui::{
    SliderState,
    controls::SliderEvent,
    slider,
    tokens::{StyledText as _, color, size, text},
};

use crate::shell::line;

/// The steps the memory goes in, and the least a server gets.
pub const MEMORY_STEP: u32 = 512;
pub const MIN_MEMORY: u32 = 1024;
/// What is left to Windows at the most.
const KEPT_FOR_WINDOWS: u32 = 2048;
/// Taken where Windows does not say how much memory there is.
pub const ASSUMED_MEMORY: u32 = 8192;

/// The most that can be given on a PC with `total_mb`.
pub fn max_memory(total_mb: u32) -> u32 {
    let left = total_mb.saturating_sub(KEPT_FOR_WINDOWS);
    (left / MEMORY_STEP * MEMORY_STEP).max(MIN_MEMORY)
}

/// "4 GB", "1.5 GB".
pub fn gigabytes(mb: u32) -> String {
    if mb.is_multiple_of(1024) {
        format!("{} GB", mb / 1024)
    } else {
        format!("{:.1} GB", f64::from(mb) / 1024.)
    }
}

/// How much of what a server may take it takes, in percent: of the memory it is
/// given and what Java needs beside that.
pub fn height(used_mb: u32, given_mb: u32) -> f32 {
    used_mb as f32 * 100. / given_mb.saturating_add(JAVA_OWN_MB) as f32
}

/// The slider of the memory, for a PC with this much to give.
pub struct MemoryField {
    max: u32,
    state: Entity<SliderState>,
    /// What the slider was last set to, by the page or by the user.
    shown: Rc<Cell<u32>>,
    _moved: Subscription,
}

impl MemoryField {
    /// Makes `field` show `memory` on a PC with `total`, making the slider
    /// anew only when the most it can go to changes. `moved` hears what the
    /// user sets.
    pub fn fill<P: 'static>(
        field: &mut Option<MemoryField>,
        memory: u32,
        total: u32,
        window: &mut Window,
        cx: &mut Context<P>,
        moved: impl Fn(&mut P, u32, &mut Context<P>) + 'static,
    ) {
        // A server from a larger PC keeps what it has.
        let max = max_memory(total).max(memory);
        if field.as_ref().is_none_or(|field| field.max != max) {
            let state = cx.new(|_| {
                SliderState::new()
                    .min(MIN_MEMORY as f32)
                    .max(max as f32)
                    .step(MEMORY_STEP as f32)
                    .default_value(memory as f32)
            });
            let shown = Rc::new(Cell::new(memory));
            let kept = shown.clone();
            let heard = cx.subscribe(&state, move |page: &mut P, _, event: &SliderEvent, cx| {
                let (SliderEvent::Change(value) | SliderEvent::Release(value)) = event;
                let mb = value.end().round() as u32;
                kept.set(mb);
                moved(page, mb, cx);
            });
            *field = Some(MemoryField {
                max,
                state,
                shown,
                _moved: heard,
            });
        }
        if let Some(field) = field
            && field.shown.get() != memory
        {
            field.shown.set(memory);
            field
                .state
                .update(cx, |state, cx| state.set_value(memory as f32, window, cx));
        }
    }
}

fn caption(id: &'static str, said: impl Into<SharedString>) -> Div {
    div()
        .text(text::CAPTION)
        .text_color(color::DIM)
        .child(line(id, said))
}

/// The slider with its value, or that the PC's memory is not known yet, and a
/// warning when more than half of it is given.
pub fn memory_control(
    // The name of the line it is in.
    name: &'static str,
    field: Option<&MemoryField>,
    memory: Option<u32>,
    total: Option<u32>,
    focus: Option<&FocusHandle>,
) -> Div {
    let half = memory
        .zip(total)
        .is_some_and(|(memory, total)| memory > total / 2);
    div()
        .w(size::FORM_CONTROL)
        .flex_none()
        .flex()
        .flex_col()
        .gap(size::FORM_GAP)
        .child(match (field, memory) {
            (Some(field), Some(memory)) => {
                let bar = slider(&field.state, name);
                let bar = match focus {
                    Some(focus) => bar.track_focus(focus),
                    None => bar,
                };
                div()
                    .flex()
                    .items_center()
                    .min_h(size::CONTROL)
                    .gap(size::FORM_GAP)
                    .child(div().flex_1().child(bar))
                    .child(
                        div()
                            .w(size::SLIDER_VALUE)
                            .flex_none()
                            .flex()
                            .justify_end()
                            .tabular()
                            .child(line("memory-now", gigabytes(memory))),
                    )
            }
            _ => caption("memory-unknown", "이 PC의 메모리를 확인하는 중입니다"),
        })
        .children(half.then(|| {
            caption(
                "memory-half",
                "PC 메모리의 절반이 넘습니다. 다른 프로그램이 느려질 수 있습니다",
            )
            .text_color(color::WAIT)
        }))
}

#[cfg(test)]
mod tests {
    use mcsm_ui::FULL_AT;

    use super::*;

    #[test]
    fn the_range_leaves_windows_its_memory() {
        assert_eq!(max_memory(16384), 14336);
        assert_eq!(max_memory(2048), MIN_MEMORY);
        assert_eq!(gigabytes(8192), "8 GB");
        assert_eq!(gigabytes(8704), "8.5 GB");
    }

    #[test]
    fn a_server_that_has_filled_its_heap_does_not_warn() {
        // What was measured of servers that ran well.
        for (heap, used) in [(1024, 1024), (1024, 1452), (2048, 2048), (2048, 2456)] {
            assert!(height(used, heap) < FULL_AT, "{used} of {heap}");
        }
        assert_eq!(height(2048 + JAVA_OWN_MB, 2048), 100.);
        assert!(height(2700, 2048) > FULL_AT);
    }
}
