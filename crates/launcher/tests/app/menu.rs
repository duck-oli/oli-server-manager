//! What the right button offers of a server, in the rail and on home.

use std::path::Path;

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
    const IDS: [&str; 6] = [
        "menu-main",
        "menu-settings",
        "menu-explorer",
        "menu-new-folder",
        "menu-leave-folder",
        "menu-delete",
    ];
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
        assert_eq!(
            names(&all),
            ["플레이", "설정", "탐색기로 열기", "새 폴더에 넣기", "삭제"]
        );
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
    let all = entries(&run, cx);
    assert_eq!(all.len(), 5);
    // It is off, and the other is on.
    let why = "서버 주인이 켜면 들어갈 수 있습니다";
    assert_eq!(all[0].1.as_deref(), Some(why));
    use_it(&run, cx, "menu-settings");
    assert_eq!(run.page(cx), Page::Server(id("oak")));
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
            assert_eq!(entries(&run, cx).len(), 5, "{server} by {key}");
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
    // Also where it stands there already, whatever has come to be offered meanwhile.
    run.wait(cx, 1000);
    run.click(cx, "모드 실험실, 켜짐");
    open_at(&run, cx, "server", "lab");
    run.change(cx, |shown| {
        let of = shown.of.get_mut(&id("lab")).unwrap();
        let Files::Known(known) = &mut of.files else {
            panic!("it is known what comes");
        };
        known.game_bytes = Some(9_000_000_000);
    });
    run.wait(cx, 1000);
    use_it(&run, cx, "menu-main");
    assert!(run.asked().is_empty());
    assert!(run.has_focus(cx, "받고 플레이"));
    // By the button it is agreed to.
    run.wait(cx, 1000);
    run.click(cx, "받고 플레이");
    assert_eq!(run.asked(), ["press lab 받고 플레이"]);
}

/// There is nothing to press on its page before that is known.
#[gpui_kit::test]
fn what_is_being_sized_is_dim_on_its_own_page(cx: &mut TestAppContext) {
    let run = small(cx, "home");
    run.change(cx, |shown| {
        let of = shown.of.get_mut(&id("lab")).unwrap();
        (of.fitted, of.files) = (false, Files::Unknown);
    });
    open_at(&run, cx, "server", "lab");
    assert_eq!(entries(&run, cx)[0].1, None);
    use_it(&run, cx, "menu-main");
    open_at(&run, cx, "server", "lab");
    let why = "파일 크기 확인 중".to_string();
    assert_eq!(entries(&run, cx)[0], ("받고 플레이".into(), Some(why)));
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
    let folder = Path::new("games").join("01010101-lab");
    let opens = format!("open folder lab {}", folder.display());
    assert_eq!(run.asked(), [opens]);
    assert_eq!(run.page(cx), Page::Home);
    run.change(cx, |shown| {
        shown.of.get_mut(&id("lab")).unwrap().there = Some(false)
    });
    open_at(&run, cx, "home-row", "lab");
    let why = "게임 폴더가 아직 없습니다".to_string();
    assert_eq!(entries(&run, cx)[2], ("탐색기로 열기".into(), Some(why)));
    use_it(&run, cx, "menu-explorer");
    assert!(run.asked().is_empty());
    run.press(cx, "escape");
    // The menu follows what is found on the disk while it is open.
    run.asked();
    open_at(&run, cx, "home-row", "lab");
    assert!(entries(&run, cx)[2].1.is_some());
    assert_eq!(looked_for(&run), ["look for lab"]);
    let is_there = |run: &Run, cx: &mut TestAppContext, there| {
        run.change(cx, move |shown| {
            shown.of.get_mut(&id("lab")).unwrap().there = there;
        });
        entries(run, cx)[2].1.is_none()
    };
    assert!(is_there(&run, cx, Some(true)));
    assert!(!is_there(&run, cx, Some(false)));
    // What was not looked for yet is looked for when it is opened.
    assert!(is_there(&run, cx, None));
    // It came back while the menu was open.
    assert!(!is_there(&run, cx, Some(false)));
    run.press(cx, "escape");
    open_at(&run, cx, "home-row", "lab");
    assert!(is_there(&run, cx, Some(true)));
    run.asked();
    use_it(&run, cx, "menu-explorer");
    let opens = format!("open folder lab {}", folder.display());
    assert_eq!(run.asked(), [opens]);
    open_at(&run, cx, "home-row", "lab");
    run.asked();
    // The one that was offered, not the one that is there once it is pressed.
    run.change(cx, |shown| {
        shown.of.get_mut(&id("lab")).unwrap().folder = "D:/games/new".into();
    });
    let why = entries(&run, cx)[2].1.clone();
    assert_eq!(why.as_deref(), Some("게임 폴더가 바뀌었습니다"));
    use_it(&run, cx, "menu-explorer");
    assert!(run.asked().is_empty());
}

#[gpui_kit::test]
fn the_settings_open_no_folder_either_that_is_not_there(cx: &mut TestAppContext) {
    let run = small(cx, "set");
    assert!(!run.disabled(cx, "게임 폴더 열기"));
    run.change(cx, |shown| {
        shown.of.get_mut(&id("lab")).unwrap().there = Some(false)
    });
    assert!(run.disabled(cx, "게임 폴더 열기"));
    let why = described(&run, cx, "게임 폴더 열기");
    assert_eq!(why.as_deref(), Some("게임 폴더가 아직 없습니다"));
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
        ("moves", Some("폴더를 바꾼 뒤 할 수 있습니다")),
    ] {
        let run = match variant {
            "moves" => {
                let run = small(cx, "ready");
                run.change(cx, |shown| shown.of.get_mut(&id("lab")).unwrap().moves = 1);
                run
            }
            _ => small(cx, variant),
        };
        open_at(&run, cx, "server", "lab");
        let all = entries(&run, cx);
        assert_eq!(
            all[4],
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
    // One that is gone has no page, no folder and no question.
    for entry in ["menu-main", "menu-settings", "menu-explorer", "menu-delete"] {
        let run = small(cx, "home");
        open_at(&run, cx, "home-row", "lab");
        run.change(cx, |shown| {
            shown.managers[0].servers.retain(|one| one.id != "lab")
        });
        use_it(&run, cx, entry);
        assert_eq!(run.page(cx), Page::Home, "{entry}");
        assert!(run.asked().is_empty(), "{entry}");
        assert!(!run.shows(cx, "삭제할까요?"), "{entry}");
    }
}

/// Two managers can have given the same name to a server.
#[gpui_kit::test]
fn a_menu_is_of_the_server_of_its_own_manager(cx: &mut TestAppContext) {
    let run = small(cx, "home");
    let other = Id {
        host: [2; 32],
        server: "lab".into(),
    };
    run.change(cx, |shown| {
        let mut manager = shown.managers[0].clone();
        manager.host = [2; 32];
        manager.servers.retain(|one| one.id == "lab");
        manager.servers[0].name = "다른 실험실".into();
        shown.managers.push(manager);
        let of = shown.of[&id("lab")].clone();
        shown.of.insert(other.clone(), of);
    });
    for place in PLACES {
        let of = SharedString::from(format!("{place}-{}-lab", "02".repeat(32)));
        run.step(cx, |window, cx| window.right_click(of.clone(), cx));
        assert!(run.shows(cx, "다른 실험실 메뉴"));
        use_it(&run, cx, "menu-delete");
        assert!(run.shows(cx, "'다른 실험실'을 삭제할까요?"), "{place}");
        run.press(cx, "escape");
        run.step(cx, |window, cx| window.right_click(of, cx));
        use_it(&run, cx, "menu-settings");
        assert_eq!(run.page(cx), Page::Server(other.clone()), "{place}");
        run.click_id(cx, "home");
    }
}

/// What had it is gone with the page or the line.
#[gpui_kit::test]
fn the_keyboard_goes_on_where_an_entry_leads(cx: &mut TestAppContext) {
    let opened = |cx: &mut TestAppContext, entry: &'static str| {
        let run = small(cx, "home");
        tab_until(&run, cx, "모드 실험실, Fabric 26.4.1, 켜짐, 3 / 20");
        run.press(cx, "shift-f10");
        while !run.step(cx, |window, _| window.find(entry).focused() == Some(true)) {
            run.press(cx, "down");
        }
        run.press(cx, "enter");
        run
    };
    let run = opened(cx, "menu-main");
    assert_eq!(run.asked(), ["press lab 플레이"]);
    assert!(run.step(cx, |window, cx| window.focused(cx).is_some()));
    assert!(run.has_focus(cx, "확인하는 중"));
    let run = opened(cx, "menu-settings");
    assert!(run.shows(cx, "게임 폴더 열기"));
    assert!(run.has_focus(cx, "설정"));
    for bin in [false, true] {
        let run = opened(cx, "menu-delete");
        if bin {
            tab_until(&run, cx, "게임 폴더도 휴지통으로 보내기");
            run.press(cx, "space");
        }
        run.wait(cx, 600);
        let answer = if bin {
            "삭제하고 휴지통으로 보내기"
        } else {
            "삭제"
        };
        tab_until(&run, cx, answer);
        run.press(cx, "enter");
        run.wait(cx, 600);
        assert_eq!(run.asked().len(), 1, "{bin}");
        assert!(run.has_focus(cx, "홈"), "{bin}");
    }
}

fn tab_until(run: &Run, cx: &mut TestAppContext, name: &str) {
    for _ in 0..90 {
        if run.has_focus(cx, name) {
            return;
        }
        run.press(cx, "tab");
    }
    panic!("Tab does not reach {name}");
}

/// Nothing is done to a server that is not seen.
#[gpui_kit::test]
fn a_menu_by_the_keyboard_brings_its_server_into_view(cx: &mut TestAppContext) {
    let far =
        gpui_kit::ScrollDelta::Pixels(gpui_kit::point(gpui_kit::px(0.), gpui_kit::px(-4000.)));
    for (place, list, name, key) in [
        ("server", "servers", "모드 실험실, 켜짐", "shift-f10"),
        (
            "home-row",
            "home-list",
            "모드 실험실, Fabric 26.4.1, 켜짐, 3 / 20",
            "menu",
        ),
        ("home-row", "home-list", "모드 실험실 메뉴", "enter"),
    ] {
        let run = small(cx, "40");
        let of = part(place, "lab");
        tab_until(&run, cx, name);
        run.step(cx, |window, cx| window.scroll(list, far, cx));
        let seen = |run: &Run, cx: &mut TestAppContext| {
            run.step(cx, |window, _| {
                let (list, at) = (window.find(list).bounds(), window.find(of.clone()).bounds());
                at.top() >= list.top() && at.bottom() <= list.bottom()
            })
        };
        assert!(!seen(&run, cx), "{place}: it was scrolled away");
        run.press(cx, key);
        assert_eq!(entries(&run, cx).len(), 5, "{place}");
        assert!(seen(&run, cx), "{place}");
        // It stands at its server, and not where that was.
        let (menu, at) = run.step(cx, |window, _| {
            let entry = window.find("menu-main").bounds();
            (entry, window.find(of.clone()).bounds())
        });
        let away = f32::from(menu.top() - at.top()).abs();
        assert!(away < 80., "{place}: {menu:?} {at:?}");
    }
}

/// A link from outside waits: that of a manager which is there would lead elsewhere, and
/// another would be asked about.
#[gpui_kit::test]
fn a_link_from_outside_leaves_an_open_menu_alone(cx: &mut TestAppContext) {
    for number in [1, 5] {
        let run = small(cx, "home");
        open_at(&run, cx, "home-row", "lab");
        let before = entries(&run, cx);
        run.asked();
        let mut answered = take(&run, cx, number);
        assert_eq!(answered.try_recv(), Ok(Said::Done), "{number}");
        run.wait(cx, 3000);
        assert_eq!(entries(&run, cx), before, "{number}");
        assert_eq!(run.page(cx), Page::Home, "{number}");
        assert!(run.added().is_empty() && !run.shows(cx, "초대 링크"));
        // The menu is used as if nothing had come.
        use_it(&run, cx, "menu-explorer");
        assert_eq!(run.asked().len(), 1, "{number}");
        run.wait(cx, 1000);
        match number {
            1 => assert_eq!(run.added(), [invite(1)]),
            _ => {
                assert!(run.shows(cx, "초대 링크"), "it did not come");
                run.press(cx, "enter");
                assert_eq!(run.added(), [invite(5)]);
            }
        }
    }
}

/// Nor does it cover the notice by which a deleted server is put back, or take its place.
#[gpui_kit::test]
fn a_link_from_outside_leaves_the_undo_of_a_deleted_server(cx: &mut TestAppContext) {
    for (number, undoes) in [(1, true), (5, true), (5, false)] {
        let run = small(cx, "home");
        open_at(&run, cx, "home-row", "lab");
        use_it(&run, cx, "menu-delete");
        run.wait(cx, 600);
        run.step(cx, |window, cx| window.click(("dialog-action", 0usize), cx));
        assert_eq!(run.asked(), ["take out lab alone"]);
        take(&run, cx, number);
        run.wait(cx, 3000);
        assert!(run.shows(cx, "모드 실험실을 삭제했습니다"), "{number}");
        assert!(run.added().is_empty() && !run.shows(cx, "초대 링크"));
        match undoes {
            true => {
                run.click(cx, "되돌리기");
                assert_eq!(run.asked(), ["put back lab"], "{number}");
                run.wait(cx, 1000);
            }
            false => run.wait(cx, 5000),
        }
        match number {
            1 => assert_eq!(run.added(), [invite(1)]),
            _ => assert!(run.shows(cx, "초대 링크"), "it did not come"),
        }
    }
}

/// The question comes with the folder that is there now, and the box as it was.
#[gpui_kit::test]
fn a_folder_that_is_another_by_then_is_asked_about_anew(cx: &mut TestAppContext) {
    let run = small(cx, "delete-bin");
    run.wait(cx, 600);
    run.click(cx, "삭제하고 휴지통으로 보내기");
    run.asked();
    let run = small(cx, "home");
    run.change(cx, |shown| {
        shown.of.get_mut(&id("lab")).unwrap().own.folder = Some("D:/games/new".into());
        shown.asks_anew = vec![(7, id("lab"))];
    });
    assert!(run.shows(cx, "'모드 실험실'을 삭제할까요?"));
    assert!(run.shows(cx, "D:/games/new"));
    assert!(run.shows(cx, "삭제하고 휴지통으로 보내기"));
    run.press(cx, "escape");
    assert!(run.asked().is_empty());
    // Once.
    run.change(cx, |shown| shown.offline = true);
    assert!(!run.shows(cx, "삭제할까요?"));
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
        assert_eq!(all.len(), 5, "{variant}");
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

/// For which folders was looked since something was asked last.
fn looked_for(run: &Run) -> Vec<String> {
    let mut asked = std::mem::take(&mut *run.desk.asked.lock().unwrap());
    asked.retain(|one| one.starts_with("look for "));
    asked
}

const BIN: &str = "삭제하고 휴지통으로 보내기";
const BOX: &str = "게임 폴더도 휴지통으로 보내기";

/// The disk is looked at when settings are shown and once the friend is back, and not
/// between.
#[gpui_kit::test]
fn a_folder_is_looked_for_when_it_is_shown_and_not_by_the_clock(cx: &mut TestAppContext) {
    let run = small(cx, "home");
    run.asked();
    run.click(cx, "모드 실험실, 켜짐");
    assert!(looked_for(&run).is_empty());
    run.click(cx, "설정");
    assert_eq!(looked_for(&run), ["look for lab"]);
    run.change(cx, |shown| shown.offline = true);
    cx.executor().advance_clock(Duration::from_secs(600));
    cx.run_until_parked();
    assert!(looked_for(&run).is_empty());
    let window = run.window(cx);
    VisualTestContext::from_window(window, cx).deactivate_window();
    run.activate(cx);
    assert_eq!(looked_for(&run), ["look for lab"]);
}

/// The path is there whole before a press counts, however long the question itself was.
#[gpui_kit::test]
fn a_press_before_the_folder_could_be_read_is_no_answer(cx: &mut TestAppContext) {
    let run = small(cx, "home");
    cx.update(|cx| cx.set_reduce_motion(false));
    open_at(&run, cx, "server", "lab");
    use_it(&run, cx, "menu-delete");
    run.wait(cx, 5000);
    let presses = |cx: &mut TestAppContext| {
        run.step(cx, |window, cx| window.click(("dialog-action", 0usize), cx));
        run.asked()
    };
    for again in [false, true] {
        run.click(cx, BOX);
        if again {
            // Off and on once more.
            run.click(cx, BOX);
            run.click(cx, BOX);
        }
        run.names(cx);
        for _ in 0..6 {
            // 200 ms until it is there, and 500 ms to read it.
            assert!(presses(cx).is_empty(), "{again}");
            run.wait(cx, 100);
        }
        assert!(run.shows(cx, BIN));
        run.click(cx, BOX);
        run.wait(cx, 400);
    }
    run.click(cx, BOX);
    run.wait(cx, 100);
    run.wait(cx, 800);
    assert_eq!(presses(cx), ["take out lab 01010101-lab"]);
}

/// Also where the question comes anew by itself, and while the one before is still going.
#[gpui_kit::test]
fn the_question_that_comes_anew_has_to_be_read_anew(cx: &mut TestAppContext) {
    let run = small(cx, "delete-bin");
    run.wait(cx, 600);
    run.step(cx, |window, cx| window.click(("dialog-action", 0usize), cx));
    assert_eq!(run.asked(), ["take out lab 01010101-lab"]);
    // The folder was another: the server is there still, and nothing went.
    let run = small(cx, "delete-bin");
    run.wait(cx, 5000);
    run.press(cx, "escape");
    run.change(cx, |shown| {
        shown.of.get_mut(&id("lab")).unwrap().own.folder = Some("D:/games/new".into());
        shown.asks_anew = vec![(3, id("lab"))];
    });
    let names = run.names(cx);
    let asked = names.iter().filter(|name| name.contains("삭제할까요?"));
    assert_eq!(asked.count(), 1, "{names:?}");
    assert!(run.shows(cx, "D:/games/new"));
    run.step(cx, |window, cx| window.click(("dialog-action", 0usize), cx));
    assert!(run.asked().is_empty(), "nobody has read that");
    run.wait(cx, 600);
    run.step(cx, |window, cx| window.click(("dialog-action", 0usize), cx));
    assert_eq!(run.asked(), ["take out lab new"]);
}

/// It neither closes nor covers the question that is open, and is asked only of what is
/// still so then.
#[gpui_kit::test]
fn a_question_that_comes_anew_waits_for_the_one_that_is_open(cx: &mut TestAppContext) {
    let (lab, oak) = ("'모드 실험실'을 삭제할까요?", "'참나무 마을'을 삭제할까요?");
    for then in ["free", "hidden", "busy"] {
        let run = small(cx, "home");
        open_at(&run, cx, "server", "oak");
        use_it(&run, cx, "menu-delete");
        run.click(cx, BOX);
        run.asked();
        run.change(cx, |shown| shown.asks_anew = vec![(4, id("lab"))]);
        assert!(run.shows(cx, oak) && !run.shows(cx, lab), "{then}");
        assert!(run.shows(cx, BIN), "{then}");
        run.change(cx, |shown| match then {
            "hidden" => shown.managers[0].servers.retain(|one| one.id != "lab"),
            "busy" => shown.of.get_mut(&id("lab")).unwrap().moves = 1,
            _ => {}
        });
        run.press(cx, "escape");
        run.wait(cx, 1000);
        assert!(!run.shows(cx, oak), "{then}");
        assert_eq!(run.shows(cx, lab), then == "free", "{then}");
        if then == "busy" {
            run.change(cx, |shown| {
                let of = shown.of.get_mut(&id("lab")).unwrap();
                (of.moves, of.own.folder) = (0, Some("D:/games/new".into()));
            });
            assert!(run.shows(cx, lab) && run.shows(cx, "D:/games/new"));
        }
        assert!(run.asked().is_empty(), "{then}");
    }
    // Two at once come one after the other.
    let run = small(cx, "home");
    run.change(cx, |shown| {
        shown.asks_anew = vec![(4, id("lab")), (5, id("oak"))]
    });
    assert!(run.shows(cx, lab) && !run.shows(cx, oak));
    run.press(cx, "escape");
    run.wait(cx, 1000);
    assert!(run.shows(cx, oak) && !run.shows(cx, lab));
}

/// Nothing is ticked that is not known, and what is known is looked at once the friend is
/// back, who ticks it themselves.
#[gpui_kit::test]
fn the_box_is_dim_until_the_disk_has_answered(cx: &mut TestAppContext) {
    let run = small(cx, "home");
    run.desk.disk.send_replace(false);
    open_at(&run, cx, "server", "lab");
    use_it(&run, cx, "menu-delete");
    assert!(run.disabled(cx, BOX));
    run.click(cx, BOX);
    assert!(!run.shows(cx, BIN));
    let there = |cx: &mut TestAppContext, there| {
        run.change(cx, move |shown| {
            shown.of.get_mut(&id("lab")).unwrap().there = Some(there);
        });
    };
    there(cx, false);
    run.desk.disk.send_replace(true);
    cx.run_until_parked();
    assert!(run.disabled(cx, BOX) && run.shows(cx, "게임 폴더가 아직 없습니다"));
    // It is put back in Explorer.
    there(cx, true);
    assert!(run.disabled(cx, BOX));
    let window = run.window(cx);
    VisualTestContext::from_window(window, cx).deactivate_window();
    run.activate(cx);
    assert!(!run.disabled(cx, BOX));
    assert!(!run.shows(cx, "게임 폴더가 아직 없습니다"));
    assert!(!run.shows(cx, BIN), "nobody has ticked it");
    run.click(cx, BOX);
    assert!(run.shows(cx, BIN));
}

#[gpui_kit::test]
fn without_a_folder_the_box_cannot_be_ticked(cx: &mut TestAppContext) {
    let run = small(cx, "home");
    run.change(cx, |shown| {
        shown.of.get_mut(&id("lab")).unwrap().there = Some(false)
    });
    open_at(&run, cx, "server", "lab");
    use_it(&run, cx, "menu-delete");
    assert!(run.disabled(cx, BOX));
    assert!(run.shows(cx, "게임 폴더가 아직 없습니다"));
    run.click(cx, BOX);
    assert!(!run.shows(cx, BIN));
    // The server alone can go.
    run.wait(cx, 600);
    run.step(cx, |window, cx| window.click(("dialog-action", 0usize), cx));
    assert_eq!(run.asked(), ["take out lab alone"]);
    // Gone between the question and the box.
    let run = small(cx, "delete");
    assert!(!run.disabled(cx, BOX));
    run.change(cx, |shown| {
        shown.of.get_mut(&id("lab")).unwrap().there = Some(false)
    });
    run.click(cx, BOX);
    assert!(run.disabled(cx, BOX) && !run.shows(cx, BIN));
}

/// Nobody knows what would go, so it is said why it stays.
#[gpui_kit::test]
fn a_folder_that_cannot_be_read_is_not_offered_to_the_bin(cx: &mut TestAppContext) {
    let run = small(cx, "home");
    *run.desk.unread.lock().unwrap() = true;
    open_at(&run, cx, "server", "lab");
    use_it(&run, cx, "menu-delete");
    assert!(run.disabled(cx, BOX));
    assert!(run.shows(cx, "게임 폴더를 확인할 수 없습니다"));
    assert!(!run.shows(cx, "게임 폴더가 아직 없습니다"));
    run.click(cx, BOX);
    assert!(!run.shows(cx, BIN));
    // The server alone can go.
    run.wait(cx, 600);
    run.step(cx, |window, cx| window.click(("dialog-action", 0usize), cx));
    assert_eq!(run.asked(), ["take out lab alone"]);
}

/// The owner hides it: nothing is left to be answered, and no path of another.
#[gpui_kit::test]
fn the_question_goes_with_its_server(cx: &mut TestAppContext) {
    for variant in ["delete", "delete-bin"] {
        let run = small(cx, variant);
        run.change(cx, |shown| {
            shown.of.get_mut(&id("lab")).unwrap().own.folder = Some("D:/games/own".into());
        });
        run.wait(cx, 600);
        run.change(cx, |shown| {
            let other = shown.managers[0].servers.iter().find(|one| one.id == "oak");
            shown.managers[0].servers = vec![other.unwrap().clone()];
            shown.of.remove(&id("lab"));
        });
        assert!(!run.shows(cx, "삭제할까요?"), "{variant}");
        assert!(run.asked().is_empty(), "{variant}");
        // And none comes for one that is not there.
        run.change(cx, |shown| shown.asks_anew = vec![(9, id("lab"))]);
        assert!(!run.shows(cx, "삭제할까요?"), "{variant}");
    }
}

/// Another list of files is another thing to agree to.
#[gpui_kit::test]
fn a_changed_list_is_not_agreed_to_from_a_menu_that_was_open(cx: &mut TestAppContext) {
    let run = small(cx, "first");
    run.wait(cx, 1000);
    open_at(&run, cx, "server", "lab");
    run.change(cx, |shown| {
        let before = shown.consent(&id("lab"));
        let of = shown.of.get_mut(&id("lab")).unwrap();
        let pack = Arc::make_mut(of.pack.as_mut().unwrap());
        pack.files.pop().unwrap();
        pack.list += 1;
        assert_ne!(shown.consent(&id("lab")), before);
    });
    run.wait(cx, 1000);
    use_it(&run, cx, "menu-main");
    assert!(run.asked().is_empty());
}
