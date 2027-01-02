//! Colors, fonts and controls of `DESIGN.md`, on top of `gpui-kit`.
//!
//! Screens use the names in [`tokens`] and the controls below; they never
//! write a color, a text size or a corner radius themselves.

use gpui_kit::App;

pub mod bar;
pub mod controls;
pub mod curve;
pub mod fields;
pub mod find;
pub mod fonts;
pub mod icons;
mod lines;
pub mod menu;
pub mod motion;
pub mod names;
pub mod numbers;
pub mod order;
pub mod overlay;
pub mod rail;
pub mod ring;
pub mod system;
pub mod theme;
mod tips;
pub mod title_bar;
pub mod tokens;
pub mod usage_curve;
pub mod web;
mod words;

pub use bar::{moving_bar, progress_bar, split_bar};
pub use controls::{
    Badge, BtnStyle, Chip, Dot, SideItem, SideMark, SideRow, SliderState, TabItem, breadcrumb,
    button, card, checkbox, choice_chips, face, icon_button, keyboard_scroll, link, nav_item,
    nav_menu, radio_rows, segmented, side_list, slider, status_dot, switch, tabs,
    with_margin_scrollbar, with_raised_scrollbar, with_scrollbar,
};
pub use controls::{HoverUnless, focus_mark, focus_mark_within, keyed_focus, tip};
pub use curve::{BLEND, FULL_AT, WARN_AT};
pub use fields::{InputState, Surface, number_input, select, text_input};
pub use icons::{IconName, assets, icon};
pub use lines::{Clear, clearing, line, nothing_found, pointer_is_back};
pub use menu::{MenuArea, MenuAt, Open, Side, asks_for_menu, menu_area};
pub use motion::{
    Glide, Reveal, Rise, arriving, arriving_in, coming_or_going, glide, mix, newcomers, reveal,
    reveal_drawn, turn, usable,
};
pub use names::{
    Ended, NAME_MAX, NameField, NameOf, name_beside, name_field, wrong_folder_name, wrong_name,
};
pub use order::{
    Held, HomePart, Place, RowState, ServerRow, folder, folder_of, heirs, one_step, row_spill,
    stops, tile_of,
};
pub use overlay::{
    ContextMenu, Dialog, Guard, MenuEntry, ToastId, close_panel, close_toast, context_menu, dialog,
    dialog_is_open, hold_changes, is_unfinished, layer_open, menu_entry, open_panel, popover,
    toast, toast_offers, toast_room,
};
pub use rail::{
    Mini, folder_face, folder_heading, folder_tile, rail_mark, server_face, server_tile,
};
pub use ring::{RingArc, RingState, progress_ring, ring_arc, spinner, turning};
pub use title_bar::{
    WindowButtons, WindowState, title_bar, title_bar_in, title_bar_with_actions, window_options,
};
pub use usage_curve::{CurveMark, CurvePoint, Past, Pointing, Scale, recent, usage_curve};
pub use words::whole_words;

/// Starts `gpui-kit` with the app's colors and fonts. Call it once, before
/// the first window.
pub fn init(cx: &mut App) {
    gpui_kit::init(cx);
    fonts::load(cx);
    theme::apply(cx);
    overlay::init(cx);
}

/// Ends the app. Its windows go first, while there is still somebody to take them off
/// the screen: after the end of the app's loop one stays there, dead, until the process
/// is gone, which may still have to take leave of others or to write.
pub fn quit(cx: &mut App) {
    after_windows(cx, |cx| cx.quit());
}

fn after_windows(cx: &mut App, then: impl FnOnce(&mut App) + 'static) {
    // Later, as this may be asked from within a window that Windows wants to close.
    cx.spawn(async move |cx| {
        cx.update(|cx| {
            for window in cx.windows() {
                let _ = window.update(cx, |_, window, _| window.remove_window());
            }
        });
        cx.update(then);
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use std::{cell::Cell, rc::Rc};

    use gpui_kit::{Empty, TestAppContext};

    use super::*;

    #[gpui_kit::test]
    fn the_windows_are_gone_before_the_app_ends(cx: &mut TestAppContext) {
        let window = cx.add_window(|_, _| Empty);
        let left = Rc::new(Cell::new(None));
        let seen = left.clone();
        let asked = window.update(cx, |_, _, cx| {
            after_windows(cx, move |cx| seen.set(Some(cx.windows().len())));
        });
        asked.unwrap();
        cx.run_until_parked();
        assert_eq!(left.get(), Some(0));
    }
}
