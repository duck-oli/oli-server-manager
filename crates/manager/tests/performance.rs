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
    pages::performance::{net_top, peak, rate, size as bytes},
};
use serde_json::Value;

const OAK: &str = "oak";
const LAB: &str = "lab";
const MB: u64 = 1_000_000;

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

    /// Where `minute` is on a curve, in the window.
    fn at(&self, cx: &mut TestAppContext, curve: &'static str, minute: usize) -> Point<Pixels> {
        let bounds = self.bounds(cx, curve);
        point(
            bounds.left() + bounds.size.width * (minute as f32 / 59.),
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
    assert_eq!(rate(0), "0 KB/s");
    assert_eq!(rate(640_000), "640 KB/s");
    assert_eq!(rate(1_800_000), "1.8 MB/s");
    assert_eq!(bytes(2_400_000_000), "2.4 GB");
    assert_eq!(bytes(212_000_000_000), "212 GB");
    assert_eq!(bytes(310 * MB), "310 MB");
    // Nothing is rounded to a thousand of a smaller unit.
    assert_eq!(rate(999_600), "1.0 MB/s");
    assert_eq!(bytes(999_600_000), "1.0 GB");
    assert_eq!(bytes(99_960_000_000), "100 GB");
    assert_eq!(bytes(0), "0 KB");
    assert_eq!(bytes(1), "1 KB");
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
    overview.space.folder.other = 40 * MB;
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
        "net-udp",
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
    for (width, height) in [(1100., 720.), (940., 600.)] {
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
    run.says(cx, "cpu-note", "최근 1시간");
    run.says(cx, "cpu-line", "가장 높았을 때 92%, 19분 전");
    run.says(cx, "memory-now", "4.1 / 8 GB");
    run.says(cx, "memory-line", "이 PC에는 5.2 GB가 남아 있습니다");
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
        world: 1_900 * MB,
        server: 0,
        content: 120 * MB,
        logs: 0,
        other: 5 * MB,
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
    run.says(
        cx,
        "net-udp",
        "음성 채팅 모드처럼 UDP를 쓰는 것은 빠져 있습니다",
    );
}

#[gpui_kit::test]
fn network_unsupported(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::unsupported_mockup());
    run.says(
        cx,
        "net-why",
        "이 Java로는 잴 수 없습니다. Adoptium으로 바꾸면 보입니다",
    );
    for id in ["net-up", "net-down", "net-line", "net-udp", "net-now"] {
        run.silent(cx, id);
    }
    // The rest is as ever.
    run.says(cx, "cpu-now", "23%");
    run.click(cx, "Java 바꾸기");
    assert_eq!(run.page(cx), Page::Settings);

    // Nothing yet.
    run.click(cx, "성능");
    let mut overview = run.overview(cx, OAK);
    overview.net = NetState::Waiting;
    run.set_overview(cx, OAK, overview);
    run.says(cx, "net-now", "재는 중");
    for id in ["net-why", "net-up", "net-down", "net-line"] {
        run.silent(cx, id);
    }
}

#[gpui_kit::test]
fn hover_moves_all_curves(cx: &mut TestAppContext) {
    let run = mockup(cx);
    let at = run.at(cx, "perf-cpu-oak", 40);
    run.move_to(cx, at);
    run.says(cx, "cpu-now", "92%");
    run.says(cx, "cpu-note", "19분 전");
    run.says(cx, "memory-now", "3.8 / 8 GB");
    run.says(cx, "memory-note", "19분 전");
    run.says(cx, "net-up", "600 KB/s");
    run.says(cx, "net-down", "60 KB/s");
    run.says(cx, "net-note", "이 서버, 19분 전");
    run.says(cx, "disk-now", "2.4 GB");
    run.says(cx, "disk-note", "서버 폴더 크기");

    // Straight from one curve to another, without a gap between them.
    for curve in ["perf-memory-oak", "perf-net-oak", "perf-cpu-oak"] {
        let at = run.at(cx, curve, 10);
        run.move_to(cx, at);
        for id in ["cpu-note", "memory-note"] {
            run.says(cx, id, "49분 전");
        }
        run.says(cx, "net-note", "이 서버, 49분 전");
    }

    run.move_to(cx, point(px(0.), px(0.)));
    run.says(cx, "cpu-now", "23%");
    run.says(cx, "cpu-note", "최근 1시간");
    run.says(cx, "memory-now", "4.1 / 8 GB");
    run.says(cx, "net-up", "640 KB/s");
    run.says(cx, "net-note", "이 서버");
}

#[gpui_kit::test]
fn stopped_server_keeps_history(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::stopped_mockup());
    run.says(cx, "cpu-now", "꺼짐");
    run.says(cx, "memory-now", "꺼짐");
    run.says(cx, "net-now", "꺼짐");
    run.silent(cx, "net-up");
    run.says(cx, "disk-now", "2.4 GB");
    run.says(cx, "cpu-line", "가장 높았을 때 92%, 19분 전");

    // The curves are there, broken off where the server was off.
    let history = run.overview(cx, OAK).history;
    assert!(history[45].is_some() && history[46..].iter().all(Option::is_none));
    for curve in ["perf-cpu-oak", "perf-memory-oak", "perf-net-oak"] {
        run.bounds(cx, curve);
    }
    let at = run.at(cx, "perf-cpu-oak", 40);
    run.move_to(cx, at);
    run.says(cx, "cpu-now", "92%");
    run.says(cx, "net-up", "600 KB/s");
    let at = run.at(cx, "perf-cpu-oak", 50);
    run.move_to(cx, at);
    run.says(cx, "cpu-now", "—");
    run.says(cx, "memory-now", "—");
    run.says(cx, "net-up", "—");
    run.says(cx, "net-down", "—");
}

// The decisions

#[gpui_kit::test]
fn sums_that_are_not_all_say_at_least(cx: &mut TestAppContext) {
    let run = mockup(cx);
    let mut overview = run.overview(cx, OAK);
    overview.net = NetState::Measuring {
        rate: None,
        total: Net {
            up: 1_800 * MB,
            down: 240 * MB,
        },
        complete: false,
    };
    run.set_overview(cx, OAK, overview);
    run.says(
        cx,
        "net-line",
        "켠 뒤로 보낸 양 1.8 GB 이상, 받은 양 240 MB 이상",
    );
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
        run.click(cx, "성능");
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
    run.says(cx, "cpu-note", "최근 1시간");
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
    run.set_state(
        cx,
        OAK,
        RunState::Crashed {
            code: Some(1),
            report: None,
        },
    );
    run.says(cx, "cpu-now", "꺼짐");
    run.set_state(
        cx,
        OAK,
        RunState::Stopping {
            since: SystemTime::now() - Duration::from_secs(3),
            overdue: false,
        },
    );
    run.says(cx, "cpu-now", "23%");
}

#[gpui_kit::test]
fn the_curves_work_with_the_keyboard(cx: &mut TestAppContext) {
    let run = mockup(cx);
    run.tab_to(cx, "perf-cpu-oak");
    for _ in 0..19 {
        run.press(cx, "left");
    }
    run.says(cx, "cpu-now", "92%");
    run.says(cx, "memory-now", "3.8 / 8 GB");
    run.says(cx, "net-note", "이 서버, 19분 전");
    let node = run.node(cx, "CPU 최근 1시간");
    assert_eq!(
        node["value"].as_str(),
        Some("19분 전, 92%"),
        "what is read of the minute: {node}"
    );

    // Going on to the next curve lets the minute go.
    run.tab_to(cx, "perf-memory-oak");
    run.says(cx, "cpu-note", "최근 1시간");
    run.press(cx, "home");
    run.says(cx, "cpu-note", "59분 전");
    run.press(cx, "escape");
    run.says(cx, "cpu-note", "최근 1시간");
}

#[gpui_kit::test]
fn each_curve_says_its_value_and_highest(cx: &mut TestAppContext) {
    let run = mockup(cx);
    let names = [
        "CPU 최근 1시간, 지금 23%, 최고 92%",
        "메모리 최근 1시간, 지금 4.1 / 8 GB, 최고 ",
        "네트워크 최근 1시간, 지금 보내기 640 KB/s, 받기 85 KB/s, 최고 보내기 640 KB/s, 받기 92 KB/s",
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
fn a_curve_that_goes_away_lets_its_minute_go(cx: &mut TestAppContext) {
    let run = mockup(cx);
    let at = run.at(cx, "perf-net-oak", 40);
    run.move_to(cx, at);
    run.says(cx, "cpu-note", "19분 전");

    // Its card now says why there is nothing, and has no curve to leave.
    let mut overview = run.overview(cx, OAK);
    overview.net = NetState::Unsupported(NoNet::Failed);
    run.set_overview(cx, OAK, overview);
    run.says(cx, "cpu-note", "최근 1시간");
    run.says(cx, "cpu-now", "23%");
}
