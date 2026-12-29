//! How the pages of the launcher come, and what in them comes, goes and glides.

use gpui_kit::{Background, Pixels, Rgba, px};
use mcsm_ui::tokens::{color, size as sizes};

use super::*;

/// Opens the launcher as `variant`, with the animations on and everything at rest.
fn moving(cx: &mut TestAppContext, variant: &str) -> Run {
    let run = launch_with(cx, variant, Answer::Added, Moved::LeftSome);
    cx.update(|cx| cx.set_reduce_motion(false));
    rest(&run, cx);
    run
}

/// Until what goes on is over, and what begins only once that was drawn.
fn rest(run: &Run, cx: &mut TestAppContext) {
    for _ in 0..2 {
        run.wait(cx, 1000);
        run.step(cx, |_, _| ());
    }
}

fn top(run: &Run, cx: &mut TestAppContext, id: &'static str) -> Pixels {
    run.step(cx, |window, _| window.find(id).bounds().top())
}

fn open(run: &Run, cx: &mut TestAppContext, page: Page) {
    run.launcher
        .update(cx, |launcher, cx| launcher.open(page, cx));
    cx.run_until_parked();
}

fn asks_for_frames(run: &Run, cx: &mut TestAppContext) -> bool {
    let window = run.window(cx);
    cx.update_window(window, |_, window, cx| {
        window.simulate_next_frame(cx);
        window.render_frame(cx);
        window.simulate_next_frame(cx) > 0
    })
    .unwrap()
}

/// Where something of this ground is painted. What is round is painted in pieces that all
/// have the bounds of the whole.
fn painted(
    run: &Run,
    cx: &mut TestAppContext,
    ground: Rgba,
    is_it: impl Fn(gpui_kit::Bounds<Pixels>) -> bool,
) -> Vec<gpui_kit::Bounds<Pixels>> {
    run.step(cx, |window, _| {
        let scale = window.scale_factor();
        let quads = window.painted_quads().into_iter();
        let mut all: Vec<_> = quads
            .filter(|quad| quad.background == Background::from(ground))
            .map(|quad| quad.bounds.map(|part| px(part.0 / scale)))
            .filter(|at| is_it(*at))
            .collect();
        all.dedup();
        all
    })
}

/// That what has this id comes up from below in one movement, while these stand.
fn comes_up(run: &Run, cx: &mut TestAppContext, id: &'static str, stand: &[&'static str]) {
    let first = top(run, cx, id);
    let stood: Vec<_> = stand.iter().map(|id| top(run, cx, id)).collect();
    run.wait(cx, 60);
    let on_its_way = top(run, cx, id);
    rest(run, cx);
    let end = top(run, cx, id);
    assert_eq!(first, end + sizes::ARRIVE, "{id}");
    assert!(first > on_its_way && on_its_way > end, "{id}");
    for (id, stood) in stand.iter().zip(stood) {
        assert_eq!(top(run, cx, id), stood, "{id}");
    }
}

#[gpui_kit::test]
fn each_page_comes_up_below_a_head_that_stands(cx: &mut TestAppContext) {
    let run = moving(cx, "ready");
    open(&run, cx, Page::Home);
    comes_up(&run, cx, "home-list", &["title", "home-count", "home"]);
    open(&run, cx, Page::Server(id("lab")));
    comes_up(&run, cx, "line", &["server-name", "server-state", "home"]);
    open(&run, cx, Page::Settings);
    comes_up(&run, cx, "account", &["title", "settings"]);
}

/// The tabs and what is in them move with the page and not by themselves.
#[gpui_kit::test]
fn another_server_comes_up_once(cx: &mut TestAppContext) {
    let run = moving(cx, "mine");
    run.click(cx, "리소스팩");
    rest(&run, cx);
    for (server, part) in [("oak", "contents-area"), ("lab", "contents-list")] {
        open(&run, cx, Page::Server(id(server)));
        comes_up(&run, cx, part, &["server-name"]);
    }
}

/// The mark of the tabs is that of the new server at once, also where another tab is in
/// front there.
#[gpui_kit::test]
fn with_another_server_nothing_glides_sideways(cx: &mut TestAppContext) {
    let run = moving(cx, "mine");
    let sideways = |cx: &mut TestAppContext| {
        run.step(cx, |window, _| {
            let scale = window.scale_factor();
            let quads = window.painted_quads().into_iter();
            let quads = quads.map(|quad| quad.bounds.map(|part| px(part.0 / scale)));
            // Below the head of the page.
            quads
                .filter(|at| at.left() > sizes::RAIL && at.top() > px(100.))
                .map(|at| (at.left(), at.size.width))
                .collect::<Vec<_>>()
        })
    };
    open(&run, cx, Page::Server(id("oak")));
    run.step(cx, |_, _| ());
    run.wait(cx, 60);
    let first = sideways(cx);
    rest(&run, cx);
    assert_eq!(first, sideways(cx));
}

#[gpui_kit::test]
fn a_tab_comes_up_below_the_tabs_and_the_line(cx: &mut TestAppContext) {
    let run = moving(cx, "ready");
    run.click(cx, "리소스팩");
    comes_up(&run, cx, "contents-area", &["line", "find"]);
    run.launcher.update(cx, |launcher, cx| {
        launcher.choose(mcsm_launcher::app::Tab::Settings, cx)
    });
    cx.run_until_parked();
    comes_up(&run, cx, "folder", &["line"]);
}

#[gpui_kit::test]
fn the_finding_comes_up_below_the_line_and_its_sources_below_its_head(cx: &mut TestAppContext) {
    let run = moving(cx, "ready");
    run.click_id(cx, "find");
    comes_up(&run, cx, "found-back", &["line"]);
    run.click(cx, "CurseForge");
    comes_up(&run, cx, "web-list", &["line", "found-back"]);
    run.press(cx, "escape");
    comes_up(&run, cx, "contents-list", &["line"]);
}

#[gpui_kit::test]
fn the_first_server_comes_up_in_place_of_the_words(cx: &mut TestAppContext) {
    let run = moving(cx, "0");
    let there = Demo::new("home").shown().borrow().clone();
    run.change(cx, |shown| *shown = there);
    comes_up(&run, cx, "home-list", &["title"]);
}

#[gpui_kit::test]
fn the_marks_of_the_rail_glide(cx: &mut TestAppContext) {
    let run = moving(cx, "ready");
    // The white one at the edge of the window, from server to server.
    let white =
        |at: gpui_kit::Bounds<Pixels>| at.left() == px(0.) && at.size.width == sizes::RAIL_MARK.0;
    let mark = |cx: &mut TestAppContext| {
        let marks = painted(&run, cx, color::TEXT, white);
        assert_eq!(marks.len(), 1, "{marks:?}");
        marks[0].top()
    };
    let lab = mark(cx);
    open(&run, cx, Page::Server(id("oak")));
    assert_eq!(mark(cx), lab, "it begins where it was");
    run.wait(cx, 60);
    let between = mark(cx);
    rest(&run, cx);
    let oak = mark(cx);
    assert!(lab < between && between < oak);

    // The ground of the buttons, from home to the settings.
    open(&run, cx, Page::Home);
    rest(&run, cx);
    let side = sizes::ICON_BUTTON_LARGE;
    let ground = |cx: &mut TestAppContext| {
        let is_it = |at: gpui_kit::Bounds<Pixels>| {
            at.right() <= sizes::RAIL && at.size.width == side && at.size.height == side
        };
        let grounds = painted(&run, cx, color::RAISED, is_it);
        assert_eq!(grounds.len(), 1, "{grounds:?}");
        grounds[0].top()
    };
    let home = ground(cx);
    open(&run, cx, Page::Settings);
    assert_eq!(ground(cx), home);
    rest(&run, cx);
    assert_eq!(ground(cx), top(&run, cx, "settings"));
}

#[gpui_kit::test]
fn what_home_shows_of_a_choice_comes_up_and_what_is_typed_changes_at_once(cx: &mut TestAppContext) {
    let run = moving(cx, "40");
    run.click(cx, "켜짐");
    comes_up(&run, cx, "home-list", &["title"]);
    let window = run.window(cx);
    run.click(cx, "서버 찾기");
    rest(&run, cx);
    run.input(cx, "모드");
    assert_eq!(run.window(cx), window);
    let first = top(&run, cx, "home-list");
    rest(&run, cx);
    assert_eq!(first, top(&run, cx, "home-list"));
}

/// A server that is new fades in, in the rail and at home. Those that are there stand.
#[gpui_kit::test]
fn a_new_server_fades_into_the_rail_and_home(cx: &mut TestAppContext) {
    let run = moving(cx, "1");
    let ground = |at: usize| color::SERVER_TILES[at];
    let there = Demo::new("home").shown().borrow().clone();
    let servers = there.managers[0].servers.clone();
    let of = |at: usize| ground(usize::from(servers[at].color.unwrap()));
    let tiles = |cx: &mut TestAppContext, at: usize| painted(&run, cx, of(at), |_| true).len();
    assert_eq!((tiles(cx, 0), tiles(cx, 1)), (2, 0));
    run.change(cx, |shown| *shown = there);
    run.wait(cx, 60);
    assert_eq!((tiles(cx, 0), tiles(cx, 1)), (2, 0), "it is on its way");
    assert!(asks_for_frames(&run, cx));
    rest(&run, cx);
    assert_eq!((tiles(cx, 0), tiles(cx, 1)), (2, 2));
}

/// That what is below a line glides when it comes, from where it was.
fn opens_above(
    run: &Run,
    cx: &mut TestAppContext,
    below: &'static str,
    comes: impl FnOnce(&mut TestAppContext),
) {
    let before = top(run, cx, below);
    comes(cx);
    let first = top(run, cx, below);
    run.wait(cx, 60);
    let between = top(run, cx, below);
    rest(run, cx);
    let end = top(run, cx, below);
    assert_eq!(first, before, "{below}");
    assert!(before < between && between < end, "{below}");
}

#[gpui_kit::test]
fn a_warning_opens_above_the_page_and_closes(cx: &mut TestAppContext) {
    let run = moving(cx, "home");
    let title = top(&run, cx, "title");
    opens_above(&run, cx, "title", |cx| {
        run.change(cx, |shown| shown.managers[0].unsaved = true);
    });
    run.change(cx, |shown| shown.managers[0].unsaved = false);
    assert!(top(&run, cx, "title") > title, "it closes from its height");
    rest(&run, cx);
    assert_eq!(top(&run, cx, "title"), title);

    // One of home does not close over the page that comes after it.
    run.change(cx, |shown| shown.set_aside = true);
    rest(&run, cx);
    open(&run, cx, Page::Settings);
    assert_eq!(top(&run, cx, "title"), title);
}

#[gpui_kit::test]
fn the_search_opens_when_there_are_many_servers(cx: &mut TestAppContext) {
    let run = moving(cx, "home");
    let many = Demo::new("40").shown().borrow().clone();
    opens_above(&run, cx, "home-list", |cx| {
        run.change(cx, |shown| *shown = many);
    });
}

#[gpui_kit::test]
fn the_lines_of_the_settings_open(cx: &mut TestAppContext) {
    let run = moving(cx, "set");
    opens_above(&run, cx, "take-out", |cx| {
        run.click_id(cx, "change-folder");
        cx.simulate_path_prompt_response(|_| Some(vec!["D:/games/lab".into()]));
        cx.run_until_parked();
    });

    // What is recommended comes with the list of the server.
    let run = launch(cx, "set");
    let pack = run.desk.demo.shown().borrow().of[&id("lab")].pack.clone();
    run.change(cx, |shown| {
        shown.of.get_mut(&id("lab")).unwrap().pack = None
    });
    open(&run, cx, Page::Home);
    open(&run, cx, Page::Server(id("lab")));
    run.launcher.update(cx, |launcher, cx| {
        launcher.choose(mcsm_launcher::app::Tab::Settings, cx)
    });
    cx.run_until_parked();
    cx.update(|cx| cx.set_reduce_motion(false));
    rest(&run, cx);
    opens_above(&run, cx, "take-out", |cx| {
        run.change(cx, |shown| {
            shown.of.get_mut(&id("lab")).unwrap().pack = pack
        });
    });
}

#[gpui_kit::test]
fn what_is_said_of_the_version_opens(cx: &mut TestAppContext) {
    let run = moving(cx, "app");
    run.change(cx, |shown| {
        shown.update = mcsm_launcher::shown::Update::Never
    });
    rest(&run, cx);
    // The row keeps its height, and the version makes room in it.
    let before = top(&run, cx, "version");
    run.change(cx, |shown| {
        shown.update = mcsm_launcher::shown::Update::Done("0.4.0".into());
    });
    assert_eq!(top(&run, cx, "version"), before);
    run.wait(cx, 60);
    let between = top(&run, cx, "version");
    rest(&run, cx);
    let end = top(&run, cx, "version");
    assert!(before > between && between > end);
}

/// The list stands on its lower edge, and goes with what it showed.
#[gpui_kit::test]
fn the_downloads_come_up_and_go_with_what_they_showed(cx: &mut TestAppContext) {
    let run = moving(cx, "fetched");
    run.click_id(cx, "downloads");
    let first = top(&run, cx, "download-list");
    rest(&run, cx);
    let end = top(&run, cx, "download-list");
    assert_eq!(first, end + sizes::OPENING);
    run.press(cx, "escape");
    assert!(run.shows(cx, "다운로드 완료"));
    assert!(!run.shows(cx, "받는 파일이 없습니다"));
    // What was under it can be pressed already.
    run.click_id(cx, "home");
    assert_eq!(run.page(cx), Page::Home);
    rest(&run, cx);
    assert!(!run.shows(cx, "받는 파일 목록"));
}

#[gpui_kit::test]
fn the_bars_go_to_their_new_value_and_close_with_the_download(cx: &mut TestAppContext) {
    let run = moving(cx, "down");
    run.click_id(cx, "downloads");
    rest(&run, cx);
    // The one in the line and the one in the list.
    let widths = |cx: &mut TestAppContext| -> Vec<Pixels> {
        let is_bar = |at: gpui_kit::Bounds<Pixels>| at.size.height == sizes::BAR;
        let bars = painted(&run, cx, color::BAR, is_bar);
        bars.into_iter().map(|at| at.size.width).collect()
    };
    let before = widths(cx);
    assert_eq!(before.len(), 2);
    run.change(cx, |shown| {
        let Some(Step::Fetching(bytes)) = shown.doing.as_mut().map(|doing| &mut doing.step) else {
            unreachable!()
        };
        bytes.done = bytes.total * 9 / 10;
    });
    assert_eq!(widths(cx), before);
    run.wait(cx, 60);
    let between = widths(cx);
    rest(&run, cx);
    let end = widths(cx);
    for at in 0..2 {
        assert!(before[at] < between[at] && between[at] < end[at]);
    }

    let high = |cx: &mut TestAppContext| {
        run.step(cx, |window, _| {
            window.find("download-list").bounds().size.height
        })
    };
    let with_bar = high(cx);
    run.change(cx, |shown| {
        shown.doing = None;
        shown.fetched = vec![id("lab")];
    });
    assert_eq!(high(cx), with_bar, "the bar closes");
    rest(&run, cx);
    assert!(high(cx) < with_bar);
}

/// Nobody waits for a movement.
#[gpui_kit::test]
fn a_press_during_a_movement_counts_at_once(cx: &mut TestAppContext) {
    let run = moving(cx, "ready");
    open(&run, cx, Page::Home);
    // The page has only begun to come.
    run.click(cx, "모드 실험실 플레이");
    assert_eq!(run.asked(), ["press lab 플레이"]);
    run.click(cx, "리소스팩");
    run.click(cx, "모드");
    run.click_id(cx, "find");
    assert!(run.shows(cx, "Modrinth"));
    run.click_id(cx, "settings");
    run.click(cx, "로그아웃");
}

/// Each page, and what goes on beside a game.
#[gpui_kit::test]
fn nothing_asks_for_a_frame_while_nothing_moves(cx: &mut TestAppContext) {
    let run = moving(cx, "mine");
    for page in [
        Page::Home,
        Page::Server(id("lab")),
        Page::Settings,
        Page::Server(id("oak")),
    ] {
        open(&run, cx, page.clone());
        assert!(asks_for_frames(&run, cx), "{page:?} comes");
        rest(&run, cx);
        assert!(!asks_for_frames(&run, cx), "{page:?} at rest");
    }
    for variant in [
        "set",
        "find",
        "find-web",
        "40",
        "mine-many",
        "crash",
        "broken",
        "set-aside",
        "elsewhere-play",
        "play",
    ] {
        let run = moving(cx, variant);
        assert!(!asks_for_frames(&run, cx), "{variant}");
        run.click_id(cx, "downloads");
        rest(&run, cx);
        assert!(!asks_for_frames(&run, cx), "the downloads over {variant}");
    }

    // Beside a game players come and go, which is no movement. Without a window there is
    // nothing to draw.
    let run = moving(cx, "play");
    run.change(cx, |shown| {
        shown.managers[0].servers[0].card.as_mut().unwrap().online = 4;
    });
    assert!(!asks_for_frames(&run, cx));
    let windows = cx.windows().len();
    run.close(cx);
    assert!(run.has_window(cx).is_none() && !run.quits(cx));
    assert_eq!(cx.windows().len(), windows - 1);
}

/// Only what is seen of it is drawn, so what is new stands at once.
#[gpui_kit::test]
fn a_long_list_changes_at_once(cx: &mut TestAppContext) {
    let run = moving(cx, "mine-many");
    drop_on(&run, cx, "contents-area", &["new.jar"]);
    run.launcher.update(cx, |_, cx| cx.notify());
    let first = top(&run, cx, "contents-list");
    rest(&run, cx);
    assert_eq!(first, top(&run, cx, "contents-list"));
}

/// The switch of Windows for animations.
#[gpui_kit::test]
fn without_animations_everything_is_there_at_once(cx: &mut TestAppContext) {
    let run = moving(cx, "ready");
    cx.update(|cx| cx.set_reduce_motion(true));
    for (page, part) in [
        (Page::Home, "home-list"),
        (Page::Server(id("oak")), "line"),
        (Page::Settings, "account"),
    ] {
        open(&run, cx, page);
        let first = top(&run, cx, part);
        assert!(!asks_for_frames(&run, cx), "{part}");
        rest(&run, cx);
        assert_eq!(top(&run, cx, part), first);
    }
    run.click_id(cx, "downloads");
    let first = top(&run, cx, "download-list");
    assert!(!asks_for_frames(&run, cx));
    rest(&run, cx);
    assert_eq!(top(&run, cx, "download-list"), first);
    run.press(cx, "escape");
    assert!(!run.shows(cx, "받는 파일 목록"));
}
