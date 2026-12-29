//! The performance page against a backend that only remembers what it was
//! asked. Nothing here touches the disk, the network or a server.

use std::{
    rc::Rc,
    time::{Duration, SystemTime},
};

use gpui_kit::{
    AnyWindowHandle, App, AppContext as _, Bounds, Entity, InputEvent as _, Modifiers,
    MouseMoveEvent, Pixels, Point, TestAppContext, VisualTestContext, Window, point, px, size,
    test::{TestQueryExt as _, TestWindowExt as _},
};
use mcsm_core::{
    metrics::{FolderSize, Net, Overview, Usage},
    net_agent::{NetState, NoNet},
    run::RunState,
};
use mcsm_manager::{
    AppModel, Desktop, Notification, Page,
    demo::DemoBackend,
    open_main_window,
    pages::performance::{file_size, net_top, peak, rate, traffic_size},
};
use mcsm_ui::tokens::size as sizes;
use serde_json::Value;

const OAK: &str = "oak";
const LAB: &str = "lab";
/// Traffic counts in thousands, files and drives in 1024.
const MB: u64 = 1_000_000;
const MIB: u64 = 1024 * 1024;
const GIB: u64 = 1024 * MIB;

#[derive(Default)]
struct FakeDesktop;

impl Desktop for FakeDesktop {
    fn quit(&self, _: &mut App) {}
    fn notify(&self, _: Notification) {}
    fn set_live(&self, _: usize) {}
    fn has_tray(&self) -> bool {
        true
    }
    fn minimize(&self, _: &mut Window) {}
}

struct Run {
    backend: Rc<DemoBackend>,
    model: Entity<AppModel>,
}

/// The app with `backend`, on its performance page.
fn launch(cx: &mut TestAppContext, backend: DemoBackend) -> Run {
    cx.update(mcsm_ui::init);
    cx.update(|cx| cx.set_reduce_motion(true));
    let backend = Rc::new(backend);
    let desktop = Rc::new(FakeDesktop);
    let model = cx.update(|cx| {
        let model = AppModel::launch(backend.clone(), desktop, cx);
        open_main_window(&model, cx);
        model
    });
    cx.run_until_parked();
    let run = Run { backend, model };
    let window = run.open(cx);
    cx.update_window(window, |_, window, _| window.activate_window())
        .unwrap();
    cx.run_until_parked();
    run.click(cx, "성능");
    run
}

fn mockup(cx: &mut TestAppContext) -> Run {
    launch(cx, DemoBackend::mockup())
}

impl Run {
    fn open(&self, cx: &mut TestAppContext) -> AnyWindowHandle {
        let window = cx.read(|cx| self.model.read(cx).window());
        window.expect("the window is open")
    }

    /// Runs `f` on a freshly drawn frame, then lets deferred work finish.
    fn step<R>(&self, cx: &mut TestAppContext, f: impl FnOnce(&mut Window, &mut App) -> R) -> R {
        let window = self.open(cx);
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

    /// By its place in the menu: a section of the settings is called "성능" too.
    fn to_performance(&self, cx: &mut TestAppContext) {
        self.step(cx, |window, cx| window.click(("nav", 1usize), cx));
    }

    fn click(&self, cx: &mut TestAppContext, name: &str) {
        self.step(cx, |window, cx| {
            let found = window
                .try_find_by_label(name)
                .unwrap_or_else(|| panic!("nothing is called {name}"));
            let id = found.path().last().unwrap().clone();
            window.click(id, cx);
        });
    }

    fn press(&self, cx: &mut TestAppContext, key: &str) {
        self.step(cx, |window, cx| window.press(key, cx));
    }

    /// What the element of this id is read as, if it is there.
    fn text(&self, cx: &mut TestAppContext, id: &'static str) -> Option<String> {
        self.step(cx, |window, _| {
            window
                .try_find(id)
                .and_then(|found| found.label().map(str::to_owned))
        })
    }

    #[track_caller]
    fn says(&self, cx: &mut TestAppContext, id: &'static str, expected: &str) {
        assert_eq!(self.text(cx, id).as_deref(), Some(expected), "{id}");
    }

    #[track_caller]
    fn silent(&self, cx: &mut TestAppContext, id: &'static str) {
        assert_eq!(self.text(cx, id), None, "{id}");
    }

    /// Whether drawing the page asks for another frame.
    fn asks_for_frames(&self, cx: &mut TestAppContext) -> bool {
        let window = self.open(cx);
        cx.update_window(window, |_, window, cx| {
            window.simulate_next_frame(cx);
            window.render_frame(cx);
            window.simulate_next_frame(cx) > 0
        })
        .unwrap()
    }

    fn set_overview(&self, cx: &mut TestAppContext, id: &str, overview: Overview) {
        self.backend.set_overview(id, overview);
        cx.run_until_parked();
    }

    fn set_state(&self, cx: &mut TestAppContext, id: &str, state: RunState) {
        self.backend.set_state(id, state);
        cx.run_until_parked();
    }

    fn overview(&self, cx: &mut TestAppContext, id: &str) -> Overview {
        cx.read(|cx| {
            let model = self.model.read(cx);
            let item = model.servers().iter().find(|item| item.id == id).unwrap();
            item.view().unwrap().overview.clone()
        })
    }

    fn page(&self, cx: &mut TestAppContext) -> Page {
        cx.read(|cx| self.model.read(cx).page())
    }

    fn bounds(&self, cx: &mut TestAppContext, id: &'static str) -> Bounds<Pixels> {
        self.step(cx, |window, _| window.find(id).bounds())
    }

    /// Where `step` is on a curve, in the window.
    fn at(&self, cx: &mut TestAppContext, curve: &'static str, step: usize) -> Point<Pixels> {
        let bounds = self.bounds(cx, curve);
        // A pixel short of the edge, which is outside.
        point(
            bounds.left() + (bounds.size.width - px(1.)) * (step as f32 / 59.),
            bounds.top() + px(48.),
        )
    }

    /// Moves the mouse there, as a user would.
    fn move_to(&self, cx: &mut TestAppContext, position: Point<Pixels>) {
        self.step(cx, |window, cx| {
            window.dispatch_event(
                MouseMoveEvent {
                    position,
                    pressed_button: None,
                    modifiers: Modifiers::default(),
                }
                .to_platform_input(),
                cx,
            );
        });
    }

    fn resize(&self, cx: &mut TestAppContext, width: f32, height: f32) {
        let window = self.open(cx);
        cx.simulate_window_resize(window, size(px(width), px(height)));
        cx.run_until_parked();
    }

    /// The accessibility tree of a new frame.
    fn tree(&self, cx: &mut TestAppContext) -> Value {
        let window = self.open(cx);
        VisualTestContext::from_window(window, cx).simulate_accessibility_activation();
        cx.run_until_parked();
        self.step(cx, |window, _| {
            serde_json::from_str(&window.debug_a11y_tree_json().unwrap()).unwrap()
        })
    }

    /// What assistive technology is told of the node with a name that starts so.
    fn node(&self, cx: &mut TestAppContext, start: &str) -> Value {
        fn find<'a>(value: &'a Value, start: &str) -> Option<&'a Value> {
            match value {
                Value::Object(map) => {
                    let aria = map.get("aria");
                    let label = aria.and_then(|aria| aria.get("label"));
                    if label
                        .and_then(Value::as_str)
                        .is_some_and(|label| label.starts_with(start))
                    {
                        return aria;
                    }
                    map.values().find_map(|value| find(value, start))
                }
                Value::Array(list) => list.iter().find_map(|value| find(value, start)),
                _ => None,
            }
        }
        let tree = self.tree(cx);
        find(&tree, start)
            .unwrap_or_else(|| panic!("nothing starts with {start}"))
            .clone()
    }

    /// Presses Tab until the element whose name starts so has the focus.
    fn tab_to(&self, cx: &mut TestAppContext, id: &'static str) {
        for _ in 0..40 {
            self.press(cx, "tab");
            if self.step(cx, |window, _| window.find(id).focused() == Some(true)) {
                return;
            }
        }
        panic!("Tab does not reach {id}");
    }
}

// What the brief names

#[test]
fn units() {
    // The network counts in thousands.
    assert_eq!(rate(0), "0 KB/s");
    assert_eq!(rate(640_000), "640 KB/s");
    assert_eq!(rate(1_800_000), "1.8 MB/s");
    assert_eq!(traffic_size(2_400_000_000), "2.4 GB");
    assert_eq!(traffic_size(212_000_000_000), "212 GB");
    assert_eq!(traffic_size(240 * MB), "240 MB");
    // Files, folders and drives count in 1024, as Explorer does.
    assert_eq!(file_size(2_400_000_000), "2.2 GB");
    assert_eq!(file_size(212 * GIB), "212 GB");
    assert_eq!(file_size(310 * MIB), "310 MB");
    assert_eq!(file_size(1945 * MIB), "1.9 GB");
    assert_eq!(file_size(0), "0 KB");
    assert_eq!(file_size(1), "1 KB");
    // Nothing is rounded to a whole of the next unit and written in this one.
    assert_eq!(rate(999_600), "1.0 MB/s");
    assert_eq!(traffic_size(999_600_000), "1.0 GB");
    assert_eq!(traffic_size(99_960_000_000), "100 GB");
    assert_eq!(file_size(MIB - 1), "1 MB");
    assert_eq!(file_size(GIB - 1), "1.0 GB");
    // A rate stays short, however fast.
    assert_eq!(rate(99_900_000), "99.9 MB/s");
    assert_eq!(rate(99_960_000), "100 MB/s");
    assert_eq!(rate(999_400_000), "999 MB/s");
    assert_eq!(rate(999_600_000), "1.0 GB/s");
    assert_eq!(rate(2_500_000_000), "2.5 GB/s");
    // No server gets there, so only the width counts.
    assert_eq!(rate(999_400_000_000), "999 GB/s");
    assert_eq!(rate(999_600_000_000), "999 GB/s");
    assert_eq!(rate(u64::MAX), "999 GB/s");
}

#[test]
fn highest_value_and_when() {
    let mut values = [None; 60];
    assert_eq!(peak(&values), None);
    values[40] = Some(92.);
    values[50] = Some(10.);
    values[59] = Some(f32::NAN);
    assert_eq!(peak(&values), Some((92., 19)));
    // The latest of two that are as high.
    values[55] = Some(92.);
    assert_eq!(peak(&values), Some((92., 4)));
}

#[gpui_kit::test]
fn four_cards_at_once(cx: &mut TestAppContext) {
    let run = mockup(cx);
    run.resize(cx, 940., 600.);
    // With all five parts of the folder, which is the most there is.
    let mut overview = run.overview(cx, OAK);
    overview.space.folder.other = 40 * MIB;
    run.set_overview(cx, OAK, overview);
    let page = Bounds::new(point(px(0.), px(0.)), size(px(940.), px(600. - 24.)));
    for id in [
        "cpu-title",
        "cpu-now",
        "cpu-line",
        "memory-title",
        "memory-now",
        "memory-line",
        "disk-title",
        "disk-now",
        "split-bar",
        "disk-line",
        "net-title",
        "net-up",
        "net-down",
        "net-line",
    ] {
        let at = run.bounds(cx, id);
        assert!(
            at.top() >= page.top() && at.bottom() <= page.bottom() && at.right() <= page.right(),
            "{id} is at {at:?}"
        );
        assert!(at.size.height > px(0.), "{id} is at {at:?}");
    }
    run.says(cx, "cpu-title", "CPU");
    run.says(cx, "memory-title", "메모리");
    run.says(cx, "disk-title", "디스크");
    run.says(cx, "net-title", "네트워크");
}

#[gpui_kit::test]
fn the_four_cards_are_of_one_size(cx: &mut TestAppContext) {
    let run = mockup(cx);
    for (width, height) in [(1600., 1000.), (1100., 720.), (940., 600.)] {
        run.resize(cx, width, height);
        let cards: Vec<_> = ["cpu-card", "memory-card", "disk-card", "net-card"]
            .map(|id| run.bounds(cx, id).size)
            .to_vec();
        assert!(cards.iter().all(|size| *size == cards[0]), "{cards:?}");
    }
}

#[gpui_kit::test]
fn cpu_peak_line(cx: &mut TestAppContext) {
    let run = mockup(cx);
    run.says(cx, "cpu-now", "23%");
    run.says(cx, "cpu-note", "최근 10분");
    run.says(cx, "cpu-line", "가장 높았을 때 92%, 3분 10초 전");
    run.says(cx, "memory-now", "4.1 GB");
    run.says(cx, "memory-line", "이 PC에는 5.2 GB가 남아 있습니다");
    // One sentence below the curve, and no word on how Java takes memory.
    run.silent(cx, "memory-java");
}

#[gpui_kit::test]
fn disk_shows_folder_parts(cx: &mut TestAppContext) {
    let run = mockup(cx);
    run.says(cx, "disk-note", "서버 폴더 크기");
    run.says(cx, "disk-now", "2.4 GB");
    run.says(cx, "disk-line", "드라이브에 212 GB가 남아 있습니다");
    run.says(
        cx,
        "split-bar",
        "월드 1.9 GB, 서버 파일 310 MB, 플러그인 120 MB, 기록 85 MB",
    );

    // A server with mods says so, and what is empty is not listed.
    run.click(cx, "모드 실험실, 꺼짐");
    run.click(cx, "성능");
    let mut overview = run.overview(cx, LAB);
    overview.space.folder = FolderSize {
        world: 1945 * MIB,
        server: 0,
        content: 120 * MIB,
        logs: 0,
        other: 5 * MIB,
    };
    run.set_overview(cx, LAB, overview);
    run.says(cx, "split-bar", "월드 1.9 GB, 모드 120 MB, 그 밖 5 MB");
}

#[gpui_kit::test]
fn network_is_this_server(cx: &mut TestAppContext) {
    let run = mockup(cx);
    run.says(cx, "net-note", "이 서버");
    run.says(cx, "net-up-name", "보내기");
    run.says(cx, "net-up", "640 KB/s");
    run.says(cx, "net-down-name", "받기");
    run.says(cx, "net-down", "85 KB/s");
    run.says(cx, "net-line", "켠 뒤로 보낸 양 1.8 GB, 받은 양 240 MB");
    run.silent(cx, "net-udp");
}

#[gpui_kit::test]
fn network_unsupported(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::unsupported_mockup());
    run.says(
        cx,
        "net-why",
        "이 Java로는 잴 수 없습니다. Adoptium으로 바꾸면 보입니다",
    );
    for id in ["net-up", "net-down", "net-line", "net-now"] {
        run.silent(cx, id);
    }
    // The rest is as ever.
    run.says(cx, "cpu-now", "23%");
    run.click(cx, "Java 바꾸기");
    assert_eq!(run.page(cx), Page::Settings);

    // Nothing yet.
    run.to_performance(cx);
    let mut overview = run.overview(cx, OAK);
    overview.net = NetState::Waiting;
    run.set_overview(cx, OAK, overview);
    run.says(cx, "net-now", "재는 중");
    for id in ["net-why", "net-up", "net-down", "net-line"] {
        run.silent(cx, id);
    }
}

#[gpui_kit::test]
fn only_the_card_pointed_at_tells_of_that_time(cx: &mut TestAppContext) {
    let run = mockup(cx);
    // What the cards say of now.
    let now = |cx: &mut TestAppContext, but: &str| {
        for (card, texts) in [
            ("cpu", [("cpu-now", "23%"), ("cpu-note", "최근 10분")]),
            (
                "memory",
                [("memory-now", "4.1 GB"), ("memory-note", "최근 10분")],
            ),
            ("net", [("net-up", "640 KB/s"), ("net-note", "이 서버")]),
        ] {
            if card != but {
                for (id, text) in texts {
                    run.says(cx, id, text);
                }
            }
        }
    };
    now(cx, "");
    let at = run.at(cx, "perf-cpu-oak", 40);
    run.move_to(cx, at);
    run.says(cx, "cpu-now", "92%");
    run.says(cx, "cpu-note", "3분 10초 전");
    now(cx, "cpu");
    // Straight from one curve to another, without a gap between them.
    let at = run.at(cx, "perf-memory-oak", 40);
    run.move_to(cx, at);
    run.says(cx, "memory-now", "3.8 GB");
    run.says(cx, "memory-note", "3분 10초 전");
    now(cx, "memory");
    let at = run.at(cx, "perf-net-oak", 40);
    run.move_to(cx, at);
    run.says(cx, "net-up", "600 KB/s");
    run.says(cx, "net-down", "60 KB/s");
    run.says(cx, "net-note", "이 서버, 3분 10초 전");
    now(cx, "net");
    run.says(cx, "disk-now", "2.4 GB");
    run.says(cx, "disk-note", "서버 폴더 크기");

    run.move_to(cx, point(px(0.), px(0.)));
    now(cx, "");
}

#[gpui_kit::test]
fn the_curves_move_to_what_is_read_next(cx: &mut TestAppContext) {
    let run = mockup(cx);
    cx.update(|cx| cx.set_reduce_motion(false));
    assert!(!run.asks_for_frames(cx), "nothing has changed yet");
    let settle = |cx: &mut TestAppContext| {
        cx.executor().advance_clock(Duration::from_millis(600));
        run.step(cx, |_, _| ());
        assert!(!run.asks_for_frames(cx), "after its time");
    };
    let read = |cx: &mut TestAppContext, cpu: f32| {
        let mut overview = run.overview(cx, OAK);
        overview.history[59].as_mut().unwrap().cpu = cpu;
        run.set_overview(cx, OAK, overview);
    };

    read(cx, 60.);
    assert!(run.asks_for_frames(cx), "new values");
    settle(cx);

    // A step is over, though the values are as they were.
    let mut overview = run.overview(cx, OAK);
    overview.history.rotate_left(1);
    overview.history[59] = overview.history[58];
    overview.history_step += 1;
    run.set_overview(cx, OAK, overview);
    assert!(run.asks_for_frames(cx), "a step");
    settle(cx);

    // A new run is shown at once, also one whose steps are as many as those of
    // the last were.
    let mut overview = run.overview(cx, OAK);
    overview.history_run += 1;
    overview.history[..59].fill(None);
    overview.history[59].as_mut().unwrap().cpu = 5.;
    run.set_overview(cx, OAK, overview);
    assert!(!run.asks_for_frames(cx), "a new run");

    // So is what came while the page was away.
    run.click(cx, "현황");
    read(cx, 10.);
    run.click(cx, "성능");
    // The page itself has come before a curve would have moved.
    cx.executor().advance_clock(mcsm_ui::tokens::motion::MOVE);
    assert!(!run.asks_for_frames(cx), "a page that was away");
    read(cx, 80.);
    assert!(run.asks_for_frames(cx));
}

#[gpui_kit::test]
fn stopped_server_keeps_history(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::stopped_mockup());
    run.says(cx, "cpu-now", "꺼짐");
    run.says(cx, "memory-now", "꺼짐");
    run.says(cx, "net-now", "꺼짐");
    run.silent(cx, "net-up");
    run.says(cx, "disk-now", "2.4 GB");
    run.says(cx, "cpu-line", "가장 높았을 때 92%, 3분 10초 전");

    // The curves are there, broken off where the server was off.
    let history = run.overview(cx, OAK).history;
    assert!(history[45].is_some() && history[46..].iter().all(Option::is_none));
    for curve in ["perf-cpu-oak", "perf-memory-oak", "perf-net-oak"] {
        run.bounds(cx, curve);
    }
    let at = run.at(cx, "perf-cpu-oak", 40);
    run.move_to(cx, at);
    run.says(cx, "cpu-now", "92%");
    let at = run.at(cx, "perf-net-oak", 40);
    run.move_to(cx, at);
    run.says(cx, "net-up", "600 KB/s");
    let at = run.at(cx, "perf-cpu-oak", 50);
    run.move_to(cx, at);
    run.says(cx, "cpu-now", "—");
    run.says(cx, "memory-now", "꺼짐");
    let at = run.at(cx, "perf-memory-oak", 50);
    run.move_to(cx, at);
    run.says(cx, "memory-now", "—");
    let at = run.at(cx, "perf-net-oak", 50);
    run.move_to(cx, at);
    run.says(cx, "net-up", "—");
    run.says(cx, "net-down", "—");
}

// The decisions

#[gpui_kit::test]
fn sums_that_are_not_all_say_at_least(cx: &mut TestAppContext) {
    let run = mockup(cx);
    let cases = [
        // All there was is rounded to the nearest, the least there was down.
        (true, 239_600_000, 1_999_999_999, "240 MB", "2.0 GB"),
        (
            false,
            239_600_000,
            1_999_999_999,
            "239 MB 이상",
            "1.9 GB 이상",
        ),
        (false, 999_999, 999_999_999, "999 KB 이상", "999 MB 이상"),
        (false, MB, 1_000_000_000, "1 MB 이상", "1.0 GB 이상"),
        (
            false,
            99_999_999_999,
            100_999_999_999,
            "99.9 GB 이상",
            "100 GB 이상",
        ),
        (false, 1_999, 2_000_000, "1 KB 이상", "2 MB 이상"),
        // Less than one of the smallest unit is not at least one of it.
        (false, 1, 999, "1 KB 미만", "1 KB 미만"),
        (false, 0, 1_000, "0 KB 이상", "1 KB 이상"),
        (true, 999, 999_600, "1 KB", "1 MB"),
    ];
    for (complete, up, down, sent, received) in cases {
        let mut overview = run.overview(cx, OAK);
        overview.net = NetState::Measuring {
            rate: None,
            total: Net { up, down },
            complete,
        };
        run.set_overview(cx, OAK, overview);
        run.says(
            cx,
            "net-line",
            &format!("켠 뒤로 보낸 양 {sent}, 받은 양 {received}"),
        );
    }
    // After a gap there is no rate, and no zero in its place.
    run.says(cx, "net-up", "—");
    run.says(cx, "net-down", "—");
}

#[gpui_kit::test]
fn each_reason_is_told_in_its_own_words(cx: &mut TestAppContext) {
    let run = mockup(cx);
    let cases = [
        (
            NoNet::Options,
            "이 서버의 Java 옵션과 함께 쓸 수 없어 재지 못합니다",
            Some("Java 옵션 바꾸기"),
        ),
        (
            NoNet::Failed,
            "이번에는 재지 못했습니다. 서버를 다시 켜면 다시 잽니다",
            None,
        ),
    ];
    for (why, text, button) in cases {
        run.to_performance(cx);
        let mut overview = run.overview(cx, OAK);
        overview.net = NetState::Unsupported(why);
        run.set_overview(cx, OAK, overview);
        run.says(cx, "net-why", text);
        assert_eq!(run.text(cx, "net-fix").as_deref(), button);
        if let Some(button) = button {
            run.click(cx, button);
            assert_eq!(run.page(cx), Page::Settings);
        }
    }
}

#[gpui_kit::test]
fn what_is_not_known_yet_is_no_zero(cx: &mut TestAppContext) {
    let run = mockup(cx);
    run.set_overview(cx, OAK, Overview::default());
    run.says(cx, "disk-now", "세는 중");
    run.silent(cx, "split-bar");
    run.says(
        cx,
        "disk-line",
        "드라이브의 남은 공간은 아직 알 수 없습니다",
    );
    run.says(
        cx,
        "memory-line",
        "이 PC의 남은 메모리는 아직 알 수 없습니다",
    );
    run.says(cx, "cpu-line", "아직 기록이 없습니다");
    // It runs, and was not looked at yet.
    run.says(cx, "cpu-now", "—");
    run.says(cx, "memory-now", "—");
    run.says(cx, "net-now", "재는 중");
}

#[gpui_kit::test]
fn another_server_changes_the_whole_page_at_once(cx: &mut TestAppContext) {
    let run = mockup(cx);
    let at = run.at(cx, "perf-cpu-oak", 40);
    run.move_to(cx, at);
    run.says(cx, "cpu-now", "92%");

    run.click(cx, "모드 실험실, 꺼짐");
    run.click(cx, "성능");
    for id in ["cpu-now", "memory-now", "net-now"] {
        run.says(cx, id, "꺼짐");
    }
    run.says(cx, "cpu-note", "최근 10분");
    run.says(cx, "net-note", "이 서버");
    run.says(cx, "disk-now", "세는 중");
    run.silent(cx, "net-line");
    run.silent(cx, "net-up");
    run.bounds(cx, "perf-cpu-lab");
    assert!(run.step(cx, |window, _| window.try_find("perf-cpu-oak").is_none()));
}

#[gpui_kit::test]
fn a_crashed_server_is_off(cx: &mut TestAppContext) {
    let run = mockup(cx);
    // One that stops still runs.
    run.set_state(
        cx,
        OAK,
        RunState::Stopping {
            since: SystemTime::now() - Duration::from_secs(3),
            overdue: false,
        },
    );
    run.says(cx, "cpu-now", "23%");
    run.set_state(
        cx,
        OAK,
        RunState::Crashed {
            code: Some(1),
            report: None,
        },
    );
    run.says(cx, "cpu-now", "꺼짐");
}

#[gpui_kit::test]
fn the_curves_work_with_the_keyboard(cx: &mut TestAppContext) {
    let run = mockup(cx);
    run.tab_to(cx, "perf-cpu-oak");
    for _ in 0..19 {
        run.press(cx, "left");
    }
    run.says(cx, "cpu-now", "92%");
    run.says(cx, "memory-now", "4.1 GB");
    run.says(cx, "net-note", "이 서버");
    let node = run.node(cx, "CPU 최근 10분");
    assert_eq!(
        node["value"].as_str(),
        Some("3분 10초 전, 92%"),
        "what is read of the step: {node}"
    );

    // Going on to the next curve lets the step go.
    run.tab_to(cx, "perf-memory-oak");
    run.says(cx, "cpu-note", "최근 10분");
    run.press(cx, "home");
    run.says(cx, "memory-note", "9분 50초 전");
    run.says(cx, "cpu-note", "최근 10분");
    run.press(cx, "escape");
    run.says(cx, "memory-note", "최근 10분");
}

#[gpui_kit::test]
fn each_curve_says_its_value_and_highest(cx: &mut TestAppContext) {
    let run = mockup(cx);
    let names = [
        "CPU 최근 10분, 지금 23%, 최고 92%",
        "메모리 최근 10분, 지금 4.1 GB, 최고 ",
        "네트워크 최근 10분, 지금 보내기 640 KB/s, 받기 85 KB/s, 최고 보내기 640 KB/s, 받기 92 KB/s",
    ];
    for name in names {
        run.node(cx, name);
    }
}

#[test]
fn the_network_scale_holds_still() {
    let history = |highest: u64| {
        let mut history = [None; 60];
        history[3] = Some(Usage {
            net: Some(Net {
                up: highest,
                down: 10,
            }),
            ..Usage::default()
        });
        history
    };
    assert_eq!(net_top(&[None; 60]), 1_000_000.);
    assert_eq!(net_top(&history(3_000)), 1_000_000.);
    // New values below the next step change nothing.
    assert_eq!(net_top(&history(1_100_000)), 2_000_000.);
    assert_eq!(net_top(&history(1_999_999)), 2_000_000.);
    assert_eq!(net_top(&history(2_100_000)), 5_000_000.);
    assert_eq!(net_top(&history(7_000_000)), 10_000_000.);
    assert_eq!(net_top(&history(12_000_000)), 20_000_000.);
}

#[gpui_kit::test]
fn a_curve_that_goes_away_lets_its_step_go(cx: &mut TestAppContext) {
    let run = mockup(cx);
    let at = run.at(cx, "perf-net-oak", 40);
    run.move_to(cx, at);
    run.says(cx, "net-note", "이 서버, 3분 10초 전");

    // Its card now says why there is nothing, and has no curve to leave.
    let mut overview = run.overview(cx, OAK);
    let measured = overview.net;
    overview.net = NetState::Unsupported(NoNet::Failed);
    run.set_overview(cx, OAK, overview);
    run.says(cx, "net-note", "이 서버");
    // Nor does it come back with the curve.
    let mut overview = run.overview(cx, OAK);
    overview.net = measured;
    run.set_overview(cx, OAK, overview);
    run.says(cx, "net-note", "이 서버");
}

#[gpui_kit::test]
fn both_rates_stay_inside_their_card(cx: &mut TestAppContext) {
    let run = mockup(cx);
    for (width, height) in [(940., 600.), (1079., 720.), (1080., 720.), (1100., 720.)] {
        run.resize(cx, width, height);
        for bytes in [999_000, 99_900_000, 999_000_000, 999_000_000_000, u64::MAX] {
            let mut overview = run.overview(cx, OAK);
            overview.net = NetState::Measuring {
                rate: Some(Net {
                    up: bytes,
                    down: bytes,
                }),
                total: Net::default(),
                complete: true,
            };
            run.set_overview(cx, OAK, overview);
            let card = run.bounds(cx, "net-card");
            let left = card.left() + sizes::CURVE_CARD_PAD_X;
            let right = card.right() - sizes::CURVE_CARD_PAD_X;
            for id in ["net-up-name", "net-up", "net-down-name", "net-down"] {
                let at = run.bounds(cx, id);
                assert!(
                    at.left() >= left && at.right() <= right,
                    "{id} at {width}x{height}, {}: {at:?} in {left:?}..{right:?}",
                    rate(bytes)
                );
            }
            assert_eq!(card.size, run.bounds(cx, "cpu-card").size);
        }
    }
}

#[gpui_kit::test]
fn the_last_step_tells_of_its_average(cx: &mut TestAppContext) {
    let run = mockup(cx);
    let mut overview = run.overview(cx, OAK);
    overview.history[59] = Some(Usage {
        cpu: 50.,
        memory_mb: 2048,
        net: Some(Net {
            up: 111_000,
            down: 22_000,
        }),
    });
    run.set_overview(cx, OAK, overview);
    let spoken = |cx: &mut TestAppContext| {
        let node = run.node(cx, "CPU 최근 10분");
        node["value"].as_str().unwrap_or_default().to_string()
    };

    // With nothing pointed at, the reading of now.
    run.says(cx, "cpu-now", "23%");
    run.says(cx, "memory-now", "4.1 GB");
    run.says(cx, "net-up", "640 KB/s");
    run.says(cx, "cpu-note", "최근 10분");
    assert_eq!(spoken(cx), "지금, 23%");

    // The last dot is a step of the history, and says so.
    let at = run.at(cx, "perf-cpu-oak", 59);
    run.move_to(cx, at);
    run.says(cx, "cpu-now", "50%");
    run.says(cx, "cpu-note", "최근 10초 평균");
    assert_eq!(spoken(cx), "최근 10초 평균, 50%");
    let at = run.at(cx, "perf-memory-oak", 59);
    run.move_to(cx, at);
    run.says(cx, "memory-now", "2.0 GB");
    run.says(cx, "memory-note", "최근 10초 평균");
    let at = run.at(cx, "perf-net-oak", 59);
    run.move_to(cx, at);
    run.says(cx, "net-up", "111 KB/s");
    run.says(cx, "net-down", "22 KB/s");
    run.says(cx, "net-note", "이 서버, 최근 10초 평균");
    run.move_to(cx, point(px(0.), px(0.)));
    run.says(cx, "cpu-now", "23%");

    // Where the history has nothing of it, there is a dash, and no dot.
    let mut overview = run.overview(cx, OAK);
    overview.history[59] = None;
    run.set_overview(cx, OAK, overview);
    for (curve, id) in [
        ("perf-memory-oak", "memory-now"),
        ("perf-net-oak", "net-up"),
        ("perf-net-oak", "net-down"),
        ("perf-cpu-oak", "cpu-now"),
    ] {
        let at = run.at(cx, curve, 59);
        run.move_to(cx, at);
        run.says(cx, id, "—");
    }
    assert_eq!(spoken(cx), "최근 10초 평균, 값 없음");
    run.move_to(cx, point(px(0.), px(0.)));
    run.says(cx, "cpu-now", "23%");
    assert_eq!(spoken(cx), "지금, 23%");
}

#[gpui_kit::test]
fn the_keyboard_and_the_mouse_point_at_their_own_curves(cx: &mut TestAppContext) {
    let run = mockup(cx);
    run.tab_to(cx, "perf-cpu-oak");
    run.press(cx, "left");
    run.says(cx, "cpu-note", "10초 전");
    // The mouse on another card says nothing of that of the keyboard.
    let at = run.at(cx, "perf-memory-oak", 40);
    run.move_to(cx, at);
    run.says(cx, "cpu-note", "10초 전");
    run.says(cx, "memory-note", "3분 10초 전");
    run.says(cx, "net-note", "이 서버");
    // The keys go on from where their own curve is.
    run.press(cx, "left");
    run.says(cx, "cpu-note", "20초 전");
    run.says(cx, "memory-note", "3분 10초 전");
    run.press(cx, "escape");
    run.says(cx, "cpu-note", "최근 10분");
    run.says(cx, "memory-note", "3분 10초 전");
    run.move_to(cx, point(px(0.), px(0.)));
    run.says(cx, "memory-note", "최근 10분");
}

#[gpui_kit::test]
fn a_full_drive_is_not_an_unknown_one(cx: &mut TestAppContext) {
    let run = mockup(cx);
    let mut overview = run.overview(cx, OAK);
    overview.space.drive_free = Some(0);
    run.set_overview(cx, OAK, overview);
    run.says(cx, "disk-line", "드라이브에 0 KB가 남아 있습니다");

    let mut overview = run.overview(cx, OAK);
    overview.space.drive_free = None;
    run.set_overview(cx, OAK, overview);
    run.says(
        cx,
        "disk-line",
        "드라이브의 남은 공간은 아직 알 수 없습니다",
    );
}

#[gpui_kit::test]
fn the_curve_takes_the_height_left_in_its_card(cx: &mut TestAppContext) {
    let run = mockup(cx);
    let cards = [
        ("perf-cpu-oak", "cpu-card", "cpu-line"),
        ("perf-memory-oak", "memory-card", "memory-line"),
        ("perf-net-oak", "net-card", "net-line"),
    ];
    for (width, height, below) in [
        (1100., 720., sizes::PERF_PAD_BOTTOM),
        (940., 600., sizes::PERF_SHORT_PAD_Y),
    ] {
        run.resize(cx, width, height);
        for (curve, card, last) in cards {
            let curve_at = run.bounds(cx, curve);
            assert!(
                curve_at.size.height >= sizes::CURVE,
                "{curve}: {curve_at:?}"
            );
            // Nothing is left empty below the sentence.
            let left = run.bounds(cx, card).bottom() - run.bounds(cx, last).bottom();
            assert!(
                (left - below).abs() <= px(1.),
                "{card} at {width}x{height}: {left:?} below {last}"
            );
        }
    }
    run.resize(cx, 1100., 720.);
    let high = run.bounds(cx, "perf-cpu-oak").size.height;
    assert!(high >= sizes::CURVE + px(30.), "{high:?}");
}

#[gpui_kit::test]
fn a_step_without_the_network_has_the_rest(cx: &mut TestAppContext) {
    let run = mockup(cx);
    let mut overview = run.overview(cx, OAK);
    if let Some(usage) = &mut overview.history[40] {
        usage.net = None;
    }
    run.set_overview(cx, OAK, overview);
    run.tab_to(cx, "perf-net-oak");
    for _ in 0..19 {
        run.press(cx, "left");
    }
    run.says(cx, "net-note", "이 서버, 3분 10초 전");
    run.says(cx, "net-up", "—");
    run.says(cx, "net-down", "—");
    let node = run.node(cx, "네트워크 최근 10분");
    assert_eq!(node["value"].as_str(), Some("3분 10초 전, 값 없음"));
}

#[gpui_kit::test]
fn why_nothing_is_measured_has_no_time(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::unsupported_mockup());
    let at = run.at(cx, "perf-cpu-oak", 40);
    run.move_to(cx, at);
    run.says(cx, "cpu-note", "3분 10초 전");
    run.says(cx, "net-note", "이 서버");
}

#[gpui_kit::test]
fn the_grid_ends_at_the_bottom_of_the_page(cx: &mut TestAppContext) {
    let run = mockup(cx);
    for (width, height) in [(1100., 720.), (1600., 1000.), (940., 600.)] {
        run.resize(cx, width, height);
        let end = px(height) - sizes::PAGE_PAD_BOTTOM;
        for card in ["disk-card", "net-card"] {
            let at = run.bounds(cx, card).bottom();
            assert!(
                (at - end).abs() <= px(1.),
                "{card} at {width}x{height} ends at {at:?}, the page at {end:?}"
            );
        }
    }
}

#[gpui_kit::test]
fn the_mouse_chooses_again_what_escape_left(cx: &mut TestAppContext) {
    let run = mockup(cx);
    run.tab_to(cx, "perf-cpu-oak");
    let at = run.at(cx, "perf-cpu-oak", 40);
    run.move_to(cx, at);
    run.press(cx, "escape");
    // It stays left as long as the mouse rests.
    run.says(cx, "cpu-note", "최근 10분");
    // A move, though still within that step.
    run.move_to(cx, at + point(px(1.), px(0.)));
    run.says(cx, "cpu-note", "3분 10초 전");
    run.move_to(cx, point(px(0.), px(0.)));
    run.says(cx, "cpu-note", "최근 10분");
}

#[gpui_kit::test]
fn no_page_draws_again_while_nothing_moves(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::stopped_mockup());
    cx.update(|cx| cx.set_reduce_motion(false));
    for page in [
        Page::Users,
        Page::Files,
        Page::Content,
        Page::Settings,
        Page::Backup,
        Page::Schedule,
        Page::Connection,
        Page::AddServer,
        Page::AppSettings,
        Page::Home,
        Page::Overview,
        Page::Performance,
    ] {
        run.model.update(cx, |model, cx| model.open(page, cx));
        assert!(run.asks_for_frames(cx), "{page:?} arrives");
        // Twice, for what begins only once the page has been drawn.
        for _ in 0..2 {
            cx.executor().advance_clock(Duration::from_secs(1));
            run.step(cx, |_, _| ());
        }
        assert!(!run.asks_for_frames(cx), "{page:?} at rest");
    }
}
