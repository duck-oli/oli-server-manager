//! The shape and the colors of a usage curve, without drawing it. `x` is in
//! minutes from the first value.

use std::ops::Range;

/// CPU use above this many percent is drawn in the warning color.
pub const WARN_AT: f32 = 75.0;
/// The limit for a curve that warns where it is at its top. Values above the top
/// are drawn there, so none is ever above 100.
pub const FULL_AT: f32 = 99.9;
/// How long the warning color takes to fade, on each side.
pub const BLEND_MINUTES: f32 = 2.0;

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

/// How steep the curve is at `x`, per minute.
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
/// fully 1 and fades within `width` minutes outside of it.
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
/// color, and parts of at most `step` minutes where the color changes.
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

#[cfg(test)]
mod tests {
    use super::*;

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
