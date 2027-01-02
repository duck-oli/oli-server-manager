use std::{
    cell::{Cell, RefCell},
    collections::BTreeSet,
    rc::Rc,
    time::Duration,
};

use gpui_kit::component::input::InputEvent;
use gpui_kit::{
    AnyElement, AnyWindowHandle, App, AppContext as _, Background, Bounds, Context, ElementId,
    Focusable as _, InteractiveElement as _, IntoElement, KeyDownEvent, KeyUpEvent, Keystroke,
    Modifiers, MouseButton, MouseDownEvent, MouseUpEvent, ParentElement as _, Pixels, Point,
    Render, Rgba, Role, ScrollDelta, Styled as _, TestAppContext, TestSupportExt as _,
    VisualTestContext, Window, WindowVisibility,
    base::Root,
    div, point, px, size,
    test::{TestEventExt as _, TestQueryExt as _, TestWindowExt as _},
};
use mcsm_ui::{
    Badge, BtnStyle, Chip, CurveMark, CurvePoint, Dot, IconName, InputState, Past, RingArc,
    RingState, Scale, SideItem, SideMark, SideRow, Surface, TabItem, WARN_AT, WindowButtons,
    WindowState, bar, breadcrumb, button, card, checkbox, choice_chips, context_menu, controls,
    dialog, icon_button, link, menu_entry, moving_bar, nav_item, nav_menu, number_input, popover,
    progress_bar, progress_ring, radio_rows, ring_arc, segmented, select, server_tile, side_list,
    slider, split_bar, status_dot, switch, tabs, text_input, title_bar, title_bar_in, toast,
    tokens::{self, color, motion, radius, size as sizes},
    usage_curve, whole_words,
};

type Build = Rc<dyn Fn(&mut Window, &mut App) -> AnyElement>;

/// Draws whatever the test gives it.
struct Host(Build);

impl Render for Host {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .bg(color::MAIN)
            .child((self.0)(window, cx))
    }
}

fn open<E: IntoElement>(
    cx: &mut TestAppContext,
    build: impl Fn(&mut Window, &mut App) -> E + 'static,
) -> AnyWindowHandle {
    cx.update(mcsm_ui::init);
    let build: Build = Rc::new(move |window, cx| build(window, cx).into_any_element());
    let window = cx.open_window(size(px(1100.), px(720.)), |window, cx| {
        let view = cx.new(|_| Host(build));
        Root::new(view, window, cx)
    });
    let window = window.into();
    step(cx, window, |window, _| window.activate_window());
    window
}

/// Runs `f` on a freshly drawn frame, then lets deferred work finish.
fn step<R>(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    f: impl FnOnce(&mut Window, &mut App) -> R,
) -> R {
    let result = cx
        .update_window(window, |_, window, cx| {
            window.render_frame(cx);
            f(window, cx)
        })
        .unwrap();
    cx.run_until_parked();
    cx.update_window(window, |_, window, cx| window.render_frame(cx))
        .unwrap();
    result
}

/// Every node that assistive technology sees, by the last part of its id.
/// Call [`listen`] first.
fn a11y_tree(window: &Window) -> serde_json::Value {
    serde_json::from_str(&window.debug_a11y_tree_json().unwrap()).unwrap()
}

/// Turns accessibility on, as a screen reader does.
fn listen(cx: &mut TestAppContext, window: AnyWindowHandle) {
    VisualTestContext::from_window(window, cx).simulate_accessibility_activation();
    cx.run_until_parked();
    step(cx, window, |_, _| ());
}

/// The node called `label`.
fn a11y_node(value: &serde_json::Value, label: &str) -> Option<serde_json::Value> {
    use serde_json::Value;
    match value {
        Value::Object(map) => {
            let own = map.get("aria").and_then(|aria| aria.get("label"));
            if own.and_then(Value::as_str) == Some(label) {
                return Some(value.clone());
            }
            map.values().find_map(|value| a11y_node(value, label))
        }
        Value::Array(list) => list.iter().find_map(|value| a11y_node(value, label)),
        _ => None,
    }
}

fn counter() -> (Rc<Cell<usize>>, Rc<Cell<usize>>) {
    let count = Rc::new(Cell::new(0));
    (count.clone(), count)
}

fn hex(value: Rgba) -> String {
    let byte = |part: f32| (part * 255.).round() as u8;
    format!(
        "#{:02X}{:02X}{:02X}",
        byte(value.r),
        byte(value.g),
        byte(value.b)
    )
}

/// Every `#RRGGBB` in backticks.
fn hex_values(text: &str) -> Vec<String> {
    text.split('`')
        .filter(|part| part.len() == 7 && part.starts_with('#'))
        .map(str::to_owned)
        .collect()
}

#[test]
fn faint_letters_can_be_read_on_the_grounds_they_stand_on() {
    let light = |color: gpui_kit::Rgba| {
        let part = |value: f32| {
            if value <= 0.04045 {
                value / 12.92
            } else {
                ((value + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * part(color.r) + 0.7152 * part(color.g) + 0.0722 * part(color.b)
    };
    let contrast = |a, b| (light(a) + 0.05) / (light(b) + 0.05);
    // The page, the menu, a card, the title bar, rail and a field that has
    // the cursor, and the placeholder of a field whose value is wrong. Popups
    // and hovered buttons are lighter still; no faint letters stand there.
    for ground in [
        color::MAIN,
        color::NAV,
        color::CARD,
        color::RAIL,
        color::FAIL_BG,
    ] {
        let ratio = contrast(color::FAINT, ground);
        assert!(ratio >= 4.5, "{ratio:.2} on {ground:?}");
    }
}

#[test]
fn tokens_match_design_md() {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../DESIGN.md");
    let design = std::fs::read_to_string(path).unwrap();
    let section = design
        .split("\n## ")
        .find(|section| section.starts_with("색\n"))
        .expect("DESIGN.md has a color section");

    let mut documented = BTreeSet::new();
    for line in section.lines().filter(|line| line.starts_with("| `")) {
        let cells: Vec<_> = line.split('|').map(str::trim).collect();
        documented.insert((
            cells[1].trim_matches('`').to_owned(),
            cells[2].trim_matches('`').to_owned(),
        ));
    }
    let in_code: BTreeSet<_> = color::ALL
        .iter()
        .map(|(name, value)| ((*name).to_owned(), hex(*value)))
        .collect();
    assert!(documented.len() >= 17, "read {documented:?}");
    assert_eq!(documented, in_code);

    let accent = section
        .lines()
        .find(|line| line.starts_with("| `accent`"))
        .unwrap();
    assert_eq!(hex_values(accent)[1], hex(color::ACCENT_HOVER));

    let tiles = section
        .lines()
        .find(|line| line.starts_with("서버 아이콘 바탕"))
        .unwrap();
    assert_eq!(hex_values(tiles), color::SERVER_TILES.map(hex).to_vec());
}

fn window_state(maximized: bool) -> WindowState {
    WindowState {
        maximized,
        active: true,
        minimizable: true,
        resizable: true,
    }
}

#[gpui_kit::test]
fn title_bar_height_and_buttons(cx: &mut TestAppContext) {
    let maximized = Rc::new(Cell::new(false));
    let kind = Rc::new(Cell::new(WindowButtons::All));
    let window = open(cx, {
        let (maximized, kind) = (maximized.clone(), kind.clone());
        move |_, _| {
            title_bar_in(
                "서버 매니저".into(),
                kind.get(),
                window_state(maximized.get()),
            )
        }
    });
    step(cx, window, |window, _| {
        assert_eq!(window.find("title-bar").bounds().size.height, px(36.));
        let mut right = window.find("title-bar").bounds().right();
        for name in ["닫기", "최대화", "최소화"] {
            let bounds = window.find_by_label(name).bounds();
            assert_eq!(bounds.size, size(px(46.), px(36.)), "{name}");
            assert_eq!(bounds.right(), right, "{name} touches its neighbor");
            right = bounds.left();
        }
    });
    maximized.set(true);
    step(cx, window, |window, _| {
        assert!(window.try_find_by_label("최대화").is_none());
        assert!(window.try_find_by_label("이전 크기로 복원").is_some());
    });
    maximized.set(false);
    kind.set(WindowButtons::NoMaximize);
    step(cx, window, |window, _| {
        assert!(window.try_find_by_label("최대화").is_none());
        assert!(window.try_find_by_label("최소화").is_some());
        assert!(window.try_find_by_label("닫기").is_some());
    });
}

#[gpui_kit::test]
fn title_bar_reads_the_window(cx: &mut TestAppContext) {
    let window = open(cx, |window, _| {
        title_bar("서버 매니저".into(), WindowButtons::All, window)
    });
    step(cx, window, |window, _| {
        assert!(window.try_find_by_label("최대화").is_some());
    });
}

#[gpui_kit::test]
fn icon_buttons_have_names(cx: &mut TestAppContext) {
    let (clicks, seen) = counter();
    let window = open(cx, move |_, _| {
        let clicks = clicks.clone();
        icon_button("fold", IconName::PanelLeft, "메뉴 접기")
            .on_click(move |_, _, _| clicks.set(clicks.get() + 1))
    });
    step(cx, window, |window, cx| {
        let found = window.find_by_label("메뉴 접기");
        assert_eq!(found.role(), Some(Role::Button));
        let id = found.path().last().unwrap().clone();
        window.click(id, cx);
    });
    assert_eq!(seen.get(), 1);
}

#[gpui_kit::test]
fn folded_nav_keeps_accessible_label(cx: &mut TestAppContext) {
    let folded = Rc::new(Cell::new(false));
    let (clicks, seen) = counter();
    let window = open(cx, {
        let folded = folded.clone();
        move |_, _| {
            let clicks = clicks.clone();
            nav_menu("menu", folded.get()).child(
                nav_item(
                    "content",
                    IconName::Package,
                    "콘텐츠",
                    false,
                    Some(Badge::New(3)),
                    folded.get(),
                )
                .on_click(move |_, _, _| clicks.set(clicks.get() + 1)),
            )
        }
    });
    for fold in [false, true] {
        folded.set(fold);
        step(cx, window, |window, cx| {
            let found = window.find_by_label("콘텐츠");
            assert_eq!(found.description(), Some("새 항목 3개"));
            assert_eq!(found.bounds().size.height, px(38.));
            window.click("content", cx);
        });
    }
    assert_eq!(seen.get(), 2);
}

#[gpui_kit::test]
fn disabled_button_ignores_click(cx: &mut TestAppContext) {
    let disabled = Rc::new(Cell::new(true));
    let (clicks, seen) = counter();
    let window = open(cx, {
        let disabled = disabled.clone();
        move |_, _| {
            let clicks = clicks.clone();
            button("save", "저장", BtnStyle::Primary)
                .icon(IconName::Check)
                .disabled(disabled.get())
                .on_click(move |_, _, _| clicks.set(clicks.get() + 1))
        }
    });
    step(cx, window, |window, cx| {
        assert_eq!(window.find_by_label("저장").disabled(), Some(true));
        window.click("save", cx);
        window.press("tab", cx);
        window.press("enter", cx);
    });
    assert_eq!(seen.get(), 0);
    disabled.set(false);
    step(cx, window, |window, cx| window.click("save", cx));
    assert_eq!(seen.get(), 1);
}

#[gpui_kit::test]
fn a_button_whose_press_is_waited_for_keeps_its_width_and_its_colour(cx: &mut TestAppContext) {
    let waits = Rc::new(Cell::new(false));
    let window = open(cx, {
        let waits = waits.clone();
        move |_, _| {
            div()
                .flex()
                .flex_col()
                .items_start()
                .gap(px(10.))
                .child(button("plain", "서버 만들기", BtnStyle::Primary).turns(waits.get(), "가"))
                .child(
                    button("iconed", "켜기", BtnStyle::Primary)
                        .icon(IconName::Power)
                        .turns(waits.get(), "나"),
                )
        }
    });
    let bounds = |cx: &mut TestAppContext| {
        step(cx, window, |window, _| {
            ["plain", "iconed"].map(|id| window.find(id).bounds())
        })
    };
    let before = bounds(cx);
    waits.set(true);
    let after = bounds(cx);
    assert_eq!(after, before);
    step(cx, window, |window, _| {
        for (button, ring) in before.into_iter().zip(["가", "나"]) {
            let ring = window.find_by_label(ring).bounds();
            assert!(button.contains(&ring.origin), "{ring:?} {button:?}");
            assert!(button.contains(&ring.bottom_right()), "{ring:?} {button:?}");
        }
        // Not paled as a button is that cannot be used.
        let accent = Background::from(color::ACCENT);
        let scale = window.scale_factor();
        for button in before {
            assert!(window.painted_quads().iter().any(|quad| {
                let middle = quad.bounds.center().map(|part| px(part.0 / scale));
                quad.background == accent && button.contains(&middle)
            }));
        }
    });
}

#[gpui_kit::test]
fn segmented_changes_with_arrow_keys(cx: &mut TestAppContext) {
    let selected = Rc::new(Cell::new(0));
    let window = open(cx, {
        let selected = selected.clone();
        move |_, _| {
            let target = selected.clone();
            segmented("usage", &["CPU", "메모리"], selected.get())
                .on_select(move |ix, _, _| target.set(ix))
        }
    });
    step(cx, window, |window, cx| window.press("tab", cx));
    step(cx, window, |window, cx| window.press("right", cx));
    assert_eq!(selected.get(), 1);
    step(cx, window, |window, _| {
        assert_eq!(window.find_by_label("메모리").selected(), Some(true));
        assert_eq!(window.find_by_label("CPU").selected(), Some(false));
    });
    step(cx, window, |window, cx| window.press("left", cx));
    assert_eq!(selected.get(), 0);
}

#[gpui_kit::test]
fn segmented_with_none_chosen_takes_the_first_from_the_keyboard(cx: &mut TestAppContext) {
    let selected = Rc::new(Cell::new(None));
    let window = open(cx, {
        let selected = selected.clone();
        move |_, _| {
            let target = selected.clone();
            // The index is that of no choice made, which is not to mark the last.
            segmented("usage", &["CPU", "메모리"], 0)
                .none_chosen(selected.get().is_none())
                .on_select(move |ix, _, _| target.set(Some(ix)))
        }
    });
    step(cx, window, |window, cx| {
        for name in ["CPU", "메모리"] {
            assert_eq!(window.find_by_label(name).selected(), Some(false), "{name}");
        }
        window.press("tab", cx);
    });
    step(cx, window, |window, _| {
        assert_eq!(window.find_by_label("CPU").focused(), Some(true));
    });
    step(cx, window, |window, cx| window.press("right", cx));
    assert_eq!(selected.get(), Some(0));
}

/// How long something is being done is not always known: the bar then has a
/// piece that moves along it, which stands where animations are off.
#[gpui_kit::test]
fn a_moving_bar_says_no_part_and_stands_still_without_animations(cx: &mut TestAppContext) {
    let window = open(cx, |_, _| moving_bar("백업 진행".into()));
    let at = |cx: &mut TestAppContext| {
        cx.executor().advance_clock(Duration::from_millis(300));
        step(cx, window, |window, _| {
            assert_eq!(window.find_by_label("백업 진행").numeric_value(), None);
            window.find("moving-piece").bounds().origin.x
        })
    };
    cx.update(|cx| cx.set_reduce_motion(false));
    assert_ne!(at(cx), at(cx));
    cx.update(|cx| cx.set_reduce_motion(true));
    assert_eq!(at(cx), at(cx));
}

#[gpui_kit::test]
fn tabs_and_radio_rows_work_with_arrow_keys(cx: &mut TestAppContext) {
    let tab = Rc::new(Cell::new(0));
    let row = Rc::new(Cell::new(0));
    let window = open(cx, {
        let (tab, row) = (tab.clone(), row.clone());
        move |_, _| {
            let (to_tab, to_row) = (tab.clone(), row.clone());
            let items = [
                TabItem::new("서버 실행"),
                TabItem::new("게임").tooltip("server.properties"),
                TabItem::new("Paper 전체").tooltip("config/paper-global.yml"),
            ];
            div()
                .child(tabs("files", &items, tab.get()).on_select(move |ix, _, _| to_tab.set(ix)))
                .child(
                    radio_rows(
                        "close",
                        &[
                            ("백그라운드에서 계속 실행", "창만 닫힙니다"),
                            ("서버도 함께 끄기", "서버를 모두 끕니다"),
                        ],
                        row.get(),
                    )
                    .on_select(move |ix, _, _| to_row.set(ix)),
                )
        }
    });
    step(cx, window, |window, cx| window.press("tab", cx));
    for (key, expected) in [
        ("right", 1),
        ("right", 2),
        ("right", 0),
        ("left", 2),
        ("home", 0),
    ] {
        step(cx, window, |window, cx| window.press(key, cx));
        assert_eq!(tab.get(), expected, "after {key}");
        step(cx, window, |window, _| {
            let label = ["서버 실행", "게임", "Paper 전체"][expected];
            let found = window.find_by_label(label);
            assert_eq!(found.selected(), Some(true));
            assert_eq!(found.focused(), Some(true));
        });
    }
    step(cx, window, |window, cx| window.press("tab", cx));
    step(cx, window, |window, cx| window.press("down", cx));
    assert_eq!(row.get(), 1);
    step(cx, window, |window, _| {
        let found = window.find_by_label("서버도 함께 끄기");
        assert_eq!(found.selected(), Some(true));
        assert_eq!(found.description(), Some("서버를 모두 끕니다"));
    });
}

#[gpui_kit::test]
fn a_radio_row_with_nothing_to_add_is_one_line_high(cx: &mut TestAppContext) {
    let window = open(cx, |_, _| {
        div().w(px(400.)).child(radio_rows(
            "vendor",
            &[
                ("Mojang", "1.16.5 이하 서버는 Adoptium을 씁니다"),
                ("Adoptium", ""),
            ],
            0,
        ))
    });
    step(cx, window, |window, _| {
        let told = window.find_by_label("Mojang");
        let bare = window.find_by_label("Adoptium");
        assert_eq!(bare.description(), None);
        let lower = told.bounds().size.height - bare.bounds().size.height;
        assert!(
            lower >= px(17.),
            "the empty line still takes room: {lower:?}"
        );
    });
}

#[gpui_kit::test]
fn tabs_scroll_sideways_when_full(cx: &mut TestAppContext) {
    let selected = Rc::new(Cell::new(0));
    let window = open(cx, {
        let selected = selected.clone();
        move |_, _| {
            let items: Vec<_> = (0..12)
                .map(|ix| TabItem::new(format!("설정 파일 {ix}")))
                .collect();
            div()
                .w(px(400.))
                .child(tabs("files", &items, selected.get()))
        }
    });
    step(cx, window, |window, _| {
        assert!(!window.find_by_label("설정 파일 11").visible());
    });
    selected.set(11);
    step(cx, window, |_, _| ());
    step(cx, window, |window, _| {
        let last = window.find_by_label("설정 파일 11");
        assert!(last.visible() && last.bounds().right() <= px(401.));
        assert_eq!(last.bounds().size.height, sizes::TAB);
    });
}

#[gpui_kit::test]
fn ring_reports_progress(cx: &mut TestAppContext) {
    let state = Rc::new(Cell::new(RingState::Fraction(0.62)));
    let drawn: Rc<RefCell<Option<RingArc>>> = Rc::default();
    let window = open(cx, {
        let (state, drawn) = (state.clone(), drawn.clone());
        move |window, cx| {
            *drawn.borrow_mut() = ring_arc(state.get(), window, cx);
            progress_ring(state.get(), IconName::Download, "받는 중".into())
        }
    });
    step(cx, window, |window, _| {
        assert_eq!(window.find("progress-ring").label(), Some("받는 중, 62%"));
        assert_eq!(window.find("progress-ring").bounds().size.width, px(42.));
    });
    assert_eq!(
        *drawn.borrow(),
        Some(RingArc {
            start: 0.,
            sweep: 0.62
        })
    );

    state.set(RingState::Idle);
    step(cx, window, |window, _| {
        assert_eq!(window.find("progress-ring").label(), Some("받는 중"));
    });
    assert_eq!(*drawn.borrow(), None);

    state.set(RingState::Unknown);
    for (reduced, moves) in [(true, false), (false, true)] {
        cx.update(|cx| cx.set_reduce_motion(reduced));
        step(cx, window, |_, _| ());
        let before = drawn.borrow().unwrap();
        assert_eq!(before.sweep, 0.25);
        cx.executor().advance_clock(Duration::from_millis(200));
        step(cx, window, |_, _| ());
        let after = drawn.borrow().unwrap();
        assert_eq!(before.start != after.start, moves, "reduced: {reduced}");
        assert_eq!(after.sweep, 0.25);
    }
}

#[test]
fn ring_never_says_100_percent_early() {
    assert_eq!(RingState::Fraction(0.999).percent(), Some(99));
    assert_eq!(RingState::Fraction(1.).percent(), Some(100));
    assert_eq!(RingState::Fraction(f32::NAN).percent(), Some(0));
    assert_eq!(RingState::Fraction(7.).percent(), Some(100));
    assert_eq!(RingState::Unknown.percent(), None);
}

#[gpui_kit::test]
fn popover_closes_with_escape_and_returns_focus(cx: &mut TestAppContext) {
    let window = open(cx, |_, _| {
        popover(
            "downloads",
            button("open", "다운로드", BtnStyle::Secondary),
            |_, _| div().child(button("cancel", "취소", BtnStyle::Secondary)),
        )
    });
    step(cx, window, |window, cx| window.press("tab", cx));
    step(cx, window, |window, _| {
        assert_eq!(window.find("open").focused(), Some(true));
    });
    step(cx, window, |window, cx| window.press("enter", cx));
    step(cx, window, |window, _| {
        assert!(window.try_find_by_label("취소").is_some());
        assert_eq!(window.find("open").focused(), Some(false));
    });
    step(cx, window, |window, cx| window.press("escape", cx));
    step(cx, window, |window, _| {
        assert!(window.try_find_by_label("취소").is_none());
        assert_eq!(window.find("open").focused(), Some(true));
    });
    step(cx, window, |window, cx| window.click("open", cx));
    step(cx, window, |window, _| {
        assert!(window.try_find_by_label("취소").is_some());
    });
}

#[gpui_kit::test]
fn folding_is_instant_with_reduced_motion(cx: &mut TestAppContext) {
    let folded = Rc::new(Cell::new(false));
    let window = open(cx, {
        let folded = folded.clone();
        move |_, _| nav_menu("menu", folded.get())
    });
    let width = |cx: &mut TestAppContext| {
        step(cx, window, |window, _| {
            window.find("menu").bounds().size.width
        })
    };
    assert_eq!(width(cx), px(212.));

    cx.update(|cx| cx.set_reduce_motion(true));
    folded.set(true);
    assert_eq!(width(cx), px(64.));

    cx.update(|cx| cx.set_reduce_motion(false));
    folded.set(false);
    assert_eq!(width(cx), px(64.));
    cx.executor().advance_clock(Duration::from_millis(40));
    let middle = width(cx);
    assert!(middle > px(64.) && middle < px(212.), "{middle:?}");
    cx.executor().advance_clock(Duration::from_millis(140));
    assert!(width(cx) < px(212.), "still folding after 180 ms");
    cx.executor().advance_clock(Duration::from_millis(20));
    assert_eq!(width(cx), px(212.));
}

#[gpui_kit::test]
fn select_opens_moves_and_chooses_with_the_keyboard(cx: &mut TestAppContext) {
    let selected = Rc::new(Cell::new(0));
    let window = open(cx, {
        let selected = selected.clone();
        move |_, _| {
            let target = selected.clone();
            select(
                "difficulty",
                "난이도",
                &["평화로움", "쉬움", "보통"],
                Some(selected.get()),
                Surface::Main,
            )
            .on_select(move |ix, _, _| target.set(ix))
        }
    });
    step(cx, window, |window, _| {
        let found = window.find_by_label("난이도");
        assert_eq!(found.value(), Some("평화로움"));
        assert_eq!(found.expanded(), Some(false));
    });
    step(cx, window, |window, cx| window.press("tab", cx));
    step(cx, window, |window, cx| window.press("enter", cx));
    step(cx, window, |window, cx| {
        assert_eq!(window.find("difficulty").expanded(), Some(true));
        window.press("down", cx);
    });
    step(cx, window, |window, cx| window.press("down", cx));
    assert_eq!(selected.get(), 0, "moving does not choose");
    step(cx, window, |window, cx| window.press("enter", cx));
    assert_eq!(selected.get(), 2);
    step(cx, window, |window, cx| {
        assert_eq!(window.find("difficulty").value(), Some("보통"));
        assert_eq!(window.find("difficulty").focused(), Some(true));
        assert_eq!(window.find("difficulty").expanded(), Some(false));
        window.click("difficulty", cx);
    });
    step(cx, window, |window, cx| {
        let id = window.find_by_label("쉬움").path().last().unwrap().clone();
        window.click(id, cx);
    });
    assert_eq!(selected.get(), 1);
}

/// So many choices, as the versions of a server are, and the `selected`.
fn open_versions(
    cx: &mut TestAppContext,
    count: usize,
    selected: &Rc<Cell<usize>>,
) -> AnyWindowHandle {
    cx.update(mcsm_ui::init);
    let selected = selected.clone();
    let window = open(cx, move |_, _| {
        let target = selected.clone();
        let names: Vec<String> = (0..count).map(|ix| format!("1.{ix}")).collect();
        let at = Some(selected.get());
        div().w(px(240.)).child(
            select("version", "버전", &names, at, Surface::Main)
                .on_select(move |ix, _, _| target.set(ix)),
        )
    });
    cx.update(|cx| cx.set_reduce_motion(true));
    step(cx, window, |window, cx| window.click("version", cx));
    window
}

/// Where the bar of the open list is painted at rest.
fn select_bar(cx: &mut TestAppContext, window: AnyWindowHandle) -> Option<Bounds<Pixels>> {
    select_bar_in(cx, window, color::MUTE)
}

fn select_bar_in(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    shade: Rgba,
) -> Option<Bounds<Pixels>> {
    step(cx, window, |window, _| {
        let list = window.find("select-list").bounds();
        let scale = window.scale_factor();
        // A round shape is painted in pieces: the thumb is what they cover together.
        window
            .painted_quads()
            .iter()
            .filter(|quad| quad.background == Background::from(shade))
            .map(|quad| quad.bounds.map(|part| px(part.0 / scale)))
            .filter(|at| at.left() >= list.right() - sizes::BAR_ROOM && at.right() <= list.right())
            .reduce(|one, other| one.union(&other))
    })
}

/// Nine fit: with one more there is a bar, in room of its own.
#[gpui_kit::test]
fn a_list_that_is_cut_off_has_a_bar(cx: &mut TestAppContext) {
    for (count, is_cut) in [(3, false), (9, false), (10, true), (40, true)] {
        let window = open_versions(cx, count, &Rc::new(Cell::new(0)));
        let bar = select_bar(cx, window);
        assert_eq!(bar.is_some(), is_cut, "{count}");
        step(cx, window, |window, _| {
            let list = window.find("select-list").bounds();
            let row = window.find_by_label("1.1").bounds();
            assert_eq!(list.size.width, window.find("version").bounds().size.width);
            let beside = if is_cut {
                sizes::BAR_ROOM
            } else {
                sizes::MENU_PAD
            };
            assert_eq!(row.right(), list.right() - beside, "{count}");
            if let Some(bar) = bar {
                assert!(bar.left() >= row.right() + px(4.), "{bar:?} beside {row:?}");
                assert!(bar.top() >= list.top() && bar.bottom() <= list.bottom());
            }
        });
    }
}

#[gpui_kit::test]
fn the_bar_of_a_list_stands_where_it_opened_and_goes_with_the_keys(cx: &mut TestAppContext) {
    let window = open_versions(cx, 40, &Rc::new(Cell::new(39)));
    let low = select_bar(cx, window).unwrap();
    step(cx, window, |window, _| {
        let list = window.find("select-list").bounds();
        let row = window.find_by_label("1.39").bounds();
        assert!(row.top() >= list.top() && row.bottom() <= list.bottom());
        assert!(
            low.bottom() > list.bottom() - px(12.),
            "{low:?} in {list:?}"
        );
    });
    step(cx, window, |window, cx| window.press("home", cx));
    let high = select_bar(cx, window).unwrap();
    assert!(high.top() < low.top() - px(100.), "{high:?}, {low:?}");
}

/// It is seen on the list at rest, and lighter while it is pointed at or dragged.
#[gpui_kit::test]
fn the_bar_of_a_list_is_lighter_under_the_pointer(cx: &mut TestAppContext) {
    let window = open_versions(cx, 40, &Rc::new(Cell::new(0)));
    let thumb = select_bar(cx, window).unwrap();
    let (on, off) = (thumb.center(), thumb.center() - point(px(100.), px(0.)));
    let has = |cx: &mut TestAppContext, rest: bool, said: &str| {
        cx.run_until_parked();
        assert_eq!(select_bar(cx, window).is_some(), rest, "{said}");
        assert_eq!(
            select_bar_in(cx, window, color::DIM).is_some(),
            !rest,
            "{said}"
        );
    };
    has(cx, true, "at rest");
    let none = Modifiers::none();
    VisualTestContext::from_window(window, cx).simulate_mouse_move(on, None, none);
    has(cx, false, "pointed at");
    let mut visual = VisualTestContext::from_window(window, cx);
    visual.simulate_mouse_down(on, MouseButton::Left, none);
    visual.simulate_mouse_move(off, MouseButton::Left, none);
    has(cx, false, "dragged");
    let mut visual = VisualTestContext::from_window(window, cx);
    visual.simulate_mouse_up(off, MouseButton::Left, none);
    visual.simulate_mouse_move(off, None, none);
    has(cx, true, "left");
}

/// Dragged, pressed beside its thumb and turned at, it only moves the list.
#[gpui_kit::test]
fn the_bar_of_a_list_chooses_nothing_and_does_not_close_it(cx: &mut TestAppContext) {
    let selected = Rc::new(Cell::new(0));
    let window = open_versions(cx, 40, &selected);
    let top = |cx: &mut TestAppContext| {
        step(cx, window, |window, _| {
            assert_eq!(window.find("version").expanded(), Some(true));
            window.find_by_label("1.0").bounds().top()
        })
    };
    let mut before = top(cx);
    let list = step(cx, window, |window, _| window.find("select-list").bounds());
    let thumb = select_bar(cx, window).unwrap();

    let mut visual = VisualTestContext::from_window(window, cx);
    let (from, to) = (thumb.center(), thumb.center() + point(px(-60.), px(80.)));
    visual.simulate_mouse_move(from, None, Modifiers::none());
    visual.simulate_mouse_down(from, MouseButton::Left, Modifiers::none());
    visual.simulate_mouse_move(to, MouseButton::Left, Modifiers::none());
    visual.simulate_mouse_up(to, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    assert!(top(cx) < before - px(100.), "it was dragged");

    before = top(cx);
    let low = point(thumb.center().x, list.bottom() - px(8.));
    let mut visual = VisualTestContext::from_window(window, cx);
    visual.simulate_mouse_down(low, MouseButton::Left, Modifiers::none());
    visual.simulate_mouse_up(low, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    assert!(top(cx) < before - px(100.), "it was pressed beside");

    before = top(cx);
    step(cx, window, |window, cx| {
        window.scroll(
            "select-list",
            ScrollDelta::Pixels(point(px(0.), px(200.))),
            cx,
        )
    });
    assert!(top(cx) > before, "the wheel was turned");
    assert_eq!(selected.get(), 0);

    // And a row is chosen as before.
    step(cx, window, |window, cx| window.press("end", cx));
    step(cx, window, |window, cx| window.press("enter", cx));
    assert_eq!(selected.get(), 39);
}

#[gpui_kit::test]
fn switch_and_slider_answer_the_keyboard(cx: &mut TestAppContext) {
    let on = Rc::new(Cell::new(false));
    let state = cx.update(|cx| {
        cx.new(|_| {
            controls::SliderState::new()
                .min(2.)
                .max(16.)
                .step(1.)
                .default_value(2.)
        })
    });
    let window = open(cx, {
        let (on, state) = (on.clone(), state.clone());
        move |_, _| {
            let target = on.clone();
            div()
                .child(
                    switch("whitelist", "허용한 사람만 접속", on.get())
                        .on_change(move |next, _, _| target.set(next)),
                )
                .child(slider(&state, "메모리"))
        }
    });
    step(cx, window, |window, cx| window.press("tab", cx));
    step(cx, window, |window, cx| window.press("space", cx));
    assert!(on.get());
    step(cx, window, |window, cx| {
        let found = window.find_by_label("허용한 사람만 접속");
        assert_eq!(found.checked(), Some(true));
        assert_eq!(found.bounds().size, size(px(40.), px(24.)));
        window.press("tab", cx);
    });
    step(cx, window, |window, cx| window.press("right", cx));
    cx.update(|cx| assert_eq!(state.read(cx).value().end(), 3.));
}

/// A box and what is written beside it are one control.
#[gpui_kit::test]
fn checkbox_is_pressed_as_a_whole_by_mouse_and_keyboard(cx: &mut TestAppContext) {
    let on = Rc::new(Cell::new(false));
    let window = open(cx, {
        let on = on.clone();
        move |_, _| {
            let target = on.clone();
            div().w(px(200.)).child(
                checkbox("world", "월드", on.get())
                    .note("2.4 GB")
                    .on_change(move |next, _, _| target.set(next)),
            )
        }
    });
    cx.update(|cx| cx.set_reduce_motion(true));
    step(cx, window, |window, cx| window.press("tab", cx));
    step(cx, window, |window, cx| window.press("space", cx));
    assert!(on.get());
    let end = step(cx, window, |window, _| {
        let found = window.find_by_label("월드");
        assert_eq!(found.checked(), Some(true));
        assert_eq!(found.description(), Some("2.4 GB"));
        // All of the line is the control, and only the box is painted blue.
        assert_eq!(found.bounds().size.width, px(200.));
        let scale = window.scale_factor();
        let blue = gpui_kit::Background::from(color::ACCENT);
        assert!(window.painted_quads().iter().any(|quad| {
            quad.background == blue
                && px(quad.bounds.size.width.0 / scale) == sizes::CHECKBOX
                && px(quad.bounds.size.height.0 / scale) == sizes::CHECKBOX
        }));
        found.bounds().top_right() + gpui_kit::point(px(-4.), px(20.))
    });
    // A press on the end of the line, where nothing is drawn.
    VisualTestContext::from_window(window, cx).simulate_click(end, Modifiers::default());
    assert!(!on.get());
}

/// The pointer is on the words, and nothing else has the box drawn again: a look that goes
/// by the group needs no id for it.
#[gpui_kit::test]
fn a_checkbox_lights_up_as_the_pointer_comes_and_goes(cx: &mut TestAppContext) {
    let window = open(cx, |_, _| {
        div()
            .pt(px(50.))
            .child(checkbox("world", "월드", false).on_change(|_, _, _| {}))
    });
    let on = step(cx, window, |window, _| {
        window.find_by_label("월드").bounds().center()
    });
    let lit = |cx: &mut TestAppContext| {
        let lit = cx.update_window(window, |_, window, _| painted(window, color::OVER).len());
        lit.unwrap() == 1
    };
    let point_at = |cx: &mut TestAppContext, at| {
        let mut mouse = VisualTestContext::from_window(window, cx);
        mouse.simulate_mouse_move(at, None, Modifiers::none());
        cx.run_until_parked();
    };
    let away = gpui_kit::point(on.x, px(10.));
    point_at(cx, away);
    assert!(!lit(cx));
    point_at(cx, on);
    assert!(lit(cx));
    point_at(cx, away);
    assert!(!lit(cx));
}

#[gpui_kit::test]
fn invalid_input_says_why(cx: &mut TestAppContext) {
    cx.update(mcsm_ui::init);
    let slot: Rc<RefCell<Option<gpui_kit::Entity<InputState>>>> = Rc::default();
    let window = open(cx, {
        let slot = slot.clone();
        move |window, cx| {
            let state = slot
                .borrow_mut()
                .get_or_insert_with(|| {
                    cx.new(|cx| InputState::new(window, cx).default_value("99999"))
                })
                .clone();
            number_input(&state, "포트", Surface::Card).invalid("1부터 65535까지 쓸 수 있습니다")
        }
    });
    step(cx, window, |window, _| {
        assert_eq!(
            window.find("input-error").label(),
            Some("1부터 65535까지 쓸 수 있습니다")
        );
        let background = gpui_kit::Background::from(color::FAIL_BG);
        assert!(
            window
                .painted_quads()
                .iter()
                .any(|quad| quad.background == background)
        );
    });
}

#[gpui_kit::test]
fn dialog_runs_its_action_and_escape_cancels(cx: &mut TestAppContext) {
    let (deleted, deletes) = counter();
    let window = open(cx, move |_, _| {
        let deleted = deleted.clone();
        button("delete", "지우기", BtnStyle::Danger).on_click(move |_, window, cx| {
            let deleted = deleted.clone();
            dialog("겨울 서버를 지울까요?")
                .text("월드와 설정이 모두 지워집니다.")
                .action("서버 지우기", BtnStyle::Danger, move |_, _| {
                    deleted.set(deleted.get() + 1);
                    true
                })
                .open(window, cx);
        })
    });
    cx.update(|cx| cx.set_reduce_motion(true));
    step(cx, window, |window, cx| window.click("delete", cx));
    step(cx, window, |window, cx| {
        assert_eq!(
            window.find_by_label("취소").focused(),
            Some(true),
            "the harmless answer has the focus"
        );
        window.press("escape", cx);
    });
    step(cx, window, |window, _| {
        assert!(window.try_find_by_label("서버 지우기").is_none());
    });
    assert_eq!(deletes.get(), 0);

    step(cx, window, |window, cx| window.click("delete", cx));
    step(cx, window, |window, cx| {
        window.click(("dialog-action", 0usize), cx);
    });
    step(cx, window, |window, _| {
        assert!(window.try_find_by_label("서버 지우기").is_none());
    });
    assert_eq!(deletes.get(), 1);
}

#[gpui_kit::test]
fn an_answer_can_ask_the_next_question(cx: &mut TestAppContext) {
    let window = open(cx, |_, _| div());
    cx.update(|cx| cx.set_reduce_motion(true));
    step(cx, window, |window, cx| {
        dialog("첫 질문")
            .action("다음", BtnStyle::Primary, |window, cx| {
                dialog("둘째 질문")
                    .action("끝", BtnStyle::Primary, |_, _| true)
                    .open(window, cx);
                true
            })
            .open(window, cx);
    });
    step(cx, window, |window, cx| {
        window.click(("dialog-action", 0usize), cx)
    });
    step(cx, window, |window, _| {
        assert!(window.try_find_by_label("다음").is_none());
        assert!(window.try_find_by_label("끝").is_some());
    });
    step(cx, window, |window, cx| window.press("escape", cx));
    step(cx, window, |window, _| {
        assert!(window.try_find_by_label("끝").is_none());
    });
}

#[gpui_kit::test]
fn toast_leaves_after_six_seconds(cx: &mut TestAppContext) {
    let (undone, undos) = counter();
    let window = open(cx, |_, _| div());
    cx.update(|cx| cx.set_reduce_motion(true));
    let show = |cx: &mut TestAppContext, text: &'static str| {
        let undone = undone.clone();
        step(cx, window, move |window, cx| {
            toast(text)
                .action("되돌리기", move |_, _| undone.set(undone.get() + 1))
                .show(window, cx);
        });
    };
    show(cx, "world를 휴지통으로 옮겼습니다");
    cx.executor().advance_clock(Duration::from_millis(5000));
    step(cx, window, |window, _| {
        let found = window.find("toast");
        assert_eq!(found.role(), Some(Role::Status));
        assert_eq!(found.label(), Some("world를 휴지통으로 옮겼습니다"));
    });

    show(cx, "저장했습니다");
    cx.executor().advance_clock(Duration::from_millis(5000));
    step(cx, window, |window, _| {
        assert_eq!(
            window.find("toast").label(),
            Some("저장했습니다"),
            "a new toast gets its own six seconds"
        );
    });
    cx.executor().advance_clock(Duration::from_millis(1001));
    step(cx, window, |window, _| {
        assert!(window.try_find("toast").is_none());
    });

    show(cx, "저장했습니다");
    step(cx, window, |window, cx| window.click("toast-action", cx));
    step(cx, window, |window, _| {
        assert!(window.try_find("toast").is_none());
    });
    assert_eq!(undos.get(), 1);
}

#[gpui_kit::test]
fn breadcrumb_reports_the_part(cx: &mut TestAppContext) {
    let chosen = Rc::new(Cell::new(9));
    let window = open(cx, {
        let chosen = chosen.clone();
        move |_, _| {
            let target = chosen.clone();
            breadcrumb("path", &["참나무 마을".into(), "plugins".into()])
                .on_select(move |ix, _, _| target.set(ix))
        }
    });
    step(cx, window, |window, cx| {
        window.within("path").click(0usize, cx);
    });
    assert_eq!(chosen.get(), 0);
}

#[test]
fn split_bar_orders_and_merges_the_rest() {
    let parts = [
        (10, "기록".into()),
        (4_000, "월드".into()),
        (0, "빈 폴더".into()),
        (300, "서버 파일".into()),
        (200, "플러그인".into()),
        (100, "백업".into()),
        (50, "라이브러리".into()),
    ];
    let pieces = bar::split_pieces(&parts);
    let names: Vec<_> = pieces.iter().map(|(_, name)| name.as_ref()).collect();
    assert_eq!(names, ["월드", "서버 파일", "플러그인", "백업", "나머지"]);
    assert_eq!(pieces[4].0, 60);
    assert_eq!(bar::format_size(0), "0 MB");
    assert_eq!(bar::format_size(1), "1 MB 미만");
    assert_eq!(bar::format_size(310 * 1024 * 1024), "310 MB");
    assert_eq!(bar::format_size(1945 * 1024 * 1024), "1.9 GB");
}

#[gpui_kit::test]
fn split_bar_keeps_small_pieces_visible(cx: &mut TestAppContext) {
    let window = open(cx, |_, _| {
        div().w(px(400.)).child(split_bar(&[
            (1_000_000_000_000, "월드".into()),
            (1_000_000, "기록".into()),
        ]))
    });
    step(cx, window, |window, _| {
        assert_eq!(window.find("split-bar").bounds().size.height, px(10.));
        assert_eq!(
            window.find(("split-piece", 1usize)).bounds().size.width,
            px(3.)
        );
    });
}

/// The keyboard focus mark is the only line, and it shows only for the
/// keyboard.
#[gpui_kit::test]
fn nothing_has_a_border_but_keyboard_focus(cx: &mut TestAppContext) {
    let inputs: Rc<RefCell<Option<gpui_kit::Entity<InputState>>>> = Rc::default();
    let window = open(cx, move |window, cx| {
        let input = inputs
            .borrow_mut()
            .get_or_insert_with(|| cx.new(|cx| InputState::new(window, cx)))
            .clone();
        card()
            .child(button("a", "저장", BtnStyle::Primary))
            .child(icon_button("b", IconName::Plus, "서버 추가"))
            .child(segmented("c", &["CPU", "메모리"], 0))
            .child(status_dot(Dot::Run))
            .child(progress_bar(0.4, "받는 중".into()))
            .child(text_input(&input, "이름", Surface::Card))
            .child(select("d", "난이도", &["쉬움"], None, Surface::Card))
            .child(switch("e", "켜기", true))
    });
    // One mark can be painted in several pieces.
    let lines = |window: &mut Window| {
        let scale = window.scale_factor();
        window
            .painted_quads()
            .into_iter()
            .filter(|quad| {
                let widths = &quad.border_widths;
                [widths.top, widths.right, widths.bottom, widths.left]
                    .iter()
                    .any(|width| width.0 > 0.)
            })
            .map(|quad| {
                assert_eq!(quad.border_color, color::BAR.into());
                quad.bounds.map(|part| px(part.0 / scale))
            })
            .reduce(|all, part| all.union(&part))
    };
    step(cx, window, |window, cx| {
        assert_eq!(lines(window), None);
        window.click("a", cx);
    });
    step(cx, window, |window, cx| {
        assert_eq!(lines(window), None, "a click shows no focus mark");
        window.press("tab", cx);
    });
    step(cx, window, |window, _| {
        let control = window.find("b").bounds();
        assert_eq!(lines(window), Some(control.dilate(px(4.))));
    });
}

#[test]
fn tokens_hold_the_dimensions_of_design_md() {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../DESIGN.md");
    let design = std::fs::read_to_string(path).unwrap();
    let pair = |(width, height): (gpui_kit::Pixels, gpui_kit::Pixels)| {
        format!("{}×{}", f32::from(width), f32::from(height))
    };
    let one = |value: gpui_kit::Pixels| f32::from(value).to_string();
    for text in [
        format!(
            "기본 {}, 최소 {}",
            pair(sizes::WINDOW),
            pair(sizes::WINDOW_MIN)
        ),
        format!("흰 막대({})", pair(sizes::RAIL_MARK)),
        format!("한 줄은 높이 {}", one(sizes::FILE_ROW)),
        format!(
            "높이 {}, 선 굵기 {}, 색은",
            one(sizes::CURVE),
            one(sizes::CURVE_LINE)
        ),
        format!(
            "채움은 {}%",
            (tokens::CURVE_FILL_HIGH_OPACITY * 100.).round()
        ),
        format!(
            "같은 색을 {}%로",
            (tokens::CURVE_FILL_OPACITY * 100.).round()
        ),
        format!("CPU가 {WARN_AT}%를 넘은"),
        format!("바깥 양쪽 폭의 {}분의 1", (1. / mcsm_ui::BLEND).round()),
        format!("서버 줄({})", one(sizes::RAIL)),
        format!("높이: 메뉴 {}", one(sizes::NAV_ITEM)),
        format!(
            "| 체크박스 | {}, 모서리 {}",
            pair((sizes::CHECKBOX, sizes::CHECKBOX)),
            one(radius::BADGE)
        ),
        format!("너비는 {}부터", one(sizes::LAUNCHER_BUTTON_WIDTH)),
        format!("버튼은 폭 {}", one(sizes::LAUNCHER_ROW_BUTTON)),
        format!(
            "| 왼쪽 목록 | 한 줄 높이 {}, 모서리 {}, 줄 사이 {}, 좌우 안쪽 {}",
            one(sizes::SIDE_ROW),
            one(radius::CONTROL),
            one(sizes::SIDE_GAP),
            one(sizes::SIDE_PAD_X)
        ),
    ] {
        assert!(design.contains(&text), "DESIGN.md does not say {text:?}");
    }
    assert_eq!(radius::RAIL_MARK, sizes::RAIL_MARK.0);
}

/// Windows answers the mouse through the control areas. Assistive technology
/// has no mouse, so it needs actions.
#[gpui_kit::test]
fn window_buttons_offer_what_gpui_can_do(cx: &mut TestAppContext) {
    let maximized = Rc::new(Cell::new(false));
    let window = open(cx, {
        let maximized = maximized.clone();
        move |_, _| {
            title_bar_in(
                "창".into(),
                WindowButtons::All,
                window_state(maximized.get()),
            )
        }
    });
    listen(cx, window);
    let actions = |cx: &mut TestAppContext, name: &str| {
        step(cx, window, |window, _| {
            let node = a11y_node(&a11y_tree(window), name).expect(name);
            assert_eq!(node["aria"]["role"], "Button");
            node["aria"]["on_action"].clone()
        })
    };
    let click = serde_json::json!(["Click"]);
    assert_eq!(actions(cx, "최소화"), click);
    assert_eq!(actions(cx, "최대화"), click);
    // GPUI 0.3.0 cannot do these; see the comments in `title_bar.rs`. An
    // action that does nothing would be worse than none.
    assert_eq!(actions(cx, "닫기"), serde_json::Value::Null);
    maximized.set(true);
    assert_eq!(actions(cx, "이전 크기로 복원"), serde_json::Value::Null);

    step(cx, window, |window, cx| window.press("tab", cx));
    step(cx, window, |window, _| {
        for name in ["최소화", "이전 크기로 복원", "닫기"] {
            assert_eq!(window.find_by_label(name).focused(), None, "{name}");
        }
    });
}

/// Windows gives a program one way to press a control: Expand and Collapse for
/// what says whether it is open, none for a button that says it is chosen, and
/// Invoke for any other button.
#[gpui_kit::test]
fn what_windows_offers_for_a_button_does_something(cx: &mut TestAppContext) {
    let window = open(cx, |_, _| {
        let more = |id: &'static str, open| {
            button(id, id, BtnStyle::Secondary)
                .expanded(open)
                .on_click(|_, _, _| {})
        };
        let item = |id: &'static str, chosen, badge| {
            nav_item(id, IconName::Folder, id, chosen, badge, false).on_click(|_, _, _| {})
        };
        div()
            .child(more("더 보기", false))
            .child(more("덜 보기", true))
            .child(more("흐림", false).disabled(true))
            .child(select(
                "종류",
                "종류",
                &["가", "나"],
                Some(0),
                Surface::Main,
            ))
            .child(item("현황", true, None))
            .child(item("성능", false, None))
            .child(item("콘텐츠", true, Some(Badge::New(3))))
            .child(
                server_tile(
                    "a",
                    "참",
                    color::SERVER_TILES[0],
                    Dot::Run,
                    true,
                    "참나무 마을, 켜짐",
                )
                .on_click(|_, _, _| {}),
            )
    });
    listen(cx, window);
    step(cx, window, |window, _| {
        let tree = a11y_tree(window);
        let aria = |name: &str| a11y_node(&tree, name).expect(name)["aria"].clone();
        let does = |name: &str, action: &str| {
            let actions = aria(name)["on_action"].clone();
            let actions = actions.as_array().cloned().unwrap_or_default();
            actions.contains(&action.into())
        };
        for name in ["더 보기", "덜 보기", "종류"] {
            assert!(!aria(name)["expanded"].is_null(), "{name}");
            assert!(does(name, "Expand") && does(name, "Collapse"), "{name}");
        }
        assert!(!does("흐림", "Expand"));
        for (name, said) in [
            ("현황", Some("지금 보는 화면")),
            ("성능", None),
            ("콘텐츠", Some("지금 보는 화면, 새 항목 3개")),
            ("참나무 마을, 켜짐", Some("고른 서버")),
        ] {
            assert!(does(name, "Click"), "{name}");
            assert!(aria(name)["selected"].is_null(), "{name}");
            assert_eq!(aria(name)["description"].as_str(), said, "{name}");
        }
    });
}

#[gpui_kit::test]
fn window_buttons_respect_what_the_window_allows(cx: &mut TestAppContext) {
    cx.update(mcsm_ui::init);
    for (minimizable, resizable) in [(false, true), (true, false)] {
        let before = cx.windows();
        cx.update(|cx| {
            let options = gpui_kit::WindowOptions {
                is_minimizable: minimizable,
                is_resizable: resizable,
                ..Default::default()
            };
            cx.open_window(options, |window, cx| {
                let view = cx.new(|_| {
                    Host(Rc::new(|window, _| {
                        title_bar("창".into(), WindowButtons::All, window).into_any_element()
                    }))
                });
                cx.new(|cx| Root::new(view, window, cx))
            })
            .detach();
        });
        cx.run_until_parked();
        let window = cx
            .windows()
            .into_iter()
            .find(|window| !before.contains(window))
            .unwrap();
        listen(cx, window);
        step(cx, window, |window, _| {
            let tree = a11y_tree(window);
            for (name, allowed) in [("최소화", minimizable), ("최대화", resizable)] {
                let node = a11y_node(&tree, name).expect(name);
                assert_eq!(!node["aria"]["on_action"].is_null(), allowed, "{name}");
            }
        });
    }
}

#[gpui_kit::test]
fn select_tells_the_cursor_from_the_choice(cx: &mut TestAppContext) {
    let window = open(cx, |_, _| {
        select(
            "difficulty",
            "난이도",
            &["평화로움", "쉬움", "보통"],
            Some(0),
            Surface::Main,
        )
    });
    listen(cx, window);
    for key in ["tab", "enter", "down"] {
        step(cx, window, |window, cx| window.press(key, cx));
    }
    step(cx, window, |window, _| {
        assert_eq!(window.find("select-list").role(), Some(Role::ListBox));
        assert_eq!(window.find("select-list").label(), Some("난이도"));
        for (name, chosen) in [("평화로움", true), ("쉬움", false)] {
            let option = window.find_by_label(name);
            assert_eq!(option.role(), Some(Role::ListBoxOption));
            assert_eq!(option.selected(), Some(chosen), "{name}");
        }
        let tree = a11y_tree(window);
        let active = tree.to_string();
        let cursor = a11y_node(&tree, "쉬움").unwrap();
        let place = find_value(&tree, "active_descendant_focus")
            .and_then(|value| value.as_str().map(str::to_owned))
            .unwrap_or_else(|| panic!("nothing is active in {active}"));
        assert_eq!(
            a11y_by_id(&tree, &place).unwrap()["accesskit_id"],
            cursor["accesskit_id"]
        );
    });
}

fn find_value(value: &serde_json::Value, key: &str) -> Option<serde_json::Value> {
    match value {
        serde_json::Value::Object(map) => map
            .get(key)
            .cloned()
            .or_else(|| map.values().find_map(|value| find_value(value, key))),
        serde_json::Value::Array(list) => list.iter().find_map(|value| find_value(value, key)),
        _ => None,
    }
}

/// The node under the short id that the dump gives it.
fn a11y_by_id(tree: &serde_json::Value, id: &str) -> Option<serde_json::Value> {
    find_value(tree, id)
}

#[gpui_kit::test]
fn focused_select_looks_like_a_focused_field(cx: &mut TestAppContext) {
    let window = open(cx, |_, _| {
        select("difficulty", "난이도", &["쉬움"], None, Surface::Main)
    });
    let has = |window: &Window, color: Rgba| {
        let wanted = gpui_kit::Background::from(color);
        window
            .painted_quads()
            .iter()
            .any(|quad| quad.background == wanted)
    };
    step(cx, window, |window, cx| {
        assert!(!has(window, color::FIELD_FOCUS));
        window.press("tab", cx);
    });
    step(cx, window, |window, _| {
        assert_eq!(window.find("difficulty").expanded(), Some(false));
        assert!(has(window, color::FIELD_FOCUS));
    });
}

/// Draws one of the rows of choices with `count` choices called "0", "1", ...
type Row = fn(usize, usize, Rc<dyn Fn(usize)>) -> AnyElement;

/// Its name, how it is made, and the keys that lead back and onward in it.
const ROWS: [(&str, Row, [&str; 2]); 4] = [
    (
        "tabs",
        |count, selected, to| {
            let items: Vec<_> = (0..count).map(|ix| TabItem::new(ix.to_string())).collect();
            tabs("row", &items, selected)
                .on_select(move |ix, _, _| to(ix))
                .into_any_element()
        },
        ["left", "right"],
    ),
    (
        "segmented",
        |count, selected, to| {
            segmented("row", &["0", "1", "2", "3"][..count], selected)
                .on_select(move |ix, _, _| to(ix))
                .into_any_element()
        },
        ["left", "right"],
    ),
    (
        "radio_rows",
        |count, selected, to| {
            let rows = [("0", "a"), ("1", "b"), ("2", "c"), ("3", "d")];
            radio_rows("row", &rows[..count], selected)
                .on_select(move |ix, _, _| to(ix))
                .into_any_element()
        },
        ["left", "right"],
    ),
    (
        "side_list",
        |count, selected, to| {
            let mut rows: Vec<_> = (0..count)
                .map(|ix| SideRow::Item(SideItem::new(ix.to_string())))
                .collect();
            // A heading is in the way of the arrows and is not counted.
            rows.insert(rows.len().min(2), SideRow::Heading("제목".into()));
            side_list("row", &rows, selected)
                .on_select(move |ix, _, _| to(ix))
                .into_any_element()
        },
        ["up", "down"],
    ),
];

fn setter(cell: &Rc<Cell<usize>>) -> Rc<dyn Fn(usize)> {
    let cell = cell.clone();
    Rc::new(move |ix| cell.set(ix))
}

fn assert_current(cx: &mut TestAppContext, window: AnyWindowHandle, name: &str, at: usize) {
    step(cx, window, |window, _| {
        let found = window.find_by_label(&at.to_string());
        assert_eq!(found.selected(), Some(true), "{name}: {at} is selected");
        assert_eq!(found.focused(), Some(true), "{name}: {at} has the focus");
    });
}

#[gpui_kit::test]
fn focus_follows_a_selection_that_the_caller_changes(cx: &mut TestAppContext) {
    for (name, row, [_, onward]) in ROWS {
        let selected = Rc::new(Cell::new(0));
        let window = open(cx, {
            let selected = selected.clone();
            move |_, _| row(4, selected.get(), setter(&selected))
        });
        step(cx, window, |window, cx| window.press("tab", cx));
        assert_current(cx, window, name, 0);
        selected.set(2);
        assert_current(cx, window, name, 2);
        step(cx, window, |window, cx| window.press(onward, cx));
        assert_eq!(selected.get(), 3, "{name}");
        assert_current(cx, window, name, 3);
    }
}

#[gpui_kit::test]
fn a_row_can_get_shorter_than_its_selection(cx: &mut TestAppContext) {
    for (name, row, [back, onward]) in ROWS {
        let selected = Rc::new(Cell::new(3));
        let count = Rc::new(Cell::new(4));
        let window = open(cx, {
            let (selected, count) = (selected.clone(), count.clone());
            move |_, _| row(count.get(), selected.get(), setter(&selected))
        });
        step(cx, window, |window, cx| window.press("tab", cx));
        assert_current(cx, window, name, 3);
        count.set(2);
        assert_current(cx, window, name, 1);
        step(cx, window, |window, cx| window.press(back, cx));
        assert_eq!(selected.get(), 0, "{name}");
        assert_current(cx, window, name, 0);
        count.set(0);
        step(cx, window, |window, cx| window.press(onward, cx));
        assert_eq!(selected.get(), 0, "{name}");
    }
}

#[gpui_kit::test]
fn a_clicked_choice_takes_the_focus_and_answers_once(cx: &mut TestAppContext) {
    for (name, row, [back, _]) in ROWS {
        let selected = Rc::new(Cell::new(0));
        let calls: Rc<RefCell<Vec<usize>>> = Rc::default();
        let window = open(cx, {
            let (selected, calls) = (selected.clone(), calls.clone());
            move |_, _| {
                let (to, calls) = (selected.clone(), calls.clone());
                row(
                    4,
                    selected.get(),
                    Rc::new(move |ix| {
                        calls.borrow_mut().push(ix);
                        to.set(ix);
                    }),
                )
            }
        });
        let click = |cx: &mut TestAppContext, label: &str| {
            step(cx, window, |window, cx| {
                let id = window.find_by_label(label).path().last().unwrap().clone();
                window.click(id, cx);
            });
        };
        click(cx, "2");
        assert_eq!(*calls.borrow(), [2], "{name}");
        assert_current(cx, window, name, 2);
        step(cx, window, |window, cx| window.press(back, cx));
        assert_eq!(*calls.borrow(), [2, 1], "{name}");

        // A tab can be asked for again, as in the kit; a radio is on already.
        click(cx, "1");
        step(cx, window, |window, cx| window.press("enter", cx));
        let expected: &[usize] = if name == "tabs" || name == "side_list" {
            &[2, 1, 1, 1]
        } else {
            &[2, 1]
        };
        assert_eq!(*calls.borrow(), expected, "{name}");
    }
}

#[gpui_kit::test]
fn enter_on_a_choice_does_not_answer_the_dialog(cx: &mut TestAppContext) {
    cx.update(|cx| cx.set_reduce_motion(true));
    for (name, row, _) in ROWS {
        let (confirmed, confirms) = counter();
        let window = open(cx, |_, _| div());
        step(cx, window, |window, cx| {
            dialog("고르기")
                .body(move |_, _| row(3, 1, Rc::new(|_| ())))
                .action("확인", BtnStyle::Primary, move |_, _| {
                    confirmed.set(confirmed.get() + 1);
                    true
                })
                .open(window, cx);
        });
        for _ in 0..5 {
            if step(cx, window, |window, _| {
                window.find_by_label("1").focused() == Some(true)
            }) {
                break;
            }
            step(cx, window, |window, cx| window.press("tab", cx));
        }
        assert_current(cx, window, name, 1);
        step(cx, window, |window, cx| window.press("enter", cx));
        assert_eq!(confirms.get(), 0, "{name}");
        step(cx, window, |window, _| {
            assert!(window.try_find_by_label("확인").is_some(), "{name}");
        });
    }
}

#[gpui_kit::test]
fn labels_are_in_the_middle_of_their_box(cx: &mut TestAppContext) {
    let window = open(cx, |_, _| {
        div()
            .child(tabs("tabs", &[TabItem::new("게임")], 0))
            .child(segmented("segmented", &["메모리"], 0))
            .child(button("button", "저장", BtnStyle::Primary))
            .child(button("small", "취소", BtnStyle::Secondary).small())
    });
    step(cx, window, |window, _| {
        let texts = gpui_kit::base::test_support::texts(window);
        for label in ["게임", "메모리", "저장", "취소"] {
            let text = texts.iter().find(|text| text.text() == label).expect(label);
            assert_eq!(
                text.bounds().center().y,
                window.find_by_label(label).bounds().center().y,
                "{label}"
            );
        }
    });
}

#[test]
fn split_bar_puts_a_large_rest_first() {
    let parts: Vec<_> = (0..6).map(|ix| (100, ix.to_string().into())).collect();
    let pieces = bar::split_pieces(&parts);
    assert_eq!(pieces.len(), 5);
    assert_eq!(pieces[0], (200, "나머지".into()));
    assert!(pieces.is_sorted_by(|a, b| a.0 >= b.0));
}

/// When the value `ix` of sixty was, which are five minutes together.
fn time_of(ix: usize) -> f64 {
    ix as f64 * mcsm_ui::usage_curve::SPAN / 59.
}

/// Sixty values, `at` those places and gaps elsewhere.
fn values_at(at: &[(usize, f32)]) -> [Option<f32>; 60] {
    let mut values = [None; 60];
    for (step, value) in at {
        values[*step] = Some(*value);
    }
    values
}

/// What is painted in `color`, in window coordinates. A round shape can be
/// painted in several pieces; those count as one.
fn painted(window: &Window, color: Rgba) -> Vec<Bounds<Pixels>> {
    let scale = window.scale_factor();
    window
        .painted_quads()
        .into_iter()
        .filter(|quad| quad.background.as_solid() == Some(color.into()))
        .inspect(|quad| {
            // A larger radius is not cut down here, and nothing is drawn.
            let most = quad.bounds.size.width.min(quad.bounds.size.height) / 2.;
            assert!(quad.corner_radii.top_left <= most, "drawn as nothing");
        })
        .map(|quad| quad.bounds.map(|part| px(part.0 / scale)))
        .fold(Vec::new(), |mut shapes: Vec<Bounds<Pixels>>, piece| {
            let near = |shape: &&mut Bounds<Pixels>| shape.dilate(px(0.5)).intersects(&piece);
            match shapes.iter_mut().find(near) {
                Some(shape) => *shape = shape.union(&piece),
                None => shapes.push(piece),
            }
            shapes
        })
}

#[gpui_kit::test]
fn curve_says_the_value_now_and_the_highest(cx: &mut TestAppContext) {
    let window = open(cx, |_, _| {
        let auto = Scale::Auto { min_top: 1. };
        div()
            .child(usage_curve(
                "cpu",
                values_at(&[(39, 92.), (58, 30.), (59, 23.)]),
                Some(WARN_AT),
                vec![],
            ))
            .child(usage_curve("off", values_at(&[(3, 40.2)]), None, vec![]))
            .child(usage_curve("empty", [None; 60], None, vec![]))
            .child(
                usage_curve("net", values_at(&[(1, 2.), (59, 0.64)]), None, vec![])
                    .second(values_at(&[(1, 0.5), (59, 0.08)]))
                    .scale(auto),
            )
    });
    step(cx, window, |window, _| {
        for (id, name) in [
            ("cpu", "최근 5분, 지금 23, 최고 92"),
            ("off", "최근 5분, 지금 값 없음, 최고 40"),
            ("empty", "최근 5분, 기록 없음"),
            (
                "net",
                "최근 5분, 지금 0.6, 최고 2, 둘째 선은 지금 0.1, 최고 0.5",
            ),
        ] {
            assert!(window.try_find_by_label(name).is_some(), "{id}: {name}");
            assert_eq!(window.find(id).bounds().size.height, sizes::CURVE, "{id}");
        }
    });
}

#[gpui_kit::test]
fn curve_keeps_odd_values_on_the_scale(cx: &mut TestAppContext) {
    let mut values = [Some(f32::NAN); 60];
    values[2] = Some(-20.);
    values[3] = Some(400.);
    values[4] = Some(f32::INFINITY);
    values[59] = Some(250.);
    let window = open(cx, move |_, _| {
        div()
            .child(usage_curve("percent", values, Some(WARN_AT), vec![]))
            .child(
                usage_curve("auto", values, Some(f32::NAN), vec![])
                    .second([Some(f32::MAX); 60])
                    .scale(Scale::Auto { min_top: f32::NAN }),
            )
            .child(
                usage_curve("zero", [Some(0.); 60], None, vec![])
                    .scale(Scale::Auto { min_top: 0. }),
            )
    });
    step(cx, window, |window, _| {
        assert!(
            window
                .try_find_by_label("최근 5분, 지금 100, 최고 100")
                .is_some()
        );
        // The dot stays at the top of the curve.
        let curve = window.find("percent").bounds();
        assert_eq!(painted(window, color::TEXT)[0].center(), curve.top_right());
    });
}

#[gpui_kit::test]
fn curve_ends_in_a_dot_unless_the_server_is_off(cx: &mut TestAppContext) {
    let last = Rc::new(Cell::new(Some(25.)));
    let window = open(cx, {
        let last = last.clone();
        move |_, _| {
            let mut values = [Some(50.); 60];
            values[59] = last.get();
            usage_curve("cpu", values, None, vec![])
        }
    });
    step(cx, window, |window, _| {
        let dots = painted(window, color::TEXT);
        assert_eq!(dots.len(), 1);
        assert_eq!(dots[0].size, size(sizes::CURVE_DOT, sizes::CURVE_DOT));
        assert_eq!(dots[0].center().x, window.find("cpu").bounds().right());
        assert_eq!(dots[0].center().y, sizes::CURVE * 0.75);
    });
    last.set(None);
    step(cx, window, |window, _| window.refresh());
    step(cx, window, |window, _| {
        assert_eq!(painted(window, color::TEXT), vec![]);
    });
}

#[gpui_kit::test]
fn curve_reports_the_time_under_the_mouse(cx: &mut TestAppContext) {
    let seen: Rc<RefCell<Vec<Option<u32>>>> = Rc::default();
    let window = open(cx, {
        let seen = seen.clone();
        move |_, _| {
            let seen = seen.clone();
            div()
                .w(px(590.))
                .child(usage_curve("cpu", [Some(50.); 60], None, vec![]).on_hover(
                    move |ago, _, _| seen.borrow_mut().push(ago.map(|ago| ago.round() as u32)),
                ))
        }
    });
    for x in [200., 201., 212., 589.] {
        VisualTestContext::from_window(window, cx).simulate_mouse_move(
            gpui_kit::point(px(x), px(20.)),
            None,
            Modifiers::default(),
        );
        step(cx, window, |window, _| {
            let at = (x / 10_f32).round();
            let dots = painted(window, color::TEXT);
            assert_eq!(dots.len(), 1);
            assert_eq!(dots[0].center().x, px(at * 10.));
            // Now has a dot but no line.
            let lines = painted(window, color::OVER).len();
            assert_eq!(lines, usize::from(at < 59.));
        });
    }
    VisualTestContext::from_window(window, cx).simulate_mouse_move(
        gpui_kit::point(px(200.), px(400.)),
        None,
        Modifiers::default(),
    );
    assert_eq!(
        *seen.borrow(),
        // Of the values 20, 21 and 59.
        vec![Some(198), Some(193), Some(0), None],
        "once for every change"
    );
}

#[gpui_kit::test]
fn curve_can_be_walked_with_the_keyboard(cx: &mut TestAppContext) {
    let seen: Rc<RefCell<Vec<Option<u32>>>> = Rc::default();
    let window = open(cx, {
        let seen = seen.clone();
        move |_, _| {
            let seen = seen.clone();
            div()
                .w(px(590.))
                .child(
                    usage_curve("cpu", [Some(50.); 60], None, vec![])
                        .walk("CPU", |at| match at {
                            Some(at) => format!("{:?}번째", at.point).into(),
                            None => "지금".into(),
                        })
                        .on_hover(move |ago, _, _| {
                            seen.borrow_mut().push(ago.map(|ago| ago.round() as u32))
                        }),
                )
                .child(button("next", "다음", BtnStyle::Secondary))
        }
    });
    listen(cx, window);
    let value = |cx: &mut TestAppContext| {
        step(cx, window, |window, _| {
            let node = a11y_node(&a11y_tree(window), "CPU").expect("the curve");
            node["aria"]["value"]
                .as_str()
                .unwrap_or_default()
                .to_owned()
        })
    };
    // Now, until something else is pointed at.
    assert_eq!(value(cx), "지금");
    step(cx, window, |window, cx| window.press("tab", cx));
    step(cx, window, |window, _| {
        assert_eq!(window.find("cpu").focused(), Some(true));
    });
    for key in [
        "left", "left", "pagedown", "pageup", "home", "left", "right", "end", "right", "escape",
        "escape", "right",
    ] {
        step(cx, window, |window, cx| window.press(key, cx));
    }
    assert_eq!(
        *seen.borrow(),
        // Once for every change.
        [
            Some(10),
            Some(20),
            Some(80),
            Some(20),
            Some(300),
            Some(290),
            Some(0),
            None,
            Some(0)
        ],
    );
    step(cx, window, |window, cx| window.press("left", cx));
    assert_eq!(value(cx), "Some(57)번째");
    step(cx, window, |window, _| {
        assert_eq!(painted(window, color::OVER).len(), 1, "a line at that time");
    });
    // It goes with the focus.
    step(cx, window, |window, cx| window.press("tab", cx));
    assert_eq!(seen.borrow().last(), Some(&None));
    assert_eq!(value(cx), "지금");
}

/// Keys do nothing for a curve that only the mouse points at.
#[gpui_kit::test]
fn curve_without_keyboard_is_not_a_tab_stop(cx: &mut TestAppContext) {
    let window = open(cx, |_, _| {
        div()
            .child(usage_curve("cpu", [Some(50.); 60], None, vec![]))
            .child(button("next", "다음", BtnStyle::Secondary))
    });
    step(cx, window, |window, cx| window.press("tab", cx));
    step(cx, window, |window, _| {
        assert_eq!(window.find("next").focused(), Some(true));
    });
}

/// A curve can take the height that is left where it is, and is never lower than
/// the others.
#[gpui_kit::test]
fn curve_can_fill_the_height_that_is_left(cx: &mut TestAppContext) {
    for (room, high) in [(300., 300.), (40., 96.)] {
        let window = open(cx, move |_, _| {
            div()
                .w(px(590.))
                .flex()
                .flex_col()
                .child(
                    div()
                        .h(px(room))
                        .flex()
                        .flex_col()
                        .child(usage_curve("tall", [Some(50.); 60], None, vec![]).fill()),
                )
                .child(usage_curve("low", [Some(50.); 60], None, vec![]))
        });
        step(cx, window, |window, _| {
            assert_eq!(window.find("tall").bounds().size.height, px(high));
            assert_eq!(window.find("low").bounds().size.height, px(96.));
            // Half of the way up, wherever the top is.
            let top = window.find("tall").bounds().top();
            assert_eq!(
                painted(window, color::TEXT)[0].center().y,
                top + px(high / 2.)
            );
        });
    }
}

#[gpui_kit::test]
fn curve_marks_have_a_dot_each(cx: &mut TestAppContext) {
    let mark = |ix, label: &str| CurveMark {
        at: time_of(ix),
        label: label.to_owned().into(),
    };
    let window = open(cx, move |_, _| {
        div().w(px(590.)).child(usage_curve(
            "cpu",
            [Some(50.); 60],
            None,
            vec![
                mark(59, "비정상 종료"),
                mark(20, "민들레\n접속"),
                mark(21, "도토리 접속"),
                mark(21, "솔방울 접속"),
                mark(60, "없는 시각"),
            ],
        ))
    });
    step(cx, window, |window, cx| {
        assert_eq!(
            window.find("cpu").bounds().size.height,
            sizes::CURVE + sizes::CURVE_MARKS
        );
        let dots = painted(window, color::DIM);
        let at: Vec<_> = dots.iter().map(|dot| dot.center().x).collect();
        assert_eq!(at, vec![px(200.), px(210.), px(590.)]);
        window.hover("cpu", cx);
    });
}

// A curve that moves

/// What a moving curve is told.
#[derive(Clone)]
struct Told {
    values: [Option<f32>; 60],
    of: &'static str,
    step: u64,
    /// Where someone joined.
    mark: Option<usize>,
    /// Whether the curve is drawn at all.
    drawn: bool,
}

impl Told {
    fn flat(value: f32) -> Told {
        Told {
            values: [Some(value); 60],
            of: "a",
            step: 100,
            mark: None,
            drawn: true,
        }
    }

    /// The same with another value now.
    fn last(mut self, value: Option<f32>) -> Told {
        self.values[59] = value;
        self
    }

    /// A step later, with `value` now.
    fn step_on(mut self, value: f32) -> Told {
        self.values.rotate_left(1);
        self.values[59] = Some(value);
        self.step += 1;
        self.mark = self.mark.map(|step| step - 1);
        self
    }
}

struct Moving {
    window: AnyWindowHandle,
    told: Rc<RefCell<Told>>,
    /// How often it was drawn.
    frames: Rc<Cell<usize>>,
}

/// A curve ten pixels a step wide that moves.
fn moving(cx: &mut TestAppContext, told: Told) -> Moving {
    let told = Rc::new(RefCell::new(told));
    let frames = Rc::new(Cell::new(0));
    let window = open(cx, {
        let (told, frames) = (told.clone(), frames.clone());
        move |_, _| {
            frames.set(frames.get() + 1);
            let told = told.borrow().clone();
            // Each step is one value further on.
            let time = |ix| time_of(ix) + time_of(told.step as usize);
            let marks = told.mark.map(|ix| CurveMark {
                at: time(ix),
                label: "접속".into(),
            });
            let point = |(ix, value)| CurvePoint {
                at: time(ix),
                value,
                after_gap: false,
            };
            let past = Past::new(
                time(59),
                mcsm_ui::usage_curve::SPAN,
                told.values.into_iter().enumerate().map(point),
            );
            let curve = usage_curve("cpu", past, None, marks.into_iter().collect()).moves(told.of);
            div().w(px(590.)).children(told.drawn.then_some(curve))
        }
    });
    Moving {
        window,
        told,
        frames,
    }
}

impl Moving {
    fn tell(&self, cx: &mut TestAppContext, change: impl FnOnce(Told) -> Told) {
        let told = self.told.borrow().clone();
        *self.told.borrow_mut() = change(told);
        step(cx, self.window, |window, _| window.refresh());
    }

    fn wait(&self, cx: &mut TestAppContext, ms: u64) {
        cx.executor().advance_clock(Duration::from_millis(ms));
        step(cx, self.window, |window, _| window.refresh());
    }

    /// The value the dot of now is drawn at.
    #[track_caller]
    fn dot(&self, cx: &mut TestAppContext) -> Option<f32> {
        step(cx, self.window, |window, _| {
            let dots = painted(window, color::TEXT);
            assert!(dots.len() <= 1, "{dots:?}");
            dots.first().map(|dot| {
                assert_eq!(dot.center().x, px(590.), "now is at the right edge");
                let y = f32::from(dot.center().y) / f32::from(sizes::CURVE);
                ((1. - y) * 100.).round()
            })
        })
    }

    /// Where the dot of the mark is.
    fn mark_at(&self, cx: &mut TestAppContext) -> f32 {
        step(cx, self.window, |window, _| {
            painted(window, color::DIM)[0].center().x.into()
        })
    }

    /// Whether drawing it asks for another frame.
    fn asks_for_frames(&self, cx: &mut TestAppContext) -> bool {
        cx.update_window(self.window, |_, window, cx| {
            window.simulate_next_frame(cx);
            window.render_frame(cx);
            window.simulate_next_frame(cx) > 0
        })
        .unwrap()
    }
}

#[gpui_kit::test]
fn curve_glides_to_new_values_in_six_tenths_of_a_second(cx: &mut TestAppContext) {
    assert_eq!(motion::CURVE, Duration::from_millis(600));
    let curve = moving(cx, Told::flat(20.));
    assert_eq!(curve.dot(cx), Some(20.));
    assert!(!curve.asks_for_frames(cx), "drawn for the first time");
    curve.tell(cx, |told| told.step_on(80.));
    assert_eq!(curve.dot(cx), Some(20.), "from what it shows");
    assert!(curve.asks_for_frames(cx));
    // What is said is true at once.
    step(cx, curve.window, |window, _| {
        assert!(
            window
                .try_find_by_label("최근 5분, 지금 80, 최고 80")
                .is_some()
        );
    });
    curve.wait(cx, 300);
    let half = curve.dot(cx).unwrap();
    // Most of the way, for it slows to the end.
    assert!(half > 60. && half < 80., "{half}");
    curve.wait(cx, 299);
    assert!(curve.asks_for_frames(cx));
    curve.wait(cx, 1);
    assert_eq!(curve.dot(cx), Some(80.));
    assert!(!curve.asks_for_frames(cx), "nothing moves any more");
}

#[gpui_kit::test]
fn curve_goes_on_from_where_it_is_when_new_values_come(cx: &mut TestAppContext) {
    let mut told = Told::flat(20.);
    told.mark = Some(30);
    let curve = moving(cx, told);
    curve.tell(cx, |told| told.step_on(80.));
    curve.wait(cx, 200);
    let under_way = curve.dot(cx).unwrap();
    assert!(under_way > 20. && under_way < 80., "{under_way}");
    let mark = curve.mark_at(cx);
    curve.tell(cx, |told| told.step_on(0.));
    assert!((curve.mark_at(cx) - mark).abs() < 0.1, "no jump");
    curve.wait(cx, 599);
    assert!(curve.asks_for_frames(cx), "a whole movement anew");
    curve.wait(cx, 1);
    assert_eq!(curve.dot(cx), Some(0.));
}

#[gpui_kit::test]
fn curve_takes_its_marks_a_step_to_the_left(cx: &mut TestAppContext) {
    let mut told = Told::flat(20.);
    told.mark = Some(30);
    let curve = moving(cx, told);
    assert_eq!(curve.mark_at(cx), 300.);
    curve.tell(cx, |told| told.step_on(20.));
    assert_eq!(curve.mark_at(cx), 300., "no jump");
    curve.wait(cx, 100);
    let at = curve.mark_at(cx);
    assert!(at > 290. && at < 300., "{at}");
    curve.wait(cx, 500);
    assert_eq!(curve.mark_at(cx), 290.);
    assert!(!curve.asks_for_frames(cx));
}

/// Two steps of the same value are told apart by their number.
#[gpui_kit::test]
fn curve_moves_on_a_step_though_nothing_else_is_new(cx: &mut TestAppContext) {
    let mut told = Told::flat(20.);
    told.values[30] = Some(80.);
    let curve = moving(cx, told);
    curve.tell(cx, |told| told.step_on(20.));
    assert!(curve.asks_for_frames(cx));
    curve.wait(cx, 600);
    // A flat curve without marks looks the same a step later, and nothing
    // moves.
    curve.tell(cx, |_| Told::flat(20.));
    curve.wait(cx, 600);
    curve.tell(cx, |told| told.step_on(20.));
    assert!(!curve.asks_for_frames(cx));
    // Nor is there anything to move where there are no values.
    curve.tell(cx, |mut told| {
        told.values = [None; 60];
        told
    });
    curve.tell(cx, |mut told| {
        told.step += 1;
        told
    });
    assert!(!curve.asks_for_frames(cx));
}

#[gpui_kit::test]
fn curve_shows_new_values_at_once_when_it_is_not_the_same_curve(cx: &mut TestAppContext) {
    let curve = moving(cx, Told::flat(20.));
    let at_once = |cx: &mut TestAppContext, value: f32, why: &str| {
        assert_eq!(curve.dot(cx), Some(value), "{why}");
        assert!(!curve.asks_for_frames(cx), "{why}");
    };
    // Another server, another metric or a new run.
    curve.tell(cx, |mut told| {
        told.of = "b";
        told.last(Some(30.))
    });
    at_once(cx, 30., "another");
    // More steps at once than a look that was late takes: it was not looked at.
    curve.tell(cx, |mut told| {
        told.step += 3;
        told.last(Some(40.))
    });
    at_once(cx, 40., "long ago");
    curve.tell(cx, |mut told| {
        told.step -= 1;
        told.last(Some(45.))
    });
    at_once(cx, 45., "steps counted anew");
    // The page was away.
    curve.tell(cx, |mut told| {
        told.drawn = false;
        told
    });
    curve.tell(cx, |mut told| {
        told.drawn = true;
        told.last(Some(50.))
    });
    at_once(cx, 50., "away");
    // The window was minimized or hidden, also if nothing was drawn meanwhile.
    cx.simulate_window_visibility_change(curve.window, WindowVisibility::Hidden);
    curve.tell(cx, |told| told.last(Some(60.)));
    at_once(cx, 60., "hidden");
    cx.simulate_window_visibility_change(curve.window, WindowVisibility::Visible);
    cx.simulate_window_visibility_change(curve.window, WindowVisibility::Hidden);
    cx.simulate_window_visibility_change(curve.window, WindowVisibility::Visible);
    curve.tell(cx, |told| told.last(Some(70.)));
    at_once(cx, 70., "seen again");
    // A movement that was under way when it was hidden is over.
    curve.tell(cx, |told| told.last(Some(10.)));
    cx.simulate_window_visibility_change(curve.window, WindowVisibility::Hidden);
    step(cx, curve.window, |window, _| window.refresh());
    at_once(cx, 10., "hidden on the way");
    cx.simulate_window_visibility_change(curve.window, WindowVisibility::Visible);
    // Animations are off.
    cx.update(|cx| cx.set_reduce_motion(true));
    curve.tell(cx, |told| told.last(Some(90.)));
    at_once(cx, 90., "no motion");
}

/// Nothing is drawn between off and a value.
#[gpui_kit::test]
fn curve_does_not_move_over_a_gap(cx: &mut TestAppContext) {
    let curve = moving(cx, Told::flat(20.));
    curve.tell(cx, |told| told.last(None));
    assert_eq!(curve.dot(cx), None, "gone at once");
    curve.wait(cx, 600);
    curve.tell(cx, |told| told.last(Some(80.)));
    assert_eq!(curve.dot(cx), Some(80.), "there at once, not from 0");
    // The same when a step is over: the new value is at its height at once.
    let mut told = Told::flat(20.);
    told.values[59] = None;
    let curve = moving(cx, told);
    curve.tell(cx, |told| told.step_on(80.));
    assert_eq!(curve.dot(cx), Some(80.));
    // A step without a value: no dot on it, from the very first frame on.
    for steps in [1, 2] {
        let curve = moving(cx, Told::flat(20.));
        curve.tell(cx, |mut told| {
            for _ in 0..steps {
                told.values.rotate_left(1);
                told.values[59] = None;
                told.step += 1;
            }
            told.values[58] = Some(20.);
            told
        });
        for time in [0, 50, 100, 200, 300] {
            assert_eq!(curve.dot(cx), None, "{steps} steps, {time} ms");
            curve.wait(cx, 50);
        }
    }
}

/// A fast screen does not make it draw more often than it can be seen to move.
#[gpui_kit::test]
fn curve_moves_at_about_sixty_frames_a_second(cx: &mut TestAppContext) {
    // Of a screen: the time between two of its refreshes, and the fewest and the
    // most frames in the 600 ms of a movement.
    for (refresh, few, many) in [(16_667, 33, 37), (6_944, 30, 46), (4_167, 34, 50)] {
        let curve = moving(cx, Told::flat(20.));
        curve.tell(cx, |told| told.step_on(80.));
        let before = curve.frames.get();
        let mut passed = 0;
        while passed < 600_000 {
            cx.executor().advance_clock(Duration::from_micros(refresh));
            passed += refresh;
            cx.update_window(curve.window, |_, window, cx| window.simulate_next_frame(cx))
                .unwrap();
            cx.run_until_parked();
        }
        let frames = curve.frames.get() - before;
        assert!(
            (few..=many).contains(&frames),
            "{frames} frames at {refresh} us"
        );
        // It has come to its end all the same.
        assert_eq!(curve.dot(cx), Some(80.));
        assert!(!curve.asks_for_frames(cx));
    }
}

#[gpui_kit::test]
fn curve_keeps_the_pointed_step_on_what_is_drawn(cx: &mut TestAppContext) {
    let mut told = Told::flat(20.);
    told.values[31] = Some(80.);
    let curve = moving(cx, told);
    VisualTestContext::from_window(curve.window, cx).simulate_mouse_move(
        gpui_kit::point(px(300.), px(20.)),
        None,
        Modifiers::default(),
    );
    let pointed = |cx: &mut TestAppContext| {
        step(cx, curve.window, |window, _| {
            let line = painted(window, color::OVER)[0].center().x;
            let dot = painted(window, color::TEXT)[0].center();
            assert!((dot.x - line).abs() < px(0.01), "{dot:?}, {line:?}");
            let value = (1. - f32::from(dot.y) / f32::from(sizes::CURVE)) * 100.;
            (f32::from(line).round(), value.round())
        })
    };
    assert_eq!(pointed(cx), (300., 20.));
    // A step on, the value that was one to the right is that of this step.
    curve.tell(cx, |told| told.step_on(20.));
    assert_eq!(pointed(cx), (310., 80.), "where that step is drawn");
    curve.wait(cx, 600);
    assert_eq!(pointed(cx), (300., 80.));
}

#[gpui_kit::test]
fn each_careful_answer_has_its_own_note_of_a_press(cx: &mut TestAppContext) {
    let (first, firsts) = counter();
    let window = open(cx, move |_, _| {
        let first = first.clone();
        button("ask", "묻기", BtnStyle::Primary).on_click(move |_, window, cx| {
            let first = first.clone();
            dialog("지울까요?")
                .careful_action("빼기", BtnStyle::Secondary, move |_, _| {
                    first.set(first.get() + 1);
                    false
                })
                .careful_action("지우기", BtnStyle::Danger, |_, _| false)
                .open(window, cx);
        })
    });
    cx.update(|cx| cx.set_reduce_motion(true));
    step(cx, window, |window, cx| window.click("ask", cx));
    cx.executor()
        .advance_clock(motion::ARM + Duration::from_millis(1));
    let at = step(cx, window, |window, _| {
        window.find(("dialog-action", 0usize)).bounds().center()
    });
    let mut visual = VisualTestContext::from_window(window, cx);
    visual.simulate_event(MouseDownEvent {
        button: MouseButton::Left,
        position: at,
        click_count: 1,
        ..Default::default()
    });
    // Meanwhile a key that was down before comes up on the other answer.
    // The focus is moved there without a key, which the first one would hear.
    step(cx, window, |window, cx| window.focus_next(cx));
    step(cx, window, |window, _| {
        assert_eq!(window.find(("dialog-action", 1usize)).focused(), Some(true));
    });
    visual = VisualTestContext::from_window(window, cx);
    visual.simulate_event(KeyUpEvent {
        keystroke: Keystroke::parse("enter").unwrap(),
    });
    visual.simulate_event(MouseUpEvent {
        button: MouseButton::Left,
        position: at,
        click_count: 1,
        ..Default::default()
    });
    cx.run_until_parked();
    assert_eq!(firsts.get(), 1, "a press on one is none on the other");
}

#[gpui_kit::test]
fn consent_is_given_by_its_own_button_once_it_was_seen(cx: &mut TestAppContext) {
    let (agreed, agreements) = counter();
    let window = open(cx, move |_, _| {
        let agreed = agreed.clone();
        button("ask", "묻기", BtnStyle::Primary).on_click(move |_, window, cx| {
            let agreed = agreed.clone();
            dialog("동의할까요?")
                .body(|_, _| link("terms", "약관 읽어 보기"))
                .consent("동의", move |_, _| agreed.set(agreed.get() + 1))
                .open(window, cx);
        })
    });
    cx.update(|cx| cx.set_reduce_motion(true));
    let ask = |cx: &mut TestAppContext| {
        step(cx, window, |window, cx| window.click("ask", cx));
        step(cx, window, |window, _| {
            assert_eq!(
                window.find_by_label("취소").focused(),
                Some(true),
                "the focus starts on the harmless answer, not on the link"
            );
        });
    };
    let seen = motion::ARM + Duration::from_millis(1);

    // Enter does not agree, wherever the focus is.
    ask(cx);
    cx.executor().advance_clock(seen);
    step(cx, window, |window, cx| window.press("enter", cx));
    assert_eq!(agreements.get(), 0);
    step(cx, window, |window, cx| window.press("escape", cx));

    // A click that was on its way when the dialog came.
    ask(cx);
    step(cx, window, |window, cx| {
        window.click(("dialog-action", 0usize), cx)
    });
    assert_eq!(agreements.get(), 0);

    // The second of a double click, however late.
    cx.executor().advance_clock(seen);
    let at = step(cx, window, |window, _| {
        window.find(("dialog-action", 0usize)).bounds().center()
    });
    let mut visual = VisualTestContext::from_window(window, cx);
    visual.simulate_event(MouseDownEvent {
        button: MouseButton::Left,
        position: at,
        click_count: 2,
        ..Default::default()
    });
    visual.simulate_event(MouseUpEvent {
        button: MouseButton::Left,
        position: at,
        click_count: 2,
        ..Default::default()
    });
    cx.run_until_parked();
    assert_eq!(agreements.get(), 0);

    step(cx, window, |window, cx| {
        window.click(("dialog-action", 0usize), cx)
    });
    step(cx, window, |window, _| {
        assert!(window.try_find_by_label("동의").is_none(), "it closed");
    });
    assert_eq!(agreements.get(), 1);
}

#[gpui_kit::test]
fn choice_chips_start_with_nothing_chosen_and_take_arrows_and_clicks(cx: &mut TestAppContext) {
    let chosen = Rc::new(Cell::new(None::<usize>));
    let window = open(cx, {
        let chosen = chosen.clone();
        move |_, _| {
            let to = chosen.clone();
            choice_chips(
                "kinds",
                vec![
                    Chip::new("하나").description("첫째입니다"),
                    Chip::new("둘").name("둘째 것"),
                    Chip::new("셋"),
                ],
                chosen.get(),
            )
            .on_select(move |ix, _, _| to.set(Some(ix)))
        }
    });
    listen(cx, window);
    step(cx, window, |window, _| {
        for name in ["하나", "둘째 것", "셋"] {
            assert_eq!(window.find_by_label(name).selected(), Some(false), "{name}");
        }
        let tree = a11y_tree(window);
        let first = a11y_node(&tree, "하나").unwrap().to_string();
        assert!(first.contains("첫째입니다"), "{first}");
    });

    // Tab reaches the row although nothing is chosen, and an arrow chooses.
    step(cx, window, |window, cx| window.press("tab", cx));
    step(cx, window, |window, cx| {
        assert_eq!(window.find_by_label("하나").focused(), Some(true));
        window.press("right", cx);
    });
    assert_eq!(chosen.get(), Some(0));
    step(cx, window, |window, cx| window.press("right", cx));
    assert_eq!(chosen.get(), Some(1));
    step(cx, window, |window, cx| {
        window.click((ElementId::from("kinds"), "2".to_string()), cx)
    });
    assert_eq!(chosen.get(), Some(2));
    step(cx, window, |window, _| {
        assert_eq!(window.find_by_label("셋").selected(), Some(true));
    });
}

#[gpui_kit::test]
fn a_chip_that_cannot_be_chosen_says_why_and_is_passed_over(cx: &mut TestAppContext) {
    let chosen = Rc::new(Cell::new(Some(0usize)));
    let window = open(cx, {
        let chosen = chosen.clone();
        move |_, _| {
            let to = chosen.clone();
            choice_chips(
                "kinds",
                vec![
                    Chip::new("하나"),
                    Chip::new("둘").blocked("이 월드는 옮길 수 없습니다"),
                    Chip::new("셋"),
                ],
                chosen.get(),
            )
            .on_select(move |ix, _, _| to.set(Some(ix)))
        }
    });
    listen(cx, window);
    step(cx, window, |window, _| {
        assert_eq!(window.find_by_label("둘").disabled(), Some(true));
        assert_ne!(window.find_by_label("셋").disabled(), Some(true));
        let tree = a11y_tree(window);
        let node = a11y_node(&tree, "둘").unwrap().to_string();
        assert!(node.contains("이 월드는 옮길 수 없습니다"), "{node}");
    });

    step(cx, window, |window, cx| window.press("tab", cx));
    step(cx, window, |window, cx| window.press("right", cx));
    assert_eq!(chosen.get(), Some(2), "the arrow passes over it");
    step(cx, window, |window, cx| window.press("left", cx));
    assert_eq!(chosen.get(), Some(0));
    step(cx, window, |window, cx| {
        window.click((ElementId::from("kinds"), "1".to_string()), cx)
    });
    assert_eq!(chosen.get(), Some(0), "a press chooses nothing");
}

#[gpui_kit::test]
fn a_row_whose_chosen_chip_cannot_be_chosen_still_takes_the_keyboard(cx: &mut TestAppContext) {
    let chosen = Rc::new(Cell::new(Some(1usize)));
    let window = open(cx, {
        let chosen = chosen.clone();
        move |_, _| {
            let to = chosen.clone();
            choice_chips(
                "kinds",
                vec![
                    Chip::new("하나"),
                    Chip::new("둘").blocked("이 월드는 옮길 수 없습니다"),
                    Chip::new("셋"),
                ],
                chosen.get(),
            )
            .on_select(move |ix, _, _| to.set(Some(ix)))
        }
    });
    listen(cx, window);
    step(cx, window, |window, cx| window.press("tab", cx));
    step(cx, window, |window, _| {
        assert_eq!(window.find_by_label("하나").focused(), Some(true));
    });
    step(cx, window, |window, cx| window.press("right", cx));
    assert_eq!(
        chosen.get(),
        Some(0),
        "an arrow chooses the one with the focus"
    );
    step(cx, window, |window, cx| window.press("right", cx));
    assert_eq!(chosen.get(), Some(2));
}

#[gpui_kit::test]
fn a_link_is_read_as_one_and_works_with_the_keyboard(cx: &mut TestAppContext) {
    let (opened, opens) = counter();
    let window = open(cx, move |_, _| {
        let opened = opened.clone();
        link("terms", "약관 읽어 보기").on_click(move |_, _, _| opened.set(opened.get() + 1))
    });
    listen(cx, window);
    step(cx, window, |window, _| {
        let tree = a11y_tree(window);
        let node = a11y_node(&tree, "약관 읽어 보기").unwrap().to_string();
        assert!(node.to_lowercase().contains("link"), "{node}");
    });
    assert_eq!(opens.get(), 0);
    step(cx, window, |window, cx| window.press("tab", cx));
    step(cx, window, |window, cx| window.press("enter", cx));
    assert_eq!(opens.get(), 1);
}

fn key_down(cx: &mut TestAppContext, window: AnyWindowHandle, key: &'static str, is_held: bool) {
    VisualTestContext::from_window(window, cx).simulate_event(KeyDownEvent {
        keystroke: Keystroke::parse(key).unwrap(),
        is_held,
        prefer_character_input: false,
    });
    step(cx, window, |_, _| ());
}

fn key_up(cx: &mut TestAppContext, window: AnyWindowHandle, key: &'static str) {
    VisualTestContext::from_window(window, cx).simulate_event(KeyUpEvent {
        keystroke: Keystroke::parse(key).unwrap(),
    });
    step(cx, window, |_, _| ());
}

fn mouse(cx: &mut TestAppContext, window: AnyWindowHandle, at: Point<Pixels>, down: bool) {
    let mut visual = VisualTestContext::from_window(window, cx);
    if down {
        visual.simulate_mouse_down(at, MouseButton::Left, Modifiers::default());
    } else {
        visual.simulate_mouse_up(at, MouseButton::Left, Modifiers::default());
    }
    step(cx, window, |_, _| ());
}

/// A page whose button asks for consent, and how often it was given.
fn consent_page(cx: &mut TestAppContext) -> (AnyWindowHandle, Rc<Cell<usize>>) {
    let (agreed, agreements) = counter();
    let window = open(cx, move |_, _| {
        let agreed = agreed.clone();
        button("ask", "묻기", BtnStyle::Primary).on_click(move |_, window, cx| {
            let agreed = agreed.clone();
            dialog("동의할까요?")
                .text("약관입니다.")
                .consent("동의", move |_, _| agreed.set(agreed.get() + 1))
                .open(window, cx);
        })
    });
    cx.update(|cx| cx.set_reduce_motion(true));
    (window, agreements)
}

/// Opens the dialog with the mouse and moves the focus to the consent button.
fn to_consent(cx: &mut TestAppContext, window: AnyWindowHandle) {
    step(cx, window, |window, cx| window.click("ask", cx));
    step(cx, window, |window, cx| window.press("tab", cx));
    step(cx, window, |window, _| {
        assert_eq!(window.find_by_label("동의").focused(), Some(true));
    });
}

#[gpui_kit::test]
fn a_key_held_over_the_opening_does_not_consent(cx: &mut TestAppContext) {
    for key in ["space", "enter"] {
        let (window, agreements) = consent_page(cx);
        // Pressed on the page, and still down when the dialog is there.
        key_down(cx, window, key, false);
        to_consent(cx, window);
        cx.executor().advance_clock(motion::ARM * 2);
        key_down(cx, window, key, true);
        key_up(cx, window, key);
        assert_eq!(agreements.get(), 0, "{key}");

        // Pressed on it too early, and let go late.
        step(cx, window, |window, cx| window.press("escape", cx));
        to_consent(cx, window);
        key_down(cx, window, key, false);
        cx.executor().advance_clock(motion::ARM * 2);
        key_down(cx, window, key, true);
        key_up(cx, window, key);
        assert_eq!(agreements.get(), 0, "{key}");

        // A press of its own, which may repeat before it ends.
        key_down(cx, window, key, false);
        key_down(cx, window, key, true);
        key_up(cx, window, key);
        assert_eq!(agreements.get(), 1, "{key}");
    }
}

#[gpui_kit::test]
fn a_press_consents_only_with_the_key_that_began_it(cx: &mut TestAppContext) {
    for (before, on) in [("space", "enter"), ("enter", "space")] {
        let (window, agreements) = consent_page(cx);
        key_down(cx, window, before, false);
        to_consent(cx, window);
        cx.executor().advance_clock(motion::ARM * 2);
        // One key goes down on the button, the other one, down from before,
        // comes up.
        key_down(cx, window, on, false);
        key_up(cx, window, before);
        assert_eq!(agreements.get(), 0, "{before} up after {on} down");
        // That ended the press.
        key_up(cx, window, on);
        assert_eq!(agreements.get(), 0, "{on} up after {before} up");

        key_down(cx, window, on, false);
        key_up(cx, window, on);
        assert_eq!(agreements.get(), 1, "{on}");
    }
}

#[gpui_kit::test]
fn a_click_consents_if_it_began_on_the_button_once_it_was_there(cx: &mut TestAppContext) {
    let (window, agreements) = consent_page(cx);
    step(cx, window, |window, cx| window.click("ask", cx));
    let at = step(cx, window, |window, _| {
        window.find(("dialog-action", 0usize)).bounds().center()
    });

    // Down too early, up late.
    mouse(cx, window, at, true);
    cx.executor().advance_clock(motion::ARM * 2);
    mouse(cx, window, at, false);
    assert_eq!(agreements.get(), 0);

    // Down on the page before the dialog is there.
    step(cx, window, |window, cx| window.press("escape", cx));
    mouse(cx, window, at, true);
    step(cx, window, |window, cx| {
        dialog("동의할까요?")
            .consent("동의", |_, _| panic!("a click from before is no consent"))
            .open(window, cx);
    });
    cx.executor().advance_clock(motion::ARM * 2);
    mouse(cx, window, at, false);
    step(cx, window, |window, cx| window.press("escape", cx));

    // Down and up on it.
    step(cx, window, |window, cx| window.click("ask", cx));
    cx.executor().advance_clock(motion::ARM * 2);
    mouse(cx, window, at, true);
    mouse(cx, window, at, false);
    assert_eq!(agreements.get(), 1);
}

#[gpui_kit::test]
fn an_answer_that_changes_is_read_and_dimmed_as_it_stands(cx: &mut TestAppContext) {
    let (ran, runs) = counter();
    let usable = Rc::new(Cell::new(false));
    let window = open(cx, {
        let usable = usable.clone();
        move |_, _| {
            let (ran, usable) = (ran.clone(), usable.clone());
            button("ask", "묻기", BtnStyle::Primary).on_click(move |_, window, cx| {
                let (ran, usable) = (ran.clone(), usable.clone());
                dialog("바꿀까요?")
                    .live_action(
                        move |_| {
                            let label = if usable.get() {
                                "끄고 바꾸기"
                            } else {
                                "바꾸기"
                            };
                            (label.into(), usable.get())
                        },
                        BtnStyle::Primary,
                        move |_, _| {
                            ran.set(ran.get() + 1);
                            true
                        },
                    )
                    .open(window, cx);
            })
        }
    });
    cx.update(|cx| cx.set_reduce_motion(true));

    step(cx, window, |window, cx| window.click("ask", cx));
    cx.executor().advance_clock(motion::ARM * 2);
    step(cx, window, |window, _| {
        assert_eq!(window.find_by_label("바꾸기").disabled(), Some(true));
    });
    step(cx, window, |window, cx| {
        window.click(("dialog-action", 0usize), cx)
    });
    assert_eq!(runs.get(), 0, "a dimmed answer does nothing");

    usable.set(true);
    step(cx, window, |window, _| window.refresh());
    step(cx, window, |window, _| {
        assert_ne!(window.find_by_label("끄고 바꾸기").disabled(), Some(true));
    });
    step(cx, window, |window, cx| {
        window.click(("dialog-action", 0usize), cx)
    });
    assert_eq!(runs.get(), 1);
}

#[gpui_kit::test]
fn careful_dialog_focuses_cancel_and_ignores_enter_outside_its_button(cx: &mut TestAppContext) {
    let (ran, runs) = counter();
    let window = open(cx, move |_, _| {
        let ran = ran.clone();
        button("ask", "묻기", BtnStyle::Primary).on_click(move |_, window, cx| {
            let ran = ran.clone();
            dialog("되살릴까요?")
                .text("지금 상태는 먼저 백업합니다.")
                .careful_action("되살리기", BtnStyle::Primary, move |_, _| {
                    ran.set(ran.get() + 1);
                    true
                })
                .open(window, cx);
        })
    });
    cx.update(|cx| cx.set_reduce_motion(true));

    step(cx, window, |window, cx| window.click("ask", cx));
    step(cx, window, |window, _| {
        assert_eq!(window.find_by_label("취소").focused(), Some(true));
    });
    // Enter on cancel closes without running the action.
    step(cx, window, |window, cx| window.press("enter", cx));
    assert_eq!(runs.get(), 0);

    // A press that was on its way when the dialog came does not run it.
    step(cx, window, |window, cx| window.click("ask", cx));
    step(cx, window, |window, cx| {
        window.click(("dialog-action", 0usize), cx)
    });
    assert_eq!(runs.get(), 0);
    step(cx, window, |window, cx| window.press("escape", cx));
    step(cx, window, |window, cx| window.click("ask", cx));
    cx.executor()
        .advance_clock(motion::ARM + Duration::from_millis(1));

    // Tabbing to the careful button and pressing Enter runs it.
    step(cx, window, |window, cx| window.press("tab", cx));
    step(cx, window, |window, _| {
        assert_eq!(window.find_by_label("되살리기").focused(), Some(true));
    });
    step(cx, window, |window, cx| window.press("enter", cx));
    assert_eq!(runs.get(), 1);
}

#[gpui_kit::test]
fn a_question_that_is_over_takes_no_answer_and_closed_is_closed(cx: &mut TestAppContext) {
    let (ran, runs) = counter();
    let (anew, anews) = counter();
    let stands = Rc::new(Cell::new(true));
    let holds = stands.clone();
    let window = open(cx, move |_, _| {
        let (ran, anew, stands) = (ran.clone(), anew.clone(), stands.clone());
        button("ask", "묻기", BtnStyle::Primary).on_click(move |_, window, cx| {
            let (first, second) = (ran.clone(), ran.clone());
            let (anew, stands) = (anew.clone(), stands.clone());
            let name = cx.new(|cx| InputState::new(window, cx));
            dialog("켤까요?")
                .body(move |_, _| text_input(&name, "이름", Surface::Card))
                .aside("따로", BtnStyle::Secondary, move |_, _| {
                    first.set(first.get() + 1);
                    true
                })
                .action("켜기", BtnStyle::Primary, move |_, _| {
                    second.set(second.get() + 1);
                    true
                })
                .stands_while(move |_| stands.get(), move |_, _| anew.set(anew.get() + 1))
                .open(window, cx);
        })
    });
    cx.update(|cx| cx.set_reduce_motion(true));

    // Enter in the field, the button at the side and that of the answer. The
    // dialog is not drawn again before the press.
    for (at, press) in ["enter", "aside", "action"].into_iter().enumerate() {
        holds.set(true);
        step(cx, window, |window, cx| window.click("ask", cx));
        while press == "enter"
            && !step(cx, window, |window, _| {
                window.find_by_label("이름").focused() == Some(true)
            })
        {
            step(cx, window, |window, cx| window.press("tab", cx));
        }
        step(cx, window, |window, cx| {
            holds.set(false);
            match press {
                "enter" => window.press("enter", cx),
                "aside" => window.click("dialog-aside", cx),
                _ => window.click(("dialog-action", 0usize), cx),
            }
        });
        assert_eq!(runs.get(), 0, "{press}");
        assert_eq!(anews.get(), at + 1, "{press}");
    }

    // Closed by the user before the next one came: none comes.
    holds.set(true);
    step(cx, window, |window, cx| window.click("ask", cx));
    step(cx, window, |window, cx| {
        holds.set(false);
        window.click(("dialog-action", 0usize), cx);
        window.press("escape", cx);
    });
    assert_eq!((runs.get(), anews.get()), (0, 3));
}

#[gpui_kit::test]
fn a_dialog_that_starts_on_cancel_gives_no_answer_to_an_enter_off_its_buttons(
    cx: &mut TestAppContext,
) {
    let (alone, alones) = counter();
    let (both, boths) = counter();
    let window = open(cx, move |_, _| {
        let (alone, both) = (alone.clone(), both.clone());
        button("ask", "묻기", BtnStyle::Primary).on_click(move |_, window, cx| {
            let (alone, both) = (alone.clone(), both.clone());
            let name = cx.new(|cx| InputState::new(window, cx));
            dialog("켤까요?")
                .cancel_first()
                // Something that has the focus and hands an Enter on.
                .body(move |_, _| text_input(&name, "이름", Surface::Card))
                .action("그냥", BtnStyle::Secondary, move |_, _| {
                    alone.set(alone.get() + 1);
                    true
                })
                .action("함께", BtnStyle::Primary, move |_, _| {
                    both.set(both.get() + 1);
                    true
                })
                .open(window, cx);
        })
    });
    cx.update(|cx| cx.set_reduce_motion(true));
    let tab_to = |cx: &mut TestAppContext, name: &'static str| {
        for _ in 0..6 {
            step(cx, window, |window, cx| window.press("tab", cx));
            if step(cx, window, |window, _| {
                window.find_by_label(name).focused() == Some(true)
            }) {
                return;
            }
        }
        panic!("could not reach {name} with Tab");
    };

    step(cx, window, |window, cx| window.click("ask", cx));
    tab_to(cx, "이름");
    step(cx, window, |window, cx| window.press("enter", cx));
    assert_eq!((alones.get(), boths.get()), (0, 0));
    step(cx, window, |window, _| {
        assert!(window.try_find_by_label("함께").is_some(), "it stays open");
    });

    tab_to(cx, "그냥");
    step(cx, window, |window, cx| window.press("enter", cx));
    assert_eq!((alones.get(), boths.get()), (1, 0));

    step(cx, window, |window, cx| window.click("ask", cx));
    tab_to(cx, "함께");
    step(cx, window, |window, cx| window.press("enter", cx));
    assert_eq!((alones.get(), boths.get()), (1, 1));
}

/// Two sections, the heading of the server's files, and one of those.
fn side_rows() -> Vec<SideRow> {
    vec![
        SideRow::Item(SideItem::new("월드")),
        SideRow::Item(SideItem::new("성능")),
        SideRow::Heading("서버 파일".into()),
        SideRow::Item(SideItem::new("Bukkit").tooltip("bukkit.yml")),
    ]
}

/// The list of [`side_rows`] with `selected` chosen, telling `calls` what is
/// asked for and choosing it.
fn open_side_list(
    cx: &mut TestAppContext,
    selected: &Rc<Cell<usize>>,
    calls: &Rc<RefCell<Vec<usize>>>,
) -> AnyWindowHandle {
    let (selected, calls) = (selected.clone(), calls.clone());
    open(cx, move |_, _| {
        let (to, calls) = (selected.clone(), calls.clone());
        side_list("side", &side_rows(), selected.get()).on_select(move |ix, _, _| {
            calls.borrow_mut().push(ix);
            to.set(ix);
        })
    })
}

fn click_named(cx: &mut TestAppContext, window: AnyWindowHandle, label: &str) {
    step(cx, window, |window, cx| {
        let id = window.find_by_label(label).path().last().unwrap().clone();
        window.click(id, cx);
    });
}

#[gpui_kit::test]
fn a_click_in_the_side_list_tells_the_place_without_the_headings(cx: &mut TestAppContext) {
    let (selected, calls) = (Rc::new(Cell::new(0)), Rc::default());
    let window = open_side_list(cx, &selected, &calls);
    click_named(cx, window, "Bukkit");
    assert_eq!(*calls.borrow(), [2]);
    step(cx, window, |window, _| {
        let chosen = window.find_by_label("Bukkit");
        assert_eq!(chosen.selected(), Some(true));
        assert_eq!(chosen.description(), Some("bukkit.yml"));
        assert_eq!(window.find_by_label("월드").selected(), Some(false));
        let heading = window.find_by_label("서버 파일");
        assert_eq!(heading.role(), Some(Role::Heading));
        assert_eq!(heading.selected(), None);
    });
}

#[gpui_kit::test]
fn up_and_down_choose_in_the_side_list_and_pass_headings(cx: &mut TestAppContext) {
    let selected = Rc::new(Cell::new(0));
    let handle: Rc<RefCell<Option<gpui_kit::FocusHandle>>> = Rc::default();
    let window = open(cx, {
        let (selected, handle) = (selected.clone(), handle.clone());
        move |_, cx| {
            let focus = handle
                .borrow_mut()
                .get_or_insert_with(|| cx.focus_handle())
                .clone();
            let to = selected.clone();
            side_list("side", &side_rows(), selected.get())
                .track_focus(&focus)
                .on_select(move |ix, _, _| to.set(ix))
        }
    });
    // The caller can give the list the focus.
    step(cx, window, |window, cx| {
        let focus = handle.borrow().clone().unwrap();
        window.focus(&focus, cx);
    });
    for (key, expected) in [
        ("down", 1),
        ("down", 2),
        ("down", 0),
        ("up", 2),
        ("up", 1),
        ("home", 0),
        ("end", 2),
        ("left", 2),
        ("right", 2),
    ] {
        step(cx, window, |window, cx| window.press(key, cx));
        assert_eq!(selected.get(), expected, "after {key}");
        step(cx, window, |window, _| {
            let found = window.find_by_label(["월드", "성능", "Bukkit"][expected]);
            assert_eq!(found.selected(), Some(true), "after {key}");
            assert_eq!(found.focused(), Some(true), "after {key}");
        });
    }
}

#[gpui_kit::test]
fn the_side_list_is_one_stop_of_the_keyboard_and_its_headings_none(cx: &mut TestAppContext) {
    let window = open(cx, |_, _| {
        div()
            .child(button("before", "앞", BtnStyle::Secondary))
            .child(side_list("side", &side_rows(), 1))
            .child(button("after", "뒤", BtnStyle::Secondary))
    });
    for label in ["앞", "성능", "뒤"] {
        step(cx, window, |window, cx| window.press("tab", cx));
        step(cx, window, |window, _| {
            assert_eq!(window.find_by_label(label).focused(), Some(true), "{label}");
        });
    }
}

#[gpui_kit::test]
fn a_side_list_with_none_chosen_takes_any_also_the_one_that_was(cx: &mut TestAppContext) {
    let calls: Rc<RefCell<Vec<usize>>> = Rc::default();
    let window = open(cx, {
        let calls = calls.clone();
        move |_, _| {
            let calls = calls.clone();
            side_list("side", &side_rows(), 1)
                .none_chosen(true)
                .on_select(move |ix, _, _| calls.borrow_mut().push(ix))
        }
    });
    step(cx, window, |window, _| {
        for label in ["월드", "성능", "Bukkit"] {
            assert_eq!(
                window.find_by_label(label).selected(),
                Some(false),
                "{label}"
            );
        }
    });
    click_named(cx, window, "성능");
    assert_eq!(*calls.borrow(), [1]);

    // The arrows start at the first one.
    calls.borrow_mut().clear();
    step(cx, window, |window, cx| window.press("down", cx));
    assert_eq!(*calls.borrow(), [0]);
}

#[gpui_kit::test]
fn a_long_side_list_scrolls_to_the_chosen_one(cx: &mut TestAppContext) {
    let selected = Rc::new(Cell::new(0));
    let window = open(cx, {
        let selected = selected.clone();
        move |_, _| {
            let mut rows: Vec<_> = (0..12)
                .map(|ix| SideRow::Item(SideItem::new(format!("설정 파일 {ix}"))))
                .collect();
            rows.insert(7, SideRow::Heading("서버 파일".into()));
            div()
                .h(px(200.))
                .flex()
                .flex_col()
                .child(side_list("side", &rows, selected.get()))
        }
    });
    step(cx, window, |window, _| {
        assert!(!window.find_by_label("설정 파일 11").visible());
    });
    for (chosen, other) in [(11, 0), (0, 11)] {
        selected.set(chosen);
        step(cx, window, |_, _| ());
        step(cx, window, |window, _| {
            let item = window.find_by_label(&format!("설정 파일 {chosen}"));
            assert!(item.visible(), "{chosen}");
            assert!(item.bounds().top() >= px(0.) && item.bounds().bottom() <= px(200.));
            assert_eq!(item.bounds().size.height, sizes::SIDE_ROW);
            assert!(
                !window
                    .find_by_label(&format!("설정 파일 {other}"))
                    .visible()
            );
        });
    }
}

/// Draws whatever the test gives it over all of the window, which can then be
/// made lower or narrower.
fn resized(cx: &mut TestAppContext, window: AnyWindowHandle, width: f32, height: f32) {
    VisualTestContext::from_window(window, cx).simulate_resize(size(px(width), px(height)));
    cx.run_until_parked();
    // What one frame finds out is shown by the next.
    step(cx, window, |_, _| ());
}

#[gpui_kit::test]
fn a_side_list_that_gets_lower_keeps_the_chosen_one_in_view(cx: &mut TestAppContext) {
    let selected = Rc::new(Cell::new(11));
    let window = open(cx, {
        let selected = selected.clone();
        move |_, _| {
            let mut rows: Vec<_> = (0..12)
                .map(|ix| SideRow::Item(SideItem::new(format!("설정 파일 {ix}"))))
                .collect();
            rows.insert(7, SideRow::Heading("서버 파일".into()));
            div()
                .size_full()
                .flex()
                .flex_col()
                .child(side_list("side", &rows, selected.get()))
        }
    });
    let seen = |window: &Window, name: &str, height: f32| {
        let item = window.find_by_label(name);
        item.visible() && item.bounds().bottom() <= px(height) + px(0.5)
    };
    step(cx, window, |window, _| {
        assert!(seen(window, "설정 파일 11", 720.));
    });

    resized(cx, window, 1100., 200.);
    step(cx, window, |window, _| {
        assert!(seen(window, "설정 파일 11", 200.), "it was in view before");
        assert!(!window.find_by_label("설정 파일 0").visible());
    });

    // The user scrolls it away, and it stays so.
    step(cx, window, |window, cx| {
        window.scroll("side", ScrollDelta::Pixels(point(px(0.), px(1000.))), cx);
    });
    step(cx, window, |window, _| {
        assert!(!seen(window, "설정 파일 11", 200.), "scrolled away");
    });
    resized(cx, window, 1100., 240.);
    step(cx, window, |window, _| {
        assert!(!seen(window, "설정 파일 11", 240.), "left where it is");
        assert!(window.find_by_label("설정 파일 0").visible());
    });
}

#[gpui_kit::test]
fn tabs_that_get_narrower_keep_the_chosen_one_in_view(cx: &mut TestAppContext) {
    let selected = Rc::new(Cell::new(7));
    let window = open(cx, {
        let selected = selected.clone();
        move |_, _| {
            let items: Vec<_> = (0..8)
                .map(|ix| TabItem::new(format!("설정 파일 {ix}")))
                .collect();
            div().w_full().child(tabs("files", &items, selected.get()))
        }
    });
    let seen = |window: &Window, name: &str, width: f32| {
        let tab = window.find_by_label(name);
        tab.visible() && tab.bounds().right() <= px(width) + px(0.5)
    };
    step(cx, window, |window, _| {
        assert!(seen(window, "설정 파일 7", 1100.));
    });
    resized(cx, window, 400., 720.);
    step(cx, window, |window, _| {
        assert!(seen(window, "설정 파일 7", 400.), "it was in view before");
    });
}

#[gpui_kit::test]
fn a_screen_reader_reads_the_side_list_as_tabs_one_above_the_other(cx: &mut TestAppContext) {
    let window = open(cx, |_, _| {
        let rows = [
            SideRow::Item(SideItem::new("월드").marked(Some(SideMark::Wrong))),
            SideRow::Item(SideItem::new("성능").marked(None)),
            SideRow::Item(SideItem::new("정보").marked(Some(SideMark::News))),
        ];
        side_list("side", &rows, 0).name("설정 분류")
    });
    listen(cx, window);
    step(cx, window, |window, _| {
        assert_eq!(window.find("side").role(), Some(Role::TabList));
        assert_eq!(window.find("side").label(), Some("설정 분류"));
        let tree = a11y_tree(window);
        let list = a11y_node(&tree, "설정 분류").expect("the list");
        assert_eq!(
            find_value(&list, "orientation")
                .as_ref()
                .and_then(|v| v.as_str()),
            Some("Vertical"),
            "{list}"
        );
        for name in ["월드, 확인 필요", "성능", "정보, 새 소식"] {
            assert_eq!(window.find_by_label(name).role(), Some(Role::Tab), "{name}");
        }
    });
}

#[gpui_kit::test]
fn a_screen_reader_is_told_the_headings_of_the_side_list(cx: &mut TestAppContext) {
    let window = open(cx, |_, _| {
        side_list("side", &side_rows(), 0).name("설정 분류")
    });
    listen(cx, window);
    step(cx, window, |window, _| {
        let heading = window.find_by_label("서버 파일");
        assert_eq!(heading.role(), Some(Role::Heading));
        let tree = a11y_tree(window);
        let node = a11y_node(&tree, "서버 파일").expect("the heading is read");
        // It takes no place among the items, as an item does.
        let item = a11y_node(&tree, "월드").expect("an item");
        assert!(find_value(&item, "position_in_set").is_some(), "{item}");
        assert_eq!(find_value(&node, "position_in_set"), None, "{node}");
    });
}

#[gpui_kit::test]
fn the_side_list_looks_as_its_draft(cx: &mut TestAppContext) {
    let window = open(cx, |_, _| {
        let mut rows = side_rows();
        rows[1] = SideRow::Item(SideItem::new("성능").marked(Some(SideMark::Wrong)));
        rows[3] = SideRow::Item(SideItem::new("Bukkit").marked(Some(SideMark::News)));
        div()
            .w(sizes::SIDE_WIDTH)
            .child(side_list("side", &rows, 0))
    });
    step(cx, window, |window, _| {
        let first = window.find_by_label("월드").bounds();
        let second = window.find_by_label("성능, 확인 필요").bounds();
        let filed = window.find_by_label("Bukkit, 새 소식").bounds();
        assert_eq!(first.size, size(sizes::SIDE_WIDTH, sizes::SIDE_ROW));
        assert_eq!(second.top() - first.bottom(), sizes::SIDE_GAP);
        // The heading, with the room above and below it and the gaps around.
        let heading =
            sizes::SIDE_HEADING_ABOVE + tokens::text::CAPTION.line + sizes::SIDE_HEADING_BELOW;
        assert_eq!(
            filed.top() - second.bottom(),
            heading + sizes::SIDE_GAP * 2.
        );
        let chosen = painted(window, color::RAISED);
        assert!(chosen.contains(&first), "{chosen:?}");
        assert!(!chosen.contains(&second));
        for (row, color) in [(second, color::FAIL), (filed, color::ACCENT)] {
            let dots = painted(window, color);
            assert_eq!(dots.len(), 1, "{dots:?}");
            assert_eq!(dots[0].size, size(sizes::DOT, sizes::DOT));
            assert_eq!(dots[0].right(), row.right() - sizes::SIDE_PAD_X);
            assert_eq!(dots[0].center().y, row.center().y);
        }
    });
}

// Tooltips

/// The tooltip there is once the pointer has rested, if there is one.
fn rested(cx: &mut TestAppContext, window: AnyWindowHandle) -> Option<Bounds<Pixels>> {
    cx.executor().advance_clock(Duration::from_secs(1));
    cx.run_until_parked();
    step(cx, window, |window, _| {
        window.try_find("tip").map(|tip| tip.bounds())
    })
}

fn point_at(cx: &mut TestAppContext, window: AnyWindowHandle, id: &'static str) {
    step(cx, window, |window, cx| window.hover(id, cx));
}

/// An icon button, a tile and a folder, apart from each other.
fn tipped(cx: &mut TestAppContext) -> AnyWindowHandle {
    open(cx, |_, _| {
        div()
            .flex()
            .items_start()
            .gap(px(200.))
            .p(px(100.))
            .child(icon_button("more", IconName::Ellipsis, "메뉴"))
            .child(server_tile(
                "server-a",
                "참",
                color::RUN,
                Dot::Run,
                false,
                "참나무 마을, 켜짐",
            ))
            .child(div().id("away").test_support().size(px(36.)))
    })
}

#[gpui_kit::test]
fn a_tooltip_stays_away_after_a_click_until_the_pointer_has_left(cx: &mut TestAppContext) {
    let window = tipped(cx);
    for id in ["more", "server-a"] {
        point_at(cx, window, id);
        assert!(rested(cx, window).is_some(), "{id}");
        step(cx, window, |window, cx| window.click(id, cx));
        assert!(rested(cx, window).is_none(), "{id} clicked");
        // A move within it brings none either.
        step(cx, window, |window, cx| {
            let at = window.find(id).bounds().origin + point(px(3.), px(3.));
            window.pointer_move(at, None, cx);
        });
        assert!(rested(cx, window).is_none(), "{id} moved within");
        point_at(cx, window, "away");
        point_at(cx, window, id);
        assert!(rested(cx, window).is_some(), "{id} come back to");
        point_at(cx, window, "away");
        assert!(rested(cx, window).is_none(), "{id} left");
    }
}

#[gpui_kit::test]
fn a_tooltip_stays_away_after_a_key_too_until_the_pointer_has_left(cx: &mut TestAppContext) {
    let window = tipped(cx);
    for (tabs, id, key) in [(1, "more", "enter"), (1, "server-a", "space")] {
        for _ in 0..tabs {
            step(cx, window, |window, cx| window.press("tab", cx));
        }
        step(cx, window, |window, cx| window.press(key, cx));
        point_at(cx, window, id);
        assert!(rested(cx, window).is_none(), "{id} used by the keyboard");
        point_at(cx, window, "away");
        point_at(cx, window, id);
        assert!(rested(cx, window).is_some(), "{id} come back to");
        point_at(cx, window, "away");
        assert!(rested(cx, window).is_none(), "{id} left");
    }
}

#[gpui_kit::test]
fn the_tooltip_of_a_tile_stands_to_its_right(cx: &mut TestAppContext) {
    let window = tipped(cx);
    point_at(cx, window, "server-a");
    let tip = rested(cx, window).expect("a tooltip");
    let tile = step(cx, window, |window, _| window.find("server-a").bounds());
    assert!(tip.left() >= tile.right(), "{tip:?} {tile:?}");
    let off = (tip.center().y - tile.center().y).abs();
    assert!(off <= px(1.), "{tip:?} {tile:?}");
}

#[gpui_kit::test]
fn no_tooltip_while_the_popup_of_the_button_is_open(cx: &mut TestAppContext) {
    let window = open(cx, |_, _| {
        div()
            .flex()
            .gap(px(200.))
            .p(px(100.))
            .child(popover(
                "popup",
                icon_button("more", IconName::Ellipsis, "메뉴"),
                |_, _| div().child(button("cancel", "취소", BtnStyle::Secondary)),
            ))
            .child(div().id("away").test_support().size(px(36.)))
    });
    step(cx, window, |window, cx| window.click("more", cx));
    point_at(cx, window, "away");
    point_at(cx, window, "more");
    step(cx, window, |window, _| {
        assert!(
            window.try_find_by_label("취소").is_some(),
            "the popup is open"
        );
    });
    assert!(rested(cx, window).is_none());
}

#[gpui_kit::test]
fn no_tooltip_while_a_menu_is_open(cx: &mut TestAppContext) {
    let window = open(cx, |_, _| {
        div()
            .flex()
            .gap(px(200.))
            .p(px(100.))
            .child(
                icon_button("more", IconName::Ellipsis, "메뉴").on_click(|_, window, cx| {
                    context_menu("메뉴")
                        .entry(menu_entry("one", "하나", IconName::Copy, |_, _| {}))
                        .open(point(px(600.), px(400.)), window, cx);
                }),
            )
            .child(div().id("away").test_support().size(px(36.)))
    });
    step(cx, window, |window, cx| window.click("more", cx));
    point_at(cx, window, "away");
    point_at(cx, window, "more");
    step(cx, window, |window, _| {
        assert!(
            window.try_find_by_label("하나").is_some(),
            "the menu is open"
        );
    });
    assert!(rested(cx, window).is_none());
}

#[gpui_kit::test]
fn a_search_field_with_words_has_a_cross_that_takes_them_away(cx: &mut TestAppContext) {
    let slot: Rc<RefCell<Option<gpui_kit::Entity<InputState>>>> = Rc::default();
    let window = open(cx, {
        let slot = slot.clone();
        move |window, cx| {
            let state = slot
                .borrow_mut()
                .get_or_insert_with(|| cx.new(|cx| InputState::new(window, cx)))
                .clone();
            div()
                .p(px(20.))
                .child(text_input(&state, "이름 찾기", Surface::Main).icon(IconName::Search))
        }
    });
    let search = slot.borrow().clone().unwrap();
    let cross = |cx: &mut TestAppContext| {
        step(cx, window, |window, _| {
            window.try_find_by_label("검색어 지우기").is_some()
        })
    };
    assert!(!cross(cx), "nothing to take away");
    let changes = Rc::new(Cell::new(0));
    let heard = cx.update({
        let changes = changes.clone();
        |cx| {
            cx.subscribe(&search, move |_, event: &InputEvent, _| {
                if matches!(event, InputEvent::Change) {
                    changes.set(changes.get() + 1);
                }
            })
        }
    });
    step(cx, window, |window, cx| {
        search.update(cx, |input, cx| input.set_value("zzz", window, cx));
    });
    assert!(cross(cx));
    step(cx, window, |window, cx| window.click("clear-search", cx));
    step(cx, window, |window, cx| {
        assert_eq!(search.read(cx).value(), "");
        assert!(search.read(cx).focus_handle(cx).is_focused(window));
    });
    assert_eq!(changes.get(), 1, "who filters hears of it");
    assert!(!cross(cx));
    drop(heard);
}

#[gpui_kit::test]
fn korean_text_is_wrapped_between_its_words(cx: &mut TestAppContext) {
    const WORDS: &str = "가나다라 마바사아 자차카타";
    let window = open(cx, |_, _| {
        // Room for a word and most of the next, not for two.
        div()
            .id("narrow")
            .test_support()
            .w(px(110.))
            .text_size(px(14.))
            .line_height(px(20.))
            .child(whole_words(WORDS))
    });
    step(cx, window, |window, _| {
        assert_eq!(window.find("narrow").bounds().size.height, px(60.));
    });
}
