//! The last ten minutes of CPU, memory or network use.

use std::{rc::Rc, time::Instant};

use gpui_kit::{
    App, Background, BorderStyle, Bounds, ContentMask, DispatchPhase, ElementId, Entity, EntityId,
    Hitbox, HitboxBehavior, InteractiveElement as _, IntoElement, KeyDownEvent, LineJoin,
    MouseExitEvent, MouseMoveEvent, ParentElement as _, Path, PathBuilder, PathStyle, Pixels,
    Point, RenderOnce, Rgba, Role, ShapedLine, SharedString, StatefulInteractiveElement as _,
    StrokeOptions, Styled as _, Subscription, TestSupportExt as _, TextAlign, TruncateFrom,
    WeakEntity, Window, canvas, div, linear_color_stop, linear_gradient, point,
    prelude::FluentBuilder as _, px, quad, size, transparent_black,
};

use crate::{
    controls::{focus_mark, keyed_focus},
    curve::{
        BLEND_STEPS, Shape, auto_top, between, blend, ease_out, nearest, on_scale, over,
        place_labels, runs, slope_at, strips, tangents, value_at,
    },
    tokens::{
        CURVE_FILL_HIGH_OPACITY, CURVE_FILL_OPACITY, StyledText as _, color, motion, radius,
        size as sizes, text,
    },
};

const STEPS: usize = 60;
const LAST: usize = STEPS - 1;
/// Length of the pieces that a change of color is made of.
const STRIP_STEPS: f32 = 0.25;
/// Ends a name that was cut.
const ELLIPSIS: &str = "…";
/// How many steps a curve glides at once. More have passed only where it was
/// not looked at.
const MOST_STEPS: u64 = 2;

type Values = [Option<f32>; STEPS];
type HoverHandler = Rc<dyn Fn(Option<usize>, &mut Window, &mut App)>;
type Say = Rc<dyn Fn(usize) -> SharedString>;

/// The step that is pointed at, by the mouse or by the keyboard.
#[derive(Default)]
struct Pointed {
    step: Option<usize>,
    by_keys: bool,
    /// What hears of it, as of the last frame.
    handler: Option<HoverHandler>,
    /// Lets the keyboard's step go with the focus.
    _blur: Option<Subscription>,
}

/// Points at `step` and tells whoever wants to know, if that is new.
fn point_at(
    pointed: &Entity<Pointed>,
    step: Option<usize>,
    by_keys: bool,
    window: &mut Window,
    cx: &mut App,
) {
    let handler = pointed.update(cx, |pointed, cx| {
        // A mouse that is elsewhere says nothing of where the keyboard is.
        if !by_keys && step.is_none() && pointed.by_keys {
            return None;
        }
        pointed.by_keys = by_keys && step.is_some();
        if pointed.step == step {
            return None;
        }
        pointed.step = step;
        cx.notify();
        pointed.handler.clone()
    });
    if let Some(handler) = handler {
        handler(step, window, cx);
    }
}

/// A curve on its way from what it showed to what it is told.
#[derive(Default)]
struct Motion {
    /// What the values it has are of. `None` before it was told of any.
    of: Option<SharedString>,
    /// The step of the history that `to` is of.
    step: u64,
    from: Shape,
    to: Shape,
    /// How many steps of the history passed between the two.
    steps: usize,
    /// When it set off; `None` while it stands.
    since: Option<Instant>,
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
            (passed.as_secs_f32() / motion::CURVE.as_secs_f32()).min(1.)
        })
    }

    /// What is drawn at `now`.
    fn at(&self, now: Instant) -> Shape {
        between(&self.from, &self.to, self.steps, ease_out(self.part(now)))
    }

    /// Takes what the curve is told: it moves there from what it shows, unless
    /// that is to be shown `at_once`. `marked` tells of names below the curve,
    /// which move with its steps.
    fn tell(
        &mut self,
        to: Shape,
        of: SharedString,
        step: u64,
        at_once: bool,
        marked: bool,
        now: Instant,
    ) {
        let same = self.of.as_ref() == Some(&of);
        let steps = step
            .checked_sub(self.step)
            .filter(|steps| same && !at_once && *steps <= MOST_STEPS);
        match steps {
            Some(0) if self.to == to => {}
            Some(steps) => {
                let steps = steps as usize;
                let from = self.at(now);
                // Frames are asked for only where something moves. A curve that
                // looks the same a step later does not.
                let still = if steps == 0 {
                    between(&from, &to, 0, 0.) == between(&from, &to, 0, 1.)
                } else {
                    !marked && self.since.is_none() && self.to == to
                };
                self.from = from;
                self.to = to;
                self.steps = steps;
                self.since = (!still).then_some(now);
            }
            None => {
                self.from = to.clone();
                self.to = to;
                self.steps = 0;
                self.since = None;
            }
        }
        self.of = Some(of);
        self.step = step;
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
    /// Index of the value at that time; 59 is now.
    pub step: usize,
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
    values: Values,
    second: Option<Values>,
    scale: Scale,
    limit: Option<f32>,
    marks: Vec<CurveMark>,
    on_hover: Option<HoverHandler>,
    walk: Option<(SharedString, Say)>,
    moves: Option<(SharedString, u64)>,
    fill: bool,
}

/// One value per ten seconds, the last one is now. `None` is a gap: the server
/// was off. Where the curve is above `limit`, the whole column below it changes
/// its color. Without `marks` there is no row for them.
pub fn usage_curve(
    id: impl Into<ElementId>,
    values: [Option<f32>; 60],
    limit: Option<f32>,
    marks: Vec<CurveMark>,
) -> UsageCurve {
    UsageCurve {
        id: id.into(),
        values,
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
    /// Another curve on the same scale: a gray line without fill.
    pub fn second(mut self, values: [Option<f32>; 60]) -> Self {
        self.second = Some(values);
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

    /// Lets the keyboard walk the curve: left and right from step to step,
    /// home and end to the ends, escape back to now, each from the step the
    /// curve points at. It is then read as `name`, with what `say` tells of the
    /// step that is pointed at.
    pub fn walk(
        mut self,
        name: impl Into<SharedString>,
        say: impl Fn(usize) -> SharedString + 'static,
    ) -> Self {
        self.walk = Some((name.into(), Rc::new(say)));
        self
    }

    /// Lets the curve move to new values instead of jumping to them. `of` names
    /// what the values are of: those of another are shown at once. `step` grows
    /// by one with each step of ten seconds that is over.
    pub fn moves(mut self, of: impl Into<SharedString>, step: u64) -> Self {
        self.moves = Some((of.into(), step));
        self
    }

    /// Called with the index of the value under the mouse or the keyboard
    /// whenever it changes, and with `None` when they leave.
    pub fn on_hover(
        mut self,
        handler: impl Fn(Option<usize>, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_hover = Some(Rc::new(handler));
        self
    }

    fn top(&self) -> f32 {
        match self.scale {
            Scale::Percent => 100.,
            Scale::Auto { min_top } => auto_top(
                &self.values,
                self.second.as_ref().map_or(&[], |v| v),
                min_top,
            ),
        }
    }

    /// What the curve is told to show.
    fn shape(&self, top: f32) -> Shape {
        let line = |values: &Values| {
            let finite = values.map(|value| value.filter(|value| value.is_finite()));
            finite.to_vec()
        };
        let lines = [Some(&self.values), self.second.as_ref()];
        Shape {
            lines: lines.into_iter().flatten().map(line).collect(),
            // One that is no number would never be the same as the last.
            top: if top.is_finite() { top } else { 0. },
            shift: 0.,
        }
    }

    /// What is drawn this frame: on the way to the values, if the curve moves.
    /// Asks for the next one as long as it does.
    fn drawn(&self, to: Shape, window: &mut Window, cx: &mut App) -> Shape {
        let Some((of, step)) = self.moves.clone() else {
            return to;
        };
        let state = window.use_keyed_state((self.id.clone(), "motion"), cx, |window, cx| {
            let _hidden =
                cx.observe_window_visibility(window, |motion: &mut Motion, visibility, _, _| {
                    motion.was_hidden |= !visibility.is_visible();
                });
            Motion {
                _hidden: Some(_hidden),
                ..Motion::default()
            }
        });
        let now = cx.background_executor().now();
        let seen = window.is_visible();
        let still = cx.reduce_motion();
        let marked = !self.marks.is_empty();
        let (drawn, asks) = state.update(cx, |motion, _| {
            let at_once = still || !seen || std::mem::take(&mut motion.was_hidden);
            motion.tell(to, of, step, at_once, marked, now);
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
        let one = |values: &Values| {
            let values = values.map(|value| match self.scale {
                Scale::Percent => on_scale(value, 100.),
                Scale::Auto { .. } => value.filter(|value| value.is_finite()),
            });
            let say = |value: f32| match self.scale {
                Scale::Percent => format!("{value:.0}"),
                Scale::Auto { .. } => {
                    let text = format!("{value:.1}");
                    text.strip_suffix(".0").map(str::to_owned).unwrap_or(text)
                }
            };
            let highest = values.into_iter().flatten().reduce(f32::max)?;
            let now = values[LAST].map_or("값 없음".into(), say);
            Some(format!("지금 {now}, 최고 {}", say(highest)))
        };
        let first = one(&self.values).unwrap_or("기록 없음".into());
        match self.second.as_ref().and_then(one) {
            Some(second) => format!("최근 10분, {first}, 둘째 선은 {second}"),
            None => format!("최근 10분, {first}"),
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
        let pointed = window.use_keyed_state((self.id.clone(), "step"), cx, |window, cx| {
            let _blur = focus.as_ref().map(|focus| {
                cx.on_blur(focus, window, |pointed: &mut Pointed, window, cx| {
                    if !std::mem::take(&mut pointed.by_keys) {
                        return;
                    }
                    pointed.step = None;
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
        let shown = pointed.read(cx).step.filter(|step| *step < STEPS);
        let on_hover = self.on_hover.clone();
        pointed.update(cx, |pointed, _| pointed.handler = on_hover);
        let name = match &self.walk {
            Some((name, _)) => name.clone(),
            None => self.spoken().into(),
        };
        let top = self.top();
        let drawn = self.drawn(self.shape(top), window, cx);
        let said = self.walk.map(|(_, say)| say(shown.unwrap_or(LAST)));
        let (shift, top) = (drawn.shift, drawn.top);
        let limit = self.limit.map(|limit| limit / top * 100.);
        // Only the first line is colored by the limit.
        let lines: Vec<Line> = drawn
            .lines
            .iter()
            .enumerate()
            .map(|(ix, values)| Line::new(values, shift, top, limit.filter(|_| ix == 0)))
            .collect();
        let mut marks = self.marks;
        marks.retain(|mark| mark.step < STEPS);
        marks.sort_by_key(|mark| mark.step);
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
                    let labels = names.update(cx, |names, _| {
                        names.labels(&marks, shown, shift, width, window)
                    });
                    (window.insert_hitbox(bounds, HitboxBehavior::Normal), labels)
                }
            },
            move |bounds, (hitbox, labels): (Hitbox, Vec<Label>), window, cx| {
                let plot = Plot(Bounds::new(
                    bounds.origin,
                    size(bounds.size.width, bounds.size.height - below),
                ));
                if plot.0.size.width <= Pixels::ZERO {
                    return;
                }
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
                    run.paint_line(plot, &strips, |_| color::DIM, window);
                }
                for (run, strips) in &own {
                    run.paint_line(plot, strips, line_color, window);
                }
                paint_step(plot, &lines, shown, shift, window);
                paint_marks(plot, &marks, shift, labels, window, cx);

                let report = Rc::new(move |step, window: &mut Window, cx: &mut App| {
                    point_at(&mouse, step, false, window, cx);
                });
                window.on_mouse_event({
                    let report = report.clone();
                    move |event: &MouseMoveEvent, phase, window, cx| {
                        if phase == DispatchPhase::Bubble {
                            let x = event.position.x - bounds.left();
                            let step = hitbox
                                .is_hovered(window)
                                .then(|| nearest(x.into(), bounds.size.width.into(), STEPS));
                            report(step, window, cx);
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
                    .aria_max_numeric_value(LAST as f64)
                    .aria_numeric_value(shown.unwrap_or(LAST) as f64)
            })
            .when_some(focus, |this, focus| {
                this.track_focus(&focus)
                    .on_key_down(move |event: &KeyDownEvent, window, cx| {
                        if event.keystroke.modifiers.modified() {
                            return;
                        }
                        let now = pointed.read(cx).step;
                        let from = now.unwrap_or(LAST);
                        let to = match event.keystroke.key.as_str() {
                            "left" => Some(from.saturating_sub(1)),
                            "right" => Some((from + 1).min(LAST)),
                            "home" => Some(0),
                            "end" => Some(LAST),
                            // Only when there is something to leave: else it is
                            // for whatever is around.
                            "escape" if now.is_some() => None,
                            _ => return,
                        };
                        cx.stop_propagation();
                        point_at(&pointed, to, true, window, cx);
                    })
                    .children(focus_mark(&focus, radius::CONTROL, window))
            })
    }
}

/// From steps and percent to the window.
#[derive(Clone, Copy)]
struct Plot(Bounds<Pixels>);

impl Plot {
    fn x(self, step: f32) -> Pixels {
        self.0.left() + self.0.size.width * (step / LAST as f32)
    }

    fn step(self, x: Pixels) -> f32 {
        (x - self.0.left()) / self.0.size.width * LAST as f32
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

/// Where the value of a step is drawn, in steps from the left edge: that far
/// right of its place on a curve that moves, but never past now.
fn place(step: usize, shift: f32) -> f32 {
    (step as f32 + shift).min(LAST as f32)
}

/// A line of the curve as it is drawn, in percent of the scale.
struct Line {
    values: Vec<Option<f32>>,
    /// Its parts without a gap.
    runs: Vec<Run>,
}

impl Line {
    fn new(values: &[Option<f32>], shift: f32, top: f32, limit: Option<f32>) -> Self {
        let at = shift - values.len().saturating_sub(STEPS) as f32;
        let values: Vec<_> = values.iter().map(|value| on_scale(*value, top)).collect();
        let runs = Run::all(&values, at, limit);
        Self { values, runs }
    }

    /// The value of the step `step`.
    fn value(&self, step: usize) -> Option<f32> {
        let before = self.values.len().saturating_sub(STEPS);
        self.values.get(before + step).copied().flatten()
    }
}

/// A part of the curve without a gap. Steps in here count from its start.
struct Run {
    start: f32,
    values: Vec<f32>,
    tangents: Vec<f32>,
    over: Vec<(f32, f32)>,
}

/// A piece to paint: from one device pixel to another, and how far the color
/// is towards the warning color at both.
struct Strip {
    x: (Pixels, Pixels),
    part: (f32, f32),
}

impl Run {
    /// Of values of which the first is `at` steps from the left edge.
    fn all(values: &[Option<f32>], at: f32, limit: Option<f32>) -> Vec<Self> {
        #[cfg(test)]
        tests::record_made(0);
        runs(values)
            .into_iter()
            .map(|run| {
                let start = at + run.start as f32;
                let values: Vec<f32> = values[run].iter().flatten().copied().collect();
                let tangents = tangents(&values);
                let over = limit.map_or(Vec::new(), |limit| over(&values, &tangents, limit));
                Self {
                    start,
                    values,
                    tangents,
                    over,
                }
            })
            .collect()
    }

    fn len(&self) -> f32 {
        (self.values.len() - 1) as f32
    }

    fn part(&self, step: f32) -> f32 {
        blend(step, &self.over, BLEND_STEPS)
    }

    /// The height `at` steps from the left edge, if this part is there.
    fn value(&self, at: f32) -> Option<f32> {
        let step = at - self.start;
        (0. ..=self.len())
            .contains(&step)
            .then(|| value_at(&self.values, &self.tangents, step))
    }

    /// Edges are whole device pixels, so that no pixel belongs to two strips
    /// and the seam between them cannot be seen.
    fn strips(&self, plot: Plot, window: &Window) -> Vec<Strip> {
        #[cfg(test)]
        tests::record_made(1);
        // Only what is within the curve: a moving one reaches past its edges.
        let from = (-self.start).max(0.);
        let to = (LAST as f32 - self.start).min(self.len());
        if from >= to {
            return Vec::new();
        }
        strips(from, to, &self.over, BLEND_STEPS, STRIP_STEPS)
            .into_iter()
            .filter_map(|(from, to)| {
                let snap = |step| window.pixel_snap(plot.x(self.start + step));
                let (left, right) = (snap(from), snap(to));
                let middle = self.part((from + to) / 2.);
                let level = self.part(from) == middle && self.part(to) == middle;
                let part = |x| {
                    if level {
                        middle
                    } else {
                        self.part(plot.step(x) - self.start)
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
        let start = plot.step(from) - self.start;
        let end = plot.step(to) - self.start;
        // Slopes are percent per step here and pixels per pixel there.
        let steepness = -(plot.0.size.height / 100.) / (plot.0.size.width / LAST as f32);
        let slope = |x| slope_at(&self.values, &self.tangents, x) * steepness;
        let mut last = (self.point(plot, from), slope(start));
        let between = (0..self.values.len())
            .map(|step| step as f32)
            .filter(|step| *step > start && *step < end)
            .map(|step| (plot.x(self.start + step), step));
        for (x, step) in between.chain([(to, end)]) {
            let next = (self.point(plot, x), slope(step));
            let third = (next.0.x - last.0.x) / 3.;
            path.cubic_bezier_to(
                next.0,
                point(last.0.x + third, last.0.y + third * last.1),
                point(next.0.x - third, next.0.y - third * next.1),
            );
            last = next;
        }
    }

    fn point(&self, plot: Plot, x: Pixels) -> Point<Pixels> {
        let step = plot.step(x) - self.start;
        point(x, plot.y(value_at(&self.values, &self.tangents, step)))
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

    fn paint_line(
        &self,
        plot: Plot,
        strips: &[Strip],
        color: impl Fn(f32) -> Rgba + Copy,
        window: &mut Window,
    ) {
        if let [value] = self.values[..] {
            if (0. ..=LAST as f32).contains(&self.start) {
                let at = point(plot.x(self.start), plot.y(value));
                paint_dot(at, sizes::CURVE_LONE_DOT, color(self.part(0.)), window);
            }
            return;
        }
        let line = sizes::CURVE_LINE;
        let ends = (
            plot.x(self.start.max(0.)),
            plot.x((self.start + self.len()).min(LAST as f32)),
        );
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

/// Dots on the values of one step: the one under the mouse, or now. They sit on
/// the curve as it is drawn.
fn paint_step(plot: Plot, lines: &[Line], shown: Option<usize>, shift: f32, window: &mut Window) {
    let step = shown.unwrap_or(LAST);
    let at = place(step, if step == LAST { 0. } else { shift });
    let x = plot.x(at);
    if step != LAST {
        let line = Bounds::from_corners(
            point(x - sizes::CURVE_POINTER / 2., plot.0.top()),
            point(x + sizes::CURVE_POINTER / 2., plot.0.bottom()),
        );
        window.paint_quad(gpui_kit::fill(line, color::OVER));
    }
    // The first line lies on top, and its dot too.
    for line in lines.iter().rev() {
        // A step without a value has no dot, whatever is drawn where it would be.
        let Some(own) = line.value(step) else {
            continue;
        };
        // A value that is new after a gap has no curve to it yet, and is shown
        // at its height at once.
        let on_curve = line.runs.iter().find_map(|run| run.value(at));
        paint_dot(
            point(x, plot.y(on_curve.unwrap_or(own))),
            sizes::CURVE_DOT,
            color::TEXT,
            window,
        );
    }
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
    /// What they were shaped of: the marks, the step pointed at and the width.
    of: Option<(Vec<CurveMark>, Option<usize>, Pixels)>,
    /// With the step of each, the oldest first.
    lines: Vec<(usize, ShapedLine)>,
    /// The one of the step pointed at, which gets its place first.
    first: Option<usize>,
}

impl Names {
    /// Where the names go, of a curve whose steps are drawn `shift` right of
    /// their places.
    fn labels(
        &mut self,
        marks: &[CurveMark],
        shown: Option<usize>,
        shift: f32,
        width: Pixels,
        window: &Window,
    ) -> Vec<Label> {
        let is_shaped = self
            .of
            .as_ref()
            .is_some_and(|of| of.0 == marks && of.1 == shown && of.2 == width);
        if !is_shaped {
            (self.lines, self.first) = shape_names(marks, shown, width, window);
            self.of = Some((marks.to_vec(), shown, width));
        }
        let places: Vec<(f32, f32)> = self
            .lines
            .iter()
            .map(|(step, line)| {
                let x = width * (place(*step, shift) / LAST as f32) - sizes::CURVE_MARK_DOT / 2.;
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

/// The names that fit, of `marks` in the order of time, each with its step, and
/// which of them is that of the step `shown`. The step under the mouse shows all
/// of its names, or as many as fit and how many more there are. A name that does
/// not fit is shortened. The count tells that more names stand there, so its
/// room is reserved first, even if the name alone would have fit. If the
/// shortened name with its count does not fit, try "…" with the count, then "…"
/// alone. If none of those lines fit, show no name.
fn shape_names(
    marks: &[CurveMark],
    shown: Option<usize>,
    width: Pixels,
    window: &Window,
) -> (Vec<(usize, ShapedLine)>, Option<usize>) {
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
    for step in marks.chunk_by(|a, b| a.step == b.step) {
        // A line of text cannot hold a line break.
        let mut names: Vec<String> = step
            .iter()
            .rev()
            .map(|mark| mark.label.replace(['\r', '\n'], " "))
            .collect();
        let at = step[0].step;
        if shown != Some(at) {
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
            if shown == Some(at) {
                first = Some(lines.len());
            }
            lines.push((at, line));
        }
    }
    (lines, first)
}

fn paint_marks(
    plot: Plot,
    marks: &[CurveMark],
    shift: f32,
    labels: Vec<Label>,
    window: &mut Window,
    cx: &mut App,
) {
    let below = plot.0.bottom_left();
    // The dots are on the time they stand for, so the first and the last one
    // reach half over the edge, like the dot on the curve. Only names are cut.
    for step in marks.chunk_by(|a, b| a.step == b.step) {
        let center = point(
            plot.x(place(step[0].step, shift)),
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

    /// Ten pixels a step.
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
                    let at = point(px(width * step as f32 / LAST as f32), px(20.));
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

    /// Paths and names of each frame of a curve that goes from `from` to `to`, a
    /// step later, at these times after it was told.
    fn paint_way(cx: &mut TestAppContext, from: Values, to: Values, times: &[u64]) -> Vec<Painted> {
        cx.update(crate::init);
        let told = std::rc::Rc::new(std::cell::Cell::new((from, 1)));
        let window = cx.open_window(size(px(800.), px(300.)), {
            let told = told.clone();
            move |_, _| {
                Page(WIDTH, move || {
                    let (values, step) = told.get();
                    usage_curve("cpu", values, Some(75.), vec![])
                        .second(values)
                        .moves("a", step)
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
        let told = std::rc::Rc::new(std::cell::RefCell::new((20., "가", WIDTH)));
        let window = cx.open_window(size(px(800.), px(300.)), {
            let told = told.clone();
            move |_, _| {
                Page(WIDTH, move || {
                    let (value, name, _) = *told.borrow();
                    let mut values = [Some(50.); 60];
                    values[59] = Some(value);
                    let marks = vec![CurveMark {
                        step: 30,
                        label: name.into(),
                    }];
                    usage_curve("cpu", values, None, marks)
                        .second(values)
                        .moves("a", 1)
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
        told.borrow_mut().0 = 80.;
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

    const LONG: &str = "아주아주 긴 이름을 가진 사람이 접속해서 이름이 그래프보다 훨씬 더 \
        길어졌습니다. 이 글은 한 줄에 다 들어가지 않으므로 뒤를 잘라서 보여줘야 합니다. \
        그러지 않으면 옆에 있는 다른 카드를 덮어 버리고, 그 카드의 숫자를 읽을 수 없게 됩니다.";

    fn mark(step: usize, label: &'static str) -> CurveMark {
        CurveMark {
            step,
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
