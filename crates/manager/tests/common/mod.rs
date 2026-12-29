//! What the tests of more than one page need.

// Each test binary takes what it needs of it.
#![allow(dead_code)]

use gpui_kit::{
    Background, Bounds, Pixels, Window, px,
    test::{TestQueryExt as _, TestWindowExt as _},
};
use mcsm_ui::tokens::color;

/// Whether what is called `name` is painted as the one blue button.
pub fn is_blue(window: &mut Window, name: &str) -> bool {
    let scale = window.scale_factor();
    let frame = window.find_by_label(name).bounds();
    let blue = Background::from(color::ACCENT);
    // A round shape is painted in pieces: the ground is what they cover together.
    let ground = window
        .painted_quads()
        .iter()
        .filter(|quad| quad.background == blue)
        .map(|quad| quad.bounds.map(|part| px(part.0 / scale)))
        .filter(|at| {
            at.left() >= frame.left() - px(1.)
                && at.right() <= frame.right() + px(1.)
                && at.top() >= frame.top() - px(1.)
                && at.bottom() <= frame.bottom() + px(1.)
        })
        .reduce(|one, other| one.union(&other));
    ground.is_some_and(|ground| ground.size.width >= frame.size.width - px(2.))
}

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
