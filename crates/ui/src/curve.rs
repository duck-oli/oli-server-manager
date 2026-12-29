//! The shape and the colors of a usage curve, without drawing it. Times are in
//! seconds.

use std::ops::Range;

/// CPU use above this many percent is drawn in the warning color.
pub const WARN_AT: f32 = 75.0;
/// The limit for a curve that warns where it is at its top. Values above the top
/// are drawn there, so none is ever above 100.
pub const FULL_AT: f32 = 99.9;
/// The part of the width of a curve over which the warning color fades, on each side.
pub const BLEND: f32 = 1. / 15.;
/// The part of it that one piece of such a change of color is wide. Between two times
/// over the limit that are no further apart the color would not be seen to change.
pub(crate) const STRIP: f32 = 1. / 120.;

/// The parts without a gap, of values each with whether it is after one.
pub(crate) fn runs(v: impl IntoIterator<Item = (Option<f32>, bool)>) -> Vec<Range<usize>> {
    let mut runs: Vec<Range<usize>> = Vec::new();
    for (ix, (value, after_gap)) in v.into_iter().enumerate() {
        if value.is_none() {
            continue;
        }
        match runs.last_mut().filter(|run| run.end == ix && !after_gap) {
            Some(run) => run.end += 1,
            None => runs.push(ix..ix + 1),
        }
    }
    runs
}

/// How far above the mean of a column its highest value has to be to be a peak that is
/// drawn, in percent of the height.
const PEAK: f32 = 10.;

/// Values, in percent of the height, with their times as the line goes through them,
/// where a column of the curve is `column` seconds wide. Where there are three or more
/// to a column, their mean stands for all: a line through each would only look thick.
/// If one of them is a clear peak, that is drawn instead, at its own time. So is the
/// highest where it is over `limit` and the mean is not: the line would hide that.
/// Elsewhere every value is its own. So are the first and the last of all. The columns stand
/// still in time, so that a curve that moves on keeps its shape.
///
/// Those before `left` are not seen, and are no part of a column: they stay as they
/// are, to lead the line in.
pub(crate) fn columns(
    points: &[(f64, f32)],
    left: f64,
    column: f64,
    limit: Option<f32>,
) -> Vec<(f64, f32)> {
    if points.len() < 3 || column <= 0. || !column.is_finite() {
        return points.to_vec();
    }
    let of = |at: f64| (at / column).floor();
    let (first, last) = (points[0], points[points.len() - 1]);
    let before = points.partition_point(|point| point.0 < left);
    let mut drawn = points[..before.max(1)].to_vec();
    if before == points.len() {
        return drawn;
    }
    let inner = |point: &(f64, f32)| *point != first && *point != last;
    for group in points[before..].chunk_by(|a, b| of(a.0) == of(b.0)) {
        let count = group.len();
        // How far they are apart, and not how many there are: that changes from
        // column to column. Readings come a little early or late.
        let apart = (group[count - 1].0 - group[0].0) / (count - 1).max(1) as f64;
        if count > 1 && apart <= column / 3. * 1.05 {
            let sum = group.iter().fold((0., 0.), |(at, sum), point| {
                (at + point.0, sum + f64::from(point.1))
            });
            let mean = narrow(sum.1 / count as f64);
            let highest = group
                .iter()
                .copied()
                .fold(group[0], |a, b| if b.1 > a.1 { b } else { a });
            let hides = |limit| highest.1 > limit && mean <= limit;
            if highest.1 - mean > PEAK || limit.is_some_and(hides) {
                drawn.extend(Some(highest).filter(inner));
            } else {
                drawn.push((sum.0 / count as f64, mean));
            }
        } else {
            drawn.extend(group.iter().copied().filter(inner));
        }
    }
    drawn.push(last);
    drawn
}

/// Back from the wider numbers that the math below needs: products and
/// differences of finite values can be too large, or too small, for `f32`.
fn narrow(value: f64) -> f32 {
    value.clamp(f32::MIN.into(), f32::MAX.into()) as f32
}

/// A curve through values at any times (monotone cubic): it passes through all of
/// them and never goes higher or lower than its two neighbors.
#[derive(Debug, Default)]
pub(crate) struct Smooth {
    /// The times, each later than the one before.
    pub x: Vec<f32>,
    pub v: Vec<f32>,
    /// The slope at every value, a second.
    m: Vec<f32>,
}

impl Smooth {
    pub fn new(x: Vec<f32>, v: Vec<f32>) -> Smooth {
        // How long each part is, and how steep on average.
        let parts: Vec<(f64, f64)> = (1..v.len())
            .map(|ix| {
                let long = (f64::from(x[ix]) - f64::from(x[ix - 1])).max(1e-6);
                (long, (f64::from(v[ix]) - f64::from(v[ix - 1])) / long)
            })
            .collect();
        let m = match (parts.first(), parts.last()) {
            (Some(first), Some(last)) => {
                let inner = parts.windows(2).map(|pair| {
                    let ((left, a), (right, b)) = (pair[0], pair[1]);
                    if a * b <= 0. {
                        return 0.;
                    }
                    let (near, far) = (2. * right + left, right + 2. * left);
                    (near + far) / (near / a + far / b)
                });
                std::iter::once(first.1)
                    .chain(inner)
                    .chain([last.1])
                    .map(narrow)
                    .collect()
            }
            _ => vec![0.; v.len()],
        };
        Smooth { x, v, m }
    }

    pub fn start(&self) -> f32 {
        self.x.first().copied().unwrap_or(0.)
    }

    pub fn end(&self) -> f32 {
        self.x.last().copied().unwrap_or(0.)
    }

    /// The part that `x` is in: its two values and slopes, how far `x` is towards
    /// the second, and how long it is. `None` when there are not two values.
    fn part(&self, x: f32) -> Option<[f64; 6]> {
        let last = self.x.len().checked_sub(2)?;
        // `max` first: it turns a NaN into the start.
        let x = x.max(self.start()).min(self.end());
        let i = self
            .x
            .partition_point(|at| *at <= x)
            .saturating_sub(1)
            .min(last);
        let long = (f64::from(self.x[i + 1]) - f64::from(self.x[i])).max(1e-6);
        let t = ((f64::from(x) - f64::from(self.x[i])) / long).min(1.);
        let [from, to, start, end] =
            [self.v[i], self.v[i + 1], self.m[i], self.m[i + 1]].map(f64::from);
        Some([from, to, start, end, t, long])
    }

    /// The height at `x`. Outside the values it stays level.
    pub fn value(&self, x: f32) -> f32 {
        let Some([from, to, start, end, t, long]) = self.part(x) else {
            return self.v.first().copied().unwrap_or(0.);
        };
        let u = 1. - t;
        let bend = long * (start * t * u * u - end * t * t * u);
        narrow(from + (to - from) * t * t * (3. - 2. * t) + bend)
    }

    /// How steep it is at `x`, a second.
    pub fn slope(&self, x: f32) -> f32 {
        let Some([from, to, start, end, t, long]) = self.part(x) else {
            return 0.;
        };
        let u = 1. - t;
        let rise = 6. * (to - from) / long * t * u;
        narrow(rise + start * u * (1. - 3. * t) + end * t * (3. * t - 2.))
    }

    /// Where it is above `limit`, from and to, in the order of time. Two that are
    /// so near that no change of color fits between them, `strip` seconds, are one.
    pub fn over(&self, limit: f32, strip: f32) -> Vec<(f32, f32)> {
        let Some(first) = self.v.first() else {
            return Vec::new();
        };
        let mut ranges: Vec<(f32, f32)> = Vec::new();
        let mut add = |from: f32, to: f32| match ranges.last_mut() {
            Some(last) if from - last.1 <= strip => last.1 = to,
            _ => ranges.push((from, to)),
        };
        let mut since = (*first > limit).then(|| self.start());
        for i in 1..self.v.len() {
            let above = self.v[i - 1] > limit;
            if above == (self.v[i] > limit) {
                continue;
            }
            // The curve only rises or only falls between two values, so it
            // crosses once.
            let (mut low, mut high) = (self.x[i - 1], self.x[i]);
            for _ in 0..16 {
                let middle = (low + high) / 2.;
                if (self.value(middle) > limit) == above {
                    low = middle;
                } else {
                    high = middle;
                }
            }
            match since.take() {
                Some(start) => add(start, low),
                None => since = Some(low),
            }
        }
        if let Some(start) = since {
            add(start, self.end());
        }
        ranges
    }
}

/// The color at `x`: 0 is the bar color, 1 the warning color. Every range is
/// fully 1 and fades within `width` outside of it. The ranges are in order and
/// do not meet.
pub(crate) fn blend(x: f32, over: &[(f32, f32)], width: f32) -> f32 {
    let next = over.partition_point(|range| range.0 <= x);
    // The nearest on either side is the stronger one there.
    let near = &over[next.saturating_sub(1)..over.len().min(next + 1)];
    near.iter()
        .map(|&(start, end)| {
            let distance = (start - x).max(x - end);
            if distance <= 0. {
                return 1.;
            }
            let q = (1. - distance / width).clamp(0., 1.);
            q * q * (3. - 2. * q)
        })
        .fold(0., f32::max)
}

/// The top of a scale without a fixed maximum: the highest value, but never
/// below `min_top`.
pub(crate) fn auto_top(values: impl IntoIterator<Item = f32>, min_top: f32) -> f32 {
    let finite = values.into_iter().filter(|value| value.is_finite());
    finite.fold(min_top, f32::max)
}

/// A value as a percentage of `top`, from 0 to 100. What is not a number is a
/// gap.
pub(crate) fn on_scale(value: Option<f32>, top: f32) -> Option<f32> {
    let value = value.filter(|value| value.is_finite())?;
    Some(if top > 0. {
        (value / top * 100.).clamp(0., 100.)
    } else {
        0.
    })
}

/// Cuts `from..to` into parts to paint: one for each stretch of a single
/// color, and parts no longer than `step` where the color changes.
pub(crate) fn strips(
    from: f32,
    to: f32,
    over: &[(f32, f32)],
    width: f32,
    step: f32,
) -> Vec<(f32, f32)> {
    let mut cuts = vec![from, to];
    for &(start, end) in over {
        let turns = [start - width, start, end, end + width];
        cuts.extend(turns.into_iter().filter(|cut| (from..to).contains(cut)));
    }
    cuts.sort_by(f32::total_cmp);
    cuts.dedup();

    let mut strips: Vec<(f32, f32)> = Vec::new();
    // The color of the last strip, if it has only one.
    let mut last = None;
    for pair in cuts.windows(2) {
        let (start, end) = (pair[0], pair[1]);
        let color = blend(start, over, width);
        let level = [(start + end) / 2., end]
            .iter()
            .all(|x| blend(*x, over, width) == color);
        if !level {
            let count = ((end - start) / step).ceil().max(1.) as usize;
            let at = |ix: usize| {
                if ix == count {
                    end
                } else {
                    start + (end - start) * ix as f32 / count as f32
                }
            };
            strips.extend((0..count).map(|ix| (at(ix), at(ix + 1))));
            last = None;
        } else if last == Some(color)
            && let Some(strip) = strips.last_mut()
        {
            strip.1 = end;
        } else {
            strips.push((start, end));
            last = Some(color);
        }
    }
    strips
}

/// Which labels fit in one line, and where they start. `labels` are positions
/// and widths, oldest first. `first` gets its place before the others, then
/// the newer ones do.
pub(crate) fn place_labels(
    labels: &[(f32, f32)],
    first: Option<usize>,
    width: f32,
    gap: f32,
) -> Vec<(usize, f32)> {
    let mut placed: Vec<(usize, f32)> = Vec::new();
    let others = (0..labels.len()).rev().filter(|ix| Some(*ix) != first);
    for ix in first.into_iter().chain(others) {
        let (x, own) = labels[ix];
        let x = x.min(width - own).max(0.);
        let free = placed
            .iter()
            .all(|&(other, start)| x + own + gap <= start || start + labels[other].1 + gap <= x);
        if free {
            placed.push((ix, x));
        }
    }
    placed
}

/// How far along a movement is after `part` of its time, from 0 to 1: fast at
/// first and slower to the end.
pub(crate) fn ease_out(part: f32) -> f32 {
    let left = 1. - part.clamp(0., 1.);
    1. - left * left * left
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_movement_slows_to_its_end() {
        assert_eq!((ease_out(0.), ease_out(1.)), (0., 1.));
        let (early, late) = (ease_out(0.25), ease_out(1.) - ease_out(0.75));
        assert!(early > 0.5 && late < 0.05, "{early}, {late}");
    }

    const SPIKE: [f32; 9] = [21.0, 23.0, 27.0, 58.0, 84.0, 92.0, 80.0, 46.0, 24.0];
    /// Read every half a second, then every five, and every second at the end.
    const TIMES: [f32; 9] = [0., 0.5, 1., 6., 11., 16., 17., 18., 19.];

    /// Values a second apart.
    fn even(v: &[f32]) -> Smooth {
        Smooth::new((0..v.len()).map(|ix| ix as f32).collect(), v.to_vec())
    }

    #[test]
    fn curve_hits_every_value_and_never_overshoots() {
        let uneven = Smooth::new(TIMES.to_vec(), SPIKE.to_vec());
        for curve in [even(&SPIKE), uneven] {
            for (at, value) in curve.x.iter().zip(&curve.v) {
                assert!((curve.value(*at) - value).abs() < 1e-3);
            }
            for ix in 1..curve.x.len() {
                let (from, to) = (curve.x[ix - 1], curve.x[ix]);
                let low = curve.v[ix - 1].min(curve.v[ix]) - 1e-3;
                let high = curve.v[ix - 1].max(curve.v[ix]) + 1e-3;
                for k in 0..=100 {
                    let y = curve.value(from + (to - from) * k as f32 / 100.);
                    assert!((low..=high).contains(&y), "{y} in {low}..{high}");
                }
            }
        }
    }

    #[test]
    fn over_finds_where_the_curve_crosses() {
        let curve = Smooth::new(TIMES.to_vec(), SPIKE.to_vec());
        let r = curve.over(75.0, 2.5);
        assert_eq!(r.len(), 1);
        let (a, b) = r[0];
        assert!(a > 6.0 && a < 11.0 && b > 17.0 && b < 18.0, "{r:?}");
        assert!((curve.value(a) - 75.0).abs() < 0.05);
    }

    #[test]
    fn times_over_the_limit_that_nearly_meet_are_one() {
        // Up and down every second: no color could be seen to change between.
        let quick: Vec<f32> = (0..60)
            .map(|ix| if ix % 2 == 0 { 90. } else { 10. })
            .collect();
        assert_eq!(even(&quick).over(75., 2.5).len(), 1);
        let mut far = vec![10.; 60];
        far[10] = 90.;
        far[30] = 90.;
        assert_eq!(even(&far).over(75., 2.5).len(), 2);
    }

    #[test]
    fn blend_is_full_inside_and_eases_outside() {
        let r = [(10.0, 12.0)];
        assert_eq!(blend(11.0, &r, 2.0), 1.0);
        assert_eq!(blend(8.0, &r, 2.0), 0.0);
        assert_eq!(blend(14.0, &r, 2.0), 0.0);
        // The middle of a smoothstep.
        assert!((blend(9.0, &r, 2.0) - 0.5).abs() < 1e-6);
        // The stronger one wins.
        for x in [12.25, 12.75] {
            let near = if x < 12.5 { (10.0, 12.0) } else { (13.0, 14.0) };
            assert_eq!(
                blend(x, &[(10.0, 12.0), (13.0, 14.0)], 2.0),
                blend(x, &[near], 2.0)
            );
        }
        assert_eq!(blend(5.0, &[], 2.0), 0.0);
    }

    #[test]
    fn gaps_split_the_curve() {
        let values = [
            (Some(1.0), true),
            (Some(2.0), false),
            (None, false),
            (Some(3.0), false),
            // Nothing is known of the time before it.
            (Some(4.0), true),
        ];
        assert_eq!(runs(values), vec![0..2, 3..4, 4..5]);
        assert!(runs([(None, false), (None, false)]).is_empty());
    }

    /// Five minutes at half a second, two readings to a pixel and eight to a column.
    #[test]
    fn close_values_become_a_calm_line_that_keeps_its_peaks() {
        let points: Vec<(f64, f32)> = (0..=600)
            .map(|ix| {
                let value = match ix {
                    401 => 97.,
                    // Hardly over the rest.
                    301 => 33.,
                    _ => 20. + (ix % 2) as f32 * 10.,
                };
                (3000. + f64::from(ix) / 2., value)
            })
            .collect();
        let drawn = columns(&points, 0., 4., None);
        assert_eq!(drawn.len(), 75 + 2);
        assert!(drawn.is_sorted_by(|a, b| a.0 < b.0));
        type Drawn = Vec<(f64, f32)>;
        let (peaks, calm): (Drawn, Drawn) = drawn[1..76].iter().partition(|of| of.1 > 30.);
        assert!(
            calm.iter().all(|of| (of.1 - 25.).abs() < 1.),
            "{calm:?} is to be calm"
        );
        // At the time it was read.
        assert_eq!(peaks, [points[401]]);
        // The ends are true values.
        assert_eq!((drawn[0], drawn[76]), (points[0], points[600]));
        // Half a second later the ones between are the same.
        let later = columns(&points[1..], 0., 4., None);
        assert_eq!(later[2..], drawn[2..]);
    }

    #[test]
    fn values_with_room_are_all_drawn() {
        for apart in [1.5, 5.] {
            let points: Vec<(f64, f32)> = (0..120)
                .map(|ix| (f64::from(ix) * apart, ix as f32))
                .collect();
            for column in [4., 0., f64::INFINITY, f64::NAN] {
                assert_eq!(
                    columns(&points, 0., column, None),
                    points,
                    "{apart} in {column}"
                );
            }
        }
    }

    #[test]
    fn auto_scale_has_a_floor() {
        assert_eq!(auto_top([0.3], 1.0), 1.0);
        assert_eq!(auto_top([0.3, 8.0], 1.0), 8.0);
        assert_eq!(auto_top([f32::NAN, f32::INFINITY, 2.0], 1.0), 2.0);
    }

    #[test]
    fn flat_and_single_values_do_not_panic() {
        for v in [&[][..], &[80.0], &[80.0; 5]] {
            let curve = even(v);
            for x in [-1.0, 0.0, 0.5, 4.0, 99.0, f32::NAN] {
                assert_eq!(curve.value(x), if v.is_empty() { 0.0 } else { 80.0 });
                assert_eq!(curve.slope(x), 0.0);
            }
            assert_eq!(curve.over(90.0, 2.5), vec![]);
            assert_eq!(curve.over(75.0, 2.5).len(), usize::from(!v.is_empty()));
        }
    }

    #[test]
    fn range_open_at_the_edges() {
        let v = [80.0, 90.0, 95.0, 85.0];
        assert_eq!(even(&v).over(75.0, 2.5), vec![(0.0, 3.0)]);
    }

    /// A value exactly at the limit is not above it.
    #[test]
    fn the_limit_itself_is_not_over() {
        assert_eq!(even(&[75.0, 75.0]).over(75.0, 2.5), vec![]);
    }

    #[test]
    fn slope_is_that_of_the_curve() {
        for curve in [even(&SPIKE), Smooth::new(TIMES.to_vec(), SPIKE.to_vec())] {
            for ix in 1..curve.x.len() {
                let (from, to) = (curve.x[ix - 1], curve.x[ix]);
                let h = (to - from) / 200.;
                for k in 1..20 {
                    let x = from + (to - from) * k as f32 / 20.;
                    let rise = curve.value(x + h) - curve.value(x - h);
                    let near = (curve.slope(x) - rise / (2.0 * h)).abs();
                    assert!(near < 0.3, "{near} at {x}");
                }
            }
        }
    }

    #[test]
    fn finite_values_never_overflow() {
        const MAX: f32 = f32::MAX;
        for v in [
            &[0., 1e20, 2e20][..],
            &[0., 1e-30, 2e-30],
            &[-MAX, 0., MAX],
            &[MAX, -MAX, MAX],
            &[-MAX, MAX],
        ] {
            let curve = even(v);
            assert!(curve.m.iter().all(|m| m.is_finite()), "{v:?}");
            for k in 0..=(v.len() - 1) * 100 {
                let x = k as f32 / 100.;
                let y = curve.value(x);
                assert!(y.is_finite(), "{v:?} at {x}: {y}");
                assert!(curve.slope(x).is_finite(), "{v:?} at {x}");
            }
        }
        // Too small to multiply, but still a slope.
        assert!((even(&[0., 1e-30, 2e-30]).m[1] - 1e-30).abs() < 1e-36);
    }

    #[test]
    fn values_stay_on_the_scale() {
        assert_eq!(on_scale(Some(50.0), 100.0), Some(50.0));
        assert_eq!(on_scale(Some(2.0), 8.0), Some(25.0));
        assert_eq!(on_scale(Some(-3.0), 100.0), Some(0.0));
        assert_eq!(on_scale(Some(250.0), 100.0), Some(100.0));
        assert_eq!(on_scale(Some(f32::MAX), f32::MAX), Some(100.0));
        assert_eq!(on_scale(Some(1.0), 0.0), Some(0.0));
        for v in [None, Some(f32::NAN), Some(f32::INFINITY)] {
            assert_eq!(on_scale(v, 100.0), None);
        }
    }

    #[test]
    fn only_the_blending_parts_are_cut() {
        let over = [(10.0, 12.0)];
        let strips = strips(0.0, 20.0, &over, 2.0, 0.25);
        assert_eq!(strips.first(), Some(&(0.0, 8.0)));
        assert_eq!(strips.last(), Some(&(14.0, 20.0)));
        assert!(strips.contains(&(10.0, 12.0)));
        assert_eq!(strips.len(), 3 + 8 + 8);
        for pair in strips.windows(2) {
            assert_eq!(pair[0].1, pair[1].0);
        }
    }

    #[test]
    fn strips_cover_close_ranges_and_edges() {
        // Between the two the color dips and comes back.
        let near = [(0.0, 4.0), (5.0, 6.0)];
        let cut = strips(0.0, 6.0, &near, 2.0, 0.25);
        assert_eq!(cut.first(), Some(&(0.0, 4.0)));
        assert_eq!(cut.last(), Some(&(5.0, 6.0)));
        assert_eq!(cut.len(), 2 + 4);
        assert_eq!(strips(0.0, 59.0, &[], 2.0, 0.25), vec![(0.0, 59.0)]);
        assert_eq!(strips(3.0, 3.0, &[], 2.0, 0.25), vec![]);
    }

    #[test]
    fn recent_labels_win_and_the_chosen_one_comes_first() {
        // Position and width of each.
        let labels = [(0.0, 50.0), (100.0, 50.0), (120.0, 50.0), (290.0, 50.0)];
        assert_eq!(
            place_labels(&labels, None, 300.0, 8.0),
            vec![(3, 250.0), (2, 120.0), (0, 0.0)]
        );
        assert_eq!(
            place_labels(&labels, Some(1), 300.0, 8.0),
            vec![(1, 100.0), (3, 250.0), (0, 0.0)]
        );
    }
}
