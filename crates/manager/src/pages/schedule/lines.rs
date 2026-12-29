//! The lines of a list that are drawn one by one, each under a number of its
//! own, with those that went a moment ago where they were, so that they can be
//! seen going. A step has no name of its own, and one known by its place would
//! make the wrong line move.

use std::time::Instant;

use mcsm_core::plans::Step;
use mcsm_ui::tokens::motion;

/// Of each line of `now`, which line of `before` it is, if any.
type Matched = Vec<Option<usize>>;

pub(super) struct Line<T> {
    pub key: u64,
    pub value: T,
    /// Where it is in the list now. `None`: it went, and is seen going.
    pub at: Option<usize>,
    born: Option<Instant>,
    left: Option<Instant>,
}

impl<T> Line<T> {
    /// Whether it went so short ago that it is still seen.
    pub fn closing(&self, now: Option<Instant>) -> bool {
        let since = self.left.zip(now);
        since.is_some_and(|(left, now)| now - left < motion::LEAVE)
    }

    /// Whether it came so short ago that it may not have been drawn yet.
    pub fn born(&self, now: Option<Instant>) -> bool {
        let since = self.born.zip(now);
        since.is_some_and(|(born, now)| now - born < motion::ENTER)
    }
}

pub(super) struct Lines<T> {
    all: Vec<Line<T>>,
    next: u64,
    /// The list was taken before: what is new from now on comes.
    filled: bool,
}

impl<T> Default for Lines<T> {
    fn default() -> Self {
        Lines {
            all: Vec::new(),
            next: 0,
            filled: false,
        }
    }
}

impl<T: Clone> Lines<T> {
    pub fn all(&self) -> &[Line<T>] {
        &self.all
    }

    /// Takes the list as it is now. `now`: the time, or `None` with the
    /// animations off, when nothing comes or goes. `stands`: what is new is
    /// there already, in the place of what was seen.
    pub fn follow(
        &mut self,
        list: &[T],
        matched: impl FnOnce(&[&T], &[T]) -> Matched,
        now: Option<Instant>,
        stands: bool,
    ) {
        let present: Vec<usize> = (0..self.all.len())
            .filter(|ix| self.all[*ix].at.is_some())
            .collect();
        let values: Vec<&T> = present.iter().map(|ix| &self.all[*ix].value).collect();
        let matched = matched(&values, list);

        let born = now.filter(|_| self.filled && !stands);
        let mut kept = vec![false; self.all.len()];
        let mut shown: Vec<Line<T>> = Vec::with_capacity(list.len());
        for (at, (value, was)) in list.iter().zip(matched).enumerate() {
            let was = was.map(|was| present[was]);
            let (key, born) = match was {
                Some(was) => {
                    kept[was] = true;
                    (self.all[was].key, self.all[was].born)
                }
                None => {
                    self.next += 1;
                    (self.next, born)
                }
            };
            shown.push(Line {
                key,
                value: value.clone(),
                at: Some(at),
                born,
                left: None,
            });
        }

        // Each that goes stays after the one it was after.
        let before: Vec<u64> = self.all.iter().map(|line| line.key).collect();
        for (ix, line) in std::mem::take(&mut self.all).into_iter().enumerate() {
            let left = match line.at {
                Some(_) if kept[ix] => continue,
                Some(_) => now,
                None => line
                    .left
                    .filter(|left| now.is_some_and(|now| now - *left < motion::ENTER)),
            };
            if left.is_none() {
                continue;
            }
            let after = before[..ix].iter().rev().find_map(|key| {
                let at = shown.iter().position(|line| line.key == *key);
                at.map(|at| at + 1)
            });
            let line = Line {
                at: None,
                born: None,
                left,
                ..line
            };
            shown.insert(after.unwrap_or(0), line);
        }
        self.all = shown;
        self.filled = true;
    }
}

/// Lines that are told apart by what they are.
pub(super) fn matched_alike<T: PartialEq>(before: &[&T], now: &[T]) -> Matched {
    let found = |value: &T| before.iter().position(|was| *was == value);
    now.iter().map(found).collect()
}

/// Steps, which can be equal to each other, be changed where they are and be
/// moved.
pub(super) fn matched_steps(before: &[&Step], now: &[Step]) -> Matched {
    let (n, m) = (before.len(), now.len());
    let changed = before.iter().zip(now).filter(|(was, is)| **was != *is);
    if n == m && changed.count() == 1 {
        return (0..m).map(Some).collect();
    }
    // The longest row of steps that are in the same order stays where it is.
    let mut long = vec![vec![0usize; m + 1]; n + 1];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            long[i][j] = match *before[i] == now[j] {
                true => long[i + 1][j + 1] + 1,
                false => long[i + 1][j].max(long[i][j + 1]),
            };
        }
    }
    let mut matched = vec![None; m];
    let mut taken = vec![false; n];
    let (mut i, mut j) = (0, 0);
    while i < n && j < m {
        if *before[i] == now[j] {
            (matched[j], taken[i]) = (Some(i), true);
            (i, j) = (i + 1, j + 1);
        } else if long[i + 1][j] >= long[i][j + 1] {
            i += 1;
        } else {
            j += 1;
        }
    }
    // What is left of both was moved.
    for (step, found) in now.iter().zip(&mut matched) {
        if found.is_none() {
            *found = (0..n).find(|i| !taken[*i] && before[*i] == step);
            if let Some(i) = *found {
                taken[i] = true;
            }
        }
    }
    matched
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    fn wait(seconds: u32) -> Step {
        Step::Wait { seconds }
    }

    /// The numbers of the lines and whether each is there, after `before` became
    /// `after`.
    fn followed(before: &[Step], after: &[Step]) -> Vec<(u64, bool)> {
        let now = Instant::now();
        let mut lines = Lines::default();
        lines.follow(before, matched_steps, Some(now), false);
        let later = now + Duration::from_secs(1);
        lines.follow(after, matched_steps, Some(later), false);
        let all = lines.all().iter();
        all.map(|line| (line.key, line.at.is_some())).collect()
    }

    #[test]
    fn the_step_that_is_taken_out_goes_where_it_was() {
        let steps = [wait(1), wait(2), wait(3)];
        let first = followed(&steps, &steps[1..]);
        assert_eq!(first, [(1, false), (2, true), (3, true)]);
        let middle = followed(&steps, &[wait(1), wait(3)]);
        assert_eq!(middle, [(1, true), (2, false), (3, true)]);
        // One of two that are equal, told by what is around it.
        let twice = [wait(1), wait(2), wait(1)];
        let left = followed(&twice, &[wait(2), wait(1)]);
        assert_eq!(left, [(1, false), (2, true), (3, true)]);
    }

    #[test]
    fn a_step_keeps_its_number_when_it_is_changed_or_moved() {
        let steps = [wait(1), wait(2), wait(3)];
        let changed = followed(&steps, &[wait(1), wait(9), wait(3)]);
        assert_eq!(changed, [(1, true), (2, true), (3, true)]);
        let moved = followed(&steps, &[wait(2), wait(3), wait(1)]);
        assert_eq!(moved, [(2, true), (3, true), (1, true)]);
    }

    #[test]
    fn what_went_is_forgotten_and_nothing_goes_without_animations() {
        let now = Instant::now();
        let mut lines = Lines::default();
        lines.follow(&[wait(1), wait(2)], matched_steps, Some(now), false);
        lines.follow(&[wait(1)], matched_steps, Some(now), false);
        assert_eq!(lines.all().len(), 2);
        let later = now + Duration::from_secs(1);
        lines.follow(&[wait(1)], matched_steps, Some(later), false);
        assert_eq!(lines.all().len(), 1);
        lines.follow(&[], matched_steps, None, false);
        assert!(lines.all().is_empty());
    }
}
