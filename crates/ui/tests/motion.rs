//! What comes, goes and glides: how it begins and ends, and that it is never in
//! the way.

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    time::Duration,
};

use gpui_kit::{
    AnyElement, AnyWindowHandle, App, AppContext as _, Bounds, Context, InputEvent as _,
    InteractiveElement as _, IntoElement, Modifiers, ModifiersChangedEvent, MouseButton,
    MouseDownEvent, MouseUpEvent, ParentElement as _, Pixels, Point, Render, Rgba, ScrollDelta,
    ScrollEvent, ScrollHandle, StatefulInteractiveElement as _, Styled as _, TestAppContext,
    TestSupportExt as _, Window,
    base::Root,
    div, point, px, size,
    test::{TestQueryExt as _, TestWindowExt as _},
};
use mcsm_ui::{
    BtnStyle, IconName, Rise as _, SideItem, SideRow, Surface, TabItem, arriving, arriving_in,
    button, context_menu, dialog, glide, menu_entry, newcomers, popover, reveal, reveal_drawn,
    segmented, select, side_list, tabs, toast,
    tokens::{color, motion, size as sizes},
};

type Build = Rc<dyn Fn(&mut Window, &mut App) -> AnyElement>;

struct Host(Build);

impl Render for Host {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .bg(color::MAIN)
            .child((self.0)(window, cx))
    }
}

struct Stage {
    window: AnyWindowHandle,
}

fn open<E: IntoElement>(
    cx: &mut TestAppContext,
    build: impl Fn(&mut Window, &mut App) -> E + 'static,
) -> Stage {
    cx.update(mcsm_ui::init);
    let build: Build = Rc::new(move |window, cx| build(window, cx).into_any_element());
    let window = cx.open_window(size(px(1100.), px(720.)), |window, cx| {
        let view = cx.new(|_| Host(build));
        Root::new(view, window, cx)
    });
    let stage = Stage {
        window: window.into(),
    };
    stage.step(cx, |window, _| window.activate_window());
    stage
}

impl Stage {
    /// Runs `f` on a freshly drawn frame, then lets deferred work finish.
    fn step<R>(&self, cx: &mut TestAppContext, f: impl FnOnce(&mut Window, &mut App) -> R) -> R {
        let result = cx
            .update_window(self.window, |_, window, cx| {
                window.render_frame(cx);
                f(window, cx)
            })
            .unwrap();
        cx.run_until_parked();
        cx.update_window(self.window, |_, window, cx| window.render_frame(cx))
            .unwrap();
        result
    }

    fn wait(&self, cx: &mut TestAppContext, length: Duration) {
        cx.executor().advance_clock(length);
        self.step(cx, |window, _| window.refresh());
    }

    fn there(&self, cx: &mut TestAppContext, id: &'static str) -> bool {
        self.step(cx, |window, _| window.try_find(id).is_some())
    }

    fn bounds(&self, cx: &mut TestAppContext, id: &'static str) -> Bounds<Pixels> {
        self.step(cx, |window, _| window.find(id).bounds())
    }

    fn top(&self, cx: &mut TestAppContext, id: &'static str) -> Pixels {
        self.bounds(cx, id).top()
    }

    fn click(&self, cx: &mut TestAppContext, id: &'static str) {
        self.step(cx, |window, cx| window.click(id, cx));
    }

    /// The mouse goes down and up there, whatever is there.
    fn press_at(&self, cx: &mut TestAppContext, position: Point<Pixels>) {
        self.step(cx, |window, cx| {
            let (button, modifiers) = (MouseButton::Left, Modifiers::none());
            let down = MouseDownEvent {
                button,
                position,
                modifiers,
                click_count: 1,
                first_mouse: false,
            };
            window.dispatch_event(down.to_platform_input(), cx);
            let up = MouseUpEvent {
                button,
                position,
                modifiers,
                click_count: 1,
            };
            window.dispatch_event(up.to_platform_input(), cx);
        });
    }

    /// Whether drawing it asks for another frame.
    fn moves(&self, cx: &mut TestAppContext) -> bool {
        cx.update_window(self.window, |_, window, cx| {
            window.simulate_next_frame(cx);
            window.render_frame(cx);
            window.simulate_next_frame(cx) > 0
        })
        .unwrap()
    }

    /// The only thing painted in `color`.
    #[track_caller]
    fn painted(&self, cx: &mut TestAppContext, color: Rgba) -> Bounds<Pixels> {
        let mut found = self.step(cx, |window, _| {
            let scale = window.scale_factor();
            window
                .painted_quads()
                .iter()
                .filter(|quad| quad.background.as_solid() == Some(color.into()))
                .map(|quad| quad.bounds.map(|side| px(side.0 / scale)))
                .collect::<Vec<_>>()
        });
        // One shape can be painted in several pieces, which say the whole of it.
        found.dedup();
        assert_eq!(found.len(), 1, "{found:?}");
        found[0]
    }
}

const HALF: Duration = Duration::from_millis(60);

fn counted() -> (Rc<Cell<usize>>, Rc<Cell<usize>>) {
    let count = Rc::new(Cell::new(0));
    (count.clone(), count)
}

struct Column {
    stage: Stage,
    shown: Rc<Cell<bool>>,
    inside: Rc<Cell<usize>>,
    below: Rc<Cell<usize>>,
}

/// A column with a part that can come and go between two that stand.
fn column(cx: &mut TestAppContext, shown: bool) -> Column {
    let shown = Rc::new(Cell::new(shown));
    let (inside, told_inside) = counted();
    let (below, told_below) = counted();
    let stage = open(cx, {
        let shown = shown.clone();
        move |_, _| {
            let (inside, below) = (told_inside.clone(), told_below.clone());
            div()
                .flex()
                .flex_col()
                .gap(px(10.))
                .child(div().id("above").test_support().h(px(40.)))
                .child(
                    reveal("part", shown.get().then_some("가"), move |said, _, _| {
                        div().id("inside").test_support().h(px(100.)).child(
                            button("press-inside", said, BtnStyle::Secondary)
                                .on_click(move |_, _, _| inside.set(inside.get() + 1)),
                        )
                    })
                    .gap(px(10.)),
                )
                .child(
                    div().id("below").test_support().h(px(40.)).child(
                        button("press-below", "아래", BtnStyle::Secondary)
                            .on_click(move |_, _, _| below.set(below.get() + 1)),
                    ),
                )
        }
    });
    Column {
        stage,
        shown,
        inside,
        below,
    }
}

#[gpui_kit::test]
fn a_part_opens_its_height_and_what_is_below_glides(cx: &mut TestAppContext) {
    let Column { stage, shown, .. } = column(cx, false);
    assert!(!stage.there(cx, "inside"));
    assert_eq!(stage.top(cx, "below"), px(50.), "as if there was no part");
    assert!(!stage.moves(cx));

    shown.set(true);
    assert_eq!(stage.top(cx, "below"), px(50.), "from where it is");
    let mut last = px(50.);
    for _ in 0..3 {
        stage.wait(cx, HALF);
        let now = stage.top(cx, "below");
        assert!(now > last && now < px(160.), "{now:?} after {last:?}");
        last = now;
    }
    stage.wait(cx, Duration::from_millis(20));
    assert_eq!(stage.top(cx, "below"), px(160.));
    assert_eq!(stage.bounds(cx, "inside").size.height, px(100.));
    assert!(!stage.moves(cx), "nothing is drawn anew when nothing moves");
}

#[gpui_kit::test]
fn a_part_closes_quicker_and_leaves_nothing(cx: &mut TestAppContext) {
    let Column { stage, shown, .. } = column(cx, true);
    assert_eq!(stage.top(cx, "below"), px(160.), "it came with the page");
    assert!(!stage.moves(cx));

    shown.set(false);
    stage.step(cx, |window, _| window.refresh());
    stage.wait(cx, HALF);
    assert!(stage.there(cx, "inside"), "its content is seen going");
    let now = stage.top(cx, "below");
    assert!(now > px(50.) && now < px(160.), "{now:?}");
    stage.wait(cx, HALF);
    assert_eq!(stage.top(cx, "below"), px(50.));
    assert!(!stage.there(cx, "inside"));
    assert!(!stage.moves(cx));
    // No stop of the keyboard is left either.
    stage.step(cx, |window, cx| window.press("tab", cx));
    stage.step(cx, |window, _| {
        assert_eq!(window.find("press-below").focused(), Some(true));
    });
}

#[gpui_kit::test]
fn a_part_that_turns_back_goes_on_from_where_it_is(cx: &mut TestAppContext) {
    let Column { stage, shown, .. } = column(cx, false);
    shown.set(true);
    stage.step(cx, |window, _| window.refresh());
    stage.wait(cx, Duration::from_millis(30));
    let there = stage.top(cx, "below");
    assert!(there > px(50.) && there < px(160.), "{there:?}");
    shown.set(false);
    assert_eq!(stage.top(cx, "below"), there);
    stage.wait(cx, Duration::from_millis(20));
    assert!(stage.top(cx, "below") < there);
}

#[gpui_kit::test]
fn what_is_in_a_part_and_below_it_can_be_pressed_while_it_opens(cx: &mut TestAppContext) {
    let Column {
        stage,
        shown,
        inside,
        below,
    } = column(cx, false);
    shown.set(true);
    stage.step(cx, |window, _| window.refresh());
    stage.wait(cx, HALF);
    assert!(stage.moves(cx));
    stage.click(cx, "press-inside");
    stage.click(cx, "press-below");
    assert_eq!((inside.get(), below.get()), (1, 1));
}

#[gpui_kit::test]
fn what_goes_cannot_be_pressed_and_keeps_no_focus(cx: &mut TestAppContext) {
    let Column {
        stage,
        shown,
        inside,
        ..
    } = column(cx, true);
    stage.step(cx, |window, cx| window.press("tab", cx));
    stage.step(cx, |window, _| {
        assert_eq!(window.find("press-inside").focused(), Some(true));
    });
    shown.set(false);
    stage.step(cx, |window, _| window.refresh());
    let at = stage.bounds(cx, "press-inside").origin + point(px(4.), px(4.));
    stage.step(cx, |window, cx| window.press("enter", cx));
    stage.press_at(cx, at);
    assert_eq!(inside.get(), 0);
    stage.step(cx, |window, _| {
        assert_ne!(window.find("press-inside").focused(), Some(true));
    });
}

#[gpui_kit::test]
fn without_animations_a_part_is_there_in_one_frame(cx: &mut TestAppContext) {
    let Column { stage, shown, .. } = column(cx, false);
    cx.update(|cx| cx.set_reduce_motion(true));
    for (there, top) in [(true, px(160.)), (false, px(50.)), (true, px(160.))] {
        shown.set(there);
        let drawn = cx
            .update_window(stage.window, |_, window, cx| {
                window.render_frame(cx);
                let below = window.find("below").bounds().top();
                (window.try_find("inside").is_some(), below)
            })
            .unwrap();
        assert_eq!(drawn, (there, top));
        assert!(!stage.moves(cx));
    }
}

#[gpui_kit::test]
fn the_mark_of_a_choice_glides_and_ends_on_the_new_one(cx: &mut TestAppContext) {
    let chosen = Rc::new(Cell::new(0));
    let stage = open(cx, {
        let chosen = chosen.clone();
        move |_, _| {
            let to = chosen.clone();
            div().flex().child(
                segmented("s", &["하나", "둘", "셋"], chosen.get())
                    .on_select(move |ix, _, _| to.set(ix)),
            )
        }
    });
    let place = |cx: &mut TestAppContext, name: &'static str| {
        stage.step(cx, |window, _| window.find_by_label(name).bounds())
    };
    let (first, second, third) = (place(cx, "하나"), place(cx, "둘"), place(cx, "셋"));
    assert_eq!(stage.painted(cx, color::RAISED), first);
    assert!(!stage.moves(cx));

    let press = |cx: &mut TestAppContext, at: Bounds<Pixels>| {
        stage.press_at(cx, at.center());
    };
    press(cx, third);
    assert_eq!(chosen.get(), 2, "it is chosen at once");
    assert_eq!(stage.painted(cx, color::RAISED), first, "from the old one");
    stage.wait(cx, Duration::from_millis(30));
    let between = stage.painted(cx, color::RAISED);
    assert!(between.left() > first.left() && between.left() < third.left());

    // In the middle of it another one is pressed.
    press(cx, second);
    assert_eq!(chosen.get(), 1);
    assert_eq!(
        stage.painted(cx, color::RAISED),
        between,
        "from where it is"
    );
    stage.wait(cx, motion::MOVE);
    assert_eq!(stage.painted(cx, color::RAISED), second);
    assert!(!stage.moves(cx));

    cx.update(|cx| cx.set_reduce_motion(true));
    press(cx, first);
    assert_eq!(stage.painted(cx, color::RAISED), first);
    assert!(!stage.moves(cx));
}

#[gpui_kit::test]
fn the_mark_of_the_tabs_does_not_glide_after_what_only_moved(cx: &mut TestAppContext) {
    let wide = Rc::new(Cell::new(false));
    let stage = open(cx, {
        let wide = wide.clone();
        move |_, _| {
            let first = if wide.get() {
                "아주 긴 이름"
            } else {
                "짧은"
            };
            tabs("t", &[TabItem::new(first), TabItem::new("둘")], 1)
        }
    });
    let second =
        |cx: &mut TestAppContext| stage.step(cx, |window, _| window.find_by_label("둘").bounds());
    let before = second(cx);
    assert_eq!(stage.painted(cx, color::RAISED), before);
    wide.set(true);
    let after = second(cx);
    assert!(after.left() > before.left());
    assert_eq!(stage.painted(cx, color::RAISED), after);
    assert!(!stage.moves(cx));
}

#[gpui_kit::test]
fn new_content_comes_up_and_can_be_pressed_on_the_way(cx: &mut TestAppContext) {
    let page = Rc::new(Cell::new(0));
    let (pressed, told) = counted();
    let stage = open(cx, {
        let page = page.clone();
        move |window, cx| {
            let told = told.clone();
            let part = arriving("page", page.get(), window, cx);
            div().risen(part, sizes::ARRIVE).child(
                button("press", "누르기", BtnStyle::Secondary)
                    .on_click(move |_, _, _| told.set(told.get() + 1)),
            )
        }
    });
    let rest = stage.top(cx, "press");
    assert!(!stage.moves(cx), "the first page stands");
    page.set(1);
    assert_eq!(stage.top(cx, "press"), rest + sizes::ARRIVE);
    stage.wait(cx, HALF);
    let now = stage.top(cx, "press");
    assert!(now > rest && now < rest + sizes::ARRIVE, "{now:?}");
    stage.click(cx, "press");
    assert_eq!(pressed.get(), 1);
    stage.wait(cx, motion::ENTER);
    assert_eq!(stage.top(cx, "press"), rest);
    assert!(!stage.moves(cx));

    cx.update(|cx| cx.set_reduce_motion(true));
    page.set(2);
    assert_eq!(stage.top(cx, "press"), rest);
}

#[gpui_kit::test]
fn a_popup_can_be_used_while_it_comes_and_not_while_it_goes(cx: &mut TestAppContext) {
    let (inside, told_inside) = counted();
    let (under, told_under) = counted();
    let stage = open(cx, move |_, _| {
        let (inside, under) = (told_inside.clone(), told_under.clone());
        div()
            .child(popover(
                "popup",
                button("open", "열기", BtnStyle::Secondary),
                move |_, _| {
                    div().child(
                        button("in-popup", "안", BtnStyle::Secondary)
                            .on_click(move |_, _, _| inside.set(inside.get() + 1)),
                    )
                },
            ))
            .child(
                button("under", "밑에 있는 아주 넓은 버튼", BtnStyle::Secondary)
                    .on_click(move |_, _, _| under.set(under.get() + 1)),
            )
    });
    stage.click(cx, "open");
    let coming = stage.top(cx, "in-popup");
    assert!(stage.moves(cx));
    stage.click(cx, "in-popup");
    assert_eq!(inside.get(), 1);
    stage.wait(cx, motion::ENTER);
    let stands = stage.top(cx, "in-popup");
    assert_eq!(coming, stands - sizes::OPENING, "from its button");
    assert!(!stage.moves(cx));

    let at = stage.bounds(cx, "in-popup").origin + point(px(2.), px(2.));
    stage.step(cx, |window, cx| window.press("escape", cx));
    stage.step(cx, |window, _| {
        assert_eq!(window.find("open").focused(), Some(true), "at once");
    });
    stage.wait(cx, HALF);
    assert!(stage.there(cx, "in-popup"), "it is seen going");
    assert!(
        stage.bounds(cx, "under").contains(&at),
        "it lay over the button"
    );
    stage.press_at(cx, at);
    assert_eq!((inside.get(), under.get()), (1, 1), "what is under it");
    stage.wait(cx, motion::LEAVE);
    assert!(!stage.there(cx, "in-popup"));
    assert!(!stage.moves(cx));
}

#[gpui_kit::test]
fn the_list_of_a_choice_goes_without_being_chosen_from_again(cx: &mut TestAppContext) {
    let chosen = Rc::new(RefCell::new(Vec::new()));
    let stage = open(cx, {
        let chosen = chosen.clone();
        move |_, _| {
            let to = chosen.clone();
            let at = chosen.borrow().last().copied().unwrap_or(0);
            select("s", "난이도", &["쉬움", "보통"], Some(at), Surface::Main)
                .on_select(move |ix, _, _| to.borrow_mut().push(ix))
        }
    });
    stage.click(cx, "s");
    let at = stage.step(cx, |window, _| {
        window.find_by_label("보통").bounds().center()
    });
    // Twice, as with a double click.
    stage.press_at(cx, at);
    stage.press_at(cx, at);
    assert_eq!(*chosen.borrow(), [1]);
    stage.wait(cx, motion::LEAVE);
    assert!(!stage.there(cx, "select-list"));
    assert!(!stage.moves(cx));
}

#[gpui_kit::test]
fn a_menu_comes_from_above_and_is_used_once(cx: &mut TestAppContext) {
    let (used, told) = counted();
    let stage = open(cx, |_, _| div());
    let show = |cx: &mut TestAppContext| {
        let told = told.clone();
        stage.step(cx, move |window, cx| {
            context_menu("메뉴")
                .entry(menu_entry("one", "하나", IconName::Copy, move |_, _| {
                    told.set(told.get() + 1)
                }))
                .open(point(px(100.), px(100.)), window, cx);
        });
    };
    show(cx);
    let coming = stage.top(cx, "one");
    let at = stage.bounds(cx, "one").center();
    stage.click(cx, "one");
    stage.press_at(cx, at);
    assert_eq!(used.get(), 1);
    stage.wait(cx, motion::LEAVE);
    assert!(!stage.there(cx, "one"));
    assert!(!stage.moves(cx));

    show(cx);
    stage.wait(cx, motion::ENTER);
    assert_eq!(stage.top(cx, "one"), coming + sizes::OPENING);
    assert!(!stage.moves(cx));
}

#[gpui_kit::test]
fn a_dialog_comes_up_to_the_place_it_has_without_animations(cx: &mut TestAppContext) {
    let stage = open(cx, |_, _| div());
    let show = |cx: &mut TestAppContext| {
        stage.step(cx, |window, cx| {
            dialog("물음").text("정말요?").open(window, cx);
        });
    };
    show(cx);
    let coming = stage.top(cx, "dialog-title");
    stage.wait(cx, motion::ENTER);
    let stands = stage.top(cx, "dialog-title");
    assert_eq!(coming, stands + sizes::ARRIVE);
    assert!(!stage.moves(cx));

    // It goes at once, also if it is answered on its way.
    stage.click(cx, "dialog-cancel");
    assert!(!stage.there(cx, "dialog-title"));
    show(cx);
    stage.wait(cx, HALF);
    stage.click(cx, "dialog-cancel");
    assert!(!stage.there(cx, "dialog-title"));

    cx.update(|cx| cx.set_reduce_motion(true));
    show(cx);
    assert_eq!(stage.top(cx, "dialog-title"), stands);
    assert!(!stage.moves(cx));
}

#[gpui_kit::test]
fn a_notice_comes_up_and_what_undoes_it_is_done_once(cx: &mut TestAppContext) {
    let (undone, told) = counted();
    let stage = open(cx, |_, _| div());
    stage.step(cx, move |window, cx| {
        toast("지웠습니다")
            .action("되돌리기", move |_, _| told.set(told.get() + 1))
            .show(window, cx);
    });
    let coming = stage.top(cx, "toast");
    stage.wait(cx, motion::ENTER);
    let stands = stage.bounds(cx, "toast");
    assert_eq!(coming, stands.top() + sizes::ARRIVE);
    assert!(!stage.moves(cx));

    let at = stage.bounds(cx, "toast-action").center();
    stage.click(cx, "toast-action");
    stage.press_at(cx, at);
    stage.step(cx, |window, cx| window.press("enter", cx));
    assert_eq!(undone.get(), 1);
    stage.wait(cx, motion::LEAVE);
    assert!(!stage.there(cx, "toast"));
    assert!(!stage.moves(cx));
}

#[gpui_kit::test]
fn only_a_line_that_is_new_in_a_list_fades_in(cx: &mut TestAppContext) {
    let list = Rc::new(RefCell::new(("a", vec![1, 2])));
    let seen = Rc::new(RefCell::new(Vec::new()));
    let stage = open(cx, {
        let (list, seen) = (list.clone(), seen.clone());
        move |window, cx| {
            let (of, keys) = list.borrow().clone();
            let parts = newcomers("list", of, keys.clone(), window, cx);
            *seen.borrow_mut() = keys.iter().map(|key| parts[key]).collect::<Vec<f32>>();
            div()
        }
    });
    assert_eq!(*seen.borrow(), [1., 1.]);
    list.borrow_mut().1.push(3);
    stage.step(cx, |window, _| window.refresh());
    assert_eq!(*seen.borrow(), [1., 1., 0.]);
    stage.wait(cx, motion::ENTER);
    assert_eq!(*seen.borrow(), [1., 1., 1.]);
    // Another list stands at once.
    *list.borrow_mut() = ("b", vec![7, 8]);
    stage.step(cx, |window, _| window.refresh());
    assert_eq!(*seen.borrow(), [1., 1.]);
}

#[gpui_kit::test]
fn a_closed_part_and_a_mark_give_a_list_nothing_to_scroll_to(cx: &mut TestAppContext) {
    let scroll = ScrollHandle::new();
    let of_list = scroll.clone();
    let stage = open(cx, move |_, _| {
        let mark = glide("mark", Some("one"));
        div().h(px(400.)).flex().flex_col().child(
            div()
                .id("list")
                .flex()
                .flex_col()
                .gap(px(10.))
                .p(px(18.))
                .relative()
                .overflow_y_scroll()
                .track_scroll(&of_list)
                .child(mark.clone())
                .child(mark.on(true, div().h(px(50.))))
                .child(reveal("closed", None::<()>, |(), _, _| div().h(px(50.)))),
        )
    });
    let max = stage.step(cx, |_, _| scroll.max_offset());
    assert_eq!(max, point(px(0.), px(0.)));
}

/// Whether the control `id` has the focus.
fn focused(stage: &Stage, cx: &mut TestAppContext, id: &'static str) -> bool {
    stage.step(cx, |window, _| {
        window.try_find(id).and_then(|found| found.focused()) == Some(true)
    })
}

#[gpui_kit::test]
fn the_keyboard_is_out_of_a_part_from_the_first_frame_it_goes_in(cx: &mut TestAppContext) {
    let shown = Rc::new(Cell::new(false));
    let (inside, told_inside) = counted();
    let (below, told_below) = counted();
    let stage = open(cx, {
        let shown = shown.clone();
        move |_, _| {
            let part = |id: &'static str, name: &'static str| {
                let told = told_inside.clone();
                reveal(id, shown.get().then_some(()), move |(), _, _| {
                    button(name, name, BtnStyle::Secondary)
                        .on_click(move |_, _, _| told.set(told.get() + 1))
                })
            };
            let (parts, below) = ([part("a", "in-a"), part("b", "in-b")], told_below.clone());
            div()
                .child(button("opener", "열기", BtnStyle::Secondary))
                .children(parts)
                .child(
                    button("below", "아래", BtnStyle::Secondary)
                        .on_click(move |_, _, _| below.set(below.get() + 1)),
                )
        }
    });
    let press = |cx: &mut TestAppContext, key: &'static str| {
        stage.step(cx, move |window, cx| window.press(key, cx));
    };
    press(cx, "tab");
    assert!(focused(&stage, cx, "opener"));
    shown.set(true);
    stage.step(cx, |window, _| window.refresh());
    stage.wait(cx, motion::ENTER);
    press(cx, "tab");
    press(cx, "tab");
    assert!(focused(&stage, cx, "in-b"), "past what goes with it");

    shown.set(false);
    let at_once = cx.update_window(stage.window, |_, window, cx| {
        window.refresh();
        window.render_frame(cx);
        window.press("enter", cx);
        window.try_find("in-b").map(|found| found.focused())
    });
    assert_eq!(
        at_once.unwrap(),
        Some(Some(false)),
        "seen, without the focus"
    );
    assert!(focused(&stage, cx, "opener"));
    // No frame is waited for between the keys.
    cx.update_window(stage.window, |_, window, cx| {
        window.press("tab", cx);
        window.press("enter", cx);
    })
    .unwrap();
    assert_eq!((inside.get(), below.get()), (0, 1));
    assert!(stage.there(cx, "in-b"), "it is still going");
    cx.update_window(stage.window, |_, window, cx| {
        let shift = |modifiers| ModifiersChangedEvent {
            modifiers,
            ..Default::default()
        };
        window.dispatch_event(shift(Modifiers::shift()).to_platform_input(), cx);
        window.press("shift-tab", cx);
        window.dispatch_event(shift(Modifiers::none()).to_platform_input(), cx);
        window.press("enter", cx);
    })
    .unwrap();
    assert_eq!((inside.get(), below.get()), (0, 1));
    assert!(focused(&stage, cx, "opener"));
}

#[gpui_kit::test]
fn the_keyboard_is_out_of_a_popup_and_a_notice_that_go(cx: &mut TestAppContext) {
    let (inside, told_inside) = counted();
    let (after, told_after) = counted();
    let stage = open(cx, move |_, _| {
        let (inside, after) = (told_inside.clone(), told_after.clone());
        div()
            .child(popover(
                "popup",
                button("open", "열기", BtnStyle::Secondary),
                move |_, _| {
                    let inside = inside.clone();
                    button("in-popup", "안", BtnStyle::Secondary)
                        .on_click(move |_, _, _| inside.set(inside.get() + 1))
                },
            ))
            .child(
                button("after", "다음", BtnStyle::Secondary)
                    .on_click(move |_, _, _| after.set(after.get() + 1)),
            )
    });
    let keys = |cx: &mut TestAppContext, keys: &'static [&'static str]| {
        cx.update_window(stage.window, |_, window, cx| {
            keys.iter().for_each(|key| window.press(key, cx));
        })
        .unwrap();
    };
    stage.click(cx, "open");
    stage.wait(cx, motion::ENTER);
    keys(cx, &["tab", "escape", "tab", "enter"]);
    assert!(stage.there(cx, "in-popup"), "it is still going");
    assert_eq!((inside.get(), after.get()), (0, 1));
    stage.wait(cx, motion::LEAVE);

    let (undone, told) = counted();
    stage.step(cx, move |window, cx| {
        toast("지웠습니다")
            .action("되돌리기", move |_, _| told.set(told.get() + 1))
            .show(window, cx);
    });
    stage.wait(cx, motion::ENTER);
    keys(cx, &["tab"]);
    assert!(focused(&stage, cx, "toast-action"));
    keys(cx, &["enter", "enter", "tab", "enter"]);
    assert!(stage.there(cx, "toast"), "it is still going");
    assert_eq!(undone.get(), 1);
    assert!(!focused(&stage, cx, "toast-action"));
}

#[gpui_kit::test]
fn what_was_under_a_dialog_can_be_pressed_and_scrolled_once_it_is_closed(cx: &mut TestAppContext) {
    let (under, told) = counted();
    let stage = open(cx, move |_, _| {
        let (pressed, turned) = (told.clone(), told.clone());
        div()
            .id("under")
            .size_full()
            .on_click(move |_, _, _| pressed.set(pressed.get() + 1))
            .on_scroll(move |_, _, _| turned.set(turned.get() + 10))
    });
    for on_its_way in [false, true] {
        under.set(0);
        stage.step(cx, |window, cx| {
            dialog("물음").text("정말요?").open(window, cx);
        });
        if !on_its_way {
            stage.wait(cx, motion::ENTER);
        }
        let at = stage.bounds(cx, "dialog-title").center();
        stage.click(cx, "dialog-cancel");
        stage.press_at(cx, at);
        stage.step(cx, |window, cx| {
            let turned = ScrollEvent {
                position: at,
                delta: ScrollDelta::Pixels(point(px(0.), px(-20.))),
                ..Default::default()
            };
            window.dispatch_event(turned.to_platform_input(), cx);
        });
        assert_eq!(under.get(), 11);
    }
}

#[gpui_kit::test]
fn a_menu_that_is_opened_again_takes_the_place_of_the_one_that_goes(cx: &mut TestAppContext) {
    let stage = open(cx, |_, _| div());
    let show = |cx: &mut TestAppContext| {
        stage.step(cx, |window, cx| {
            context_menu("메뉴")
                .entry(menu_entry("one", "하나", IconName::Copy, |_, _| ()))
                .open(point(px(100.), px(100.)), window, cx);
        });
    };
    show(cx);
    stage.wait(cx, motion::ENTER);
    show(cx);
    stage.wait(cx, HALF);
    // Whatever of it is to be seen yet.
    let menus = stage.step(cx, |window, _| {
        let width = sizes::CONTEXT_MENU * window.scale_factor();
        let quads = window.painted_quads();
        let mut menus: Vec<_> = quads.iter().map(|quad| quad.bounds).collect();
        menus.retain(|bounds| (bounds.size.width.0 - f32::from(width)).abs() < 1.);
        menus.dedup();
        menus.len()
    });
    assert_eq!(menus, 1);
}

#[gpui_kit::test]
fn a_tab_arrives_and_stands_when_the_page_around_it_is_another(cx: &mut TestAppContext) {
    let at = Rc::new(Cell::new(("a", 0)));
    let seen = Rc::new(Cell::new(1.));
    let stage = open(cx, {
        let (at, seen) = (at.clone(), seen.clone());
        move |window, cx| {
            let (of, tab) = at.get();
            seen.set(arriving_in("tab", of, tab, window, cx));
            div()
        }
    });
    let to = |cx: &mut TestAppContext, now| {
        at.set(now);
        stage.step(cx, |window, _| window.refresh());
        seen.get()
    };
    assert_eq!(to(cx, ("a", 1)), 0., "another tab");
    assert_eq!(to(cx, ("b", 0)), 1., "another page, on the way");
    assert_eq!(to(cx, ("b", 1)), 0.);
}

#[gpui_kit::test]
fn what_was_ended_by_turning_animations_off_does_not_go_on(cx: &mut TestAppContext) {
    let page = Rc::new(Cell::new(0));
    let seen = Rc::new(Cell::new((1., 1.)));
    let stage = open(cx, {
        let (page, seen) = (page.clone(), seen.clone());
        move |window, cx| {
            let part = arriving("page", page.get(), window, cx);
            let lines = newcomers("list", "a", 0..=page.get(), window, cx);
            seen.set((part, lines[&page.get()]));
            div()
        }
    });
    page.set(1);
    stage.step(cx, |window, _| window.refresh());
    assert_eq!(seen.get(), (0., 0.));
    for off in [true, false] {
        cx.update(|cx| cx.set_reduce_motion(off));
        stage.step(cx, |window, _| window.refresh());
        assert_eq!(seen.get(), (1., 1.));
    }
}

#[gpui_kit::test]
fn the_mark_of_the_list_at_the_side_glides_and_can_be_overtaken(cx: &mut TestAppContext) {
    let chosen = Rc::new(Cell::new(0));
    let stage = open(cx, {
        let chosen = chosen.clone();
        move |_, _| {
            let to = chosen.clone();
            let rows = [
                SideRow::Item(SideItem::new("실행")),
                SideRow::Heading("게임".into()),
                SideRow::Item(SideItem::new("월드")),
                SideRow::Item(SideItem::new("접속")),
            ];
            div()
                .w(px(200.))
                .child(side_list("side", &rows, chosen.get()).on_select(move |ix, _, _| to.set(ix)))
        }
    });
    let place = |cx: &mut TestAppContext, name: &'static str| {
        stage.step(cx, |window, _| window.find_by_label(name).bounds())
    };
    let [first, second, third] = ["실행", "월드", "접속"].map(|name| place(cx, name));
    assert_eq!(stage.painted(cx, color::RAISED), first);
    assert!(!stage.moves(cx));
    stage.press_at(cx, third.center());
    assert_eq!(chosen.get(), 2, "it is chosen at once");
    stage.wait(cx, Duration::from_millis(30));
    let between = stage.painted(cx, color::RAISED);
    assert!(between.top() > first.top() && between.top() < third.top());
    stage.press_at(cx, second.center());
    assert_eq!(stage.painted(cx, color::RAISED), between);
    stage.wait(cx, motion::MOVE);
    assert_eq!(stage.painted(cx, color::RAISED), second);
    assert!(!stage.moves(cx));
}

#[gpui_kit::test]
fn a_part_that_goes_at_once_runs_on_nowhere_and_opens_from_nothing(cx: &mut TestAppContext) {
    let shown = Rc::new(Cell::new(true));
    let stage = open(cx, {
        let shown = shown.clone();
        move |_, _| {
            let part = shown.get().then(|| div().h(px(100.)));
            div()
                .flex()
                .flex_col()
                .child(reveal_drawn("part", part))
                .child(div().id("below").test_support().h(px(40.)))
        }
    });
    assert_eq!(stage.top(cx, "below"), px(100.));
    shown.set(false);
    assert_eq!(stage.top(cx, "below"), px(0.));
    assert!(!stage.moves(cx), "nothing is left to be drawn");
    shown.set(true);
    assert_eq!(stage.top(cx, "below"), px(0.), "from nothing");
    stage.wait(cx, motion::ENTER);
    assert_eq!(stage.top(cx, "below"), px(100.));
}

#[gpui_kit::test]
fn a_notice_that_goes_at_once_gives_the_keyboard_back(cx: &mut TestAppContext) {
    let stage = open(cx, |_, _| button("before", "앞", BtnStyle::Secondary));
    cx.update(|cx| cx.set_reduce_motion(true));
    stage.step(cx, |window, cx| window.press("tab", cx));
    assert!(focused(&stage, cx, "before"));
    stage.step(cx, |window, cx| {
        toast("지웠습니다")
            .action("되돌리기", |_, _| ())
            .show(window, cx);
    });
    stage.step(cx, |window, cx| window.press("tab", cx));
    assert!(focused(&stage, cx, "toast-action"));
    stage.wait(cx, motion::TOAST + Duration::from_millis(1));
    assert!(!stage.there(cx, "toast"));
    assert!(focused(&stage, cx, "before"));
}
