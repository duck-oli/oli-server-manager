//! The last minutes of CPU, memory or network use.

use std::{ops::Range, rc::Rc, time::Duration, time::Instant};

use gpui_kit::{
    App, Background, BorderStyle, Bounds, ContentMask, DispatchPhase, ElementId, Entity, EntityId,
    Hitbox, HitboxBehavior, InteractiveElement as _, IntoElement, KeyDownEvent, LineJoin,
    MouseExitEvent, MouseMoveEvent, ParentElement as _, Path, PathBuilder, PathStyle, Pixels,
    Point, RenderOnce, Rgba, Role, ShapedLine, SharedString, Size, StatefulInteractiveElement as _,
    StrokeOptions, Styled as _, Subscription, TestSupportExt as _, TextAlign, TruncateFrom,
    WeakEntity, Window, canvas, div, linear_color_stop, linear_gradient, point,
    prelude::FluentBuilder as _, px, quad, size, transparent_black,
};

use crate::{
    controls::{focus_mark, keyed_focus},
    curve::{
        BLEND, Column, STRIP, Smooth, auto_top, blend, columns, ease_out, on_scale, place_labels,
        runs, strips,
    },
    tokens::{
        CURVE_BAND_OPACITY, CURVE_FILL_HIGH_OPACITY, CURVE_FILL_OPACITY, StyledText as _, color,
        motion, radius, size as sizes, text,
    },
};

/// How far back a curve of plain values reaches, in seconds.
pub const SPAN: f64 = 300.;
/// How far one press of an arrow key goes, and one of a page key.
const KEY_STEP: f64 = 10.;
const PAGE_STEP: f64 = 60.;
/// The part of a curve's width within which a mark says its name when that place is
/// pointed at. A reading is pointed at from half of it, where nothing is known.
const NEAR: f64 = 0.01;
/// Ends a name that was cut.
const ELLIPSIS: &str = "…";
/// How many seconds a curve glides on at once. More have passed only where it was
/// not looked at.
const MOST: f64 = 11.;
/// Two times that are no further apart are the same.
const SAME: f64 = 1e-3;
/// Points that are nearer than this are joined by a straight line, which looks the
/// same.
const STRAIGHT: Pixels = px(2.);

/// What the time that a curve of `span` seconds shows is called: "최근 5분".
pub fn recent(span: f64) -> String {
    format!("최근 {:.0}분", span / 60.)
}

type HoverHandler = Rc<dyn Fn(Option<f64>, &mut Window, &mut App)>;
type Say = Rc<dyn Fn(Option<Pointing>) -> SharedString>;

/// A value of a curve and when it was read.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CurvePoint {
    /// In seconds, from any moment that is the same for all of the curve.
    pub at: f64,
    /// `None` if there was a reading, but nothing of this.
    pub value: Option<f32>,
    /// Whether nothing is known of the time before it.
    pub after_gap: bool,
}

/// What a curve shows: the time before `now`, which is counted as that of the points
/// is.
#[derive(Clone, Debug, PartialEq)]
pub struct Past {
    pub now: f64,
    /// How far back it reaches, in seconds.
    pub span: f64,
    /// The oldest first. There may be some that are older than what is shown.
    pub points: Rc<[CurvePoint]>,
}

/// A time that is pointed at.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pointing {
    /// How many seconds before now: when the reading there was, if there is one.
    pub ago: f64,
    /// Which of the points it is.
    pub point: Option<usize>,
}

impl Past {
    pub fn new(now: f64, span: f64, points: impl IntoIterator<Item = CurvePoint>) -> Past {
        Past {
            now,
            span,
            points: points.into_iter().collect(),
        }
    }

    /// The reading that was `ago` seconds before now: the nearest one. There is none
    /// where the server was off.
    pub fn pointing(&self, ago: f64) -> Pointing {
        let ago = ago.clamp(0., self.span);
        let at = self.now - ago;
        let from = self.shown().start;
        let next = from + self.points[from..].partition_point(|of| of.at < at);
        let before = next.checked_sub(1).filter(|ix| *ix >= from);
        let after = self.points.get(next);
        let away = |ix: usize| (self.points[ix].at - at).abs();
        let both = before.is_some() && after.is_some_and(|after| !after.after_gap);
        let nearest = before
            .into_iter()
            .chain(after.map(|_| next))
            .min_by(|a, b| away(*a).total_cmp(&away(*b)))
            .filter(|ix| both || away(*ix) <= self.span * NEAR / 2.);
        Pointing {
            ago: nearest.map_or(ago, |ix| (self.now - self.points[ix].at).max(0.)),
            point: nearest,
        }
    }

    /// Those that are not older than what is shown.
    fn shown(&self) -> Range<usize> {
        let from = self.now - self.span - SAME;
        self.points.partition_point(|of| of.at < from)..self.points.len()
    }

    fn values(&self) -> impl Iterator<Item = f32> {
        let shown = self.points[self.shown()].iter();
        let finite = |of: &CurvePoint| of.value.filter(|value| value.is_finite());
        shown.filter_map(finite)
    }

    /// The value of now.
    fn last(&self) -> Option<f32> {
        let last = self.points.last()?;
        last.value
            .filter(|value| last.at >= self.now - SAME && value.is_finite())
    }

    /// About how high it was at `at`, for telling whether something moves.
    fn near(&self, at: f64) -> Option<f32> {
        let next = self.points.partition_point(|of| of.at < at);
        let after = self.points.get(next).filter(|of| !of.after_gap)?;
        let before = &self.points[next.checked_sub(1)?];
        let (from, to) = (before.value?, after.value?);
        let part = (at - before.at) / (after.at - before.at).max(SAME);
        Some(from + (to - from) * part as f32)
    }

    /// Whether it looks the same as it goes on: there is nothing, or one level line.
    fn is_even(&self) -> bool {
        let shown = &self.points[self.shown()];
        let Some(first) = shown.first() else {
            return true;
        };
        let is_whole = first.at <= self.now - self.span + SAME || first.value.is_none();
        let level = |of: &CurvePoint| of.value == first.value;
        let joined = || shown[1..].iter().all(|of| !of.after_gap);
        is_whole && shown.iter().all(level) && (first.value.is_none() || joined())
    }
}

/// Values as far from each other as they can be: the first is as old as [`SPAN`] and the
/// last is now. `None` is a gap.
impl<const N: usize> From<[Option<f32>; N]> for Past {
    fn from(values: [Option<f32>; N]) -> Past {
        let step = SPAN / N.saturating_sub(1).max(1) as f64;
        let point = |(ix, value)| CurvePoint {
            at: ix as f64 * step,
            value,
            after_gap: false,
        };
        Past::new(SPAN, SPAN, values.into_iter().enumerate().map(point))
    }
}

/// The time that is pointed at, by the mouse or by the keyboard.
#[derive(Default)]
struct Pointed {
    /// In seconds before now.
    ago: Option<f64>,
    by_keys: bool,
    /// What hears of it, as of the last frame.
    handler: Option<HoverHandler>,
    /// Lets the keyboard's time go with the focus.
    _blur: Option<Subscription>,
}

/// Points at the time `ago` and tells whoever wants to know, if that is new.
fn point_at(
    pointed: &Entity<Pointed>,
    ago: Option<f64>,
    by_keys: bool,
    window: &mut Window,
    cx: &mut App,
) {
    let handler = pointed.update(cx, |pointed, cx| {
        // A mouse that is elsewhere says nothing of where the keyboard is.
        if !by_keys && ago.is_none() && pointed.by_keys {
            return None;
        }
        pointed.by_keys = by_keys && ago.is_some();
        if pointed.ago == ago {
            return None;
        }
        pointed.ago = ago;
        cx.notify();
        pointed.handler.clone()
    });
    if let Some(handler) = handler {
        handler(ago, window, cx);
    }
}

/// Where a key takes the keyboard from the time `now`, in seconds ago: the arrows go
/// to the next whole step, and none past `span`. `None` if the key is not one for it.
fn walk_to(key: &str, now: Option<f64>, span: f64) -> Option<Option<f64>> {
    // It is shown at the left edge if there is less to see now than there was.
    let from = now.unwrap_or(0.).min(span);
    let steps = from / KEY_STEP;
    let to = match key {
        "left" => ((steps + 1e-6).floor() + 1.) * KEY_STEP,
        "right" => ((steps - 1e-6).ceil() - 1.) * KEY_STEP,
        // As with every slider, up is on to the end.
        "pagedown" => from + PAGE_STEP,
        "pageup" => from - PAGE_STEP,
        "home" => span,
        "end" => 0.,
        // Only when there is something to leave: else it is for whatever is around.
        "escape" if now.is_some() => return Some(None),
        _ => return None,
    };
    Some(Some(to.clamp(0., span)))
}

/// What a curve is told to show, but for its values: which time is at its right edge,
/// and the top of its scale.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct View {
    now: f64,
    top: f32,
}

/// A curve on its way from what it showed to what it is told. It goes on in time: its
/// values stay where they were read, and what is new comes in from the right.
#[derive(Default)]
struct Motion {
    /// What the values it has are of. `None` before it was told of any.
    of: Option<SharedString>,
    from: View,
    to: View,
    /// How long the way takes.
    takes: Duration,
    /// When it set off; `None` while it stands.
    since: Option<Instant>,
    /// How large the curve was drawn last.
    size: Option<Size<Pixels>>,
    /// When the curve was drawn last.
    drawn_at: Option<Instant>,
    /// Whether a refresh of the screen is waited for, to draw the next frame.
    waiting: bool,
    /// Whether the window was not seen at some time since the last frame.
    was_hidden: bool,
    _hidden: Option<Subscription>,
}

impl Motion {
    /// How much of the time of the movement has passed, 1 while it stands.
    fn part(&self, now: Instant) -> f32 {
        self.since.map_or(1., |since| {
            let passed = now.saturating_duration_since(since);
            (passed.as_secs_f32() / self.takes.as_secs_f32().max(1e-3)).min(1.)
        })
    }

    /// What is drawn at `now`.
    fn at(&self, now: Instant) -> View {
        let part = ease_out(self.part(now));
        if part >= 1. {
            return self.to;
        }
        View {
            now: self.from.now + (self.to.now - self.from.now) * f64::from(part),
            top: mix(self.from.top, self.to.top, part),
        }
    }

    /// Takes what the curve is told: it moves there from what it shows, unless that
    /// is to be shown `at_once`. `can_be_seen` tells whether the way between two views
    /// can be seen at all: frames are asked for only where something moves.
    fn tell(
        &mut self,
        to: View,
        of: SharedString,
        at_once: bool,
        can_be_seen: impl FnOnce(View, View) -> bool,
        now: Instant,
    ) {
        let same = self.of.as_ref() == Some(&of);
        let passed = to.now - self.to.now;
        if !same || at_once || !(0. ..=MOST).contains(&passed) {
            self.since = None;
        } else if to != self.to {
            let from = self.at(now);
            // It stands for at least as long as it moved before the next reading comes:
            // a curve that never stood would be drawn anew all the time.
            if passed > 0. {
                self.takes = motion::CURVE.min(Duration::from_secs_f64(passed / 2.));
            }
            self.since = can_be_seen(from, to).then_some(now);
            self.from = from;
        }
        self.to = to;
        self.of = Some(of);
    }
}

/// Draws the next frame at the first refresh of the screen that comes
/// `motion::CURVE_FRAME` or more after the last one: a fast screen refreshes more
/// often than the movement needs.
fn next_frame(state: WeakEntity<Motion>, view: EntityId, window: &Window) {
    window.on_next_frame(move |window, cx| {
        // A curve that is gone, such as that of a page that was left, is not
        // waited for.
        let Some(motion) = state.upgrade() else {
            return;
        };
        let now = cx.background_executor().now();
        let (moving, due) = {
            let motion = motion.read(cx);
            let since = |at| now.saturating_duration_since(at) >= motion::CURVE_FRAME;
            (motion.since.is_some(), motion.drawn_at.is_none_or(since))
        };
        if moving && !due {
            next_frame(state, view, window);
            return;
        }
        motion.update(cx, |motion, _| motion.waiting = false);
        if moving {
            cx.notify(view);
        }
    });
}

/// Something that happened, written below the curve.
#[derive(Clone, Debug, PartialEq)]
pub struct CurveMark {
    /// When, counted as the times of the values are.
    pub at: f64,
    pub label: SharedString,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Scale {
    /// From 0 to 100.
    Percent,
    /// From 0 to the highest value, but at least to `min_top`.
    Auto { min_top: f32 },
}

#[derive(IntoElement)]
pub struct UsageCurve {
    id: ElementId,
    past: Past,
    second: Option<Past>,
    scale: Scale,
    limit: Option<f32>,
    marks: Vec<CurveMark>,
    on_hover: Option<HoverHandler>,
    walk: Option<(SharedString, Say)>,
    moves: Option<SharedString>,
    fill: bool,
}

/// The time that `past` is of, now at the right edge. The line is broken where nothing is
/// known, such as while the server was off. Where the curve is above `limit`, the
/// whole column below it changes its color. Without `marks` there is no row for them.
pub fn usage_curve(
    id: impl Into<ElementId>,
    past: impl Into<Past>,
    limit: Option<f32>,
    marks: Vec<CurveMark>,
) -> UsageCurve {
    UsageCurve {
        id: id.into(),
        past: past.into(),
        second: None,
        scale: Scale::Percent,
        limit,
        marks,
        on_hover: None,
        walk: None,
        moves: None,
        fill: false,
    }
}

impl UsageCurve {
    /// Another curve on the same scale and of the same times: a gray line without
    /// fill.
    pub fn second(mut self, past: impl Into<Past>) -> Self {
        self.second = Some(past.into());
        self
    }

    /// Takes the height that is left where the curve is, and is never lower
    /// than it is without this.
    pub fn fill(mut self) -> Self {
        self.fill = true;
        self
    }

    pub fn scale(mut self, scale: Scale) -> Self {
        self.scale = scale;
        self
    }

    /// Lets the keyboard walk the curve: left and right by ten seconds, with the page
    /// keys by a minute, home and end to the ends, escape back to now, each from the
    /// time the curve points at. It is then read as `name`, with what `say` tells of
    /// what is pointed at, or of now.
    pub fn walk(
        mut self,
        name: impl Into<SharedString>,
        say: impl Fn(Option<Pointing>) -> SharedString + 'static,
    ) -> Self {
        self.walk = Some((name.into(), Rc::new(say)));
        self
    }

    /// Lets the curve glide on to new values instead of jumping to them. `of` names
    /// what the values are of: those of another are shown at once.
    pub fn moves(mut self, of: impl Into<SharedString>) -> Self {
        self.moves = Some(of.into());
        self
    }

    /// Called with how many seconds ago the mouse or the keyboard points at,
    /// whenever that changes, and with `None` when they leave. [`Past::pointing`]
    /// tells of it.
    pub fn on_hover(
        mut self,
        handler: impl Fn(Option<f64>, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_hover = Some(Rc::new(handler));
        self
    }

    fn lines(&self) -> impl Iterator<Item = &Past> {
        [Some(&self.past), self.second.as_ref()]
            .into_iter()
            .flatten()
    }

    fn top(&self) -> f32 {
        let top = match self.scale {
            Scale::Percent => 100.,
            Scale::Auto { min_top } => auto_top(self.lines().flat_map(Past::values), min_top),
        };
        // One that is no number would never be the same as the last.
        if top.is_finite() { top } else { 0. }
    }

    /// Whether anything moves by a pixel or more on the way between two views, of a
    /// curve that is `size` large.
    fn can_be_seen(&self, from: View, to: View, size: Size<Pixels>) -> bool {
        let by = (to.now - from.now) / self.past.span * f64::from(f32::from(size.width));
        let is_even = self.marks.is_empty() && self.lines().all(Past::is_even);
        let height = f32::from(size.height);
        let up = |value: Option<f32>, top| on_scale(value, top).map(|y| y / 100. * height);
        let mut dots = self.lines().filter_map(|line| {
            let was = up(line.near(from.now), from.top)?;
            Some((up(line.last(), to.top)? - was).abs())
        });
        from.top != to.top || (by >= 1. && !is_even) || dots.any(|by| by >= 1.)
    }

    /// What is drawn this frame: on the way to the values, if the curve moves.
    /// Asks for the next one as long as it does.
    fn drawn(&self, motion: Option<&Entity<Motion>>, window: &mut Window, cx: &mut App) -> View {
        let to = View {
            now: self.past.now,
            top: self.top(),
        };
        let Some((state, of)) = motion.zip(self.moves.as_ref()) else {
            return to;
        };
        // One that reaches further back is another curve.
        let of = format!("{of} {}", self.past.span).into();
        let now = cx.background_executor().now();
        let seen = window.is_visible();
        let still = cx.reduce_motion();
        let (drawn, asks) = state.update(cx, |motion, _| {
            let at_once = still || !seen || std::mem::take(&mut motion.was_hidden);
            let size = motion.size;
            let can_be_seen = |from, to| size.is_none_or(|size| self.can_be_seen(from, to, size));
            motion.tell(to, of, at_once, can_be_seen, now);
            let drawn = motion.at(now);
            if motion.part(now) >= 1. {
                motion.since = None;
            }
            motion.drawn_at = Some(now);
            let asks = motion.since.is_some() && !motion.waiting;
            motion.waiting |= asks;
            (drawn, asks)
        });
        if asks {
            next_frame(state.downgrade(), window.current_view(), window);
        }
        drawn
    }

    fn spoken(&self) -> String {
        let one = |past: &Past| {
            let shown = |value: f32| match self.scale {
                Scale::Percent => on_scale(Some(value), 100.),
                Scale::Auto { .. } => Some(value),
            };
            let say = |value: f32| match self.scale {
                Scale::Percent => format!("{value:.0}"),
                Scale::Auto { .. } => {
                    let text = format!("{value:.1}");
                    text.strip_suffix(".0").map(str::to_owned).unwrap_or(text)
                }
            };
            let highest = past.values().filter_map(shown).reduce(f32::max)?;
            let now = past.last().and_then(shown).map_or("값 없음".into(), say);
            Some(format!("지금 {now}, 최고 {}", say(highest)))
        };
        let first = one(&self.past).unwrap_or("기록 없음".into());
        let recent = recent(self.past.span);
        match self.second.as_ref().and_then(one) {
            Some(second) => format!("{recent}, {first}, 둘째 선은 {second}"),
            None => format!("{recent}, {first}"),
        }
    }
}

impl RenderOnce for UsageCurve {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let focus = self.walk.is_some().then(|| {
            keyed_focus(&self.id, window, cx)
                .tab_index(0)
                .tab_stop(true)
        });
        let pointed = window.use_keyed_state((self.id.clone(), "pointed"), cx, |window, cx| {
            let _blur = focus.as_ref().map(|focus| {
                cx.on_blur(focus, window, |pointed: &mut Pointed, window, cx| {
                    if !std::mem::take(&mut pointed.by_keys) {
                        return;
                    }
                    pointed.ago = None;
                    cx.notify();
                    if let Some(handler) = pointed.handler.clone() {
                        handler(None, window, cx);
                    }
                })
            });
            Pointed {
                _blur,
                ..Pointed::default()
            }
        });
        let shown = pointed.read(cx).ago.map(|ago| self.past.pointing(ago));
        let on_hover = self.on_hover.clone();
        pointed.update(cx, |pointed, _| pointed.handler = on_hover);
        let name = match &self.walk {
            Some((name, _)) => name.clone(),
            None => self.spoken().into(),
        };
        let motion = self.moves.is_some().then(|| {
            window.use_keyed_state((self.id.clone(), "motion"), cx, |window, cx| {
                let _hidden = cx.observe_window_visibility(
                    window,
                    |motion: &mut Motion, visibility, _, _| {
                        motion.was_hidden |= !visibility.is_visible();
                    },
                );
                Motion {
                    _hidden: Some(_hidden),
                    ..Motion::default()
                }
            })
        });
        let drawn = self.drawn(motion.as_ref(), window, cx);
        let said = self.walk.as_ref().map(|(_, say)| say(shown));
        let limit = self.limit.map(|limit| limit / drawn.top * 100.);
        let (now, span) = (self.past.now, self.past.span);
        let lines = [Some(self.past), self.second];
        let mut marks = self.marks;
        marks.retain(|mark| (now - span - SAME..=now + SAME).contains(&mark.at));
        marks.sort_by(|a, b| a.at.total_cmp(&b.at));
        let below = if marks.is_empty() {
            Pixels::ZERO
        } else {
            sizes::CURVE_MARKS
        };
        let height = sizes::CURVE + below;
        let fill = self.fill;

        let names = window.use_keyed_state((self.id.clone(), "names"), cx, |_, _| Names::default());
        let mouse = pointed.clone();
        let drawing = canvas(
            {
                let marks = marks.clone();
                move |bounds, window, cx| {
                    let width = bounds.size.width;
                    if let Some(motion) = motion {
                        let size = size(width, bounds.size.height - below);
                        motion.update(cx, |motion, _| motion.size = Some(size));
                    }
                    let at = shown.map(|shown| now - shown.ago);
                    let labels = names.update(cx, |names, _| {
                        names.labels(&marks, at, (drawn.now, span), width, window)
                    });
                    (window.insert_hitbox(bounds, HitboxBehavior::Normal), labels)
                }
            },
            move |bounds, (hitbox, labels): (Hitbox, Vec<Label>), window, cx| {
                let size = size(bounds.size.width, bounds.size.height - below);
                let plot = Plot(Bounds::new(bounds.origin, size), span as f32);
                if plot.0.size.width <= Pixels::ZERO {
                    return;
                }
                let column = span * f64::from(sizes::CURVE_COLUMN / plot.0.size.width);
                let lines: Vec<Line> = lines
                    .into_iter()
                    .flatten()
                    .enumerate()
                    // Only the first line is colored by the limit.
                    .map(|(ix, past)| Line::new(past, drawn, column, limit.filter(|_| ix == 0)))
                    .collect();
                // What the fill and the line of the first one are painted in.
                let own: Vec<(&Run, Vec<Strip>)> = lines[0]
                    .runs
                    .iter()
                    .map(|run| (run, run.strips(plot, window)))
                    .collect();
                for (run, strips) in &own {
                    run.paint_fill(plot, strips, window);
                }
                for run in lines.iter().skip(1).flat_map(|line| &line.runs) {
                    let strips = run.strips(plot, window);
                    run.paint_band(plot, &strips, |_| color::DIM, window);
                    run.paint_line(plot, &strips, |_| color::DIM, window);
                }
                for (run, strips) in &own {
                    run.paint_band(plot, strips, line_color, window);
                    run.paint_line(plot, strips, line_color, window);
                }
                paint_pointed(plot, &lines, shown, drawn.now, window);
                paint_marks(plot, &marks, drawn.now, labels, window, cx);

                let past = lines.into_iter().next().map(|line| line.past);
                let report = Rc::new(move |ago, window: &mut Window, cx: &mut App| {
                    point_at(&mouse, ago, false, window, cx);
                });
                window.on_mouse_event({
                    let report = report.clone();
                    move |event: &MouseMoveEvent, phase, window, cx| {
                        if phase == DispatchPhase::Bubble {
                            let at = drawn.now - span + f64::from(plot.time(event.position.x));
                            let past = past.as_ref().filter(|_| hitbox.is_hovered(window));
                            let ago = past.map(|past| past.pointing(past.now - at).ago);
                            report(ago, window, cx);
                        }
                    }
                });
                window.on_mouse_event(move |_: &MouseExitEvent, phase, window, cx| {
                    if phase == DispatchPhase::Bubble {
                        report(None, window, cx);
                    }
                });
            },
        );

        let walked = focus.is_some();
        div()
            .id(self.id)
            .test_support()
            .role(if walked { Role::Slider } else { Role::Image })
            .aria_label(name)
            .relative()
            .w_full()
            .map(|this| {
                if fill {
                    this.flex_1().min_h(height)
                } else {
                    this.h(height).flex_none()
                }
            })
            .text(text::CAPTION)
            .text_color(color::DIM)
            // Over the whole box, also where its height is what was left.
            .child(drawing.absolute().top_0().left_0().size_full())
            .when_some(said, |this, said| {
                this.aria_value(said)
                    .aria_min_numeric_value(0.)
                    .aria_max_numeric_value(span)
                    .aria_numeric_value(span - shown.map_or(0., |shown| shown.ago))
            })
            .when_some(focus, |this, focus| {
                this.track_focus(&focus)
                    .on_key_down(move |event: &KeyDownEvent, window, cx| {
                        if event.keystroke.modifiers.modified() {
                            return;
                        }
                        let now = pointed.read(cx).ago;
                        let Some(to) = walk_to(event.keystroke.key.as_str(), now, span) else {
                            return;
                        };
                        cx.stop_propagation();
                        point_at(&pointed, to, true, window, cx);
                    })
                    .children(focus_mark(&focus, radius::CONTROL, window))
            })
    }
}

/// From seconds since the left edge and percent to the window: where the curve is, and
/// how many seconds it is wide.
#[derive(Clone, Copy)]
struct Plot(Bounds<Pixels>, f32);

impl Plot {
    fn x(self, time: f32) -> Pixels {
        self.0.left() + self.0.size.width * (time / self.1)
    }

    fn time(self, x: Pixels) -> f32 {
        (x - self.0.left()) / self.0.size.width * self.1
    }

    fn y(self, percent: f32) -> Pixels {
        self.0.bottom() - self.0.size.height * (percent / 100.)
    }
}

fn mix(from: f32, to: f32, part: f32) -> f32 {
    from + (to - from) * part
}

fn line_color(part: f32) -> Rgba {
    let (from, to) = (color::BAR, color::WAIT);
    Rgba {
        r: mix(from.r, to.r, part),
        g: mix(from.g, to.g, part),
        b: mix(from.b, to.b, part),
        a: 1.,
    }
}

fn fill_color(part: f32) -> Rgba {
    Rgba {
        a: mix(CURVE_FILL_OPACITY, CURVE_FILL_HIGH_OPACITY, part),
        ..line_color(part)
    }
}

/// Where a time is drawn while `now` is at the right edge, in seconds from the left
/// one, which is `span` before: never past the right one.
fn place(at: f64, now: f64, span: f64) -> f32 {
    (span - (now - at)).min(span) as f32
}

/// A line of the curve as it is drawn, in percent of the scale.
struct Line {
    past: Past,
    top: f32,
    /// Its parts without a gap.
    runs: Vec<Run>,
}

impl Line {
    /// Of `past` as `view` shows it, where a column is `column` seconds wide.
    fn new(past: Past, view: View, column: f64, limit: Option<f32>) -> Self {
        #[cfg(test)]
        tests::record_made(0);
        // The one before the left edge says how the curve comes in there.
        let left = view.now - past.span;
        let blend = past.span as f32 * BLEND;
        let strip = past.span as f32 * STRIP;
        let from = past.points.partition_point(|of| of.at < left);
        let points = &past.points[from.saturating_sub(1)..];
        let value = |of: &CurvePoint| on_scale(of.value, view.top);
        let runs = runs(points.iter().map(|of| (value(of), of.after_gap)))
            .into_iter()
            .map(|run| {
                let own = points[run].iter();
                let own: Vec<(f64, f32)> = own.filter_map(|of| Some((of.at, value(of)?))).collect();
                let drawn = columns(&own, left, column);
                let seen = drawn.partition_point(|of| of.at < left);
                let line = |columns: &[Column], value: fn(&Column) -> f32| {
                    let points = columns.iter().map(|of| ((of.at - left) as f32, value(of)));
                    let (x, v) = points.unzip();
                    Smooth::new(x, v)
                };
                let curve = line(&drawn, |of| of.mean);
                // What only leads the line in is in no band, and warns of nothing.
                let seen = &drawn[seen..];
                let band = seen.iter().any(|of| of.low < of.high);
                let band = band.then(|| (line(seen, |of| of.low), line(seen, |of| of.high)));
                // Also where only a peak is.
                let highest = line(seen, |of| of.high);
                let over = limit.map_or(Vec::new(), |limit| highest.over(limit, strip));
                Run {
                    curve,
                    band,
                    over,
                    blend,
                }
            })
            .collect();
        Self {
            past,
            top: view.top,
            runs,
        }
    }

    /// The height of one of its points.
    fn value(&self, point: usize) -> Option<f32> {
        on_scale(self.past.points.get(point)?.value, self.top)
    }
}

/// A part of the curve without a gap. Times in here are from the left edge, before
/// which it can begin.
struct Run {
    curve: Smooth,
    /// The lowest and the highest values, where the curve is their mean.
    band: Option<(Smooth, Smooth)>,
    /// Where it is above the limit.
    over: Vec<(f32, f32)>,
    /// Over how many seconds the color changes beside that.
    blend: f32,
}

/// A piece to paint: from one device pixel to another, and how far the color
/// is towards the warning color at both.
struct Strip {
    x: (Pixels, Pixels),
    part: (f32, f32),
}

impl Run {
    fn part(&self, time: f32) -> f32 {
        blend(time, &self.over, self.blend)
    }

    /// The height at a time, if this part is there.
    fn value(&self, time: f32) -> Option<f32> {
        (self.curve.start()..=self.curve.end())
            .contains(&time)
            .then(|| self.curve.value(time))
    }

    /// Edges are whole device pixels, so that no pixel belongs to two strips
    /// and the seam between them cannot be seen.
    fn strips(&self, plot: Plot, window: &Window) -> Vec<Strip> {
        #[cfg(test)]
        tests::record_made(1);
        // Only what is within the curve: a moving one reaches past its edges.
        let from = self.curve.start().max(0.);
        let to = self.curve.end().min(plot.1);
        if from >= to {
            return Vec::new();
        }
        strips(from, to, &self.over, self.blend, plot.1 * STRIP)
            .into_iter()
            .filter_map(|(from, to)| {
                let snap = |time| window.pixel_snap(plot.x(time));
                let (left, right) = (snap(from), snap(to));
                let middle = self.part((from + to) / 2.);
                let level = self.part(from) == middle && self.part(to) == middle;
                let part = |x| {
                    if level {
                        middle
                    } else {
                        self.part(plot.time(x))
                    }
                };
                (left < right).then(|| Strip {
                    x: (left, right),
                    part: (part(left), part(right)),
                })
            })
            .collect()
    }

    /// Adds the curve between two places to a path that is at the first one.
    fn trace(&self, plot: Plot, from: Pixels, to: Pixels, path: &mut PathBuilder) {
        let (start, end) = (plot.time(from), plot.time(to));
        // Slopes are percent per second here and pixels per pixel there.
        let steepness = -(plot.0.size.height / 100.) / (plot.0.size.width / plot.1);
        let slope = |time| self.curve.slope(time) * steepness;
        let times = &self.curve.x;
        let first = times.partition_point(|time| *time <= start);
        let between = times[first..].iter().take_while(|time| **time < end);
        let mut last = (self.point(plot, from), start);
        for (x, time) in between
            .map(|time| (plot.x(*time), *time))
            .chain([(to, end)])
        {
            let next = (self.point(plot, x), time);
            if next.0.x - last.0.x < STRAIGHT {
                path.line_to(next.0);
            } else {
                let third = (next.0.x - last.0.x) / 3.;
                path.cubic_bezier_to(
                    next.0,
                    point(last.0.x + third, last.0.y + third * slope(last.1)),
                    point(next.0.x - third, next.0.y - third * slope(next.1)),
                );
            }
            last = next;
        }
    }

    fn point(&self, plot: Plot, x: Pixels) -> Point<Pixels> {
        point(x, plot.y(self.curve.value(plot.time(x))))
    }

    fn paint_fill(&self, plot: Plot, strips: &[Strip], window: &mut Window) {
        for &Strip { x, part } in strips {
            let bottom = plot.0.bottom();
            let mut path = PathBuilder::fill();
            path.move_to(point(x.0, bottom));
            path.line_to(self.point(plot, x.0));
            self.trace(plot, x.0, x.1, &mut path);
            path.line_to(point(x.1, bottom));
            path.close();
            if let Ok(path) = path.build() {
                paint_path(path, gradient(part, (0., 1.), fill_color), window);
            }
        }
    }

    fn paint_band(
        &self,
        plot: Plot,
        strips: &[Strip],
        color: impl Fn(f32) -> Rgba + Copy,
        window: &mut Window,
    ) {
        let Some((low, high)) = &self.band else {
            return;
        };
        let faint = |part| Rgba {
            a: CURVE_BAND_OPACITY,
            ..color(part)
        };
        for &Strip { x, part } in strips {
            // There is none on the way in from before the left edge.
            let (from, to) = (plot.time(x.0).max(low.start()), plot.time(x.1));
            if from >= to {
                continue;
            }
            let first = low.x.partition_point(|time| *time <= from);
            let last = low.x.partition_point(|time| *time < to).max(first);
            let between = low.x[first..last].iter().copied();
            let times: Vec<f32> = [from].into_iter().chain(between).chain([to]).collect();
            let at = |of: &Smooth, time: f32| point(plot.x(time), plot.y(of.value(time)));
            let mut path = PathBuilder::fill();
            path.move_to(at(high, from));
            for time in &times[1..] {
                path.line_to(at(high, *time));
            }
            for time in times.iter().rev() {
                path.line_to(at(low, *time));
            }
            path.close();
            if let Ok(path) = path.build() {
                paint_path(path, gradient(part, (0., 1.), faint), window);
            }
        }
    }

    fn paint_line(
        &self,
        plot: Plot,
        strips: &[Strip],
        color: impl Fn(f32) -> Rgba + Copy,
        window: &mut Window,
    ) {
        let (start, end) = (self.curve.start(), self.curve.end());
        if let [value] = self.curve.v[..] {
            if (0. ..=plot.1).contains(&start) {
                let at = point(plot.x(start), plot.y(value));
                paint_dot(at, sizes::CURVE_LONE_DOT, color(self.part(start)), window);
            }
            return;
        }
        let line = sizes::CURVE_LINE;
        let ends = (plot.x(start.max(0.)), plot.x(end.min(plot.1)));
        for &Strip { x, part } in strips {
            // A stroke ends at a right angle to itself, not at a column of
            // pixels. So each piece is longer than its strip and cut to it.
            let from = (x.0 - line).max(ends.0);
            let to = (x.1 + line).min(ends.1);
            // The level ends are never seen. They fix how wide the path is,
            // which is what a gradient is measured by.
            let (left, right) = (from - line * 2., to + line * 2.);
            let mut path = PathBuilder::stroke(line).with_style(PathStyle::Stroke(StrokeOptions {
                line_width: line.into(),
                line_join: LineJoin::Round,
                ..Default::default()
            }));
            let start = self.point(plot, from);
            path.move_to(point(left, start.y));
            path.line_to(start);
            self.trace(plot, from, to, &mut path);
            path.line_to(point(right, self.point(plot, to).y));
            let Ok(path) = path.build() else {
                continue;
            };
            let stop = |x: Pixels| (x - left) / (right - left);
            let color = gradient(part, (stop(x.0), stop(x.1)), color);
            let strip = Bounds::from_corners(
                point(x.0, plot.0.top() - line),
                point(x.1, plot.0.bottom() + line),
            );
            window.with_content_mask(Some(ContentMask { bounds: strip }), |window| {
                paint_path(path, color, window);
            });
        }
    }
}

fn paint_path(path: Path, color: Background, window: &mut Window) {
    #[cfg(test)]
    tests::record_path(&path, window);
    window.paint_path(path, color);
}

/// One color, or two at `stops` of the width of what is painted.
fn gradient(part: (f32, f32), stops: (f32, f32), color: impl Fn(f32) -> Rgba) -> Background {
    if part.0 == part.1 {
        color(part.0).into()
    } else {
        linear_gradient(
            90.,
            linear_color_stop(color(part.0), stops.0),
            linear_color_stop(color(part.1), stops.1),
        )
    }
}

fn paint_dot(center: Point<Pixels>, diameter: Pixels, color: Rgba, window: &mut Window) {
    window.paint_quad(quad(
        Bounds::centered_at(center, size(diameter, diameter)),
        diameter / 2.,
        color,
        Pixels::ZERO,
        transparent_black(),
        BorderStyle::default(),
    ));
}

/// Dots on the values of what is pointed at, or on those of now, on a curve with
/// `now` at its right edge. Those of now sit on the curve as it is drawn.
fn paint_pointed(
    plot: Plot,
    lines: &[Line],
    shown: Option<Pointing>,
    now: f64,
    window: &mut Window,
) {
    let shown = shown.filter(|shown| shown.ago > SAME);
    let time = match (shown, lines.first()) {
        (Some(shown), Some(line)) => place(line.past.now - shown.ago, now, line.past.span),
        _ => plot.1,
    };
    let x = plot.x(time);
    if shown.is_some() {
        let line = Bounds::from_corners(
            point(x - sizes::CURVE_POINTER / 2., plot.0.top()),
            point(x + sizes::CURVE_POINTER / 2., plot.0.bottom()),
        );
        window.paint_quad(gpui_kit::fill(line, color::OVER));
    }
    // The first line lies on top, and its dot too.
    for line in lines.iter().rev() {
        // A time without a value has no dot, whatever is drawn where it would be.
        let own = match shown {
            Some(shown) => shown.point.and_then(|point| line.value(point)),
            None => on_scale(line.past.last(), line.top),
        };
        let Some(own) = own else {
            continue;
        };
        // A value that is new after a gap has no curve to it yet, and is shown
        // at its height at once.
        let on_curve = || line.runs.iter().find_map(|run| run.value(time));
        let height = match shown {
            Some(_) => own,
            None => on_curve().unwrap_or(own),
        };
        paint_dot(
            point(x, plot.y(height)),
            sizes::CURVE_DOT,
            color::TEXT,
            window,
        );
    }
}

/// The marks that stand together: a name is of all that are so near that their dots
/// nearly touch, `near` seconds. They are in the order of time.
fn together(marks: &[CurveMark], near: f64) -> impl Iterator<Item = &[CurveMark]> {
    let mut left = marks;
    std::iter::from_fn(move || {
        let first = left.first()?.at;
        let count = left.partition_point(|mark| mark.at <= first + near);
        let (group, rest) = left.split_at(count);
        left = rest;
        Some(group)
    })
}

/// A name below the curve, and where it starts.
struct Label {
    line: ShapedLine,
    x: Pixels,
}

/// The names below the curve as they were shaped last. Shaping costs more than
/// the rest of a frame of a moving curve, and they stay as they are while it
/// moves.
#[derive(Default)]
struct Names {
    /// What they were shaped of: the marks, which of them are pointed at, the width and
    /// the seconds in it.
    of: Option<(Vec<CurveMark>, Option<usize>, Pixels, f64)>,
    /// With the time of each, the oldest first.
    lines: Vec<(f64, ShapedLine)>,
    /// The one of those pointed at, which gets its place first.
    first: Option<usize>,
}

impl Names {
    /// Where the names go, of a curve with `now` at its right edge and `span` seconds
    /// wide. `at` is the time
    /// that is pointed at.
    fn labels(
        &mut self,
        marks: &[CurveMark],
        at: Option<f64>,
        (now, span): (f64, f64),
        width: Pixels,
        window: &Window,
    ) -> Vec<Label> {
        let within = span * NEAR;
        let shown = at.and_then(|at| {
            let away = |group: &[CurveMark]| {
                let each = group.iter().map(|mark| (mark.at - at).abs());
                each.fold(f64::MAX, f64::min)
            };
            let near = together(marks, within)
                .enumerate()
                .map(|(ix, of)| (ix, away(of)));
            let nearest = near.min_by(|a, b| a.1.total_cmp(&b.1));
            nearest
                .filter(|(_, away)| *away <= within)
                .map(|(ix, _)| ix)
        });
        let is_shaped = self
            .of
            .as_ref()
            .is_some_and(|of| (&of.0[..], of.1, of.2, of.3) == (marks, shown, width, span));
        if !is_shaped {
            (self.lines, self.first) = shape_names(marks, shown, within, width, window);
            self.of = Some((marks.to_vec(), shown, width, span));
        }
        let places: Vec<(f32, f32)> = self
            .lines
            .iter()
            .map(|(at, line)| {
                let x = width * (place(*at, now, span) / span as f32) - sizes::CURVE_MARK_DOT / 2.;
                (x.into(), line.width.into())
            })
            .collect();
        let gap = sizes::CURVE_MARK_GAP.into();
        place_labels(&places, self.first, width.into(), gap)
            .into_iter()
            .map(|(ix, x)| Label {
                line: self.lines[ix].1.clone(),
                x: px(x),
            })
            .collect()
    }
}

/// The names that fit, of `marks` in the order of time, each with its time, and which
/// of them is that of those pointed at, the group `shown`. That one says all of its
/// names, or as many as fit and how many more there are. A name that does not fit is
/// shortened. The count tells that more names stand there, so its room is reserved
/// first, even if the name alone would have fit. If the shortened name with its count
/// does not fit, try "…" with the count, then "…" alone. If none of those lines fit,
/// show no name.
fn shape_names(
    marks: &[CurveMark],
    shown: Option<usize>,
    near: f64,
    width: Pixels,
    window: &Window,
) -> (Vec<(f64, ShapedLine)>, Option<usize>) {
    let style = window.text_style();
    let shape = |text: String| {
        #[cfg(test)]
        tests::record_made(2);
        let run = style.to_run(text.len());
        window
            .text_system()
            .shape_line(text.into(), text::CAPTION.size, &[run], None)
    };
    // The start of `name` with "…" and `more`. The wrapper adds up rounded
    // widths of single letters, so its answer can still be too wide, and is
    // asked again with less room until the whole line fits.
    let shorten = |name: &str, more: &str| {
        let mut wrapper = window
            .text_system()
            .line_wrapper(style.font(), text::CAPTION.size);
        let name = SharedString::from(name.to_owned());
        let mut room = width - shape(more.to_owned()).width;
        while room > Pixels::ZERO {
            let (short, _) =
                wrapper.truncate_line(name.clone(), room, ELLIPSIS, &[], TruncateFrom::End);
            if short == ELLIPSIS {
                break;
            }
            let line = shape(format!("{short}{more}"));
            if line.width <= width {
                return Some(line);
            }
            room -= (line.width - width).max(px(1.));
        }
        if !more.is_empty() {
            let line = shape(format!("{ELLIPSIS}{more}"));
            if line.width <= width {
                return Some(line);
            }
        }
        Some(shape(ELLIPSIS.into())).filter(|line| line.width <= width)
    };
    let mut lines = Vec::new();
    let mut first = None;
    for (ix, group) in together(marks, near).enumerate() {
        // A line of text cannot hold a line break.
        let mut names: Vec<String> = group
            .iter()
            .rev()
            .map(|mark| mark.label.replace(['\r', '\n'], " "))
            .collect();
        if shown != Some(ix) {
            names.truncate(1);
        }
        let more = |count| match names.len() - count {
            0 => String::new(),
            more => format!(" 외 {more}개"),
        };
        let line = (1..=names.len())
            .rev()
            .map(|count| shape(names[..count].join(", ") + &more(count)))
            .find(|line| line.width <= width)
            .or_else(|| shorten(&names[0], &more(1)));
        if let Some(line) = line {
            if shown == Some(ix) {
                first = Some(lines.len());
            }
            lines.push((group[group.len() - 1].at, line));
        }
    }
    (lines, first)
}

fn paint_marks(
    plot: Plot,
    marks: &[CurveMark],
    now: f64,
    labels: Vec<Label>,
    window: &mut Window,
    cx: &mut App,
) {
    let below = plot.0.bottom_left();
    // The dots are on the time they stand for, so the first and the last one
    // reach half over the edge, like the dot on the curve. Only names are cut.
    let mut last = None;
    for mark in marks {
        let x = plot.x(place(mark.at, now, f64::from(plot.1)));
        // Many at one time are one dot.
        if last.is_some_and(|last| x - last < px(1.)) {
            continue;
        }
        last = Some(x);
        let center = point(
            x,
            below.y + sizes::CURVE_MARK_DOT_TOP + sizes::CURVE_MARK_DOT / 2.,
        );
        paint_dot(center, sizes::CURVE_MARK_DOT, color::DIM, window);
    }
    let row = Bounds::new(below, size(plot.0.size.width, sizes::CURVE_MARKS));
    window.with_content_mask(Some(ContentMask { bounds: row }), |window| {
        for Label { line, x } in labels {
            let origin = below + point(x, sizes::CURVE_MARK_TEXT_TOP);
            #[cfg(test)]
            tests::record_name(&line, origin, window);
            // Fails only when a glyph cannot be drawn; the curve is still
            // useful.
            let _ = line.paint(
                origin,
                text::CAPTION.line,
                TextAlign::Left,
                None,
                window,
                cx,
            );
        }
    });
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use gpui_kit::{
        AppContext as _, Context, Modifiers, Primitive, Render, TestAppContext, VisualTestContext,
        test::TestWindowExt as _,
    };

    use super::*;

    /// GPUI lets tests see painted quads only, so paths and names are written
    /// down here on their way to it. Areas are what is left after clipping.
    #[derive(Default)]
    struct Painted {
        paths: Vec<Bounds<Pixels>>,
        names: Vec<(String, Bounds<Pixels>, Bounds<Pixels>)>,
    }

    thread_local! {
        static PAINTED: RefCell<Painted> = RefCell::default();
        /// How often runs, strips and names were made.
        static MADE: RefCell<[usize; 3]> = RefCell::default();
    }

    pub(super) fn record_made(what: usize) {
        MADE.with_borrow_mut(|made| made[what] += 1);
    }

    pub(super) fn record_path(path: &Path, window: &Window) {
        let scale = window.scale_factor();
        let mask = window.content_mask();
        let painted = gpui_kit::PaintedPath::new(path.clone(), scale, mask, color::BAR.into());
        let area = Primitive::from(painted)
            .bounds()
            .map(|part| px(part.0 / scale));
        PAINTED.with_borrow_mut(|all| all.paths.push(area.intersect(&mask.bounds)));
    }

    pub(super) fn record_name(line: &ShapedLine, origin: Point<Pixels>, window: &Window) {
        let area = Bounds::new(origin, size(line.width, text::CAPTION.line));
        let name = line.text.to_string();
        let mask = window.content_mask().bounds;
        PAINTED.with_borrow_mut(|all| all.names.push((name, area, mask)));
    }

    struct Page<F>(f32, F);

    impl<F: Fn() -> UsageCurve + 'static> Render for Page<F> {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
                .size_full()
                .child(div().w(px(self.0)).child((self.1)()))
        }
    }

    /// Ten pixels a value, of sixty.
    const WIDTH: f32 = 590.;

    /// Everything painted in one frame.
    fn paint(cx: &mut TestAppContext, curve: impl Fn() -> UsageCurve + 'static) -> Painted {
        paint_in(cx, [WIDTH], curve).remove(0)
    }

    /// The same in charts of several widths, one after the other.
    fn paint_in(
        cx: &mut TestAppContext,
        widths: impl IntoIterator<Item = f32>,
        curve: impl Fn() -> UsageCurve + 'static,
    ) -> Vec<Painted> {
        paint_pointed(cx, widths, None, curve)
    }

    /// The same with the mouse on the step `pointed` of each of them.
    fn paint_pointed(
        cx: &mut TestAppContext,
        widths: impl IntoIterator<Item = f32>,
        pointed: Option<usize>,
        curve: impl Fn() -> UsageCurve + 'static,
    ) -> Vec<Painted> {
        cx.update(crate::init);
        let window = cx.open_window(size(px(800.), px(300.)), |_, _| Page(WIDTH, curve));
        widths
            .into_iter()
            .map(|width| {
                window
                    .update(cx, |page, _, cx| {
                        page.0 = width;
                        cx.notify();
                    })
                    .unwrap();
                if let Some(step) = pointed {
                    cx.update_window(window.into(), |_, window, cx| window.render_frame(cx))
                        .unwrap();
                    let at = point(px(width * step as f32 / 59.), px(20.));
                    VisualTestContext::from_window(window.into(), cx).simulate_mouse_move(
                        at,
                        None,
                        Modifiers::default(),
                    );
                }
                cx.update_window(window.into(), |_, window, cx| {
                    PAINTED.take();
                    window.refresh();
                    window.render_frame(cx);
                    PAINTED.take()
                })
                .unwrap()
            })
            .collect()
    }

    #[gpui_kit::test]
    fn nothing_is_painted_in_a_gap(cx: &mut TestAppContext) {
        for gap in [None, Some(f32::NAN), Some(f32::INFINITY)] {
            let mut values = [Some(90.); 60];
            values[10] = Some(20.);
            values[21..30].fill(gap);
            let painted = paint(cx, move || {
                usage_curve("cpu", values, Some(75.), vec![]).second(values)
            });
            // Edges of paths are soft, by one pixel.
            let (from, to) = (px(201.), px(299.));
            for area in &painted.paths {
                assert!(
                    area.right() <= from || area.left() >= to,
                    "{gap:?}: painted {area:?}"
                );
            }
            let ends = |area: &&Bounds<Pixels>| area.right() >= px(199.) && area.right() <= from;
            let starts = |area: &&Bounds<Pixels>| area.left() >= to && area.left() <= px(301.);
            // Fill, line and second line.
            assert_eq!(painted.paths.iter().filter(ends).count(), 3);
            assert_eq!(painted.paths.iter().filter(starts).count(), 3);
        }
    }

    /// Sixty values that are now `by` values further on.
    fn past(values: [Option<f32>; 60], by: usize) -> Past {
        let on = by as f64 * SPAN / 59.;
        let mut past = Past::from(values);
        past.now += on;
        for point in Rc::make_mut(&mut past.points) {
            point.at += on;
        }
        past
    }

    /// Paths and names of each frame of a curve that goes from `from` to `to`, a
    /// value later, at these times after it was told.
    fn paint_way(
        cx: &mut TestAppContext,
        from: [Option<f32>; 60],
        to: [Option<f32>; 60],
        times: &[u64],
    ) -> Vec<Painted> {
        cx.update(crate::init);
        let told = std::rc::Rc::new(std::cell::Cell::new((from, 1)));
        let window = cx.open_window(size(px(800.), px(300.)), {
            let told = told.clone();
            move |_, _| {
                Page(WIDTH, move || {
                    let (values, step) = told.get();
                    usage_curve("cpu", past(values, step), Some(75.), vec![])
                        .second(past(values, step))
                        .moves("a")
                })
            }
        });
        let frame = |cx: &mut TestAppContext| {
            cx.update_window(window.into(), |_, window, cx| {
                PAINTED.take();
                window.render_frame(cx);
                PAINTED.take()
            })
            .unwrap()
        };
        frame(cx);
        told.set((to, 2));
        frame(cx);
        let mut passed = 0;
        times
            .iter()
            .map(|&time| {
                cx.executor()
                    .advance_clock(std::time::Duration::from_millis(time - passed));
                passed = time;
                frame(cx)
            })
            .collect()
    }

    #[gpui_kit::test]
    fn a_curve_on_its_way_stays_in_its_box_and_out_of_gaps(cx: &mut TestAppContext) {
        let mut from = [Some(90.); 60];
        from[0] = Some(20.);
        from[21..30].fill(None);
        let mut to = from;
        to.rotate_left(1);
        to[59] = Some(30.);
        let times = [0, 50, 150, 600];
        for (time, painted) in times.iter().zip(paint_way(cx, from, to, &times)) {
            assert!(!painted.paths.is_empty());
            // The gap goes to the left with the curve. Edges of paths are soft,
            // by one pixel.
            let shift = if *time == 600 { 0. } else { 10. };
            let (from, to) = (px(191. + shift), px(289.));
            for area in &painted.paths {
                assert!(
                    area.left() >= px(-1.) && area.right() <= px(WIDTH + 1.),
                    "at {time} ms: {area:?}"
                );
                assert!(
                    area.right() <= from || area.left() >= to,
                    "at {time} ms in the gap: {area:?}"
                );
            }
        }
    }

    /// What was worked out in the frames of a curve with names that moves: in
    /// each, how often its runs, their strips and the names were made.
    #[gpui_kit::test]
    fn a_frame_makes_each_thing_once(cx: &mut TestAppContext) {
        cx.update(crate::init);
        let told = std::rc::Rc::new(std::cell::RefCell::new((0, "가", WIDTH)));
        let window = cx.open_window(size(px(800.), px(300.)), {
            let told = told.clone();
            move |_, _| {
                Page(WIDTH, move || {
                    let (by, name, _) = *told.borrow();
                    let marks = vec![mark(30, name)];
                    usage_curve("cpu", past([Some(50.); 60], by), None, marks)
                        .second(past([Some(50.); 60], by))
                        .moves("a")
                })
            }
        });
        let frame = |cx: &mut TestAppContext| {
            // Without a notice, so that the frame below is the only one.
            window
                .update(cx, |page, _, _| page.0 = told.borrow().2)
                .unwrap();
            cx.update_window(window.into(), |_, window, cx| {
                MADE.take();
                window.render_frame(cx);
                MADE.take()
            })
            .unwrap()
        };
        frame(cx);
        told.borrow_mut().0 = 1;
        for _ in 0..3 {
            cx.executor()
                .advance_clock(std::time::Duration::from_millis(20));
            // Runs and strips of the two lines, and no name shaped.
            assert_eq!(frame(cx), [2, 2, 0]);
        }
        // Another name, and another width.
        told.borrow_mut().1 = "나";
        assert!(frame(cx)[2] > 0);
        assert_eq!(frame(cx)[2], 0);
        told.borrow_mut().2 = 400.;
        assert!(frame(cx)[2] > 0);
        assert_eq!(frame(cx)[2], 0);
    }

    /// As long as a curve is at `pace` seconds, with all that a server does.
    fn busy(pace: f64) -> Past {
        let count = (SPAN / pace) as usize;
        let point = |ix: usize| CurvePoint {
            at: ix as f64 * pace,
            value: Some(30. + (ix * 7 % 23) as f32 + (ix as f32 / 40.).sin() * 25.),
            after_gap: false,
        };
        Past::new(SPAN, SPAN, (0..=count).map(point))
    }

    #[gpui_kit::test]
    fn a_curve_of_every_pace_is_painted_whole(cx: &mut TestAppContext) {
        for pace in [0.5, 1., 2., 5.] {
            let painted = paint(cx, move || usage_curve("cpu", busy(pace), None, vec![]));
            // One fill and one line, from edge to edge: there is no hole. And the band
            // of what is too close for a line.
            let count = if pace < 0.6 { 3 } else { 2 };
            assert_eq!(painted.paths.len(), count, "{pace}");
            for area in &painted.paths {
                assert!(
                    area.left() <= px(1.) && area.right() >= px(WIDTH - 1.),
                    "{area:?}"
                );
            }
        }
    }

    /// Close together, so that one line stands for many, and far apart.
    #[test]
    fn what_was_before_the_left_edge_only_leads_the_line_in() {
        for (pace, column) in [(0.5, 30.), (5., 5.)] {
            // The left edge is at 3610, and right before it there was a peak.
            let count = (1800. / pace) as usize;
            let points = (0..=count + 1).map(|ix| CurvePoint {
                at: 3610. + (ix as f64 - 1.) * pace + pace / 4.,
                value: Some(if ix == 0 { 95. } else { 20. + (ix % 2) as f32 }),
                after_gap: false,
            });
            let now = 5410. + pace / 4.;
            let past = Past::new(now, 1800., points);
            let view = View {
                now: 5410.,
                top: 100.,
            };
            let line = Line::new(past, view, column, Some(75.));
            let [run] = &line.runs[..] else {
                panic!("{} parts", line.runs.len());
            };
            assert!(run.over.is_empty(), "{pace}: {:?}", run.over);
            assert!(run.curve.start() < 0. && run.curve.v[0] == 95.);
            assert!(run.curve.v[1..].iter().all(|value| *value <= 21.));
            assert_eq!(run.band.is_some(), pace < 1.);
            if let Some((low, high)) = &run.band {
                let mut all = low.v.iter().chain(&high.v);
                assert!(all.all(|value| *value <= 21.), "{pace}: {:?}", high.v);
            }
        }
    }

    /// The same readings and marks, of which less is shown or more.
    #[gpui_kit::test]
    fn a_curve_shows_as_much_as_it_is_told_to(cx: &mut TestAppContext) {
        for (span, names) in [
            (120., vec!["다"]),
            (300., vec!["나", "다"]),
            (1800., vec!["가", "나", "다"]),
        ] {
            let painted = paint(cx, move || {
                let points = (0..=360).map(|ix| CurvePoint {
                    at: f64::from(ix) * 5.,
                    value: Some(50.),
                    after_gap: false,
                });
                let marks = [(900., "가"), (1560., "나"), (1740., "다")];
                let mark = |(at, label): (f64, &'static str)| CurveMark {
                    at,
                    label: label.into(),
                };
                let past = Past::new(1800., span, points);
                usage_curve("cpu", past, None, marks.map(mark).to_vec())
            });
            let mut seen: Vec<String> = painted.names.iter().map(|name| name.0.clone()).collect();
            seen.sort();
            assert_eq!(seen, names, "{span}");
            // A minute before now is at its own place on each.
            let last = painted.names.iter().find(|name| name.0 == "다").unwrap();
            let x = WIDTH * (1. - 60. / span as f32);
            assert!(
                (f32::from(last.1.left()) - x).abs() < 6.,
                "{span}: {last:?}"
            );
        }
    }

    #[test]
    fn a_time_is_that_of_the_nearest_reading() {
        // Every half a second, five seconds and then a sleep of a minute.
        let mut points: Vec<CurvePoint> = Vec::new();
        for at in [400., 400.5, 401., 406., 411., 471., 476.] {
            points.push(CurvePoint {
                at,
                value: Some(at as f32),
                after_gap: at == 471.,
            });
        }
        let past = Past::new(500., SPAN, points);
        let at = |time: f64| {
            let pointing = past.pointing(500. - time);
            (500. - pointing.ago, pointing.point)
        };
        assert_eq!(at(400.6), (400.5, Some(1)));
        assert_eq!(at(404.), (406., Some(3)));
        assert_eq!(at(412.), (411., Some(4)));
        // Where nothing is known it is the time itself.
        assert_eq!(at(440.), (440., None));
        assert_eq!(at(470.), (471., Some(5)));
        assert_eq!(at(490.), (490., None));
        assert_eq!(at(300.), (300., None));
        for span in [120., SPAN, 1800.] {
            assert_eq!(Past::new(5., span, []).pointing(7000.).ago, span);
        }
    }

    #[test]
    fn keys_go_by_ten_seconds_and_by_a_minute() {
        let from = |key, now| walk_to(key, now, SPAN).unwrap().unwrap();
        assert_eq!(from("left", None), 10.);
        assert_eq!(from("left", Some(10.)), 20.);
        // To the next whole one from where the mouse was.
        assert_eq!(from("left", Some(187.3)), 190.);
        assert_eq!(from("right", Some(187.3)), 180.);
        assert_eq!(from("right", Some(190.)), 180.);
        assert_eq!(from("right", None), 0.);
        assert_eq!(from("pagedown", None), 60.);
        assert_eq!(from("pageup", Some(190.)), 130.);
        assert_eq!(from("pageup", Some(30.)), 0.);
        assert_eq!(from("pagedown", Some(290.)), SPAN);
        assert_eq!((from("home", None), from("end", Some(9.))), (SPAN, 0.));
        assert_eq!(walk_to("home", None, 120.), Some(Some(120.)));
        assert_eq!(walk_to("pagedown", Some(90.), 120.), Some(Some(120.)));
        // From where it is shown, when it was further back than there is now.
        assert_eq!(walk_to("right", Some(1800.), 120.), Some(Some(110.)));
        assert_eq!(walk_to("pageup", Some(1800.), 120.), Some(Some(60.)));
        assert_eq!(walk_to("escape", Some(3.), SPAN), Some(None));
        let none = |key| walk_to(key, None, SPAN);
        assert_eq!((none("escape"), none("a")), (None, None));
    }

    /// No glide lasts longer than half of the time until the next reading.
    #[test]
    fn a_glide_is_no_longer_than_half_the_pace() {
        for (pace, millis) in [(0.5, 250), (1., 500), (5., 600)] {
            let mut motion = Motion::default();
            let start = Instant::now();
            let tell = |motion: &mut Motion, now: f64, at| {
                let view = View { now, top: 100. };
                motion.tell(view, "a".into(), false, |_, _| true, at);
            };
            tell(&mut motion, 100., start);
            assert_eq!(motion.at(start).now, 100.);
            tell(&mut motion, 100. + pace, start);
            assert_eq!(motion.at(start).now, 100.);
            let end = start + Duration::from_millis(millis);
            assert!(motion.at(end - Duration::from_millis(100)).now < 100. + pace);
            assert_eq!(motion.at(end).now, 100. + pace);
        }
    }

    const LONG: &str = "아주아주 긴 이름을 가진 사람이 접속해서 이름이 그래프보다 훨씬 더 \
        길어졌습니다. 이 글은 한 줄에 다 들어가지 않으므로 뒤를 잘라서 보여줘야 합니다. \
        그러지 않으면 옆에 있는 다른 카드를 덮어 버리고, 그 카드의 숫자를 읽을 수 없게 됩니다.";

    fn mark(step: usize, label: &'static str) -> CurveMark {
        CurveMark {
            at: step as f64 * SPAN / 59.,
            label: label.into(),
        }
    }

    #[gpui_kit::test]
    fn a_name_wider_than_the_chart_is_shortened(cx: &mut TestAppContext) {
        for (shown, marks, end) in [
            (None, vec![mark(30, LONG)], "…"),
            (Some(30), vec![mark(30, LONG)], "…"),
            (None, vec![mark(30, "짧은 이름"), mark(30, LONG)], "…"),
            (
                Some(30),
                vec![mark(30, "짧은 이름"), mark(30, LONG)],
                "… 외 1개",
            ),
        ] {
            let curve = move || usage_curve("cpu", [Some(50.); 60], None, marks.clone());
            let painted = paint_pointed(cx, [WIDTH], shown, curve).remove(0);
            let [(name, area, mask)] = &painted.names[..] else {
                panic!("{:?}", painted.names);
            };
            assert!(
                name.starts_with("아주아주 긴") && name.ends_with(end),
                "{name}"
            );
            assert!(
                area.left() >= Pixels::ZERO && area.right() <= px(WIDTH),
                "{area:?}"
            );
            assert!(area.size.width > px(WIDTH * 0.8), "cut too short: {area:?}");
            assert_eq!((mask.left(), mask.right()), (Pixels::ZERO, px(WIDTH)));
        }
    }

    #[gpui_kit::test]
    fn a_name_that_fits_is_not_shortened(cx: &mut TestAppContext) {
        let marks = vec![mark(30, "민들레 접속"), mark(30, "도토리 접속")];
        let curve = move || usage_curve("cpu", [Some(50.); 60], None, marks.clone());
        let painted = paint_pointed(cx, [WIDTH], Some(30), curve).remove(0);
        assert_eq!(painted.names[0].0, "도토리 접속, 민들레 접속");
    }

    /// The only name painted in each of these charts, and how wide it is.
    fn only_names(
        cx: &mut TestAppContext,
        widths: impl IntoIterator<Item = f32>,
        marks: &[CurveMark],
    ) -> Vec<Option<(String, f32)>> {
        let marks = marks.to_vec();
        let curve = move || usage_curve("cpu", [Some(50.); 60], None, marks.clone());
        let check = |painted: Painted| {
            assert!(painted.names.len() <= 1, "{:?}", painted.names);
            let (name, area, mask) = painted.names.into_iter().next()?;
            assert!(
                area.left() >= mask.left() && area.right() <= mask.right(),
                "{name:?} is {area:?} in {mask:?}"
            );
            Some((name, area.size.width.into()))
        };
        let painted = paint_pointed(cx, widths, Some(30), curve);
        painted.into_iter().map(check).collect()
    }

    fn only_name(
        cx: &mut TestAppContext,
        width: f32,
        marks: &[CurveMark],
    ) -> Option<(String, f32)> {
        only_names(cx, [width], marks).remove(0)
    }

    fn width_of(cx: &mut TestAppContext, name: &'static str) -> f32 {
        only_name(cx, WIDTH, &[mark(30, name)]).unwrap().1
    }

    #[gpui_kit::test]
    fn an_ellipsis_keeps_the_count_at_its_width_threshold(cx: &mut TestAppContext) {
        let minimum = width_of(cx, "… 외 1개").ceil();
        let marks = [mark(30, "민들레 접속"), mark(30, "도토리 접속")];
        let (name, _) = only_name(cx, minimum - 1., &marks).unwrap();
        assert_eq!(name, "…");
        let (name, _) = only_name(cx, minimum, &marks).unwrap();
        assert_eq!(name, "… 외 1개");
    }

    #[gpui_kit::test]
    fn the_hover_count_is_kept_whenever_the_ellipsis_and_count_fit(cx: &mut TestAppContext) {
        let minimum = width_of(cx, "… 외 2개");
        let marks = [
            mark(30, "민들레 접속"),
            mark(30, "도토리 접속"),
            mark(30, LONG),
        ];
        let names = only_names(cx, (0..150).map(|width| width as f32), &marks);
        for (width, name) in names.iter().enumerate() {
            if width as f32 >= minimum {
                assert!(
                    name.as_ref()
                        .is_some_and(|(name, _)| name.ends_with("… 외 2개")),
                    "missing count at {width}px: {name:?}"
                );
            }
        }
    }

    #[gpui_kit::test]
    fn a_chart_narrower_than_the_count_shows_an_ellipsis(cx: &mut TestAppContext) {
        let count = width_of(cx, " 외 1개");
        let marks = [mark(30, "민들레 접속"), mark(30, "도토리 접속")];
        let (name, _) = only_name(cx, count.ceil() - 1., &marks).unwrap();
        assert_eq!(name, "…");
    }

    #[gpui_kit::test]
    fn a_chart_narrower_than_an_ellipsis_shows_no_name(cx: &mut TestAppContext) {
        let ellipsis = width_of(cx, "…");
        for width in [ellipsis.ceil() - 1., 1., 0.] {
            assert_eq!(only_name(cx, width, &[mark(30, LONG)]), None);
            let marks = [mark(30, "민들레 접속"), mark(30, "도토리 접속")];
            assert_eq!(only_name(cx, width, &marks), None);
        }
    }

    #[gpui_kit::test]
    fn a_name_slightly_wider_than_the_chart_is_shortened(cx: &mut TestAppContext) {
        let mut checked = 0;
        for name in [
            "민들레 접속",
            "도토리",
            "Steve joined",
            "Alex_1234",
            "자동 백업 1",
        ] {
            let own = width_of(cx, name);
            // Charts are whole pixels wide.
            if own.fract() == 0. {
                continue;
            }
            checked += 1;
            let (short, _) = only_name(cx, own.floor(), &[mark(30, name)]).unwrap();
            assert!(short.ends_with('…') && short.chars().count() > 1, "{short}");
        }
        assert!(checked > 0, "no name has the width this test needs");
    }

    #[gpui_kit::test]
    fn names_fit_in_every_chart(cx: &mut TestAppContext) {
        for marks in [
            vec![mark(30, "민들레 접속")],
            vec![
                mark(30, "민들레 접속"),
                mark(30, "Steve joined"),
                mark(30, "도토리"),
            ],
        ] {
            let names = only_names(cx, (0..150).map(|width| width as f32), &marks);
            assert_eq!(names[0], None);
            assert!(names[149].is_some());
        }
    }
}
