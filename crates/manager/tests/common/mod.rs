//! What the tests of more than one page need.

use gpui_kit::{Background, Window, px, test::TestWindowExt as _};
use mcsm_ui::tokens::color;

/// Whether the thumb of a scroll bar is painted at the right edge of `id`.
pub fn has_thumb(window: &mut Window, id: &'static str) -> bool {
    let scale = window.scale_factor();
    let frame = window.find(id).bounds();
    let thumb = Background::from(color::RAISED);
    window.painted_quads().iter().any(|quad| {
        let at = quad.bounds.map(|part| px(part.0 / scale));
        quad.background == thumb
            && at.size.width <= px(10.)
            && at.size.height >= px(20.)
            && at.left() >= frame.right() - px(18.)
            && at.right() <= frame.right()
            && at.top() >= frame.top()
            && at.bottom() <= frame.bottom()
    })
}
