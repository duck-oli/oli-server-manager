use std::time::Instant;

use gpui_kit::{
    App, ElementId, InteractiveElement as _, IntoElement, ParentElement as _, RenderOnce, Rgba,
    Role, SharedString, StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, Window,
    base::{Progress, Transition, transition},
    div,
    prelude::FluentBuilder as _,
    relative,
};

use crate::{
    motion::slowing,
    tokens::{StyledText as _, color, motion, radius, size, text},
};

/// Between 0 and 1. Nothing done of nothing (NaN) is 0.
pub(crate) fn part_of_one(fraction: f32) -> f32 {
    if fraction.is_nan() {
        0.
    } else {
        fraction.clamp(0., 1.)
    }
}

/// The part of a moving bar that its piece is.
const PIECE: f32 = 0.25;

#[derive(IntoElement)]
pub struct ProgressBar {
    id: ElementId,
    /// `None` while no one can tell how much there is to do.
    fraction: Option<f32>,
    name: SharedString,
    empty: Rgba,
}

/// How full something is, from 0 to 1. `name` is read aloud and holds both
/// numbers, such as "접속자 4 / 20"; show them next to the bar as well.
pub fn progress_bar(fraction: f32, name: SharedString) -> ProgressBar {
    ProgressBar {
        id: "progress-bar".into(),
        fraction: Some(fraction),
        name,
        empty: color::RAISED,
    }
}

/// Something that goes on, of which no one can tell how far it is: a piece
/// moves along the bar, and stands where animations are off.
pub fn moving_bar(name: SharedString) -> ProgressBar {
    ProgressBar {
        id: "progress-bar".into(),
        fraction: None,
        name,
        empty: color::RAISED,
    }
}

impl ProgressBar {
    /// Needed when a parent holds more than one bar.
    pub fn id(mut self, id: impl Into<ElementId>) -> Self {
        self.id = id.into();
        self
    }

    /// For a bar in a popup, whose background is that of the empty part.
    pub fn on_raised(mut self) -> Self {
        self.empty = color::NAV;
        self
    }
}

impl RenderOnce for ProgressBar {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let Some(fraction) = self.fraction else {
            return moving(self.id, self.name, self.empty, window, cx).into_any_element();
        };
        let fraction = part_of_one(fraction);
        let shown = transition(
            (self.id.clone(), "fill"),
            fraction,
            Transition::new(motion::MOVE).easing(slowing()),
            window,
            cx,
        );
        Progress::new(self.id)
            .value(fraction * 100.)
            .accessibility_label(self.name)
            .w_full()
            .h(size::BAR)
            .flex_none()
            .rounded(radius::BAR)
            .bg(self.empty)
            .when(shown > 0., |this| {
                this.child(
                    div()
                        .h_full()
                        .w(relative(shown))
                        .rounded(radius::BAR)
                        .bg(color::BAR),
                )
            })
            .into_any_element()
    }
}

/// The bar of [`moving_bar`]. Asks for the next frame while its piece moves.
fn moving(
    id: ElementId,
    name: SharedString,
    empty: Rgba,
    window: &mut Window,
    cx: &mut App,
) -> Progress {
    let at = if cx.reduce_motion() {
        0.
    } else {
        let now = cx.background_executor().now();
        let since: Instant = *window
            .use_keyed_state((id.clone(), "since"), cx, |_, _| now)
            .read(cx);
        window.request_animation_frame();
        let elapsed = now.saturating_duration_since(since).as_secs_f32();
        // In from the left edge and out past the right one.
        (elapsed / motion::RING_TURN.as_secs_f32()).fract() * (1. + PIECE) - PIECE
    };
    Progress::new(id)
        .indeterminate(true)
        .accessibility_label(name)
        .relative()
        .overflow_hidden()
        .w_full()
        .h(size::BAR)
        .flex_none()
        .rounded(radius::BAR)
        .bg(empty)
        .child(
            div()
                .id("moving-piece")
                .test_support()
                .absolute()
                .top_0()
                .left(relative(at))
                .h_full()
                .w(relative(PIECE))
                .rounded(radius::BAR)
                .bg(color::BAR),
        )
}

type Piece = (u64, SharedString);

/// Largest first. What does not get a color of its own is added up, and the
/// sum takes its place among the others.
#[doc(hidden)]
pub fn split_pieces(parts: &[Piece]) -> Vec<Piece> {
    let mut pieces = parts.to_vec();
    let largest_first = |(bytes, _): &Piece| std::cmp::Reverse(*bytes);
    pieces.sort_by_key(largest_first);
    let last = color::SPLIT.len() - 1;
    if pieces.len() > color::SPLIT.len() {
        let rest = pieces.split_off(last);
        let bytes = rest.iter().map(|(bytes, _)| bytes).sum();
        pieces.push((bytes, "나머지".into()));
        pieces.sort_by_key(largest_first);
    }
    pieces
}

/// Bytes as "310 MB" or "1.9 GB".
pub fn format_size(bytes: u64) -> String {
    const MB: f64 = 1024. * 1024.;
    let mb = bytes as f64 / MB;
    if bytes > 0 && mb < 1. {
        "1 MB 미만".into()
    } else if mb.round() < 1024. {
        format!("{mb:.0} MB")
    } else {
        format!("{:.1} GB", mb / 1024.)
    }
}

/// The size of one file for a list of files: as [`format_size`], but small
/// ones in bytes and kilobytes, which it lumps together.
pub fn format_file_size(bytes: u64) -> String {
    const KB: f64 = 1024.;
    let kb = bytes as f64 / KB;
    if bytes < 1024 {
        format!("{bytes} B")
    } else if kb.round() < KB {
        format!("{kb:.0} KB")
    } else if (kb / KB * 10.).round() < 100. {
        format!("{:.1} MB", kb / KB)
    } else {
        format_size(bytes)
    }
}

#[derive(IntoElement)]
pub struct SplitBar {
    pieces: Vec<Piece>,
    say: fn(u64) -> String,
    compact: bool,
}

/// What a folder's size is made of: a bar, and below it every part with its
/// name and size. `parts` are bytes and names in any order.
pub fn split_bar(parts: &[(u64, SharedString)]) -> SplitBar {
    SplitBar {
        pieces: split_pieces(parts),
        say: format_size,
        compact: false,
    }
}

impl SplitBar {
    /// How sizes are written and read, if not as [`format_size`] does it.
    pub fn sizes(mut self, say: fn(u64) -> String) -> Self {
        self.say = say;
        self
    }

    /// A smaller list, for where there is little height.
    pub fn compact(mut self, compact: bool) -> Self {
        self.compact = compact;
        self
    }
}

impl RenderOnce for SplitBar {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let total: u64 = self.pieces.iter().map(|(bytes, _)| bytes).sum();
        let say = self.say;
        let (top, gap, style) = if self.compact {
            (
                size::SPLIT_LIST_TOP_COMPACT,
                size::SPLIT_LIST_GAP_COMPACT,
                text::CAPTION,
            )
        } else {
            (size::SPLIT_LIST_TOP, size::SPLIT_LIST_GAP, text::BODY)
        };
        let name = self
            .pieces
            .iter()
            .map(|(bytes, name)| format!("{name} {}", say(*bytes)))
            .collect::<Vec<_>>()
            .join(", ");
        let filled = self.pieces.iter().filter(|(bytes, _)| *bytes > 0).count();

        div()
            .w_full()
            .child(
                div()
                    .id("split-bar")
                    .test_support()
                    .role(Role::Image)
                    .aria_label(name)
                    .w_full()
                    .h(size::SPLIT)
                    .flex()
                    .gap(size::SPLIT_GAP)
                    .children(self.pieces.iter().take(filled).enumerate().map(
                        |(ix, (bytes, _))| {
                            div()
                                .id(("split-piece", ix))
                                .test_support()
                                .h_full()
                                .flex_basis(gpui_kit::Pixels::ZERO)
                                .flex_grow((*bytes as f64 / total as f64) as f32)
                                .min_w(size::SPLIT_MIN)
                                .bg(color::SPLIT[ix])
                                .when(ix == 0, |this| this.rounded_l(radius::SPLIT))
                                .when(ix + 1 == filled, |this| this.rounded_r(radius::SPLIT))
                        },
                    )),
            )
            .child(
                div()
                    .mt(top)
                    .flex()
                    .flex_col()
                    .gap(gap)
                    .text(style)
                    .children(self.pieces.into_iter().enumerate().map(
                        move |(ix, (bytes, name))| {
                            div()
                                .flex()
                                .items_center()
                                .gap(size::CONTROL_GAP)
                                .child(
                                    div()
                                        .size(size::DOT)
                                        .flex_none()
                                        .rounded(radius::ROUND)
                                        .bg(color::SPLIT[ix]),
                                )
                                .child(div().flex_1().min_w_0().truncate().child(name))
                                .child(
                                    div()
                                        .flex_none()
                                        .tabular()
                                        .text_color(color::DIM)
                                        .child(say(bytes)),
                                )
                        },
                    )),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_is_sized_in_bytes_and_kilobytes_too() {
        const KB: u64 = 1024;
        const MB: u64 = 1024 * KB;
        for (bytes, said) in [
            (0, "0 B"),
            (312, "312 B"),
            (KB - 1, "1023 B"),
            (KB, "1 KB"),
            (18 * KB + 100, "18 KB"),
            // Never 1024 of a unit.
            (MB - 1, "1.0 MB"),
            (MB, "1.0 MB"),
            (3 * MB + 100 * KB, "3.1 MB"),
            (53 * MB, "53 MB"),
            (1024 * MB, "1.0 GB"),
        ] {
            assert_eq!(format_file_size(bytes), said, "{bytes}");
        }
    }
}
