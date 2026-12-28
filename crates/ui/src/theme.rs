//! The colors of `DESIGN.md` for the parts that `gpui-kit` draws itself:
//! text cursor, selection, scrollbars, dialogs.

use gpui_kit::{
    App, Rgba,
    component::{Theme, ThemeMode, scroll::ScrollbarMode},
};

use crate::tokens::{self, color, motion, radius, size, text};

pub(crate) fn apply(cx: &mut App) {
    gpui_kit::component::set_locale("ko");
    Theme::change(ThemeMode::Dark, None, cx);
    Theme::update(cx, |theme| {
        theme.font_family = tokens::FONT.into();
        // Also the length of 1rem, so that `gap_2` is 8 and not 7. Text gets
        // its size from `tokens::text`.
        theme.font_size = size::REM;
        theme.mono_font_family = tokens::FONT_MONO.into();
        theme.mono_font_size = text::CONSOLE.size;
        theme.radius = radius::CONTROL;
        theme.radius_lg = radius::CARD;
        theme.shadow = false;
        theme.focus_ring = false;
        // Whether there is more is seen without scrolling.
        theme.scrollbar_mode = ScrollbarMode::Always;
        theme.motion.duration_fast = motion::QUICK;
        // Of a dialog, which takes its longer time to come for itself.
        theme.motion.duration_normal = motion::LEAVE;
        theme.motion.duration_slow = motion::QUICK;
        theme.motion.easing_enter = crate::motion::slowing();
        // The kit has a dialog come down; ours comes up.
        theme.motion.distance_short = gpui_kit::rems(0.);

        let colors = &mut theme.colors;
        let set = |slots: &mut [&mut gpui_kit::Hsla], color: Rgba| {
            for slot in slots {
                **slot = color.into();
            }
        };
        set(&mut [&mut colors.background], color::MAIN);
        set(
            &mut [
                &mut colors.foreground,
                &mut colors.popover_foreground,
                &mut colors.secondary_foreground,
                &mut colors.accent_foreground,
                &mut colors.caret,
            ],
            color::TEXT,
        );
        set(&mut [&mut colors.muted_foreground], color::FAINT);
        set(
            &mut [
                &mut colors.popover,
                &mut colors.secondary,
                &mut colors.muted,
            ],
            color::RAISED,
        );
        set(
            &mut [&mut colors.accent, &mut colors.secondary_hover],
            color::OVER,
        );
        set(&mut [&mut colors.primary], color::ACCENT);
        set(&mut [&mut colors.primary_hover], color::ACCENT_HOVER);
        set(&mut [&mut colors.primary_foreground], color::ON_ACCENT);
        set(&mut [&mut colors.ring], color::BAR);
        set(&mut [&mut colors.selection], color::SELECTION);
        set(&mut [&mut colors.overlay], color::BACKDROP);
        set(&mut [&mut colors.scrollbar_thumb], color::RAISED);
        set(&mut [&mut colors.scrollbar_thumb_hover], color::OVER);
        set(
            &mut [
                &mut colors.border,
                &mut colors.input,
                &mut colors.scrollbar,
                &mut colors.window_border,
            ],
            color::CLEAR,
        );
    });
}

#[cfg(test)]
mod tests {
    use gpui_kit::{
        TestAppContext,
        component::{Theme, scroll::ScrollbarMode},
    };

    /// What Windows hides until it is pointed at is there all the time here.
    #[gpui_kit::test]
    fn scroll_bars_are_always_there(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            Theme::set_scrollbar_mode(ScrollbarMode::Hover, cx);
            super::apply(cx);
            assert_eq!(Theme::global(cx).scrollbar_mode, ScrollbarMode::Always);
        });
    }
}
