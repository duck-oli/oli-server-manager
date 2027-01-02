//! The download button: an icon with its progress drawn around it.

use std::{f32::consts::TAU, rc::Rc, time::Instant};

use gpui_kit::{
    App, Bounds, ClickEvent, ElementId, InteractiveElement as _, IntoElement, ParentElement as _,
    Path, PathBuilder, Pixels, Point, RenderOnce, Rgba, Role, SharedString,
    StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, Window,
    base::{Button, Selectable, Transition, transition},
    canvas, div, point,
    prelude::FluentBuilder as _,
};

use crate::{
    bar::part_of_one,
    controls::{ClickHandler, Dot, HOVER, focus_mark, keyed_focus, status_dot},
    icons::{IconName, icon},
    motion::slowing,
    tips::{Tip, tipped},
    tokens::{color, motion, radius, size},
};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum RingState {
    /// Nothing is being done: only the icon.
    Idle,
    /// From 0 to 1.
    Fraction(f32),
    /// Working, but nobody knows how much is left.
    Unknown,
}

impl RingState {
    /// Whole percent. 100 only when everything is done.
    pub fn percent(self) -> Option<u32> {
        match self {
            Self::Fraction(done) if done >= 1. => Some(100),
            Self::Fraction(done) => Some(((done.max(0.) * 100.).round() as u32).min(99)),
            Self::Idle | Self::Unknown => None,
        }
    }
}

/// The filled part of a ring, in turns from the top, clockwise.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RingArc {
    pub start: f32,
    pub sweep: f32,
}

/// What a ring in `state` shows now. Asks for the next frame while it turns,
/// so call it only while drawing.
#[doc(hidden)]
pub fn ring_arc(state: RingState, window: &mut Window, cx: &mut App) -> Option<RingArc> {
    match state {
        RingState::Idle => None,
        RingState::Fraction(done) => Some(RingArc {
            start: 0.,
            sweep: part_of_one(done),
        }),
        RingState::Unknown => {
            let start = if cx.reduce_motion() {
                0.
            } else {
                let now = cx.background_executor().now();
                let since: Instant = *window
                    .use_keyed_state("ring-turning-since", cx, |_, _| now)
                    .read(cx);
                window.request_animation_frame();
                let elapsed = now.saturating_duration_since(since).as_secs_f32();
                (elapsed / motion::RING_TURN.as_secs_f32()).fract()
            };
            Some(RingArc { start, sweep: 0.25 })
        }
    }
}

#[derive(IntoElement)]
pub struct ProgressRing {
    id: ElementId,
    state: RingState,
    icon: IconName,
    name: SharedString,
    label: Option<SharedString>,
    dot: Option<Dot>,
    selected: bool,
    expanded: Option<bool>,
    on_click: Option<ClickHandler>,
}

/// `name` says what is going on, such as "받는 중"; the percentage is added.
pub fn progress_ring(state: RingState, icon: IconName, name: SharedString) -> ProgressRing {
    ProgressRing {
        id: "progress-ring".into(),
        state,
        icon,
        name,
        label: None,
        dot: None,
        selected: false,
        expanded: None,
        on_click: None,
    }
}

impl ProgressRing {
    /// Only needed when there is more than one.
    pub fn id(mut self, id: impl Into<ElementId>) -> Self {
        self.id = id.into();
        self
    }

    /// The whole accessible name, in place of the one made from the state.
    pub fn label(mut self, label: impl Into<SharedString>) -> Self {
        self.label = Some(label.into());
        self
    }

    /// `Dot::New` when everything arrived, `Dot::Fail` when something failed.
    /// It is not shown while there is a ring.
    pub fn dot(mut self, dot: Option<Dot>) -> Self {
        self.dot = dot;
        self
    }

    /// For a button that shows and hides a list beside it.
    pub fn expanded(mut self, expanded: bool) -> Self {
        self.expanded = Some(expanded);
        self
    }

    pub fn on_click(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_click = Some(Rc::new(handler));
        self
    }
}

impl Selectable for ProgressRing {
    fn selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }

    fn is_selected(&self) -> bool {
        self.selected
    }
}

impl RenderOnce for ProgressRing {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let focus = keyed_focus(&self.id, window, cx);
        let name: SharedString = match (self.label, self.state.percent()) {
            (Some(label), _) => label,
            (None, Some(percent)) => format!("{}, {percent}%", self.name).into(),
            (None, None) => self.name,
        };
        let arc = ring_arc(self.state, window, cx).map(|arc| RingArc {
            sweep: transition(
                (self.id.clone(), "sweep"),
                arc.sweep,
                Transition::new(motion::MOVE).easing(slowing()),
                window,
                cx,
            ),
            ..arc
        });
        let lit = arc.is_some() || self.selected;
        // The dot would lie on the ring: it waits until that is gone.
        let dot = self.dot.filter(|_| arc.is_none());
        // Selected is while its list is open.
        let wanted = Tip {
            name: name.clone(),
            beside: true,
            quiet: self.selected,
        };

        let button = Button::new(self.id.clone())
            .track_focus(&focus)
            .accessibility_label(name)
            .when_some(self.expanded, |this, expanded| this.aria_expanded(expanded))
            .group(HOVER)
            .relative()
            .size(size::ICON_BUTTON_LARGE)
            .flex_none()
            .rounded(radius::SERVER)
            .cursor_pointer()
            .when(self.selected, |this| this.bg(color::RAISED))
            .hover(|style| style.bg(color::RAISED))
            .when_some(arc, |this, arc| {
                this.child(
                    canvas(
                        |_, _, _| {},
                        move |bounds, _, window, _| {
                            paint(
                                bounds,
                                arc,
                                size::RING + size::RING_LINE,
                                size::RING_LINE,
                                [color::BAR, color::OVER],
                                window,
                            )
                        },
                    )
                    .absolute()
                    .inset_0()
                    .size_full(),
                )
            })
            .child(
                icon(
                    self.icon,
                    size::NAV_ICON,
                    if lit { color::TEXT } else { color::DIM },
                )
                .id("icon")
                .group_hover(HOVER, |style| style.text_color(color::TEXT)),
            )
            .children(dot.map(|dot| {
                div()
                    .absolute()
                    .top(size::RING_DOT_INSET)
                    .right(size::RING_DOT_INSET)
                    .child(status_dot(dot))
            }))
            .children(focus_mark(&focus, radius::SERVER, window))
            .when_some(self.on_click, |this, handler| {
                this.on_click(move |event, window, cx| handler(event, window, cx))
            });
        tipped(button, &self.id, wanted, window, cx)
    }
}

/// A small ring that turns, for a button whose work is under way. Where
/// animations are turned off it stands still.
pub fn spinner() -> impl IntoElement {
    Spinner::default()
}

#[derive(IntoElement)]
struct Spinner {
    side: Pixels,
    /// The filled part and what it fills.
    colors: [Rgba; 2],
}

impl Default for Spinner {
    fn default() -> Self {
        Self {
            side: size::SPINNER,
            colors: [color::BAR, color::OVER],
        }
    }
}

impl RenderOnce for Spinner {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let arc = ring_arc(RingState::Unknown, window, cx);
        let Self { side, colors } = self;
        canvas(
            |_, _, _| {},
            move |bounds, _, window, _| {
                if let Some(arc) = arc {
                    paint(bounds, arc, side, size::SPINNER_LINE, colors, window);
                }
            },
        )
        .flex_none()
        .size(side)
    }
}

/// The [`spinner`] where it stands for itself: something goes on whose length
/// nobody knows.
#[derive(IntoElement)]
pub struct Turning {
    id: ElementId,
    name: SharedString,
    spinner: Spinner,
}

/// `name` says what goes on.
pub fn turning(id: impl Into<ElementId>, name: impl Into<SharedString>) -> Turning {
    Turning {
        id: id.into(),
        name: name.into(),
        spinner: Spinner::default(),
    }
}

impl Turning {
    /// On a button: `side` wide and in the color of its words.
    pub(crate) fn on_button(mut self, side: Pixels, front: Rgba) -> Self {
        self.spinner = Spinner {
            side,
            colors: [front, color::track(front)],
        };
        self
    }
}

impl RenderOnce for Turning {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        div()
            .id(self.id)
            .test_support()
            .role(Role::ProgressIndicator)
            .aria_label(self.name)
            .flex_none()
            .size(self.spinner.side)
            .child(self.spinner)
    }
}

/// The empty ring and on it the filled part, `side` wide with the line.
fn paint(
    bounds: Bounds<Pixels>,
    arc: RingArc,
    side: Pixels,
    line: Pixels,
    [filled, empty]: [Rgba; 2],
    window: &mut Window,
) {
    let full = RingArc {
        start: 0.,
        sweep: 1.,
    };
    for (arc, color) in [(full, empty), (arc, filled)] {
        if let Some(path) = arc_path(bounds.center(), arc, side, line) {
            window.paint_path(path, color);
        }
    }
}

fn arc_path(center: Point<Pixels>, arc: RingArc, side: Pixels, width: Pixels) -> Option<Path> {
    if arc.sweep <= 0. {
        return None;
    }
    // The line is inside what was given to it.
    let radius = (side - width) / 2.;
    let at = |turn: f32| {
        let (sin, cos) = (turn * TAU).sin_cos();
        point(center.x + radius * sin, center.y - radius * cos)
    };
    let mut line = PathBuilder::stroke(width);
    line.move_to(at(arc.start));
    // An arc cannot end where it starts, so a full ring needs two.
    for part in [0.5, 1.] {
        line.arc_to(
            point(radius, radius),
            Pixels::ZERO,
            false,
            true,
            at(arc.start + arc.sweep * part),
        );
    }
    line.build().ok()
}
