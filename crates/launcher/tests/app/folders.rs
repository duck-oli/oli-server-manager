//! The order of the servers and their folders, in the rail and on home.

use gpui_kit::{
    Background, Bounds, Hsla, MouseButton, Pixels, Point, SharedString, point, px,
    test::TestEventExt as _,
};
use mcsm_core::layout::{Group, Item, Layout};
use mcsm_ui::tokens::{color, size as sizes};

use super::looks::{of_id, small};
use super::*;

const UPPER: f32 = 0.1;
const MIDDLE: f32 = 0.5;
const LOWER: f32 = 0.9;

fn key(server: &str) -> String {
    id(server).key()
}

fn tile(server: &str) -> String {
    format!("server-{}", key(server))
}

fn folder(name: &str) -> String {
    format!("folder-{name}")
}

/// An order as [`shape`] writes it, of servers and folders that are called as their ids.
fn read(shape: &str) -> Layout {
    let mut items: Vec<Item> = Vec::new();
    let mut inside = false;
    for word in shape.split(' ') {
        let (head, server) = match word.split_once('[') {
            Some((name, server)) => (Some(name), server),
            None => (None, word),
        };
        if let Some(name) = head {
            items.push(Item::Group(Group {
                id: name.trim_start_matches('-').into(),
                name: name.trim_start_matches('-').into(),
                open: !name.starts_with('-'),
                servers: Vec::new(),
            }));
            inside = true;
        }
        let server_key = key(server.trim_end_matches(']'));
        match items.last_mut() {
            Some(Item::Group(group)) if inside => group.servers.push(server_key),
            _ => items.push(Item::Server(server_key)),
        }
        inside &= !server.ends_with(']');
    }
    Layout { items }
}

/// The order of the rail: a folder is its name and what is in it, in brackets, with a `-`
/// if it is closed.
fn shape(run: &Run, cx: &mut TestAppContext) -> String {
    let name = |key: &String| Id::from_key(key).unwrap().server;
    cx.read(|cx| {
        let items = &run.launcher.read(cx).layout().items;
        let item = |item: &Item| match item {
            Item::Server(id) => name(id),
            Item::Group(group) => {
                let closed = if group.open { "" } else { "-" };
                let servers: Vec<_> = group.servers.iter().map(name).collect();
                format!("{closed}{}[{}]", group.name, servers.join(" "))
            }
        };
        items.iter().map(item).collect::<Vec<_>>().join(" ")
    })
}

/// Shows servers in this order, all of them off.
fn lay(run: &Run, cx: &mut TestAppContext, shape: &str) {
    let order = read(shape);
    run.change(cx, |shown| {
        let like = shown.managers[0].servers[1].clone();
        let of = shown.of[&id("oak")].clone();
        let mut servers: Vec<String> = order.servers().into_iter().map(str::to_string).collect();
        servers.sort();
        let servers = servers.iter().map(|key| Id::from_key(key).unwrap().server);
        shown.managers[0].servers = servers
            .map(|name| {
                shown.of.insert(id(&name), of.clone());
                let mut one = like.clone();
                (one.id, one.name) = (name.clone(), name.clone());
                let card = one.card.as_mut().unwrap();
                (card.id, card.name) = (name.clone(), name);
                one
            })
            .collect();
        shown.order = order;
    });
}

fn laid(cx: &mut TestAppContext, shape: &str) -> Run {
    let run = small(cx, "home");
    lay(&run, cx, shape);
    run
}

fn bounds(run: &Run, cx: &mut TestAppContext, part: &str) -> Bounds<Pixels> {
    let part = SharedString::from(part.to_string());
    run.step(cx, |window, _| window.find(part).bounds())
}

fn has(run: &Run, cx: &mut TestAppContext, part: &str) -> bool {
    let part = SharedString::from(part.to_string());
    run.step(cx, |window, _| window.try_find(part).is_some())
}

/// The point `part` of the way down the middle of a tile.
fn on(run: &Run, cx: &mut TestAppContext, tile: &str, part: f32) -> Point<Pixels> {
    let bounds = bounds(run, cx, tile);
    point(bounds.center().x, bounds.top() + bounds.size.height * part)
}

/// Presses on a tile and moves to `to`, without letting go.
fn hold(run: &Run, cx: &mut TestAppContext, tile: &str, to: Point<Pixels>) {
    let from = on(run, cx, tile, MIDDLE);
    run.step(cx, |window, cx| {
        window.pointer_move(from, None, cx);
        window.pointer_down(from, MouseButton::Left, cx);
    });
    move_to(run, cx, to);
}

fn move_to(run: &Run, cx: &mut TestAppContext, to: Point<Pixels>) {
    run.step(cx, |window, cx| {
        window.pointer_move(to, Some(MouseButton::Left), cx);
    });
}

fn let_go(run: &Run, cx: &mut TestAppContext, at: Point<Pixels>) {
    run.step(cx, |window, cx| {
        window.pointer_up(at, MouseButton::Left, cx)
    });
}

/// Takes a tile and drags it to `part` of another.
fn drag(run: &Run, cx: &mut TestAppContext, held: &str, over: &str, part: f32) {
    let to = on(run, cx, over, part);
    hold(run, cx, held, to);
    let_go(run, cx, to);
}

fn right_click(run: &Run, cx: &mut TestAppContext, part: &str) {
    let part = SharedString::from(part.to_string());
    run.step(cx, |window, cx| window.right_click(part, cx));
}

fn tab_to(run: &Run, cx: &mut TestAppContext, name: &str) {
    for _ in 0..60 {
        run.press(cx, "tab");
        let there = run.step(cx, |window, _| {
            let all = window.find_all_by_label(name);
            all.iter().any(|one| one.focused() == Some(true))
        });
        if there {
            return;
        }
    }
    panic!("Tab does not reach {name}");
}

/// The marks of a drag that are painted over the rail.
fn marks(run: &Run, cx: &mut TestAppContext) -> usize {
    let (bar, line) = (Background::from(color::BAR), Hsla::from(color::BAR));
    let around = sizes::SERVER_TILE + (sizes::DROP_GAP + sizes::DROP_LINE) * 2.;
    run.step(cx, |window, _| {
        let scale = window.scale_factor();
        let quads = window.painted_quads().into_iter();
        let marks = quads.filter(|quad| {
            // The dot of something new is as blue, and so is the line of the keyboard.
            // Both ends of it are painted at whole pixels of the screen.
            let off = if scale.fract() == 0. { 0. } else { 1. };
            let is = |part: f32, all: Pixels| (part - f32::from(all) * scale).abs() <= off;
            let size = quad.bounds.size;
            let of = |width, height| is(size.width.0, width) && is(size.height.0, height);
            (quad.background == bar && of(sizes::DROP_BAR.0, sizes::DROP_BAR.1))
                || (quad.border_color == line && of(around, around))
        });
        // One is painted in parts, each with the bounds of the whole.
        let mut all: Vec<_> = marks.map(|quad| quad.bounds).collect();
        all.dedup();
        all.len()
    })
}

// By the mouse

#[gpui_kit::test]
fn dragging_changes_the_order_and_never_opens_a_server(cx: &mut TestAppContext) {
    let run = laid(cx, "a b c");
    drag(&run, cx, &tile("c"), &tile("a"), UPPER);
    assert_eq!(shape(&run, cx), "c a b");
    drag(&run, cx, &tile("c"), &tile("b"), LOWER);
    assert_eq!(shape(&run, cx), "a b c");
    assert_eq!(run.asked(), ["order", "order"]);
    // Dragged and brought back: neither moved nor pressed.
    let home = on(&run, cx, &tile("b"), MIDDLE);
    hold(&run, cx, &tile("b"), point(home.x, home.y + px(60.)));
    assert_eq!(marks(&run, cx), 1);
    move_to(&run, cx, home);
    let_go(&run, cx, home);
    assert_eq!(
        (shape(&run, cx), run.page(cx)),
        ("a b c".into(), Page::Home)
    );
    assert!(run.asked().is_empty());
    // Up to six pixels it is a press.
    let near = point(home.x, home.y + px(6.));
    hold(&run, cx, &tile("b"), near);
    assert_eq!(marks(&run, cx), 0);
    let_go(&run, cx, near);
    assert_eq!(run.page(cx), Page::Server(id("b")));
    // And the next press is one, whatever was dragged before.
    drag(&run, cx, &tile("c"), &tile("a"), UPPER);
    let next = SharedString::from(tile("a"));
    run.step(cx, |window, cx| window.click(next, cx));
    assert_eq!(run.page(cx), Page::Server(id("a")));
}

#[gpui_kit::test]
fn dropping_in_the_middle_makes_a_folder_and_fills_it(cx: &mut TestAppContext) {
    let run = laid(cx, "a b c d");
    drag(&run, cx, &tile("d"), &tile("b"), MIDDLE);
    assert_eq!(shape(&run, cx), "a 새 폴더[b d] c");
    assert!(run.shows(cx, "새 폴더 폴더, 서버 2개, 켜짐 0"));
    let made = cx.read(|cx| match &run.launcher.read(cx).layout().items[1] {
        Item::Group(group) => group.id.clone(),
        other => panic!("{other:?}"),
    });
    drag(&run, cx, &tile("a"), &folder(&made), MIDDLE);
    assert_eq!(shape(&run, cx), "새 폴더[b d a] c");
}

#[gpui_kit::test]
fn a_server_is_dragged_into_and_out_of_a_folder(cx: &mut TestAppContext) {
    let run = laid(cx, "a 열림[b c] -닫힘[e] d");
    drag(&run, cx, &tile("a"), &tile("b"), 0.6);
    assert_eq!(shape(&run, cx), "열림[b a c] -닫힘[e] d");
    drag(&run, cx, &tile("d"), &folder("닫힘"), MIDDLE);
    assert_eq!(shape(&run, cx), "열림[b a c] -닫힘[e d]");
    drag(&run, cx, &tile("a"), &folder("열림"), UPPER);
    assert_eq!(shape(&run, cx), "a 열림[b c] -닫힘[e d]");
    drag(&run, cx, &tile("b"), &tile("a"), UPPER);
    // The last server takes its folder with it.
    drag(&run, cx, &tile("c"), &tile("a"), UPPER);
    assert_eq!(shape(&run, cx), "b c a -닫힘[e d]");
}

#[gpui_kit::test]
fn a_folder_is_dragged_as_a_whole_and_into_no_other(cx: &mut TestAppContext) {
    let run = laid(cx, "a 열림[b c] d -닫힘[e f]");
    drag(&run, cx, &folder("열림"), &tile("a"), UPPER);
    assert_eq!(shape(&run, cx), "열림[b c] a d -닫힘[e f]");
    drag(&run, cx, &folder("닫힘"), &tile("a"), 0.4);
    assert_eq!(shape(&run, cx), "열림[b c] -닫힘[e f] a d");
    drag(&run, cx, &folder("닫힘"), &folder("열림"), 0.4);
    assert_eq!(shape(&run, cx), "-닫힘[e f] 열림[b c] a d");
}

#[gpui_kit::test]
fn a_drag_that_is_given_up_changes_nothing(cx: &mut TestAppContext) {
    let run = laid(cx, "a b c");
    let to = on(&run, cx, &tile("a"), UPPER);
    let own = on(&run, cx, &tile("c"), MIDDLE);
    // Escape, and the press that is still held is none either.
    hold(&run, cx, &tile("c"), to);
    run.press(cx, "escape");
    assert_eq!(marks(&run, cx), 0);
    move_to(&run, cx, own);
    let_go(&run, cx, own);
    // Far from the rail.
    hold(&run, cx, &tile("c"), point(px(64. + 91.), to.y));
    let_go(&run, cx, point(px(64. + 91.), to.y));
    // Another window in front.
    hold(&run, cx, &tile("c"), to);
    let window = run.window(cx);
    VisualTestContext::from_window(window, cx).deactivate_window();
    let_go(&run, cx, to);
    run.activate(cx);
    // A window that asks.
    hold(&run, cx, &tile("c"), to);
    run.launcher
        .update(cx, |launcher, cx| launcher.quit_requested(cx));
    run.change(cx, |shown| {
        shown.playing = Demo::new("relayed").shown().borrow().playing.clone();
    });
    run.launcher
        .update(cx, |launcher, cx| launcher.quit_requested(cx));
    cx.run_until_parked();
    let_go(&run, cx, to);
    assert_eq!(
        (shape(&run, cx), run.page(cx)),
        ("a b c".into(), Page::Home)
    );
    assert!(run.asked().is_empty());
}

/// The mouse can be let go where it was not heard of before.
#[gpui_kit::test]
fn a_drop_is_where_the_button_is_let_go(cx: &mut TestAppContext) {
    let run = laid(cx, "a b c d");
    let to = on(&run, cx, &tile("a"), UPPER);
    hold(&run, cx, &tile("d"), to);
    assert_eq!(marks(&run, cx), 1);
    let_go(&run, cx, point(px(64. + 91.), to.y));
    assert_eq!(shape(&run, cx), "a b c d");
    assert!(run.asked().is_empty());
    hold(&run, cx, &tile("d"), to);
    let other = on(&run, cx, &tile("b"), LOWER);
    let_go(&run, cx, other);
    assert_eq!(shape(&run, cx), "a b d c");
    assert_eq!(run.page(cx), Page::Home);
}

/// The window is taken to a screen of another scale while a server is held.
#[gpui_kit::test]
fn a_drag_goes_on_at_another_scale(cx: &mut TestAppContext) {
    let run = laid(cx, "a b c");
    let to = on(&run, cx, &tile("a"), MIDDLE);
    hold(&run, cx, &tile("c"), to);
    assert_eq!(marks(&run, cx), 1);
    for scale in [1.5, 1.25] {
        let window = run.window(cx);
        cx.simulate_window_scale_factor_change(window, scale);
        cx.run_until_parked();
        let now = run.step(cx, |window, _| window.scale_factor());
        assert_eq!(now, scale);
        assert_eq!(marks(&run, cx), 1, "{scale}");
    }
    let to = on(&run, cx, &tile("a"), UPPER);
    move_to(&run, cx, to);
    assert_eq!(marks(&run, cx), 1);
    let_go(&run, cx, to);
    assert_eq!(shape(&run, cx), "c a b");
}

#[gpui_kit::test]
fn a_drag_near_an_end_of_forty_scrolls_them(cx: &mut TestAppContext) {
    let run = small(cx, "folders");
    let list = of_id(&run, cx, "servers");
    let first = bounds(&run, cx, &tile("oak")).top();
    let ticks = |cx: &mut TestAppContext, many: usize| {
        for _ in 0..many {
            run.wait(cx, 20);
        }
    };
    let low = point(list.center().x, list.bottom() - px(10.));
    hold(&run, cx, &tile("lab"), low);
    ticks(cx, 10);
    assert!(bounds(&run, cx, &tile("oak")).top() < first);
    // In the middle it stays.
    move_to(&run, cx, list.center());
    let still = bounds(&run, cx, &tile("oak")).top();
    ticks(cx, 10);
    assert_eq!(bounds(&run, cx, &tile("oak")).top(), still);
    move_to(&run, cx, low);
    ticks(cx, 400);
    let_go(&run, cx, low);
    assert!(shape(&run, cx).ends_with(" lab"), "{}", shape(&run, cx));
}

/// The dot of a state: nobody could tell of which server that of a closed folder is.
#[gpui_kit::test]
fn a_closed_folder_shows_no_state_and_an_open_one_that_of_each(cx: &mut TestAppContext) {
    let run = laid(cx, "-모드팩[a b c]");
    run.change(cx, |shown| {
        shown.managers[0].servers[1].card.as_mut().unwrap().state = State::On;
    });
    let dots = |cx: &mut TestAppContext| {
        let all = super::looks::grounds(&run, cx, color::RUN);
        let in_rail = all.iter().filter(|dot| dot.left() < sizes::RAIL);
        in_rail.count()
    };
    assert_eq!(dots(cx), 0);
    assert!(run.shows(cx, "모드팩 폴더, 서버 3개, 켜짐 1"));
    run.click_id(cx, "folder-모드팩");
    assert_eq!(shape(&run, cx), "모드팩[a b c]");
    assert_eq!(dots(cx), 1);
    // Nobody knows how many are on while their manager is away.
    run.change(cx, |shown| {
        shown.managers[0].reach = Reach::Away;
        for server in &mut shown.managers[0].servers {
            server.card = None;
        }
    });
    let names = run.names(cx);
    assert!(
        names.iter().any(|name| name == "모드팩 폴더, 서버 3개"),
        "{names:?}"
    );
}

#[gpui_kit::test]
fn the_mark_is_on_the_folder_that_hides_the_server_of_the_page(cx: &mut TestAppContext) {
    let run = laid(cx, "a 모드팩[b c]");
    run.launcher
        .update(cx, |launcher, cx| launcher.open(Page::Server(id("c")), cx));
    cx.run_until_parked();
    assert!(has(&run, cx, &format!("{}-mark", tile("c"))));
    run.click_id(cx, "folder-모드팩");
    assert!(!has(&run, cx, &tile("c")));
    assert!(has(&run, cx, "folder-모드팩-mark"));
    assert_eq!(run.page(cx), Page::Server(id("c")));
}

// By the keyboard

#[gpui_kit::test]
fn the_order_is_changed_with_the_keyboard_alone(cx: &mut TestAppContext) {
    let run = laid(cx, "a 열림[b c] d -닫힘[e] f");
    tab_to(&run, cx, "a, 꺼짐");
    run.press(cx, "alt-up");
    let steps = [
        "열림[a b c] d -닫힘[e] f",
        "열림[b a c] d -닫힘[e] f",
        "열림[b c a] d -닫힘[e] f",
        "열림[b c] a d -닫힘[e] f",
        "열림[b c] d a -닫힘[e] f",
        "열림[b c] d -닫힘[e] a f",
    ];
    for after in steps {
        run.press(cx, "alt-down");
        assert_eq!(shape(&run, cx), after);
    }
    for after in steps.iter().rev().skip(1) {
        run.press(cx, "alt-up");
        assert_eq!(shape(&run, cx), *after);
    }
    run.press(cx, "alt-up");
    assert_eq!(shape(&run, cx), "a 열림[b c] d -닫힘[e] f");
    // The arrows alone go from tile to tile, folders among them, and move nothing.
    run.press(cx, "down");
    assert!(run.has_focus(cx, "열림 폴더, 서버 2개, 켜짐 0"));
    for _ in 0..4 {
        run.press(cx, "down");
    }
    let closed = "닫힘 폴더, 서버 1개, 켜짐 0";
    assert!(run.has_focus(cx, closed));
    run.press(cx, "alt-up");
    run.press(cx, "alt-up");
    assert_eq!(shape(&run, cx), "a -닫힘[e] 열림[b c] d f");
    assert!(run.has_focus(cx, closed));
    // Enter opens it, and what is in it can be reached.
    run.press(cx, "enter");
    assert_eq!(shape(&run, cx), "a 닫힘[e] 열림[b c] d f");
    run.press(cx, "down");
    run.press(cx, "enter");
    assert_eq!(run.page(cx), Page::Server(id("e")));
}

#[gpui_kit::test]
fn a_folder_is_made_named_and_deleted_with_the_keyboard_alone(cx: &mut TestAppContext) {
    let run = laid(cx, "a b");
    tab_to(&run, cx, "a, 꺼짐");
    let choose = |cx: &mut TestAppContext, entry: &str| {
        run.press(cx, "shift-f10");
        for _ in 0..8 {
            if run.has_focus(cx, entry) {
                return run.press(cx, "enter");
            }
            run.press(cx, "down");
        }
        panic!("the arrows do not reach {entry}");
    };
    choose(cx, "새 폴더에 넣기");
    assert_eq!(shape(&run, cx), "새 폴더[a] b");
    assert!(run.has_focus(cx, "a, 꺼짐"));
    run.press(cx, "up");
    choose(cx, "이름 바꾸기");
    run.input(cx, "주말");
    run.press(cx, "enter");
    assert_eq!(shape(&run, cx), "주말[a] b");
    assert!(run.has_focus(cx, "주말 폴더, 서버 1개, 켜짐 0"));
    choose(cx, "폴더 삭제");
    assert_eq!(shape(&run, cx), "a b");
    assert!(run.has_focus(cx, "a, 꺼짐"));
    assert!(!run.shows(cx, "삭제할까요?"));
}

/// The rail is one stop of Tab, whatever is in it.
#[gpui_kit::test]
fn servers_and_folders_are_one_stop_of_tab(cx: &mut TestAppContext) {
    let run = laid(cx, "-닫힘[a b] c 열림[d]");
    run.click_id(cx, "home");
    let of_rail = [
        "닫힘 폴더, 서버 2개, 켜짐 0",
        "c, 꺼짐",
        "열림 폴더, 서버 1개, 켜짐 0",
    ];
    let mut stops = 0;
    for _ in 0..12 {
        run.press(cx, "tab");
        stops += usize::from(of_rail.iter().any(|name| run.has_focus(cx, name)));
        if run.has_focus(cx, "런처 설정") {
            break;
        }
    }
    assert_eq!(stops, 1);
}

#[gpui_kit::test]
fn what_the_keyboard_reaches_is_scrolled_into_view_past_open_folders(cx: &mut TestAppContext) {
    let run = small(cx, "folders");
    let seen = |cx: &mut TestAppContext, part: &str| {
        let (one, list) = (bounds(&run, cx, part), of_id(&run, cx, "servers"));
        one.top() >= list.top() && one.bottom() <= list.bottom()
    };
    assert!(!seen(cx, &tile("s37")));
    tab_to(&run, cx, "모드 실험실, 켜짐");
    run.press(cx, "end");
    assert!(seen(cx, &tile("s37")));
    for _ in 0..12 {
        run.press(cx, "alt-up");
        assert!(seen(cx, &tile("s37")));
    }
    run.press(cx, "home");
    assert!(seen(cx, &tile("lab")));
    // The page of a server shows it in the rail, or the folder it is in.
    for (server, shows) in [("s36", tile("s36")), ("s17", folder("group-test"))] {
        run.click_id(cx, "home");
        run.launcher.update(cx, |launcher, cx| {
            launcher.open(Page::Server(id(server)), cx);
        });
        run.step(cx, |window, cx| window.blur(cx));
        assert!(seen(cx, &shows), "{server}");
    }
}

// The menus

#[gpui_kit::test]
fn the_menu_of_a_server_takes_it_into_a_folder_and_out(cx: &mut TestAppContext) {
    for place in ["server", "home-row"] {
        let run = laid(cx, "a b c");
        let of = |server: &str| format!("{place}-{}", key(server));
        right_click(&run, cx, &of("b"));
        assert!(!has(&run, cx, "menu-leave-folder"));
        run.click_id(cx, "menu-new-folder");
        assert_eq!(shape(&run, cx), "a 새 폴더[b] c");
        right_click(&run, cx, &of("b"));
        assert!(!has(&run, cx, "menu-new-folder"));
        run.click_id(cx, "menu-leave-folder");
        assert_eq!(shape(&run, cx), "a b c");
        assert_eq!(run.asked(), ["new folder", "order"], "{place}");
        assert_eq!(run.page(cx), Page::Home);
        // Out of one that stays it comes below it.
        lay(&run, cx, "a 모드팩[b c] d");
        right_click(&run, cx, &of("b"));
        run.click_id(cx, "menu-leave-folder");
        assert_eq!(shape(&run, cx), "a 모드팩[c] b d", "{place}");
    }
}

#[gpui_kit::test]
fn a_folder_is_renamed_beside_its_tile_and_in_its_heading(cx: &mut TestAppContext) {
    for part in ["folder-모드팩", "home-group-모드팩"] {
        let run = laid(cx, "a 모드팩[b c]");
        right_click(&run, cx, part);
        run.click_id(cx, "menu-rename");
        assert!(run.has_focus(cx, "폴더 이름"), "{part}");
        // Nothing is no name.
        run.press(cx, "backspace");
        run.press(cx, "enter");
        assert!(run.shows(cx, "이름을 적어 주세요"));
        run.input(cx, "  겨울  ");
        run.press(cx, "enter");
        assert_eq!(shape(&run, cx), "a 겨울[b c]");
        assert!(!run.shows(cx, "폴더 이름"));
        // Escape leaves it, and a press elsewhere keeps it.
        right_click(&run, cx, part);
        run.click_id(cx, "menu-rename");
        run.input(cx, "아니");
        run.press(cx, "escape");
        assert_eq!(shape(&run, cx), "a 겨울[b c]");
        right_click(&run, cx, part);
        run.click_id(cx, "menu-rename");
        run.input(cx, "봄");
        run.click_id(cx, "title");
        assert_eq!(shape(&run, cx), "a 봄[b c]", "{part}");
    }
}

#[gpui_kit::test]
fn deleting_a_folder_keeps_its_servers_at_its_place(cx: &mut TestAppContext) {
    for part in ["folder-모드팩", "home-group-모드팩"] {
        let run = laid(cx, "a -모드팩[b c] d");
        right_click(&run, cx, part);
        assert!(run.shows(cx, "폴더 삭제"));
        run.click_id(cx, "menu-ungroup");
        assert_eq!(shape(&run, cx), "a b c d", "{part}");
        assert_eq!(run.asked(), ["delete a folder"]);
    }
}

#[gpui_kit::test]
fn deleting_a_folder_says_to_a_screen_reader_that_the_servers_stay(cx: &mut TestAppContext) {
    let run = laid(cx, "a -모드팩[b c] d");
    right_click(&run, cx, "folder-모드팩");
    let said = run.step(cx, |window, _| {
        let entry = window.find("menu-ungroup");
        entry.description().unwrap_or_default().to_string()
    });
    assert_eq!(said, "서버는 그대로 남습니다");
}

fn is_focused(run: &Run, cx: &mut TestAppContext, part: &str) -> bool {
    let part = SharedString::from(part.to_string());
    run.step(cx, |window, _| {
        window.try_find(part).and_then(|part| part.focused()) == Some(true)
    })
}

/// Deletes the folder that has the focus, by the keyboard.
fn delete_by_keyboard(run: &Run, cx: &mut TestAppContext) {
    run.press(cx, "shift-f10");
    run.press(cx, "end");
    assert!(run.has_focus(cx, "폴더 삭제"));
    run.press(cx, "enter");
}

#[gpui_kit::test]
fn the_focus_goes_from_a_deleted_folder_to_its_first_server(cx: &mut TestAppContext) {
    let run = laid(cx, "a -닫힘[b c] d");
    tab_to(&run, cx, "a, 꺼짐");
    run.press(cx, "down");
    delete_by_keyboard(&run, cx);
    assert_eq!(shape(&run, cx), "a b c d");
    assert!(run.has_focus(cx, "b, 꺼짐"));
    // The keyboard goes on from there.
    run.press(cx, "down");
    assert!(run.has_focus(cx, "c, 꺼짐"));

    // From its heading on home.
    lay(&run, cx, "a -닫힘[b c] d");
    run.step(cx, |window, cx| window.blur(cx));
    for _ in 0..40 {
        if is_focused(&run, cx, "home-group-닫힘") {
            break;
        }
        run.press(cx, "tab");
    }
    delete_by_keyboard(&run, cx);
    assert_eq!(shape(&run, cx), "a b c d");
    assert!(is_focused(&run, cx, &format!("home-open-{}", key("b"))));

    // The right button gives the focus to what it presses, and it goes the same way.
    let row = format!("home-open-{}", key("b"));
    for (part, to) in [("folder-열림", tile("b")), ("home-group-열림", row)] {
        lay(&run, cx, "a 열림[b c] d");
        run.step(cx, |window, cx| window.blur(cx));
        right_click(&run, cx, part);
        run.click_id(cx, "menu-ungroup");
        assert_eq!(shape(&run, cx), "a b c d");
        assert!(is_focused(&run, cx, &to), "{part}");
    }
}

/// Of a folder only some servers are shown while they are searched.
#[gpui_kit::test]
fn the_focus_goes_to_a_server_that_is_shown(cx: &mut TestAppContext) {
    let run = laid(cx, "a b c d e f 폴더[g1 g2 h] i");
    tab_to(&run, cx, "서버 찾기");
    run.input(cx, "g2");
    for _ in 0..40 {
        if is_focused(&run, cx, "home-group-폴더") {
            break;
        }
        run.press(cx, "tab");
    }
    delete_by_keyboard(&run, cx);
    assert_eq!(shape(&run, cx), "a b c d e f g1 g2 h i");
    assert!(is_focused(&run, cx, &format!("home-open-{}", key("g2"))));
}

/// All in the folder go from the page while its menu is open.
#[gpui_kit::test]
fn the_focus_goes_to_the_neighbour_of_a_folder_with_nothing_shown(cx: &mut TestAppContext) {
    let run = laid(cx, "a b c d 폴더[g1 g2] e f");
    let turn = |cx: &mut TestAppContext, on: &[&str]| {
        run.change(cx, |shown| {
            for one in &mut shown.managers[0].servers {
                let is_on = on.contains(&one.id.as_str());
                one.card.as_mut().unwrap().state = if is_on { State::On } else { State::Off };
            }
        });
    };
    turn(cx, &["a", "c", "g1", "g2", "f"]);
    run.click(cx, "켜짐");
    for _ in 0..60 {
        if is_focused(&run, cx, "home-group-폴더") {
            break;
        }
        run.press(cx, "tab");
    }
    run.press(cx, "shift-f10");
    run.press(cx, "end");
    assert!(run.has_focus(cx, "폴더 삭제"));
    turn(cx, &["a", "c", "f"]);
    assert!(!has(&run, cx, "home-group-폴더"));
    run.press(cx, "enter");
    assert_eq!(shape(&run, cx), "a b c d g1 g2 e f");
    assert!(is_focused(&run, cx, &format!("home-open-{}", key("f"))));
}

/// The one that is shown of it leaves the list while the menu is open. Another stays in the
/// folder, which is not shown.
#[gpui_kit::test]
fn the_focus_goes_to_the_neighbour_of_a_folder_that_lost_what_was_shown(cx: &mut TestAppContext) {
    let run = laid(cx, "a b c d 폴더[g1 g2] e f h");
    run.change(cx, |shown| {
        for one in &mut shown.managers[0].servers {
            let is_on = ["a", "c", "g1", "f", "h"].contains(&one.id.as_str());
            one.card.as_mut().unwrap().state = if is_on { State::On } else { State::Off };
        }
    });
    run.click(cx, "켜짐");
    for _ in 0..60 {
        if is_focused(&run, cx, "home-group-폴더") {
            break;
        }
        run.press(cx, "tab");
    }
    run.press(cx, "shift-f10");
    run.press(cx, "end");
    assert!(run.has_focus(cx, "폴더 삭제"));
    run.change(cx, |shown| {
        shown.managers[0].servers.retain(|one| one.id != "g1");
    });
    run.press(cx, "enter");
    assert_eq!(shape(&run, cx), "a b c d g2 e f h");
    assert!(is_focused(&run, cx, &format!("home-open-{}", key("f"))));
}

#[gpui_kit::test]
fn a_folder_name_that_would_be_refused_is_told_in_its_field(cx: &mut TestAppContext) {
    for part in ["folder-모드팩", "home-group-모드팩"] {
        let run = laid(cx, "a 모드팩[b c]");
        for (name, wrong) in [
            ("두\u{2028}줄", "줄 바꿈 없이 64자까지 적어 주세요"),
            ("탭\u{7}이름", "줄 바꿈 없이 64자까지 적어 주세요"),
            (&*"가".repeat(65), "이름은 64자까지 적을 수 있습니다"),
        ] {
            right_click(&run, cx, part);
            run.click_id(cx, "menu-rename");
            run.input(cx, name);
            run.press(cx, "enter");
            assert!(run.shows(cx, wrong), "{part}: {name:?}");
            assert!(run.has_focus(cx, "폴더 이름"));
            run.press(cx, "escape");
        }
        assert!(run.asked().is_empty());
        assert_eq!(shape(&run, cx), "a 모드팩[b c]");
    }
}

/// How many are on is said only where that is known of all, in the rail and on home.
#[gpui_kit::test]
fn what_is_on_is_counted_only_if_all_is_known(cx: &mut TestAppContext) {
    let run = laid(cx, "a b");
    let other = Id {
        host: [2; 32],
        server: "far".into(),
    };
    let of = other.clone();
    run.change(cx, move |shown| {
        let mut away = shown.managers[0].clone();
        (away.host, away.reach) = (of.host, Reach::There { relayed: false });
        away.servers.truncate(1);
        (away.servers[0].id, away.servers[0].name) = (of.server.clone(), "먼 곳".into());
        shown.of.insert(of.clone(), shown.of[&id("a")].clone());
        shown.managers.push(away);
        shown.order = Layout {
            items: vec![Item::Group(Group {
                id: "둘".into(),
                name: "둘".into(),
                open: false,
                servers: vec![key("a"), of.key()],
            })],
        };
    });
    let counted = |cx: &mut TestAppContext| {
        let names = run.names(cx);
        names.into_iter().find(|name| name.starts_with("3개"))
    };
    assert!(run.shows(cx, "둘 폴더, 서버 2개, 켜짐 0"));
    assert_eq!(counted(cx).as_deref(), Some("3개, 켜짐 0"));
    run.change(cx, |shown| {
        shown.managers[1].reach = Reach::Away;
        shown.managers[1].servers[0].card = None;
    });
    assert!(run.shows(cx, "둘 폴더, 서버 2개"));
    assert!(!run.shows(cx, "둘 폴더, 서버 2개, 켜짐 0"));
    // One manager is there still.
    assert_eq!(counted(cx).as_deref(), Some("3개"));
}

// What changes meanwhile

/// Lists these servers in place of those there were. The order that is kept stays.
fn list(run: &Run, cx: &mut TestAppContext, names: &[&str]) {
    run.change(cx, |shown| {
        let like = shown.managers[0].servers[0].clone();
        let of = shown.of.values().next().unwrap().clone();
        let servers = names.iter().map(|name| {
            shown.of.insert(id(name), of.clone());
            let mut one = like.clone();
            (one.id, one.name) = (name.to_string(), name.to_string());
            one
        });
        shown.managers[0].servers = servers.collect();
    });
}

#[gpui_kit::test]
fn a_list_that_changes_during_a_drag_loses_no_server(cx: &mut TestAppContext) {
    let run = laid(cx, "a b c d");
    let to = on(&run, cx, &tile("a"), UPPER);
    hold(&run, cx, &tile("c"), to);
    list(&run, cx, &["a", "b", "c", "d", "e"]);
    let_go(&run, cx, to);
    assert_eq!(shape(&run, cx), "c a b d e");
    // The one it was to go into is gone.
    let to = on(&run, cx, &tile("b"), MIDDLE);
    hold(&run, cx, &tile("d"), to);
    list(&run, cx, &["a", "c", "d", "e"]);
    let_go(&run, cx, to);
    assert_eq!(shape(&run, cx), "c a d e");
    // The one that is dragged is gone, and the copy of it with it.
    let to = on(&run, cx, &tile("c"), UPPER);
    hold(&run, cx, &tile("e"), to);
    list(&run, cx, &["a", "c", "d"]);
    assert_eq!(marks(&run, cx), 0);
    let_go(&run, cx, to);
    assert_eq!(shape(&run, cx), "c a d");
    assert_eq!(run.page(cx), Page::Home);
}

/// The owner hides the last server of a folder while the friend types its name.
#[gpui_kit::test]
fn a_name_is_not_kept_for_a_folder_that_goes_while_it_is_typed(cx: &mut TestAppContext) {
    for part in ["folder-모드팩", "home-group-모드팩"] {
        let run = laid(cx, "a 모드팩[b] c");
        right_click(&run, cx, part);
        run.click_id(cx, "menu-rename");
        run.input(cx, "겨울");
        list(&run, cx, &["a", "c"]);
        assert!(!run.shows(cx, "폴더 이름"), "{part}");
        assert_eq!(shape(&run, cx), "a c");
        run.press(cx, "enter");
        assert!(run.asked().is_empty());
        // Shown again it is where it was, by the name it had.
        list(&run, cx, &["a", "b", "c"]);
        assert_eq!(shape(&run, cx), "a 모드팩[b] c");
    }
}

#[gpui_kit::test]
fn servers_of_two_managers_with_one_id_are_two(cx: &mut TestAppContext) {
    let run = laid(cx, "a b");
    run.change(cx, |shown| {
        let mut other = shown.managers[0].clone();
        other.host = [2; 32];
        other.servers.truncate(1);
        other.servers[0].name = "다른 a".into();
        shown.managers.push(other);
    });
    let other = Id {
        host: [2; 32],
        server: "a".into(),
    };
    let tile_of_other = format!("server-{}", other.key());
    drag(&run, cx, &tile_of_other, &tile("a"), UPPER);
    cx.read(|cx| {
        let layout = run.launcher.read(cx).layout();
        assert_eq!(layout.servers(), [&other.key(), &key("a"), &key("b")]);
    });
    assert_ne!(other.key(), key("a"));
    let pressed = SharedString::from(tile_of_other);
    run.step(cx, |window, cx| window.click(pressed, cx));
    assert_eq!(run.page(cx), Page::Server(other));
}

// Home

#[gpui_kit::test]
fn home_has_the_order_of_the_rail_with_folders_as_headings(cx: &mut TestAppContext) {
    let run = small(cx, "folders");
    let top = |cx: &mut TestAppContext, part: &str| bounds(&run, cx, part).top();
    let row = |server: &str| format!("home-row-{}", key(server));
    // Also what is in a folder that is closed in the rail.
    let order = [
        row("lab"),
        row("oak"),
        "home-group-group-past".into(),
        row("s0"),
        row("s4"),
        row("s5"),
        row("s6"),
        "home-group-group-mods".into(),
        row("s7"),
        row("s11"),
        row("s12"),
    ];
    let tops: Vec<Pixels> = order.iter().map(|part| top(cx, part)).collect();
    assert!(tops.is_sorted(), "{tops:?}");
    // What is looked for is found in folders, and those without any go.
    run.click(cx, "서버 찾기");
    run.input(cx, "모드 연습 1기");
    assert!(has(&run, cx, &row("s7")) && has(&run, cx, "home-group-group-mods"));
    assert!(!has(&run, cx, "home-group-group-past") && !has(&run, cx, &row("lab")));
}

/// Without a folder home looks as it did before there were any.
#[gpui_kit::test]
fn home_without_folders_is_one_card(cx: &mut TestAppContext) {
    let run = small(cx, "home");
    let cards = super::looks::grounds(&run, cx, color::CARD);
    // The field above it is of the same colour.
    let cards = cards.iter().filter(|card| card.size.width > px(500.));
    assert_eq!(cards.count(), 1);
}

// Moving and standing still

fn asks_for_frames(run: &Run, cx: &mut TestAppContext) -> bool {
    let window = run.window(cx);
    cx.update_window(window, |_, window, cx| {
        window.simulate_next_frame(cx);
        window.render_frame(cx);
        window.simulate_next_frame(cx) > 0
    })
    .unwrap()
}

#[gpui_kit::test]
fn a_folder_opens_and_what_is_below_glides(cx: &mut TestAppContext) {
    let run = laid(cx, "a -모드팩[b c] d");
    cx.update(|cx| cx.set_reduce_motion(false));
    let below = |cx: &mut TestAppContext| bounds(&run, cx, &tile("d")).top();
    let closed = below(cx);
    run.click_id(cx, "folder-모드팩");
    run.wait(cx, 60);
    let between = below(cx);
    run.wait(cx, 1000);
    let open = below(cx);
    assert!(
        closed < between && between < open,
        "{closed:?} {between:?} {open:?}"
    );
    assert!(!asks_for_frames(&run, cx), "it rests");
    // Without motion it is there at once.
    cx.update(|cx| cx.set_reduce_motion(true));
    run.click_id(cx, "folder-모드팩");
    assert_eq!(below(cx), closed);
}

#[gpui_kit::test]
fn nothing_moves_while_the_rail_stands_still(cx: &mut TestAppContext) {
    for variant in ["folders", "folder-open", "folder-drag", "folder-make"] {
        let run = small(cx, variant);
        cx.update(|cx| cx.set_reduce_motion(false));
        run.wait(cx, 2000);
        assert!(!asks_for_frames(&run, cx), "{variant}");
    }
}

#[gpui_kit::test]
fn the_demos_show_what_they_are_called(cx: &mut TestAppContext) {
    let run = small(cx, "folder-open");
    let list = of_id(&run, cx, "servers");
    let head = bounds(&run, cx, &folder("group-mods"));
    assert!(head.top() >= list.top() && head.bottom() < list.top() + px(80.));
    for variant in ["folder-drag", "folder-make"] {
        let run = small(cx, variant);
        assert_eq!(marks(&run, cx), 1, "{variant}");
    }
}
