//! The last hour of CPU, memory or network use.

use std::rc::Rc;

use gpui_kit::{
    App, Background, BorderStyle, Bounds, ContentMask, DispatchPhase, ElementId, Entity, Hitbox,
    HitboxBehavior, InteractiveElement as _, IntoElement, KeyDownEvent, LineJoin, MouseExitEvent,
    MouseMoveEvent, ParentElement as _, Path, PathBuilder, PathStyle, Pixels, Point, RenderOnce,
    Rgba, Role, ShapedLine, SharedString, StatefulInteractiveElement as _, StrokeOptions,
    Styled as _, Subscription, TestSupportExt as _, TextAlign, TruncateFrom, Window, canvas, div,
    linear_color_stop, linear_gradient, point, prelude::FluentBuilder as _, px, quad, size,
    transparent_black,
};

use crate::{
    controls::{focus_mark, keyed_focus},
    curve::{
        BLEND_MINUTES, auto_top, blend, nearest, on_scale, over, place_labels, runs, slope_at,
        strips, tangents, value_at,
    },
    tokens::{
        CURVE_FILL_HIGH_OPACITY, CURVE_FILL_OPACITY, StyledText as _, color, radius, size as sizes,
        text,
    },
};

const MINUTES: usize = 60;
const LAST: usize = MINUTES - 1;
/// Length of the pieces that a change of color is made of.
const STRIP_MINUTES: f32 = 0.25;
/// Ends a name that was cut.
const ELLIPSIS: &str = "…";

type Values = [Option<f32>; MINUTES];
type HoverHandler = Rc<dyn Fn(Option<usize>, &mut Window, &mut App)>;
type Say = Rc<dyn Fn(usize) -> SharedString>;

/// The minute that is pointed at, by the mouse or by the keyboard.
#[derive(Default)]
struct Pointed {
    minute: Option<usize>,
    /// The minute the curve shows, which can have been chosen elsewhere.
    shown: Option<usize>,
    by_keys: bool,
    /// What hears of it, as of the last frame.
    handler: Option<HoverHandler>,
    /// Lets the keyboard's minute go with the focus.
    _blur: Option<Subscription>,
}

/// Points at `minute` and tells whoever wants to know, if that is new: another
/// minute than the curve pointed at, or than the one it shows, which can have
/// been chosen or left elsewhere.
fn point_at(
    pointed: &Entity<Pointed>,
    minute: Option<usize>,
    by_keys: bool,
    window: &mut Window,
    cx: &mut App,
) {
    let handler = pointed.update(cx, |pointed, cx| {
        // A mouse that is elsewhere says nothing of where the keyboard is.
        if !by_keys && minute.is_none() && pointed.by_keys {
            return None;
        }
        pointed.by_keys = by_keys && minute.is_some();
        // Leaving is only told by a curve that pointed at something.
        let is_new = pointed.minute != minute || (minute.is_some() && pointed.shown != minute);
        if !is_new {
            return None;
        }
        pointed.minute = minute;
        pointed.shown = minute;
        cx.notify();
        pointed.handler.clone()
    });
    if let Some(handler) = handler {
        handler(minute, window, cx);
    }
}

/// Something that happened, written below the curve.
#[derive(Clone, Debug, PartialEq)]
pub struct CurveMark {
    /// Index of the value at that time; 59 is now.
    pub minute: usize,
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
    hovered: Option<Option<usize>>,
    on_hover: Option<HoverHandler>,
    walk: Option<(SharedString, Say)>,
    fill: bool,
}

/// One value a minute, the last one is now. `None` is a gap: the server was
/// off. Where the curve is above `limit`, the whole column below it changes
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
        hovered: None,
        on_hover: None,
        walk: None,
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

    /// Shows this minute instead of the one under the mouse, so that several
    /// curves can show the same one.
    pub fn hovered(mut self, minute: Option<usize>) -> Self {
        self.hovered = Some(minute);
        self
    }

    /// Lets the keyboard walk the curve: left and right from minute to minute,
    /// home and end to the ends, escape back to now, each from the minute the
    /// curve shows. It is then read as `name`, with what `say` tells of the
    /// minute that is pointed at.
    pub fn walk(
        mut self,
        name: impl Into<SharedString>,
        say: impl Fn(usize) -> SharedString + 'static,
    ) -> Self {
        self.walk = Some((name.into(), Rc::new(say)));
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
            Some(second) => format!("최근 1시간, {first}, 둘째 선은 {second}"),
            None => format!("최근 1시간, {first}"),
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
        let pointed = window.use_keyed_state((self.id.clone(), "minute"), cx, |window, cx| {
            let _blur = focus.as_ref().map(|focus| {
                cx.on_blur(focus, window, |pointed: &mut Pointed, window, cx| {
                    if !std::mem::take(&mut pointed.by_keys) {
                        return;
                    }
                    pointed.minute = None;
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
        let shown = self.hovered.unwrap_or(pointed.read(cx).minute);
        let shown = shown.filter(|minute| *minute < MINUTES);
        // Whether others can have chosen what the curve shows.
        let shared = self.hovered.is_some();
        let on_hover = self.on_hover.clone();
        pointed.update(cx, |pointed, _| {
            pointed.handler = on_hover;
            pointed.shown = shown;
        });
        let name = match &self.walk {
            Some((name, _)) => name.clone(),
            None => self.spoken().into(),
        };
        let top = self.top();
        let said = self.walk.map(|(_, say)| say(shown.unwrap_or(LAST)));
        let on_scale = |values: Values| values.map(|value| on_scale(value, top));
        let curve = on_scale(self.values);
        let second = self.second.map(on_scale);
        let limit = self.limit.map(|limit| limit / top * 100.);
        let mut marks = self.marks;
        marks.retain(|mark| mark.minute < MINUTES);
        marks.sort_by_key(|mark| mark.minute);
        let below = if marks.is_empty() {
            Pixels::ZERO
        } else {
            sizes::CURVE_MARKS
        };
        let height = sizes::CURVE + below;
        let fill = self.fill;

        let mouse = pointed.clone();
        let drawing = canvas(
            {
                let marks = marks.clone();
                move |bounds, window, _| {
                    let labels = shape_labels(&marks, shown, bounds.size.width, window);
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
                let own = Run::all(&curve, limit);
                for run in &own {
                    run.paint_fill(plot, window);
                }
                for run in second.iter().flat_map(|values| Run::all(values, None)) {
                    run.paint_line(plot, |_| color::DIM, window);
                }
                for run in &own {
                    run.paint_line(plot, line_color, window);
                }
                paint_minute(plot, [second.as_ref(), Some(&curve)], shown, window);
                paint_marks(plot, &marks, labels, window, cx);

                let report = Rc::new(move |minute, window: &mut Window, cx: &mut App| {
                    point_at(&mouse, minute, false, window, cx);
                });
                window.on_mouse_event({
                    let report = report.clone();
                    move |event: &MouseMoveEvent, phase, window, cx| {
                        if phase == DispatchPhase::Bubble {
                            let x = event.position.x - bounds.left();
                            let minute = hitbox
                                .is_hovered(window)
                                .then(|| nearest(x.into(), bounds.size.width.into(), MINUTES));
                            report(minute, window, cx);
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
                        let (now, handler) = {
                            let pointed = pointed.read(cx);
                            (pointed.shown, pointed.handler.clone())
                        };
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
                        // The keys go on from what is shown.
                        pointed.update(cx, |pointed, _| pointed.minute = now);
                        // A minute chosen elsewhere is taken over before it is
                        // left, so that whoever shares it hears of the leaving
                        // from the curve that has it.
                        if to.is_none()
                            && shared
                            && let (Some(minute), Some(handler)) = (now, handler)
                        {
                            handler(Some(minute), window, cx);
                        }
                        point_at(&pointed, to, true, window, cx);
                    })
                    .children(focus_mark(&focus, radius::CONTROL, window))
            })
    }
}

/// From minutes and percent to the window.
#[derive(Clone, Copy)]
struct Plot(Bounds<Pixels>);

impl Plot {
    fn x(self, minute: f32) -> Pixels {
        self.0.left() + self.0.size.width * (minute / LAST as f32)
    }

    fn minute(self, x: Pixels) -> f32 {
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

/// A part of the curve without a gap. Minutes in here count from its start.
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
    fn all(values: &Values, limit: Option<f32>) -> Vec<Self> {
        runs(values)
            .into_iter()
            .map(|run| {
                let start = run.start as f32;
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

    fn part(&self, minute: f32) -> f32 {
        blend(minute, &self.over, BLEND_MINUTES)
    }

    /// Edges are whole device pixels, so that no pixel belongs to two strips
    /// and the seam between them cannot be seen.
    fn strips(&self, plot: Plot, window: &Window) -> Vec<Strip> {
        strips(0., self.len(), &self.over, BLEND_MINUTES, STRIP_MINUTES)
            .into_iter()
            .filter_map(|(from, to)| {
                let snap = |minute| window.pixel_snap(plot.x(self.start + minute));
                let (left, right) = (snap(from), snap(to));
                let middle = self.part((from + to) / 2.);
                let level = self.part(from) == middle && self.part(to) == middle;
                let part = |x| {
                    if level {
                        middle
                    } else {
                        self.part(plot.minute(x) - self.start)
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
        let start = plot.minute(from) - self.start;
        let end = plot.minute(to) - self.start;
        // Slopes are percent per minute here and pixels per pixel there.
        let steepness = -(plot.0.size.height / 100.) / (plot.0.size.width / LAST as f32);
        let slope = |x| slope_at(&self.values, &self.tangents, x) * steepness;
        let mut last = (self.point(plot, from), slope(start));
        let between = (0..self.values.len())
            .map(|minute| minute as f32)
            .filter(|minute| *minute > start && *minute < end)
            .map(|minute| (plot.x(self.start + minute), minute));
        for (x, minute) in between.chain([(to, end)]) {
            let next = (self.point(plot, x), slope(minute));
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
        let minute = plot.minute(x) - self.start;
        point(x, plot.y(value_at(&self.values, &self.tangents, minute)))
    }

    fn paint_fill(&self, plot: Plot, window: &mut Window) {
        for Strip { x, part } in self.strips(plot, window) {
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

    fn paint_line(&self, plot: Plot, color: impl Fn(f32) -> Rgba + Copy, window: &mut Window) {
        if let [value] = self.values[..] {
            let at = point(plot.x(self.start), plot.y(value));
            paint_dot(at, sizes::CURVE_LONE_DOT, color(self.part(0.)), window);
            return;
        }
        let line = sizes::CURVE_LINE;
        let ends = (plot.x(self.start), plot.x(self.start + self.len()));
        for Strip { x, part } in self.strips(plot, window) {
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

/// Dots on the values of one minute: the one under the mouse, or now.
fn paint_minute(
    plot: Plot,
    curves: [Option<&Values>; 2],
    shown: Option<usize>,
    window: &mut Window,
) {
    let minute = shown.unwrap_or(LAST);
    let x = plot.x(minute as f32);
    if minute != LAST {
        let line = Bounds::from_corners(
            point(x - sizes::CURVE_POINTER / 2., plot.0.top()),
            point(x + sizes::CURVE_POINTER / 2., plot.0.bottom()),
        );
        window.paint_quad(gpui_kit::fill(line, color::OVER));
    }
    for value in curves.into_iter().flatten().filter_map(|v| v[minute]) {
        paint_dot(
            point(x, plot.y(value)),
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

/// The names that fit, of `marks` in the order of time. The minute under the
/// mouse shows all of its names, or as many as fit and how many more there
/// are. A name that does not fit is shortened. The count tells that more names
/// stand there, so its room is reserved first, even if the name alone would
/// have fit. If the shortened name with its count does not fit, try "…" with
/// the count, then "…" alone. If none of those lines fit, show no name.
fn shape_labels(
    marks: &[CurveMark],
    shown: Option<usize>,
    width: Pixels,
    window: &Window,
) -> Vec<Label> {
    let style = window.text_style();
    let shape = |text: String| {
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
    for minute in marks.chunk_by(|a, b| a.minute == b.minute) {
        // A line of text cannot hold a line break.
        let mut names: Vec<String> = minute
            .iter()
            .rev()
            .map(|mark| mark.label.replace(['\r', '\n'], " "))
            .collect();
        let at = minute[0].minute;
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
    let places: Vec<(f32, f32)> = lines
        .iter()
        .map(|(minute, line)| {
            let x = width * (*minute as f32 / LAST as f32) - sizes::CURVE_MARK_DOT / 2.;
            (x.into(), line.width.into())
        })
        .collect();
    place_labels(&places, first, width.into(), sizes::CURVE_MARK_GAP.into())
        .into_iter()
        .map(|(ix, x)| Label {
            line: lines[ix].1.clone(),
            x: px(x),
        })
        .collect()
}

fn paint_marks(
    plot: Plot,
    marks: &[CurveMark],
    labels: Vec<Label>,
    window: &mut Window,
    cx: &mut App,
) {
    let below = plot.0.bottom_left();
    // The dots are on the time they stand for, so the first and the last one
    // reach half over the edge, like the dot on the curve. Only names are cut.
    for minute in marks.chunk_by(|a, b| a.minute == b.minute) {
        let center = point(
            plot.x(minute[0].minute as f32),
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
        AppContext as _, Context, Primitive, Render, TestAppContext, test::TestWindowExt as _,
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

    /// Ten pixels a minute.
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

    const LONG: &str = "아주아주 긴 이름을 가진 사람이 접속해서 이름이 그래프보다 훨씬 더 \
        길어졌습니다. 이 글은 한 줄에 다 들어가지 않으므로 뒤를 잘라서 보여줘야 합니다. \
        그러지 않으면 옆에 있는 다른 카드를 덮어 버리고, 그 카드의 숫자를 읽을 수 없게 됩니다.";

    fn mark(minute: usize, label: &'static str) -> CurveMark {
        CurveMark {
            minute,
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
            let painted = paint(cx, move || {
                usage_curve("cpu", [Some(50.); 60], None, marks.clone()).hovered(shown)
            });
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
        let painted = paint(cx, move || {
            usage_curve("cpu", [Some(50.); 60], None, marks.clone()).hovered(Some(30))
        });
        assert_eq!(painted.names[0].0, "도토리 접속, 민들레 접속");
    }

    /// The only name painted in each of these charts, and how wide it is.
    fn only_names(
        cx: &mut TestAppContext,
        widths: impl IntoIterator<Item = f32>,
        marks: &[CurveMark],
    ) -> Vec<Option<(String, f32)>> {
        let marks = marks.to_vec();
        let curve =
            move || usage_curve("cpu", [Some(50.); 60], None, marks.clone()).hovered(Some(30));
        let check = |painted: Painted| {
            assert!(painted.names.len() <= 1, "{:?}", painted.names);
            let (name, area, mask) = painted.names.into_iter().next()?;
            assert!(
                area.left() >= mask.left() && area.right() <= mask.right(),
                "{name:?} is {area:?} in {mask:?}"
            );
            Some((name, area.size.width.into()))
        };
        paint_in(cx, widths, curve).into_iter().map(check).collect()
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
