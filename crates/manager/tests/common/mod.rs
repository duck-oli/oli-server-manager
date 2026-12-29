//! What the tests of more than one page need.

use gpui_kit::{Background, Bounds, Pixels, Window, px, test::TestWindowExt as _};
use mcsm_ui::tokens::color;

/// Whether the thumb of a scroll bar is painted at the right edge of `id`.
pub fn has_thumb(window: &mut Window, id: &'static str) -> bool {
    thumb(window, id).is_some()
}

/// Where the thumb of the scroll bar at the right edge of `id` is painted.
pub fn thumb(window: &mut Window, id: &'static str) -> Option<Bounds<Pixels>> {
    let scale = window.scale_factor();
    let frame = window.find(id).bounds();
    let thumb = Background::from(color::RAISED);
    // A round shape is painted in pieces: the thumb is what they cover together.
    window
        .painted_quads()
        .iter()
        .filter(|quad| quad.background == thumb)
        .map(|quad| quad.bounds.map(|part| px(part.0 / scale)))
        .filter(|at| {
            at.size.width <= px(10.)
                && at.left() >= frame.right() - px(18.)
                && at.right() <= frame.right()
                && at.top() >= frame.top()
                && at.bottom() <= frame.bottom()
        })
        .reduce(|one, other| one.union(&other))
        .filter(|at| at.size.height >= px(20.))
}
