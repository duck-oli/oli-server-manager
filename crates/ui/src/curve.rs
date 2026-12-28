//! The shape and the colors of a usage curve, without drawing it. `x` is in
//! steps from the first value.

use std::ops::Range;

/// CPU use above this many percent is drawn in the warning color.
pub const WARN_AT: f32 = 75.0;
/// The limit for a curve that warns where it is at its top. Values above the top
/// are drawn there, so none is ever above 100.
pub const FULL_AT: f32 = 99.9;
/// How long the warning color takes to fade, on each side.
pub const BLEND_STEPS: f32 = 2.0;

/// The parts without a gap.
pub fn runs(v: &[Option<f32>]) -> Vec<Range<usize>> {
    let mut start = 0;
    v.split(Option::is_none)
        .filter_map(|part| {
            let run = start..start + part.len();
            start = run.end + 1;
            (!run.is_empty()).then_some(run)
        })
        .collect()
}

/// Back from the wider numbers that the math below needs: products and
/// differences of finite values can be too large, or too small, for `f32`.
fn narrow(value: f64) -> f32 {
    value.clamp(f32::MIN.into(), f32::MAX.into()) as f32
}

/// The slope at every value (monotone cubic): the curve passes through all of
/// them and never goes higher or lower than its two neighbors.
pub fn tangents(v: &[f32]) -> Vec<f32> {
    let steps: Vec<f64> = v
        .windows(2)
        .map(|pair| f64::from(pair[1]) - f64::from(pair[0]))
        .collect();
    let (Some(first), Some(last)) = (steps.first(), steps.last()) else {
        return vec![0.; v.len()];
    };
    let inner = steps.windows(2).map(|pair| {
        let (a, b) = (pair[0], pair[1]);
        if a * b <= 0. {
            0.
        } else {
            2. * a * b / (a + b)
        }
    });
    std::iter::once(*first)
        .chain(inner)
        .chain([*last])
        .map(narrow)
        .collect()
}

/// The value left of `x`, and how far `x` is towards the next one. `None` when
/// there are not two values.
fn segment(v: &[f32], x: f32) -> Option<(usize, f32)> {
    let last = v.len().checked_sub(2)?;
    // `max` first: it turns a NaN into 0.
    let x = x.max(0.).min((last + 1) as f32);
    let i = (x as usize).min(last);
    Some((i, x - i as f32))
}

/// The height of the curve at `x`. Outside the values it stays level.
pub fn value_at(v: &[f32], m: &[f32], x: f32) -> f32 {
    let Some((i, t)) = segment(v, x) else {
        return v.first().copied().unwrap_or(0.);
    };
    let [from, to, start, end, t] = [v[i], v[i + 1], m[i], m[i + 1], t].map(f64::from);
    let u = 1. - t;
    narrow(from + (to - from) * t * t * (3. - 2. * t) + start * t * u * u - end * t * t * u)
}

/// How steep the curve is at `x`, per step.
pub(crate) fn slope_at(v: &[f32], m: &[f32], x: f32) -> f32 {
    let Some((i, t)) = segment(v, x) else {
        return 0.;
    };
    let [from, to, start, end, t] = [v[i], v[i + 1], m[i], m[i + 1], t].map(f64::from);
    let u = 1. - t;
    narrow(6. * (to - from) * t * u + start * u * (1. - 3. * t) + end * t * (3. * t - 2.))
}

/// Where the curve is above `limit`, from and to.
pub fn over(v: &[f32], m: &[f32], limit: f32) -> Vec<(f32, f32)> {
    let Some(first) = v.first() else {
        return Vec::new();
    };
    let mut ranges = Vec::new();
    let mut since = (*first > limit).then_some(0.);
    for i in 1..v.len() {
        let above = v[i - 1] > limit;
        if above == (v[i] > limit) {
            continue;
        }
        // The curve only rises or only falls between two values, so it
        // crosses once.
        let (mut low, mut high) = (0., 1.);
        for _ in 0..30 {
            let middle = (low + high) / 2.;
            if (value_at(v, m, (i - 1) as f32 + middle) > limit) == above {
                low = middle;
            } else {
                high = middle;
            }
        }
        let x = (i - 1) as f32 + low;
        match since.take() {
            Some(start) => ranges.push((start, x)),
            None => since = Some(x),
        }
    }
    ranges.extend(since.map(|start| (start, (v.len() - 1) as f32)));
    ranges
}

/// The color at `x`: 0 is the bar color, 1 the warning color. Every range is
/// fully 1 and fades within `width` steps outside of it.
pub fn blend(x: f32, over: &[(f32, f32)], width: f32) -> f32 {
    over.iter()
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
pub fn auto_top(a: &[Option<f32>], b: &[Option<f32>], min_top: f32) -> f32 {
    a.iter()
        .chain(b)
        .flatten()
        .copied()
        .filter(|value| value.is_finite())
        .fold(min_top, f32::max)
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
/// color, and parts of at most `step` steps where the color changes.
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

/// The value nearest to `x`, when `count` values share `width`.
pub(crate) fn nearest(x: f32, width: f32, count: usize) -> usize {
    let last = count.saturating_sub(1);
    ((x / width * last as f32).round() as usize).min(last)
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

/// The lines of a curve as they are drawn, also on the way from one reading to
/// the next.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Shape {
    /// The values of each line, by step, the oldest first: those of the curve,
    /// the last one now, and before them those that are still seen as they
    /// leave to the left.
    pub lines: Vec<Vec<Option<f32>>>,
    /// The top of the scale.
    pub top: f32,
    /// How many steps right of its place each value is.
    pub shift: f32,
}

/// How far along a movement is after `part` of its time, from 0 to 1: fast at
/// first and slower to the end.
pub(crate) fn ease_out(part: f32) -> f32 {
    let left = 1. - part.clamp(0., 1.);
    1. - left * left * left
}

/// What is drawn when `part` of the way from `from` to `to` is done, a number
/// from 0 to 1. `steps` is how many steps of the history have passed between the
/// two, by which the values of `from` are further left in `to`. `to` holds the
/// values of the curve and nothing left of it.
pub(crate) fn between(from: &Shape, to: &Shape, steps: usize, part: f32) -> Shape {
    // At the end, what is left of the curve is let go of too: it looks as it
    // does when shown at once.
    if part >= 1. {
        return to.clone();
    }
    let way = |from: f32, to: f32| from + (to - from) * part;
    let shift = way(from.shift + steps as f32, 0.);
    let lines = from.lines.iter().zip(&to.lines).map(|(from, to)| {
        // Of `from` there are these left of the curve already.
        let left = from.len().saturating_sub(to.len());
        // One beyond the edge is seen in part, and the one before it shapes the
        // curve there.
        let kept = (left + steps).min(shift as usize + 2);
        let old = |ix: usize| from.get(ix).copied().flatten();
        let before = (0..kept).rev().map(|back| {
            let ix = (left + steps).checked_sub(back + 1);
            ix.and_then(old)
        });
        let curve = to.iter().enumerate().map(|(ix, to)| {
            // What was drawn there, or what was now for a step that is new.
            let from = old((left + ix + steps).min(from.len().saturating_sub(1)));
            // No value rises from a gap or falls into one.
            from.zip(*to).map(|(from, to)| way(from, to)).or(*to)
        });
        before.chain(curve).collect()
    });
    Shape {
        lines: lines.collect(),
        top: way(from.top, to.top),
        shift,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A curve of four values, which is enough to see them move.
    fn shape(values: [Option<f32>; 4]) -> Shape {
        Shape {
            lines: vec![values.to_vec()],
            top: 100.,
            shift: 0.,
        }
    }

    fn all(values: [f32; 4]) -> Shape {
        shape(values.map(Some))
    }

    /// Where each value of the first line is, and what it is: in steps from the
    /// left edge of the curve.
    fn places(shape: &Shape) -> Vec<(f32, Option<f32>)> {
        let line = &shape.lines[0];
        let before = line.len() - 4;
        line.iter()
            .enumerate()
            .map(|(ix, value)| (ix as f32 - before as f32 + shape.shift, *value))
            .filter(|(at, _)| (0. ..=3.).contains(at))
            .collect()
    }

    #[test]
    fn a_value_that_changes_glides_to_the_new_one() {
        let (from, to) = (all([1., 2., 3., 4.]), all([1., 2., 3., 8.]));
        assert_eq!(between(&from, &to, 0, 0.), from);
        assert_eq!(between(&from, &to, 0, 0.5), all([1., 2., 3., 6.]));
        assert_eq!(between(&from, &to, 0, 1.), to);
    }

    #[test]
    fn a_step_that_passes_takes_the_curve_one_to_the_left() {
        let (from, to) = (all([1., 2., 3., 4.]), all([2., 3., 4., 4.]));
        // At first all is where it was.
        let start = between(&from, &to, 1, 0.);
        assert_eq!(places(&start), places(&from));
        // Half a step on, the oldest one is half out of sight and the newest
        // one half in it.
        let half = between(&from, &to, 1, 0.5);
        assert_eq!(half.shift, 0.5);
        assert_eq!(half.lines[0], [1., 2., 3., 4., 4.].map(Some));
        assert_eq!(between(&from, &to, 1, 1.), to);
    }

    #[test]
    fn a_step_and_new_values_move_at_once() {
        let (from, to) = (all([1., 2., 3., 4.]), all([2., 3., 6., 9.]));
        let half = between(&from, &to, 1, 0.5);
        assert_eq!(half.shift, 0.5);
        // The one that was now goes to what it was at the end of its step, and
        // the new one from there to its own.
        assert_eq!(half.lines[0], [1., 2., 3., 5., 6.5].map(Some));
    }

    #[test]
    fn a_gap_is_never_drawn_over() {
        // A value where there was none is there at once, and one that is gone
        // is gone at once: nothing rises from 0 or falls to it.
        let from = shape([Some(1.), None, None, Some(4.)]);
        let to = shape([Some(1.), Some(2.), None, None]);
        assert_eq!(between(&from, &to, 0, 0.), to);
        assert_eq!(between(&from, &to, 0, 0.5), to);
        // The same at both ends of a step.
        let from = shape([None, None, Some(3.), Some(4.)]);
        let to = shape([None, Some(3.), Some(4.), None]);
        let half = between(&from, &to, 1, 0.5);
        assert_eq!(half.lines[0], [None, None, Some(3.), Some(4.), None]);
    }

    #[test]
    fn the_scale_changes_on_the_way() {
        let from = Shape {
            top: 10.,
            ..all([1., 2., 3., 4.])
        };
        let to = Shape {
            top: 20.,
            ..all([1., 2., 3., 4.])
        };
        assert_eq!(between(&from, &to, 0, 0.5).top, 15.);
    }

    #[test]
    fn every_line_moves() {
        let two = |second: f32| Shape {
            lines: vec![vec![Some(1.); 4], vec![Some(second); 4]],
            top: 100.,
            shift: 0.,
        };
        let half = between(&two(2.), &two(4.), 0, 0.5);
        assert_eq!(half.lines, two(3.).lines);
    }

    #[test]
    fn a_new_movement_goes_on_from_where_the_last_was() {
        let first = all([1., 2., 3., 4.]);
        let second = all([2., 3., 4., 4.]);
        let under_way = between(&first, &second, 1, 0.5);
        // With new values of the same step.
        let third = all([2., 3., 4., 8.]);
        let start = between(&under_way, &third, 0, 0.);
        assert_eq!(places(&start), places(&under_way));
        assert_eq!(between(&under_way, &third, 0, 0.5).shift, 0.25);
        assert_eq!(places(&between(&under_way, &third, 0, 1.)), places(&third));
        // With one more step, which is added to the way left.
        let fourth = all([3., 4., 8., 8.]);
        let start = between(&under_way, &fourth, 1, 0.);
        assert_eq!(start.shift, 1.5);
        assert_eq!(places(&start), places(&under_way));
        assert_eq!(
            places(&between(&under_way, &fourth, 1, 1.)),
            places(&fourth)
        );
    }

    #[test]
    fn what_is_left_of_the_curve_is_not_kept() {
        let mut drawn = all([1., 2., 3., 4.]);
        for n in 0..20 {
            let next = all([2., 3., 4., n as f32]);
            drawn = between(&drawn, &next, 1, 0.5);
            assert!(drawn.lines[0].len() <= 4 + 3, "{drawn:?}");
        }
    }

    #[test]
    fn a_movement_slows_to_its_end() {
        assert_eq!((ease_out(0.), ease_out(1.)), (0., 1.));
        let (early, late) = (ease_out(0.25), ease_out(1.) - ease_out(0.75));
        assert!(early > 0.5 && late < 0.05, "{early}, {late}");
    }

    const SPIKE: [f32; 9] = [21.0, 23.0, 27.0, 58.0, 84.0, 92.0, 80.0, 46.0, 24.0];

    #[test]
    fn curve_hits_every_value_and_never_overshoots() {
        let m = tangents(&SPIKE);
        for (i, v) in SPIKE.iter().enumerate() {
            assert!((value_at(&SPIKE, &m, i as f32) - v).abs() < 1e-3);
        }
        for k in 0..=800 {
            let y = value_at(&SPIKE, &m, k as f32 / 100.0);
            assert!((21.0 - 1e-3..=92.0 + 1e-3).contains(&y));
        }
    }

    #[test]
    fn over_finds_where_the_curve_crosses() {
        let m = tangents(&SPIKE);
        let r = over(&SPIKE, &m, 75.0);
        assert_eq!(r.len(), 1);
        let (a, b) = r[0];
        assert!(a > 3.0 && a < 4.0 && b > 6.0 && b < 7.0);
        assert!((value_at(&SPIKE, &m, a) - 75.0).abs() < 0.05);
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
        assert_eq!(
            blend(12.5, &[(10.0, 12.0), (13.0, 14.0)], 2.0),
            blend(12.5, &[(13.0, 14.0)], 2.0)
        );
    }

    #[test]
    fn gaps_split_the_curve() {
        assert_eq!(
            runs(&[Some(1.0), Some(2.0), None, Some(3.0)]),
            vec![0..2, 3..4]
        );
        assert!(runs(&[None, None]).is_empty());
    }

    #[test]
    fn auto_scale_has_a_floor() {
        assert_eq!(auto_top(&[Some(0.3), None], &[], 1.0), 1.0);
        assert_eq!(auto_top(&[Some(0.3)], &[Some(8.0)], 1.0), 8.0);
        assert_eq!(
            auto_top(&[Some(f32::NAN), Some(f32::INFINITY)], &[Some(2.0)], 1.0),
            2.0
        );
    }

    #[test]
    fn flat_and_single_values_do_not_panic() {
        for v in [&[][..], &[80.0], &[80.0; 5]] {
            let m = tangents(v);
            assert_eq!(m.len(), v.len());
            for x in [-1.0, 0.0, 0.5, 4.0, 99.0, f32::NAN] {
                let y = value_at(v, &m, x);
                assert_eq!(y, if v.is_empty() { 0.0 } else { 80.0 });
                assert_eq!(slope_at(v, &m, x), 0.0);
            }
            assert_eq!(over(v, &m, 90.0), vec![]);
            assert_eq!(over(v, &m, 75.0).len(), usize::from(!v.is_empty()));
        }
    }

    #[test]
    fn range_open_at_the_edges() {
        let v = [80.0, 90.0, 95.0, 85.0];
        assert_eq!(over(&v, &tangents(&v), 75.0), vec![(0.0, 3.0)]);
    }

    /// A value exactly at the limit is not above it.
    #[test]
    fn the_limit_itself_is_not_over() {
        let v = [75.0, 75.0];
        assert_eq!(over(&v, &tangents(&v), 75.0), vec![]);
    }

    #[test]
    fn slope_is_that_of_the_curve() {
        let m = tangents(&SPIKE);
        for k in 1..80 {
            let x = k as f32 / 10.0 + 0.05;
            if x >= 7.98 {
                break;
            }
            let h = 0.01;
            let rise = value_at(&SPIKE, &m, x + h) - value_at(&SPIKE, &m, x - h);
            assert!((slope_at(&SPIKE, &m, x) - rise / (2.0 * h)).abs() < 0.1);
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
            let m = tangents(v);
            assert!(m.iter().all(|m| m.is_finite()), "{v:?}: {m:?}");
            for k in 0..=(v.len() - 1) * 100 {
                let x = k as f32 / 100.;
                let y = value_at(v, &m, x);
                assert!(y.is_finite(), "{v:?} at {x}: {y}");
                assert!(slope_at(v, &m, x).is_finite(), "{v:?} at {x}");
            }
        }
        // Too small to multiply, but still a slope.
        assert!((tangents(&[0., 1e-30, 2e-30])[1] - 1e-30).abs() < 1e-36);
        assert_eq!(tangents(&[0., 1e20, 2e20]), vec![1e20; 3]);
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
    fn nearest_value_to_the_mouse() {
        assert_eq!(nearest(0.0, 590.0, 60), 0);
        assert_eq!(nearest(-20.0, 590.0, 60), 0);
        assert_eq!(nearest(194.0, 590.0, 60), 19);
        assert_eq!(nearest(196.0, 590.0, 60), 20);
        assert_eq!(nearest(900.0, 590.0, 60), 59);
        assert_eq!(nearest(5.0, 0.0, 60), 59);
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
