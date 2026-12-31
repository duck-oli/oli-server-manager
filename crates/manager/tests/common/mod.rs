//! What the tests of more than one page need.

// Each test binary takes what it needs of it.
#![allow(dead_code)]

use std::{
    cell::Cell,
    time::{Duration, SystemTime},
};

use gpui_kit::{
    Background, Bounds, Pixels, Window, px,
    test::{TestQueryExt as _, TestWindowExt as _},
};
use mcsm_core::schedule::{Clock as _, WindowsClock};
use mcsm_ui::tokens::color;

/// For a test that asks for "오늘" or "어제", before it makes the first time of such a day:
/// the page goes by the real clock, so within the last minute of a day it waits for the
/// next one. Only once in a test, as what it made already is of the day it began on.
pub fn stay_within_a_day() {
    thread_local! {
        static LOOKED: Cell<bool> = const { Cell::new(false) };
    }
    if LOOKED.replace(true) {
        return;
    }
    let now = WindowsClock.local(SystemTime::now());
    if (now.hour, now.minute) == (23, 59) {
        std::thread::sleep(Duration::from_secs(61 - u64::from(now.second)));
    }
}

/// Whether what is called `name` is painted as the one blue button.
pub fn is_blue(window: &mut Window, name: &str) -> bool {
    let scale = window.scale_factor();
    let frame = window.find_by_label(name).bounds();
    let blue = Background::from(color::ACCENT);
    // A round shape is painted in pieces: the ground is what they cover together.
    let ground = window
        .painted_quads()
        .iter()
        .filter(|quad| quad.background == blue)
        .map(|quad| quad.bounds.map(|part| px(part.0 / scale)))
        .filter(|at| {
            at.left() >= frame.left() - px(1.)
                && at.right() <= frame.right() + px(1.)
                && at.top() >= frame.top() - px(1.)
                && at.bottom() <= frame.bottom() + px(1.)
        })
        .reduce(|one, other| one.union(&other));
    ground.is_some_and(|ground| ground.size.width >= frame.size.width - px(2.))
}

/// Whether the thumb of a scroll bar is painted at the right edge of `id`.
pub fn has_thumb(window: &mut Window, id: &'static str) -> bool {
    thumb(window, id).is_some()
}

/// Where the thumb of the scroll bar at the right edge of `id` is painted.
pub fn thumb(window: &mut Window, id: &'static str) -> Option<Bounds<Pixels>> {
    let scale = window.scale_factor();
    let frame = window.find(id).bounds();
    let thumb = Background::from(color::RAISED);
    // A round shape is painted in pieces: the thumb is what they cover together.
    window
        .painted_quads()
        .iter()
        .filter(|quad| quad.background == thumb)
        .map(|quad| quad.bounds.map(|part| px(part.0 / scale)))
        .filter(|at| {
            at.size.width <= px(10.)
                && at.left() >= frame.right() - px(18.)
                && at.right() <= frame.right()
                && at.top() >= frame.top()
                && at.bottom() <= frame.bottom()
        })
        .reduce(|one, other| one.union(&other))
        .filter(|at| at.size.height >= px(20.))
}

/// The room between the cards of the page that stand one under another. A card
/// is as much painted card colour as hangs together and is wider and higher
/// than a field: a round shape is painted in pieces.
pub fn card_gaps(window: &mut Window) -> Vec<Pixels> {
    let scale = window.scale_factor();
    let ground = Background::from(color::CARD);
    let mut cards: Vec<Bounds<Pixels>> = window
        .painted_quads()
        .iter()
        .filter(|quad| quad.background == ground)
        .map(|quad| quad.bounds.map(|part| px(part.0 / scale)))
        .collect();
    let touch = |one: &Bounds<Pixels>, other: &Bounds<Pixels>| {
        one.left() <= other.right()
            && other.left() <= one.right()
            && one.top() <= other.bottom()
            && other.top() <= one.bottom()
    };
    while let Some((one, other)) = (0..cards.len()).find_map(|one| {
        (one + 1..cards.len())
            .find(|other| touch(&cards[one], &cards[*other]))
            .map(|other| (one, other))
    }) {
        let joined = cards.swap_remove(other);
        cards[one] = cards[one].union(&joined);
    }
    cards.retain(|card| card.size.width > px(300.) && card.size.height >= px(44.));
    cards.sort_by(|one, other| one.top().partial_cmp(&other.top()).unwrap());
    cards
        .windows(2)
        .filter(|pair| {
            (pair[0].left() - pair[1].left()).abs() < px(1.)
                && (pair[0].right() - pair[1].right()).abs() < px(20.)
        })
        .map(|pair| pair[1].top() - pair[0].bottom())
        .collect()
}
