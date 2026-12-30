//! Where things stand, how they look, and where the keyboard goes.

use gpui_kit::{
    Background, Bounds, Hsla, KeyDownEvent, Keystroke, Pixels, Rgba, ScrollDelta, ScrollEvent,
    point, px,
};
use mcsm_launcher::app::Tab;
use mcsm_ui::tokens::{color, size as sizes};

use super::*;

const WIDE: f32 = 940.;
const HIGH: f32 = 600.;

/// Opens the launcher as `variant` in its smallest window.
pub fn small(cx: &mut TestAppContext, variant: &str) -> Run {
    let run = launch(cx, variant);
    run.resize(cx, WIDE, HIGH);
    run
}

pub fn of_id(run: &Run, cx: &mut TestAppContext, id: &'static str) -> Bounds<Pixels> {
    run.step(cx, |window, _| window.find(id).bounds())
}

/// The first that has this name.
pub fn named(run: &Run, cx: &mut TestAppContext, name: &str) -> Bounds<Pixels> {
    run.step(cx, |window, _| {
        let all = window.find_all_by_label(name);
        all.first().expect(name).bounds()
    })
}

fn tab_to(run: &Run, cx: &mut TestAppContext, name: &str) {
    for _ in 0..90 {
        run.press(cx, "tab");
        if focused(run, cx, name) {
            return;
        }
    }
    panic!("Tab does not reach {name}");
}

fn focused(run: &Run, cx: &mut TestAppContext, name: &str) -> bool {
    run.step(cx, |window, _| {
        let all = window.find_all_by_label(name);
        all.iter().any(|one| one.focused() == Some(true))
    })
}

/// Where a line of this colour is drawn around something.
fn framed(run: &Run, cx: &mut TestAppContext, ink: Rgba) -> Vec<Bounds<Pixels>> {
    run.step(cx, |window, _| {
        let scale = window.scale_factor();
        let quads = window.painted_quads().into_iter();
        quads
            .filter(|quad| quad.border_color == Hsla::from(ink) && quad.border_widths.top.0 > 0.)
            .map(|quad| quad.bounds.map(|part| px(part.0 / scale)))
            .collect()
    })
}

/// Where something of this ground is drawn.
pub fn grounds(run: &Run, cx: &mut TestAppContext, ground: Rgba) -> Vec<Bounds<Pixels>> {
    run.step(cx, |window, _| {
        let scale = window.scale_factor();
        let quads = window.painted_quads().into_iter();
        let mut all: Vec<Bounds<Pixels>> = quads
            .filter(|quad| quad.background == Background::from(ground))
            .map(|quad| quad.bounds.map(|part| px(part.0 / scale)))
            .collect();
        all.dedup();
        all
    })
}

/// Where the bar of a list has its place, from the right edge of the page.
fn bar() -> Pixels {
    px(WIDE) - sizes::PAGE_PAD_X - sizes::BAR_ROOM
}

pub fn is_within(inner: Bounds<Pixels>, outer: Bounds<Pixels>) -> bool {
    inner.left() >= outer.left()
        && inner.right() <= outer.right()
        && inner.top() >= outer.top()
        && inner.bottom() <= outer.bottom()
}

/// The repeat of a key that is held.
fn hold(run: &Run, cx: &mut TestAppContext, key: &'static str) {
    let event = KeyDownEvent {
        keystroke: Keystroke::parse(key).unwrap(),
        is_held: true,
        prefer_character_input: false,
    };
    run.step(cx, |window, cx| {
        window.dispatch_event(event.to_platform_input(), cx);
    });
}

/// Turns the wheel over `part`: up by so much.
fn scroll(run: &Run, cx: &mut TestAppContext, part: &'static str, by: f32) {
    let position = of_id(run, cx, part).center();
    let event = ScrollEvent {
        position,
        delta: ScrollDelta::Pixels(point(px(0.), px(by))),
        ..ScrollEvent::default()
    };
    run.step(cx, |window, cx| {
        window.dispatch_event(event.to_platform_input(), cx);
    });
}

// The list of a server

#[gpui_kit::test]
fn ones_own_stands_above_what_the_server_has(cx: &mut TestAppContext) {
    let run = launch(cx, "mine");
    run.resize(cx, 1100., 1400.);
    let own = named(&run, cx, "내가 넣은 것").top();
    let servers = named(&run, cx, "서버").top();
    let (mine, of_it) = (
        named(&run, cx, "미니맵").top(),
        named(&run, cx, "Mod Menu").top(),
    );
    assert!(own < mine && mine < servers && servers < of_it);
    let run = launch(cx, "ready");
    assert!(run.shows(cx, "겨울도우미"));
    assert!(!run.shows(cx, "내가 넣은 것"));
}

/// What comes in above does not push away what is read, nor the line of the keyboard.
#[gpui_kit::test]
fn the_list_stays_where_it_is_when_something_comes_in_above(cx: &mut TestAppContext) {
    let run = small(cx, "mine-many");
    tab_to(&run, cx, "모드 목록");
    run.press(cx, "end");
    let before = named(&run, cx, "Mod 300").top();
    drop_on(&run, cx, "contents-area", &["new.jar"]);
    run.wait(cx, 6000);
    run.step(cx, |_, _| ());
    assert_eq!(named(&run, cx, "Mod 300").top(), before);
    run.asked();
    run.press(cx, "space");
    assert_eq!(run.asked(), ["turn lab Mod 300.jar false"]);

    // And when it is taken back.
    let run = small(cx, "mine-many");
    drop_on(&run, cx, "contents-area", &["new.jar"]);
    tab_to(&run, cx, "모드 목록");
    run.press(cx, "end");
    for _ in 0..20 {
        run.press(cx, "up");
    }
    let before = named(&run, cx, "Mod 280").top();
    run.click(cx, "되돌리기");
    run.wait(cx, 1000);
    run.step(cx, |_, _| ());
    assert!(!run.names(cx).iter().any(|name| name == "new"));
    assert_eq!(named(&run, cx, "Mod 280").top(), before);
}

/// Presses `name` with the keyboard, which goes there from the list.
fn use_with_the_keyboard(run: &Run, cx: &mut TestAppContext, name: &str) {
    tab_to(run, cx, name);
    run.press(cx, "enter");
}

/// What is taken out by its menu does not take the keyboard with it.
#[gpui_kit::test]
fn the_keyboard_stays_in_the_list_when_its_line_goes(cx: &mut TestAppContext) {
    let run = small(cx, "mine-many");
    tab_to(&run, cx, "모드 목록");
    run.press(cx, "down");
    use_with_the_keyboard(&run, cx, "내 모드 2 메뉴");
    run.press(cx, "end");
    run.press(cx, "enter");
    assert_eq!(run.asked(), ["take out mine 내 모드 2.jar"]);
    assert!(!run.shows(cx, "내 모드 2 메뉴"));
    assert!(focused(&run, cx, "모드 목록"));
    // It is seen where the keyboard is, though it stands at no line.
    let area = of_id(&run, cx, "contents-area");
    let lines = framed(&run, cx, color::BAR);
    assert!(
        lines.iter().any(|line| line.contains(&area.origin)),
        "{lines:?}"
    );
    // No other file is turned by it, and the arrows go on from there.
    run.press(cx, "space");
    assert_eq!(run.asked(), Vec::<String>::new());
    run.press(cx, "down");
    run.press(cx, "space");
    let asked = run.asked();
    assert!(
        asked.len() == 1 && asked[0].starts_with("turn mine"),
        "{asked:?}"
    );
}

/// With the last line it goes to what adds one.
#[gpui_kit::test]
fn the_keyboard_goes_on_when_nothing_is_left_of_a_list(cx: &mut TestAppContext) {
    let run = small(cx, "mine-only");
    let empty = |shown: &mut Shown| {
        let of = shown.of.get_mut(&id("lab")).unwrap();
        Arc::make_mut(&mut of.mine).files.clear();
    };
    tab_to(&run, cx, "모드 목록");
    run.change(cx, empty);
    assert!(run.shows(cx, "모드가 없습니다"));
    assert!(focused(&run, cx, "모드 찾기"));
    // And from the switch of all that is one's own, where the server has some.
    let run = small(cx, "mine");
    tab_to(&run, cx, "내가 넣은 것 모두 켜기");
    run.change(cx, empty);
    assert!(focused(&run, cx, "모드 목록"));
}

#[gpui_kit::test]
fn a_button_of_a_line_keeps_the_keyboard_where_the_line_goes(cx: &mut TestAppContext) {
    let run = small(cx, "mine-many");
    tab_to(&run, cx, "모드 목록");
    run.press(cx, "down");
    let button = "내 모드 2 메뉴";
    tab_to(&run, cx, button);
    drop_on(&run, cx, "contents-area", &["가.jar"]);
    assert!(focused(&run, cx, button));
}

/// The line of the keyboard is not left under what opens below the list.
#[gpui_kit::test]
fn a_notice_does_not_cover_the_line_of_the_keyboard(cx: &mut TestAppContext) {
    let run = small(cx, "mine-many");
    tab_to(&run, cx, "모드 목록");
    run.press(cx, "end");
    run.desk.demo.tell("알림", false, None);
    cx.run_until_parked();
    run.wait(cx, 300);
    run.step(cx, |_, _| ());
    let area = of_id(&run, cx, "contents-area");
    assert!(is_within(named(&run, cx, "Mod 300"), area));
    // Who looks elsewhere with the wheel is left there.
    let run = small(cx, "mine-many");
    tab_to(&run, cx, "모드 목록");
    run.press(cx, "end");
    scroll(&run, cx, "contents-list", 2000.);
    let before = named(&run, cx, "Mod 300").top();
    run.desk.demo.tell("알림", false, None);
    cx.run_until_parked();
    run.wait(cx, 300);
    assert_eq!(named(&run, cx, "Mod 300").top(), before);
}

/// Whether the middle of this is inside the list.
fn is_seen(run: &Run, cx: &mut TestAppContext, name: &str) -> bool {
    let (of, area) = (named(run, cx, name), of_id(run, cx, "contents-area"));
    of.center().y > area.top() && of.center().y < area.bottom()
}

/// Nothing of one's own, every line of the server a choice, and the keyboard at the lowest
/// line that is seen whole with the list still at its top. Gives its name.
fn at_the_lowest_line(run: &Run, cx: &mut TestAppContext) -> String {
    run.change(cx, |shown| {
        let of = shown.of.get_mut(&id("lab")).unwrap();
        Arc::make_mut(&mut of.mine).files.clear();
        let pack = Arc::make_mut(of.pack.as_mut().unwrap());
        pack.files.iter_mut().for_each(|file| file.must = false);
    });
    tab_to(run, cx, "모드 목록");
    let lowest = (1..20)
        .rev()
        .find(|at| {
            let name = format!("Mod {at}");
            let area = of_id(run, cx, "contents-area");
            run.shows(cx, &name) && named(run, cx, &name).bottom() <= area.bottom()
        })
        .unwrap();
    for _ in 1..lowest {
        run.press(cx, "down");
    }
    format!("Mod {lowest}")
}

/// What comes in above, and the notice of it that makes the list lower, do not take the
/// chosen line out of sight. One the friend had scrolled away stays away.
#[gpui_kit::test]
fn the_chosen_line_stays_in_sight_when_a_line_comes_in_above(cx: &mut TestAppContext) {
    let run = small(cx, "mine-many");
    let name = at_the_lowest_line(&run, cx);
    drop_on(&run, cx, "contents-area", &["new.jar"]);
    run.wait(cx, 300);
    run.step(cx, |_, _| ());
    let area = of_id(&run, cx, "contents-area");
    let line = named(&run, cx, &name);
    assert!(is_within(line, area), "{line:?} {area:?}");
    run.asked();
    run.press(cx, "space");
    let turned = format!("turn lab {name}.jar false");
    assert_eq!(run.asked(), [turned]);

    let run = small(cx, "mine-many");
    let name = at_the_lowest_line(&run, cx);
    scroll(&run, cx, "contents-list", -5000.);
    drop_on(&run, cx, "contents-area", &["new.jar"]);
    run.wait(cx, 300);
    run.step(cx, |_, _| ());
    assert!(!is_seen(&run, cx, &name));
}

#[gpui_kit::test]
fn space_turns_nothing_that_is_not_seen(cx: &mut TestAppContext) {
    let run = small(cx, "mine-many");
    let name = at_the_lowest_line(&run, cx);
    let turned = format!("turn lab {name}.jar false");
    scroll(&run, cx, "contents-list", -5000.);
    assert!(!is_seen(&run, cx, &name));
    run.asked();

    run.press(cx, "space");

    assert_eq!(run.asked(), Vec::<String>::new());
    assert!(is_seen(&run, cx, &name), "it is shown instead");
    run.press(cx, "space");
    assert_eq!(run.asked(), [turned]);

    // Nor by its switch, once the wheel took it away.
    let switch = format!("{name} 켜기");
    tab_to(&run, cx, &switch);
    scroll(&run, cx, "contents-list", -5000.);
    assert!(!is_seen(&run, cx, &name));
    run.asked();
    run.press(cx, "space");
    assert_eq!(run.asked(), Vec::<String>::new());
    assert!(is_seen(&run, cx, &name));
    assert!(focused(&run, cx, &switch));
    run.press(cx, "space");
    assert_eq!(run.asked().len(), 1);

    // Nor all of one's own at once.
    let all = "내가 넣은 것 모두 켜기";
    let run = small(cx, "mine-many");
    tab_to(&run, cx, all);
    scroll(&run, cx, "contents-list", -5000.);
    assert!(!is_seen(&run, cx, all));
    run.press(cx, "space");
    assert_eq!(run.asked(), Vec::<String>::new());
    assert!(is_seen(&run, cx, all));
    run.press(cx, "space");
    assert_eq!(run.asked().len(), 1);
}

#[gpui_kit::test]
fn the_keyboard_does_not_stay_at_a_switch_that_is_gone(cx: &mut TestAppContext) {
    let run = small(cx, "ready");
    tab_to(&run, cx, "모드 목록");
    run.press(cx, "end");
    tab_to(&run, cx, "Mod Menu 켜기");
    // The owner makes it one that the game may not be without.
    run.change(cx, |shown| {
        let of = shown.of.get_mut(&id("lab")).unwrap();
        let pack = Arc::make_mut(of.pack.as_mut().unwrap());
        let mut files = pack.files.iter_mut();
        files.find(|file| file.title == "Mod Menu").unwrap().must = true;
    });
    assert!(!run.shows(cx, "Mod Menu 켜기"));
    assert!(focused(&run, cx, "모드 목록"));
    // At the line it was at, from which the arrows go on.
    let chosen = |run: &Run, cx: &mut TestAppContext| {
        run.step(cx, |window, _| {
            let all = window.find_all_by_label("Mod Menu");
            all.iter().any(|one| one.selected() == Some(true))
        })
    };
    assert!(chosen(&run, cx));
    run.press(cx, "space");
    assert_eq!(run.asked(), Vec::<String>::new());
    run.press(cx, "up");
    assert!(!chosen(&run, cx));
}

/// What is opened of a line is about what is seen.
#[gpui_kit::test]
fn a_menu_of_a_line_is_opened_only_where_the_line_is_seen(cx: &mut TestAppContext) {
    let (name, menu) = ("내 모드 1", "내 모드 1 메뉴");
    for key in ["shift-f10", "enter"] {
        let run = small(cx, "mine-many");
        tab_to(&run, cx, "모드 목록");
        if key == "enter" {
            tab_to(&run, cx, menu);
        }
        scroll(&run, cx, "contents-list", -5000.);
        assert!(!is_seen(&run, cx, name), "{key}");

        run.press(cx, key);

        assert!(!run.shows(cx, "빼기"), "{key}");
        assert!(is_seen(&run, cx, name), "{key}");
        run.press(cx, key);
        assert!(run.shows(cx, "빼기"), "{key}");
    }
}

/// A list that is come back to after the window grew is drawn all the way down.
#[gpui_kit::test]
fn a_list_is_drawn_anew_when_its_view_has_grown(cx: &mut TestAppContext) {
    let run = small(cx, "mine-many");
    let other = |place| {
        move |run: &Run, cx: &mut TestAppContext| {
            run.launcher
                .update(cx, |launcher, cx| launcher.choose(Tab::Content(place), cx));
            cx.run_until_parked();
        }
    };
    other(Place::ResourcePack)(&run, cx);
    run.resize(cx, 1100., 1400.);
    other(Place::Mod)(&run, cx);
    // As it was drawn, with no frame of the test's own.
    let window = run.window(cx);
    let drawn = cx
        .update_window(window, |_, window, _| {
            !window.find_all_by_label("내 모드 15").is_empty()
        })
        .unwrap();
    assert!(drawn);
}

/// The arrows move the list only as far as their line needs to be seen.
#[gpui_kit::test]
fn a_line_that_is_seen_is_not_moved(cx: &mut TestAppContext) {
    let run = small(cx, "mine-many");
    tab_to(&run, cx, "모드 목록");
    let before = named(&run, cx, "내 모드 1").top();
    run.press(cx, "down");
    assert_eq!(named(&run, cx, "내 모드 1").top(), before);
    for _ in 0..8 {
        run.press(cx, "down");
    }
    let area = of_id(&run, cx, "contents-area");
    assert!(is_within(named(&run, cx, "내 모드 10"), area));
    let before = named(&run, cx, "내 모드 9").top();
    run.press(cx, "up");
    assert_eq!(named(&run, cx, "내 모드 9").top(), before);
}

/// Who is at the top sees what came there.
#[gpui_kit::test]
fn a_list_at_its_top_stays_there(cx: &mut TestAppContext) {
    let run = small(cx, "mine-many");
    let before = named(&run, cx, "내 모드 1").top();
    run.change(cx, |shown| {
        let of = shown.of.get_mut(&id("lab")).unwrap();
        let files = &mut Arc::make_mut(&mut of.mine).files;
        let mut first = files[0].clone();
        (first.title, first.name) = ("앞.jar".into(), "앞.jar".into());
        first.at = At::new(Place::Mod, "앞.jar");
        files.insert(0, first);
    });
    assert_eq!(named(&run, cx, "앞").top(), before);
}

#[gpui_kit::test]
fn the_bar_of_a_list_has_its_own_place(cx: &mut TestAppContext) {
    let run = small(cx, "mine-many");
    assert!(named(&run, cx, "내 모드 1 메뉴").right() <= bar());
    tab_to(&run, cx, "모드 목록");
    let area = of_id(&run, cx, "contents-area");
    let lines = framed(&run, cx, color::BAR);
    assert!(!lines.is_empty());
    for line in lines {
        assert!(is_within(line, area) && line.right() <= bar(), "{line:?}");
    }
    let run = small(cx, "40");
    assert!(named(&run, cx, "생존 1기 열기").right() <= bar());
}

#[gpui_kit::test]
fn the_line_around_a_row_of_home_is_inside_the_row(cx: &mut TestAppContext) {
    let run = small(cx, "40");
    let name = "모드 실험실, Fabric 26.4.1, 켜짐, 3 / 20";
    tab_to(&run, cx, name);
    let (list, row) = (of_id(&run, cx, "home-list"), named(&run, cx, name));
    let lines = framed(&run, cx, color::BAR);
    assert!(!lines.is_empty());
    for line in lines {
        assert!(is_within(line, list), "{line:?} {list:?}");
        assert!(line.top() >= row.top() && line.bottom() <= row.bottom());
    }
}

#[gpui_kit::test]
fn a_tile_has_the_colour_of_its_name(cx: &mut TestAppContext) {
    let run = launch(cx, "ready");
    let row = named(&run, cx, "겨울도우미");
    // As on the page 런처 of the manager.
    let green = grounds(&run, cx, color::SERVER_TILES[3]);
    assert!(green.iter().any(|tile| is_within(*tile, row)), "{green:?}");
}

/// What is found, and a file that came, look as they do in the list.
#[gpui_kit::test]
fn a_tile_of_the_finding_has_the_colour_it_has_in_the_list(cx: &mut TestAppContext) {
    // Of the picture beside this name.
    let near = |run: &Run, cx: &mut TestAppContext, name: &str| {
        let at = named(run, cx, name).center().y;
        let mut there = Vec::new();
        for ground in color::SERVER_TILES {
            let tiles = grounds(run, cx, ground).into_iter();
            let tiles = tiles.filter(|tile| tile.size.width == sizes::FOUND_PICTURE);
            there.extend(tiles.map(|tile| ((tile.center().y - at).abs(), ground)));
        }
        let nearest = there.into_iter().min_by_key(|one| one.0);
        nearest.expect(name).1
    };
    let run = launch(cx, "find");
    run.resize(cx, 1100., 1400.);
    for name in ["Xaero’s Minimap", "Sodium", "AppleSkin", "Mouse Tweaks"] {
        assert_eq!(near(&run, cx, name), color::tile_of(name), "{name}");
    }
    let run = launch(cx, "find-came");
    assert_eq!(near(&run, cx, "BossArena"), color::tile_of("BossArena"));
}

#[gpui_kit::test]
fn with_all_off_nothing_of_ones_own_looks_on(cx: &mut TestAppContext) {
    let run = launch(cx, "mine-only");
    run.change(cx, |shown| {
        let of = shown.of.get_mut(&id("lab")).unwrap();
        Arc::make_mut(&mut of.mine).all_off = vec![Place::Mod];
    });
    assert!(run.shows(cx, "내가 넣은 것, 모두 꺼짐"));
    assert!(describes(&run, cx, "25.2, 직접 넣음, 꺼짐"));
    let area = of_id(&run, cx, "contents-area");
    let blue = grounds(&run, cx, color::ACCENT);
    assert!(!blue.iter().any(|on| is_within(*on, area)), "{blue:?}");
    // What each is in itself comes back.
    run.click(cx, "내가 넣은 것 모두 켜기");
    assert!(describes(&run, cx, "25.2, 직접 넣음, 켜짐"));
    assert!(describes(&run, cx, "3.0.6, Modrinth, 꺼짐"));
}

/// Stands in the middle of the place of the list, from side to side and from top to
/// bottom.
fn in_the_middle(run: &Run, cx: &mut TestAppContext, words: &'static str) {
    let (words, area) = (of_id(run, cx, words), of_id(run, cx, "contents-area"));
    let off = words.center() - area.center();
    assert!(off.x.abs() < px(1.) && off.y.abs() < px(1.), "{off:?}");
}

#[gpui_kit::test]
fn an_empty_place_says_so_in_the_middle(cx: &mut TestAppContext) {
    let run = small(cx, "ready");
    run.click(cx, "참나무 마을, 꺼짐");
    run.click(cx, "모드");
    assert!(run.shows(cx, "모드가 없습니다"));
    in_the_middle(&run, cx, "contents-none");
}

#[gpui_kit::test]
fn until_the_list_has_come_it_is_said_so(cx: &mut TestAppContext) {
    const WAITS: &str = "파일을 확인하는 중";
    let run = small(cx, "listing");
    assert!(run.shows(cx, WAITS));
    in_the_middle(&run, cx, "contents-wait");
    run.launcher
        .update(cx, |launcher, cx| launcher.choose(Tab::Settings, cx));
    cx.run_until_parked();
    assert!(run.shows(cx, WAITS));
    assert!(run.shows(cx, "게임 폴더"), "what is known is there");
    // Nothing is looked at where nobody is reached, or where that failed.
    for failed in [true, false] {
        let run = small(cx, "listing");
        run.change(cx, |shown| match failed {
            true => shown.of.get_mut(&id("lab")).unwrap().files = Files::Failed,
            false => shown.managers[0].reach = Reach::Away,
        });
        assert!(!run.shows(cx, WAITS), "{failed}");
    }
    let run = small(cx, "set");
    assert!(!run.shows(cx, WAITS));
}

/// What is one's own is known sooner than what the server has.
#[gpui_kit::test]
fn below_ones_own_it_is_said_that_the_list_of_the_server_comes(cx: &mut TestAppContext) {
    const WAITS: &str = "파일을 확인하는 중";
    let run = small(cx, "mine-many");
    assert!(!run.shows(cx, WAITS));
    let await_it = |shown: &mut Shown| {
        let of = shown.of.get_mut(&id("lab")).unwrap();
        (of.pack, of.files) = (None, Files::Unknown);
    };
    run.change(cx, await_it);
    assert!(run.shows(cx, "내 모드 1"));
    let (area, words) = (
        of_id(&run, cx, "contents-area"),
        of_id(&run, cx, "contents-wait"),
    );
    assert!(is_within(words, area), "{words:?} {area:?}");
    assert!(of_id(&run, cx, "contents-list").bottom() <= words.top());
}

/// Below what can be under a notice there is room for it.
#[gpui_kit::test]
fn a_notice_lies_over_no_list(cx: &mut TestAppContext) {
    for (variant, part) in [
        ("mine-many", "contents-area"),
        ("find", "found-list"),
        ("40", "home-list"),
    ] {
        let run = small(cx, variant);
        run.desk.demo.tell("알림", false, None);
        cx.run_until_parked();
        run.wait(cx, 300);
        let (list, notice) = (of_id(&run, cx, part), of_id(&run, cx, "toast"));
        assert!(list.bottom() <= notice.top(), "{variant}");
        run.wait(cx, 10_000);
        run.step(cx, |_, _| ());
        assert!(of_id(&run, cx, part).bottom() > list.bottom(), "{variant}");
    }
}

// The rail

#[gpui_kit::test]
fn the_servers_of_the_rail_are_one_stop_of_tab(cx: &mut TestAppContext) {
    let run = small(cx, "40");
    let (first, second) = ("모드 실험실, 켜짐", "참나무 마을, 꺼짐");
    tab_to(&run, cx, "홈");
    run.press(cx, "tab");
    assert!(focused(&run, cx, first));
    let before = named(&run, cx, first).top();
    run.press(cx, "down");
    assert_eq!(named(&run, cx, first).top(), before, "both are seen");
    run.press(cx, "up");
    run.press(cx, "tab");
    assert!(focused(&run, cx, "링크로 추가"));
    run.press(cx, "shift-tab");
    assert!(focused(&run, cx, first));
    for (key, to) in [
        ("up", first),
        ("down", second),
        ("end", "마을 5기, 꺼짐"),
        ("down", "마을 5기, 꺼짐"),
        ("home", first),
        ("down", second),
    ] {
        run.press(cx, key);
        assert!(focused(&run, cx, to), "{key} {to}");
        // With the line around it.
        let (tile, servers) = (named(&run, cx, to), of_id(&run, cx, "servers"));
        let around = sizes::FOCUS_LINE + sizes::FOCUS_GAP;
        assert!(is_within(tile.dilate(around), servers), "{key} {to}");
    }
    // Enter opens it, and it is where Tab comes back to.
    run.press(cx, "enter");
    assert_eq!(run.page(cx), Page::Server(id("oak")));
    tab_to(&run, cx, "홈");
    run.press(cx, "tab");
    assert!(focused(&run, cx, second));
}

/// Also where it was scrolled away while the focus was elsewhere.
#[gpui_kit::test]
fn a_server_that_gets_the_focus_is_brought_into_sight(cx: &mut TestAppContext) {
    let run = small(cx, "40");
    let last = "마을 5기, 꺼짐";
    tab_to(&run, cx, "모드 실험실, 켜짐");
    run.press(cx, "end");
    run.press(cx, "enter");
    run.press(cx, "tab");
    assert!(focused(&run, cx, "링크로 추가"));
    scroll(&run, cx, "servers", 5000.);
    let servers = of_id(&run, cx, "servers");
    assert!(!is_within(named(&run, cx, last), servers));
    run.press(cx, "shift-tab");
    assert!(focused(&run, cx, last));
    assert!(is_within(named(&run, cx, last), servers));
}

// Searching

#[gpui_kit::test]
fn a_search_of_home_without_a_hit_can_be_cleared(cx: &mut TestAppContext) {
    let run = small(cx, "40");
    run.click(cx, "서버 찾기");
    run.input(cx, "없는 이름");
    assert!(run.shows(cx, "찾는 서버가 없습니다"));
    run.click_id(cx, "found-none-clear");
    assert!(run.shows(cx, "모드 실험실 플레이"));
    assert!(run.has_focus(cx, "서버 찾기"));
}

#[gpui_kit::test]
fn escape_takes_the_words_first_and_then_closes_the_finding(cx: &mut TestAppContext) {
    let run = small(cx, "ready");
    run.click(cx, "모드 찾기");
    run.input(cx, "map");
    run.press(cx, "escape");
    assert!(run.shows(cx, "찾은 것"));
    assert!(run.has_focus(cx, "모드 이름으로 찾기"));
    run.wait(cx, 1000);
    let last = run.desk.searched.lock().unwrap().last().cloned().unwrap();
    assert_eq!(last.text, "");
    // Held on, it is the same press.
    hold(&run, cx, "escape");
    assert!(run.shows(cx, "찾은 것"));
    run.press(cx, "escape");
    assert!(run.shows(cx, "모드 목록"));
}

// Smaller things

#[gpui_kit::test]
fn ending_a_game_with_the_launcher_is_a_grey_button(cx: &mut TestAppContext) {
    let run = small(cx, "quit");
    let ends = named(&run, cx, "끝내기");
    let blue = grounds(&run, cx, color::ACCENT);
    assert!(!blue.iter().any(|at| at.intersects(&ends)), "{blue:?}");
}

/// What follows a name that is cut stands beside it.
#[gpui_kit::test]
fn a_cut_name_takes_no_more_room_than_is_drawn(cx: &mut TestAppContext) {
    let run = small(cx, "long");
    run.change(cx, |shown| {
        shown.managers[0].servers[0].name = "참나무 마을 ".repeat(20);
    });
    let mut free = Vec::new();
    for wide in (940..=1000).step_by(6) {
        run.resize(cx, wide as f32, HIGH);
        for _ in 0..3 {
            run.step(cx, |_, _| ());
        }
        let (name, chip) = (
            of_id(&run, cx, "server-name"),
            of_id(&run, cx, "server-state"),
        );
        let go = named(&run, cx, "플레이");
        // The words of the chip stand after its dot.
        let gap = chip.left() - name.right();
        assert!(gap > sizes::TITLE_GAP && gap < px(50.), "{gap:?}");
        let end = chip.right() + sizes::CHIP_PAD + sizes::HEADER_GAP;
        assert!(end <= go.left() + px(1.), "{end:?} {go:?}");
        free.push(go.left() - end);
    }
    assert!(free.iter().any(|free| *free > px(3.)), "{free:?}");
}

#[gpui_kit::test]
fn the_settings_are_one_card(cx: &mut TestAppContext) {
    let run = small(cx, "app");
    let page = sizes::RAIL + sizes::PAGE_PAD_X;
    let mut cards = grounds(&run, cx, color::CARD);
    cards.retain(|card| card.left() >= page && card.size.width > px(400.));
    // The account, the folder and the version.
    let high = sizes::APP_ROW * 3. + sizes::APP_ROWS_PAD_Y * 2.;
    assert_eq!(cards.len(), 1, "{cards:?}");
    assert_eq!(cards[0].size.height, high);
}

#[gpui_kit::test]
fn the_folder_that_goes_is_told_whole(cx: &mut TestAppContext) {
    let run = small(cx, "set");
    let folder = format!(r"D:\{}\끝", ["게임 폴더"; 30].join(r"\"));
    run.change(cx, |shown| {
        shown.of.get_mut(&id("lab")).unwrap().own.folder = Some(folder.clone().into());
    });
    run.click_id(cx, "take-out");
    let told = |cx: &mut TestAppContext| {
        run.names(cx);
        run.step(cx, |window, _| {
            let at = window.try_find("take-out-folder");
            at.map(|at| (at.label().map(str::to_string), at.bounds()))
        })
    };
    assert!(told(cx).is_none());
    run.click(cx, "게임 폴더도 휴지통으로 보내기");
    let (path, at) = told(cx).expect("it is told");
    assert_eq!(path.as_deref(), Some(&*folder));
    assert!(at.size.height > px(30.), "over lines: {at:?}");
    assert!(at.right() < px(WIDE) && at.size.width < sizes::DIALOG);
    assert!(run.shows(cx, "삭제하고 휴지통으로 보내기"));
    run.click(cx, "게임 폴더도 휴지통으로 보내기");
    assert!(told(cx).is_none());
}

#[gpui_kit::test]
fn the_button_to_another_server_says_which(cx: &mut TestAppContext) {
    let run = small(cx, "elsewhere-play");
    assert!(
        run.names(cx)
            .iter()
            .any(|name| name == "참나무 마을 서버 열기")
    );
}

#[gpui_kit::test]
fn a_ring_turns_while_a_file_of_a_page_is_waited_for(cx: &mut TestAppContext) {
    let run = small(cx, "find-waiting");
    cx.update(|cx| cx.set_reduce_motion(false));
    run.wait(cx, 1000);
    let window = run.window(cx);
    let turns = cx.update_window(window, |_, window, cx| {
        window.simulate_next_frame(cx);
        window.render_frame(cx);
        window.simulate_next_frame(cx) > 0
    });
    assert!(turns.unwrap());
}
