//! What the tests of more than one page need.

// Each test binary takes what it needs of it.
#![allow(dead_code)]

use std::{
    cell::Cell,
    rc::Rc,
    time::{Duration, SystemTime},
};

use gpui_kit::{
    Background, Bounds, Pixels, Window, px,
    test::{TestQueryExt as _, TestWindowExt as _},
};
use mcsm_core::schedule::{Clock as _, WindowsClock};
use mcsm_manager::{AppModel, OpenError, Page, Question, demo::DemoBackend};
use mcsm_ui::tokens::{color, motion};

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
    thumb_of(window, id, color::RAISED)
}

/// The same for one that is painted in `color`, as in a list over the page.
pub fn thumb_of(
    window: &mut Window,
    id: &'static str,
    color: gpui_kit::Rgba,
) -> Option<Bounds<Pixels>> {
    let scale = window.scale_factor();
    let frame = window.find(id).bounds();
    let thumb = Background::from(color);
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

/// How often a timer wakes the app in a minute in which nothing else happens.
pub fn timers_in_a_minute(cx: &mut gpui_kit::TestAppContext) -> usize {
    cx.run_until_parked();
    let end = cx.executor().now() + std::time::Duration::from_secs(60);
    let mut wakes = 0;
    while cx.dispatcher.advance_clock_to_next_timer() && cx.executor().now() <= end {
        cx.run_until_parked();
        wakes += 1;
    }
    wakes
}

/// Closes the window to the notification area, as the close button does while a
/// server is on.
pub fn to_the_tray(model: &gpui_kit::Entity<AppModel>, cx: &mut gpui_kit::TestAppContext) {
    use gpui_kit::AppContext as _;

    let window = cx.read(|cx| model.read(cx).window()).unwrap();
    cx.update_window(window, |_, window, cx| {
        model.update(cx, |model, cx| model.close_requested(window, cx));
    })
    .unwrap();
    cx.run_until_parked();
    assert!(cx.read(|cx| model.read(cx).window()).is_none());
}

/// Has the window go at each turn of the app between a refusal, which `released`
/// lets go of, and the `question` that asks anew about it: wherever that is, it is
/// told once.
pub fn gone_at_each_turn(
    cx: &mut gpui_kit::TestAppContext,
    question: &str,
    released: impl Fn(&mut gpui_kit::TestAppContext) -> gpui_kit::Entity<AppModel>,
) {
    use gpui_kit::AppContext as _;

    for turns in 0..200 {
        let model = released(cx);
        for _ in 0..turns {
            cx.executor().tick();
        }
        let window = cx.read(|cx| model.read(cx).window()).unwrap();
        let is_asked = cx
            .update_window(window, |_, window, cx| {
                window.render_frame(cx);
                window.try_find_by_label(question).is_some()
            })
            .unwrap();
        if is_asked {
            assert!(turns > 1, "it was asked at once");
            return;
        }
        to_the_tray(&model, cx);
        assert_eq!(told(&model, cx).len(), 1, "after {turns}");
    }
    panic!("it is never asked about");
}

/// Something was asked for in the page, and the core refuses it for what waits.
pub struct Refused {
    pub model: gpui_kit::Entity<AppModel>,
    pub backend: Rc<DemoBackend>,
    /// Has the refusal come, which is held until then.
    pub comes: fn(&DemoBackend),
    /// How often the core was asked to do it.
    pub done: fn(&DemoBackend) -> usize,
}

/// Has the user turn away from the page where something is `refused` for what
/// waits: while they are asked whether that may go, which `yes` says, and while
/// something else is in front of that question. It is not asked over what they are
/// at then, and a yes to it does nothing. There has to be a server "lab", and
/// `gone` takes away what it is about, if that can be.
pub fn asked_only_where_it_belongs(
    cx: &mut gpui_kit::TestAppContext,
    yes: &str,
    failed: &str,
    refused: impl Fn(&mut gpui_kit::TestAppContext) -> Refused,
    gone: Option<fn(&DemoBackend)>,
) {
    use gpui_kit::AppContext as _;

    let has = |model: &gpui_kit::Entity<AppModel>, cx: &mut gpui_kit::TestAppContext| {
        let window = cx.read(|cx| model.read(cx).window()).unwrap();
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.try_find_by_label(yes).is_some()
        })
        .unwrap()
    };
    let turns = ["page", "server", "window", "gone"];
    for turn in &turns[..3 + usize::from(gone.is_some())] {
        for behind in [false, true] {
            let at = format!("{turn}, behind another: {behind}");
            let of = refused(cx);
            let model = &of.model;
            if behind {
                of.backend.fail_next_open(OpenError::Failed);
                cx.update(|cx| {
                    model.update(cx, |model, cx| model.open_backup_folder("lab", cx));
                });
                cx.run_until_parked();
            }
            (of.comes)(&of.backend);
            cx.run_until_parked();
            assert_eq!(has(model, cx), !behind, "{at}");
            let before = (of.done)(&of.backend);

            match *turn {
                "page" => cx.update(|cx| {
                    model.update(cx, |model, cx| model.open(Page::Users, cx));
                }),
                "server" => cx.update(|cx| {
                    model.update(cx, |model, cx| model.select("lab", cx));
                }),
                "window" => {
                    to_the_tray(model, cx);
                    cx.update(|cx| model.update(cx, |model, cx| model.show_window(cx)));
                }
                _ => gone.unwrap()(&of.backend),
            }
            cx.run_until_parked();
            if behind {
                // What was in front is read.
                let front = cx.read(|cx| model.read(cx).question().map(|(number, _)| number));
                cx.update(|cx| {
                    model.update(cx, |model, cx| model.answer(front.unwrap(), false, cx));
                });
                cx.run_until_parked();
                assert!(!has(model, cx), "{at}");
            } else if has(model, cx) {
                cx.executor().advance_clock(motion::ARM * 2);
                let window = cx.read(|cx| model.read(cx).window()).unwrap();
                cx.update_window(window, |_, window, cx| {
                    window.render_frame(cx);
                    let id = window.find_by_label(yes).path().last().unwrap().clone();
                    window.click(id, cx);
                })
                .unwrap();
                cx.run_until_parked();
                assert!(!has(model, cx), "{at}");
            }
            assert_eq!((of.done)(&of.backend), before, "{at}");
            let told = told(model, cx);
            // Whoever closes the window has seen the question.
            let is_told = told.iter().any(|told| told.ends_with(failed));
            assert!(is_told || *turn == "window", "{at}: {told:?}");
        }
    }
}

/// The titles of all that went wrong and was told, which are answered by this.
pub fn told(model: &gpui_kit::Entity<AppModel>, cx: &mut gpui_kit::TestAppContext) -> Vec<String> {
    let mut told = Vec::new();
    cx.update(|cx| {
        model.update(cx, |model, cx| {
            while let Some((number, question)) = model.question() {
                if let Question::Failed { title, .. } = question {
                    told.push(title.clone());
                }
                model.answer(number, false, cx);
            }
        });
    });
    cx.run_until_parked();
    told
}
