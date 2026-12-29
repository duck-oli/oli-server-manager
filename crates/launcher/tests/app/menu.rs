//! What the right button offers of a server, in the rail and on home.

use gpui_kit::SharedString;
use mcsm_launcher::app::Tab;

use super::looks::small;
use super::*;

/// The id of a part of the window that is of this server.
fn part(what: &str, server: &str) -> SharedString {
    let host = "01".repeat(32);
    format!("{what}-{host}-{server}").into()
}

/// Where a server has its menu: its tile in the rail, and its line on home.
const PLACES: [&str; 2] = ["server", "home-row"];

fn open_at(run: &Run, cx: &mut TestAppContext, place: &str, server: &str) {
    let of = part(place, server);
    run.step(cx, |window, cx| window.right_click(of, cx));
}

/// The entries of the menu that is open, with why one cannot be used now.
fn entries(run: &Run, cx: &mut TestAppContext) -> Vec<(String, Option<String>)> {
    const IDS: [&str; 4] = ["menu-main", "menu-settings", "menu-explorer", "menu-delete"];
    let all = IDS.into_iter().filter_map(|id| {
        let (name, off) = run.step(cx, |window, _| {
            let found = window.try_find(id)?;
            let name = found.label().unwrap_or_default().to_string();
            Some((name, found.disabled() == Some(true)))
        })?;
        let why = described(run, cx, &name);
        assert_eq!(off, why.is_some(), "{name}: {why:?}");
        Some((name, why))
    });
    all.collect()
}

fn described(run: &Run, cx: &mut TestAppContext, name: &str) -> Option<String> {
    fn find(value: &serde_json::Value, name: &str) -> Option<String> {
        use serde_json::Value;
        match value {
            Value::Object(map) => {
                let aria = map.get("aria");
                let own = aria.filter(|aria| aria.get("label") == Some(&Value::from(name)));
                let own = own.and_then(|aria| aria.get("description")?.as_str());
                let own = own.map(str::to_string);
                own.or_else(|| map.values().find_map(|value| find(value, name)))
            }
            Value::Array(list) => list.iter().find_map(|value| find(value, name)),
            _ => None,
        }
    }
    run.names(cx);
    run.step(cx, |window, _| {
        let tree = serde_json::from_str(&window.debug_a11y_tree_json().unwrap()).unwrap();
        find(&tree, name)
    })
}

fn names(entries: &[(String, Option<String>)]) -> Vec<&str> {
    entries.iter().map(|(name, _)| name.as_str()).collect()
}

fn use_it(run: &Run, cx: &mut TestAppContext, id: &'static str) {
    run.click_id(cx, id);
}

#[gpui_kit::test]
fn a_server_has_the_same_menu_in_the_rail_and_on_home(cx: &mut TestAppContext) {
    for place in PLACES {
        let run = small(cx, "home");
        open_at(&run, cx, place, "lab");
        let all = entries(&run, cx);
        assert_eq!(names(&all), ["플레이", "설정", "탐색기로 열기", "삭제"]);
        assert!(all.iter().all(|(_, why)| why.is_none()), "{all:?}");
        assert!(run.shows(cx, "모드 실험실 메뉴"));
        run.press(cx, "escape");
        assert!(entries(&run, cx).is_empty(), "{place}");
        assert!(run.asked().is_empty());
        assert_eq!(run.page(cx), Page::Home);
    }
}

#[gpui_kit::test]
fn the_dots_of_a_line_open_the_same_menu(cx: &mut TestAppContext) {
    let run = small(cx, "home");
    run.click(cx, "참나무 마을 메뉴");
    assert_eq!(entries(&run, cx).len(), 4);
}

#[gpui_kit::test]
fn the_keyboard_opens_the_menu_of_a_server(cx: &mut TestAppContext) {
    for key in ["menu", "shift-f10"] {
        let run = small(cx, "home");
        for (name, server) in [
            ("모드 실험실, 켜짐", "server"),
            ("모드 실험실, Fabric 26.4.1, 켜짐, 3 / 20", "a line of home"),
        ] {
            for _ in 0..30 {
                run.press(cx, "tab");
                if run.has_focus(cx, name) {
                    break;
                }
            }
            assert!(run.has_focus(cx, name), "{server}");
            run.press(cx, key);
            assert_eq!(entries(&run, cx).len(), 4, "{server} by {key}");
            run.press(cx, "escape");
            assert!(run.has_focus(cx, name), "{server} by {key}");
        }
    }
}

/// It is what the big button of the server says and does, with what stands in its way.
#[gpui_kit::test]
fn the_first_entry_is_the_big_button_of_the_server(cx: &mut TestAppContext) {
    for (variant, word, why) in [
        ("ready", "플레이", None),
        ("login", "로그인", None),
        ("first", "받고 플레이", None),
        ("off", "플레이", Some("서버 주인이 켜면 들어갈 수 있습니다")),
        (
            "check",
            "확인하는 중",
            Some("바뀐 파일이 있는지 확인하는 중"),
        ),
        ("down", "받는 중", Some("받는 중")),
        ("play", "게임 중", Some("게임 중")),
        (
            "away",
            "플레이",
            Some("서버 주인의 PC에 연결할 수 없습니다"),
        ),
        (
            "elsewhere-play",
            "게임 중",
            Some("'참나무 마을'에서 게임 중"),
        ),
    ] {
        let run = small(cx, variant);
        open_at(&run, cx, "server", "lab");
        let all = entries(&run, cx);
        assert_eq!(all[0], (word.into(), why.map(str::to_string)), "{variant}");
    }
}

#[gpui_kit::test]
fn playing_from_the_menu_is_the_press_of_the_big_button(cx: &mut TestAppContext) {
    for place in PLACES {
        let run = small(cx, "home");
        open_at(&run, cx, place, "lab");
        use_it(&run, cx, "menu-main");
        assert_eq!(run.asked(), ["press lab 플레이"], "{place}");
        assert_eq!(run.page(cx), Page::Server(id("lab")));
    }
    let run = small(cx, "login");
    run.click_id(cx, "home");
    open_at(&run, cx, "server", "oak");
    use_it(&run, cx, "menu-main");
    assert_eq!(run.asked(), ["press oak 로그인"]);
}

/// How much comes and from whom stands on the page of the server: nobody has agreed to it
/// before that was to be read.
#[gpui_kit::test]
fn what_is_fetched_is_agreed_to_on_the_page_of_the_server(cx: &mut TestAppContext) {
    let run = small(cx, "first");
    run.click_id(cx, "home");
    open_at(&run, cx, "server", "lab");
    use_it(&run, cx, "menu-main");
    assert!(run.asked().is_empty());
    assert_eq!(run.page(cx), Page::Server(id("lab")));
    assert!(run.shows(cx, "처음 받는 서버입니다"));
    assert!(run.has_focus(cx, "받고 플레이"));
    // Once it stands there it is the same as the button.
    run.wait(cx, 1000);
    open_at(&run, cx, "server", "lab");
    use_it(&run, cx, "menu-main");
    assert_eq!(run.asked(), ["press lab 받고 플레이"]);
}

/// A server that nobody has looked at yet: its page asks how much comes.
#[gpui_kit::test]
fn one_that_was_never_looked_at_is_opened_to_be_sized(cx: &mut TestAppContext) {
    let run = small(cx, "home");
    run.change(cx, |shown| {
        let of = shown.of.get_mut(&id("lab")).unwrap();
        (of.fitted, of.files) = (false, Files::Unknown);
    });
    open_at(&run, cx, "server", "lab");
    assert_eq!(entries(&run, cx)[0], ("받고 플레이".into(), None));
    use_it(&run, cx, "menu-main");
    assert_eq!(run.page(cx), Page::Server(id("lab")));
    assert!(run.asked().is_empty());
}

#[gpui_kit::test]
fn the_settings_of_a_server_are_opened_from_its_menu(cx: &mut TestAppContext) {
    for place in PLACES {
        let run = small(cx, "home");
        open_at(&run, cx, place, "oak");
        use_it(&run, cx, "menu-settings");
        assert_eq!(run.page(cx), Page::Server(id("oak")));
        assert!(run.shows(cx, "게임 폴더 열기"), "{place}");
        assert!(run.asked().is_empty());
    }
    // Also from its own page, where something is being looked for.
    let run = small(cx, "find");
    open_at(&run, cx, "server", "lab");
    use_it(&run, cx, "menu-settings");
    assert!(run.shows(cx, "게임 폴더 열기"));
    // The tab is that of the server from here on.
    run.click(cx, "참나무 마을, 꺼짐");
    run.click(cx, "모드 실험실, 켜짐");
    assert!(run.shows(cx, "게임 폴더 열기"), "{:?}", Tab::Settings);
}

#[gpui_kit::test]
fn the_folder_of_a_game_is_opened_where_there_is_one(cx: &mut TestAppContext) {
    let run = small(cx, "home");
    open_at(&run, cx, "home-row", "lab");
    use_it(&run, cx, "menu-explorer");
    assert_eq!(run.asked(), ["open folder lab"]);
    assert_eq!(run.page(cx), Page::Home);
    run.change(cx, |shown| {
        shown.of.get_mut(&id("lab")).unwrap().fitted = false
    });
    open_at(&run, cx, "home-row", "lab");
    let why = "게임 폴더가 아직 없습니다".to_string();
    assert_eq!(entries(&run, cx)[2], ("탐색기로 열기".into(), Some(why)));
    use_it(&run, cx, "menu-explorer");
    assert!(run.asked().is_empty());
    run.press(cx, "escape");
    // One the friend chose is there, whatever was fetched.
    run.change(cx, |shown| {
        shown.of.get_mut(&id("lab")).unwrap().own.folder = Some("D:/games/lab".into());
    });
    open_at(&run, cx, "home-row", "lab");
    assert_eq!(entries(&run, cx)[2].1, None);
}

#[gpui_kit::test]
fn a_server_is_deleted_from_its_menu_by_the_question_of_the_settings(cx: &mut TestAppContext) {
    for place in PLACES {
        let run = small(cx, "home");
        open_at(&run, cx, place, "lab");
        use_it(&run, cx, "menu-delete");
        assert!(run.shows(cx, "'모드 실험실'을 삭제할까요?"));
        assert!(run.shows(cx, "내 런처에서만 사라집니다. 서버는 그대로입니다."));
        run.press(cx, "escape");
        assert!(!run.shows(cx, "삭제할까요?"));
        assert!(run.asked().is_empty(), "{place}");
        open_at(&run, cx, place, "lab");
        use_it(&run, cx, "menu-delete");
        run.wait(cx, 600);
        run.step(cx, |window, cx| window.click(("dialog-action", 0usize), cx));
        assert_eq!(run.asked(), ["take out lab alone"], "{place}");
        assert!(run.shows(cx, "모드 실험실을 삭제했습니다"));
        run.click(cx, "되돌리기");
        assert_eq!(run.asked(), ["put back lab"]);
        assert!(run.shows(cx, "모드 실험실, 켜짐"));
    }
}

#[gpui_kit::test]
fn deleting_is_dim_while_something_goes_on_and_not_while_the_owner_is_away(
    cx: &mut TestAppContext,
) {
    for (variant, why) in [
        ("play", Some("게임이 끝난 뒤 할 수 있습니다")),
        ("down", Some("받은 뒤 할 수 있습니다")),
        ("away", None),
        ("offline", None),
        ("link", None),
    ] {
        let run = small(cx, variant);
        open_at(&run, cx, "server", "lab");
        let all = entries(&run, cx);
        assert_eq!(
            all[3],
            ("삭제".into(), why.map(str::to_string)),
            "{variant}"
        );
        use_it(&run, cx, "menu-delete");
        assert_eq!(run.shows(cx, "삭제할까요?"), why.is_none(), "{variant}");
    }
}

/// The server can be another by the time an entry is pressed.
#[gpui_kit::test]
fn an_entry_that_fits_no_more_does_nothing(cx: &mut TestAppContext) {
    let run = small(cx, "home");
    let playing = Demo::new("play").shown().borrow().playing.clone();
    for entry in ["menu-main", "menu-delete"] {
        open_at(&run, cx, "home-row", "lab");
        // Before a frame has shown it.
        let window = run.window(cx);
        let now = playing.clone();
        run.desk.demo.change(move |shown| shown.playing = now);
        cx.update_window(window, |_, window, cx| window.click(entry, cx))
            .unwrap();
        cx.run_until_parked();
        assert!(!run.shows(cx, "삭제할까요?"), "{entry}");
        assert!(run.asked().is_empty(), "{entry}");
        run.press(cx, "escape");
        run.change(cx, |shown| shown.playing = None);
    }
    // One that is gone has no menu and no page.
    open_at(&run, cx, "home-row", "lab");
    run.change(cx, |shown| {
        shown.managers[0].servers.retain(|one| one.id != "lab")
    });
    for entry in ["menu-settings", "menu-explorer"] {
        if run.step(cx, |window, _| window.try_find(entry).is_some()) {
            use_it(&run, cx, entry);
        }
        assert_eq!(run.page(cx), Page::Home);
        assert!(run.asked().is_empty());
    }
}

#[gpui_kit::test]
fn the_right_button_beside_the_tiles_does_nothing(cx: &mut TestAppContext) {
    let run = small(cx, "home");
    let below = run.step(cx, |window, _| {
        let last = window.find(part("server", "oak")).bounds();
        gpui_kit::point(last.center().x, last.bottom() + gpui_kit::px(150.))
    });
    let window = run.window(cx);
    let mut mouse = VisualTestContext::from_window(window, cx);
    let none = gpui_kit::Modifiers::default();
    mouse.simulate_mouse_down(below, gpui_kit::MouseButton::Right, none);
    mouse.simulate_mouse_up(below, gpui_kit::MouseButton::Right, none);
    assert!(entries(&run, cx).is_empty());
}

/// The states the pictures are taken of.
#[gpui_kit::test]
fn the_menu_and_the_question_can_be_shown_by_a_demo(cx: &mut TestAppContext) {
    let dim = |entries: &[(String, Option<String>)]| {
        let dim = entries.iter().filter(|(_, why)| why.is_some());
        dim.map(|(name, _)| name.clone()).collect::<Vec<_>>()
    };
    for (variant, off) in [
        ("menu", vec![]),
        ("menu-home", vec![]),
        ("menu-play", vec!["게임 중", "삭제"]),
        ("menu-new", vec!["탐색기로 열기"]),
    ] {
        let run = small(cx, variant);
        let all = entries(&run, cx);
        assert_eq!(all.len(), 4, "{variant}");
        assert_eq!(dim(&all), off, "{variant}");
        run.press(cx, "escape");
        assert!(entries(&run, cx).is_empty(), "{variant}: opens once");
    }
    for (variant, answer) in [
        ("delete", "삭제"),
        ("delete-bin", "삭제하고 휴지통으로 보내기"),
    ] {
        let run = small(cx, variant);
        assert!(run.shows(cx, "'모드 실험실'을 삭제할까요?"), "{variant}");
        let word = run.step(cx, |window, _| {
            let action = window.find(("dialog-action", 0usize));
            action.label().map(str::to_string)
        });
        assert_eq!(word.as_deref(), Some(answer), "{variant}");
        run.press(cx, "escape");
        assert!(!run.shows(cx, "삭제할까요?"), "{variant}: asks once");
    }
}
