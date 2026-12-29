//! What stands in the window as it does in that of the manager.

use gpui_kit::{Bounds, Modifiers, Pixels, px};
use mcsm_ui::tokens::{color, size as sizes};

use super::looks::{grounds, is_within, named, of_id, small};
use super::*;

const WIDE: f32 = 940.;

/// Where the buttons in the head of a page begin.
fn head() -> Pixels {
    sizes::TITLE_BAR + sizes::PAGE_PAD_TOP
}

/// The right edge of a page.
fn edge() -> Pixels {
    px(WIDE) - sizes::PAGE_PAD_X
}

fn is_blue(run: &Run, cx: &mut TestAppContext, at: Bounds<Pixels>) -> bool {
    let blue = grounds(run, cx, color::ACCENT);
    blue.iter().any(|ground| ground.intersects(&at))
}

#[gpui_kit::test]
fn the_big_button_stands_as_the_buttons_of_a_head(cx: &mut TestAppContext) {
    for (variant, word) in [
        ("ready", "플레이"),
        ("first", "받고 플레이"),
        ("early", "미리 받기"),
        ("check", "확인하는 중"),
        ("down", "받는 중"),
        ("login", "로그인"),
    ] {
        let run = small(cx, variant);
        let go = named(&run, cx, word);
        assert_eq!((go.top(), go.size.height), (head(), px(36.)), "{variant}");
        assert_eq!((go.right(), go.size.width), (edge(), px(128.)), "{variant}");
    }
}

#[gpui_kit::test]
fn the_buttons_of_home_are_small_and_of_one_width(cx: &mut TestAppContext) {
    for (variant, words) in [
        ("home", ["모드 실험실 플레이", "참나무 마을 열기"]),
        ("check", ["모드 실험실 확인하는 중", "참나무 마을 열기"]),
    ] {
        let run = small(cx, variant);
        run.click_id(cx, "home");
        for name in words {
            let at = named(&run, cx, name).size;
            assert_eq!(at, gpui_kit::size(px(88.), px(28.)), "{name}");
        }
    }
}

/// It is the blue one only where nothing below is to be played on.
#[gpui_kit::test]
fn home_adds_by_a_link_in_its_head(cx: &mut TestAppContext) {
    for (variant, blue) in [("home", false), ("40", false), ("away", true)] {
        let run = small(cx, variant);
        run.click_id(cx, "home");
        let at = of_id(&run, cx, "home-add-link");
        assert_eq!((at.top(), at.right()), (head(), edge()), "{variant}");
        assert_eq!(at.size.height, sizes::CONTROL);
        assert_eq!(is_blue(&run, cx, at), blue, "{variant}");
        run.click_id(cx, "home-add-link");
        assert!(run.shows(cx, "초대 링크"));
    }
}

/// Its cards end where all others do, and the bar stands beside them.
#[gpui_kit::test]
fn the_bar_of_home_stands_beside_its_card(cx: &mut TestAppContext) {
    let run = small(cx, "40");
    let go = named(&run, cx, "생존 1기 열기");
    let dots = named(&run, cx, "생존 1기 메뉴");
    assert_eq!(
        dots.right(),
        edge() - sizes::HOME_LIST_PAD - sizes::HOME_ROW_PAD_X
    );
    assert_eq!(go.right(), dots.left() - sizes::HOME_ROW_GAP);
    let bars = grounds(&run, cx, color::RAISED);
    let mut bars = bars.iter().filter(|bar| bar.size.width <= px(10.));
    assert!(bars.any(|bar| bar.left() >= edge()));
}

#[gpui_kit::test]
fn the_settings_of_a_server_stand_as_there(cx: &mut TestAppContext) {
    let run = small(cx, "set");
    let (left, right) = (
        sizes::RAIL + sizes::PAGE_PAD_X + sizes::FORM_PAD_X,
        edge() - sizes::FORM_PAD_X,
    );
    let options = grounds(&run, cx, color::MAIN)
        .into_iter()
        .find(|at| at.size.height == sizes::CONTROL && at.left() == left && at.right() == right);
    assert!(options.is_some(), "the options have the whole width");
    let now = of_id(&run, cx, "memory-now");
    let bars = grounds(&run, cx, color::RAISED).into_iter();
    let mut bars = bars.filter(|at| at.size.height == sizes::BAR && at.top() < now.bottom());
    assert!(bars.any(|bar| bar.left() == right - sizes::SETTINGS_CONTROL));
    assert!(run.shows(cx, "게임 폴더 바꾸기"));
    run.click_id(cx, "take-out");
    assert!(run.shows(cx, "'모드 실험실'을 삭제할까요?"));
    // Why not now is said where it is, as there.
    let run = small(cx, "set");
    let now = Demo::new("play").shown().borrow().clone();
    run.change(cx, |shown| *shown = now);
    assert!(run.shows(cx, "게임이 끝난 뒤 할 수 있습니다"));
}

#[gpui_kit::test]
fn the_settings_of_the_launcher_are_called_so(cx: &mut TestAppContext) {
    let run = small(cx, "app");
    let names = run.names(cx);
    // The title, and the button in the rail.
    assert_eq!(names.iter().filter(|name| *name == "런처 설정").count(), 2);
    // A newer version is seen from everywhere.
    let run = small(cx, "app-update");
    assert!(run.shows(cx, "런처 설정, 새 버전 있음"));
    assert!(run.shows(cx, "새 버전 0.4.0이 나왔습니다"));
    let own = format!("지금 버전 {}", env!("CARGO_PKG_VERSION"));
    assert!(run.shows(cx, &own));
}

#[gpui_kit::test]
fn a_line_of_a_list_lights_up_under_the_mouse(cx: &mut TestAppContext) {
    let run = small(cx, "mine");
    let row = named(&run, cx, "미니맵");
    let lit = |cx: &mut TestAppContext| grounds(&run, cx, color::RAIL).contains(&row);
    assert!(!lit(cx));
    let window = run.window(cx);
    let mut mouse = VisualTestContext::from_window(window, cx);
    mouse.simulate_mouse_move(row.center(), None, Modifiers::default());
    assert!(lit(cx));
    // As far from the edge as there.
    let dots = named(&run, cx, "미니맵 메뉴");
    assert_eq!(dots.right(), row.right() - sizes::CONTENT_ROW_PAD_X);
    assert!(is_within(dots, row));
}
