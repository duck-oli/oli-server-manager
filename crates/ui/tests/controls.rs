use std::{
    cell::{Cell, RefCell},
    collections::BTreeSet,
    rc::Rc,
    time::Duration,
};

use gpui_kit::{
    AnyElement, AnyWindowHandle, App, AppContext as _, Context, IntoElement, ParentElement as _,
    Render, Rgba, Role, Styled as _, TestAppContext, Window,
    base::Root,
    div, px, size,
    test::{TestQueryExt as _, TestWindowExt as _},
};
use mcsm_ui::{
    Badge, BtnStyle, Dot, IconName, InputState, RingArc, RingState, Surface, TabItem,
    WindowButtons, bar, breadcrumb, button, card, controls, dialog, icon_button, nav_item,
    nav_menu, number_input, popover, progress_bar, progress_ring, radio_rows, ring_arc, segmented,
    select, slider, split_bar, status_dot, switch, tabs, text_input, title_bar, title_bar_in,
    toast,
    tokens::{color, size as sizes},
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

#[gpui_kit::test]
fn title_bar_height_and_buttons(cx: &mut TestAppContext) {
    let maximized = Rc::new(Cell::new(false));
    let kind = Rc::new(Cell::new(WindowButtons::All));
    let window = open(cx, {
        let (maximized, kind) = (maximized.clone(), kind.clone());
        move |_, _| title_bar_in("서버 구동기".into(), kind.get(), maximized.get(), true)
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
        title_bar("서버 구동기".into(), WindowButtons::All, window)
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
    cx.executor().advance_clock(Duration::from_millis(80));
    let middle = width(cx);
    assert!(middle > px(64.) && middle < px(212.), "{middle:?}");
    cx.executor().advance_clock(Duration::from_millis(40));
    assert!(width(cx) < px(212.), "still folding after 120 ms");
    cx.executor().advance_clock(Duration::from_millis(40));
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
