//! The order of the servers and their folders in `AppModel`.

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    time::{Duration, SystemTime},
};

use gpui_kit::{
    AnyWindowHandle, App, AppContext as _, Entity, TestAppContext, VisualTestContext, Window,
    test::{TestQueryExt as _, TestWindowExt as _},
};
use mcsm_core::{
    Error,
    layout::{Group, Item, Layout, LayoutChange, Spot},
    metrics::{Overview, Usage},
    model::ServerKind,
    ping::Players,
    run::{Problem, RunState, StartError},
};
use mcsm_manager::{
    AppModel, BrokenWhy, Desktop, Notification, Page, Question,
    demo::{Call, DemoBackend},
    open_main_window,
};
use serde_json::Value;

#[derive(Default)]
struct FakeDesktop {
    quits: Cell<usize>,
    notices: RefCell<Vec<Notification>>,
}

impl Desktop for FakeDesktop {
    fn quit(&self, _: &mut App) {
        self.quits.set(self.quits.get() + 1);
    }

    fn notify(&self, notice: Notification) {
        self.notices.borrow_mut().push(notice);
    }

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

fn launch(cx: &mut TestAppContext, backend: DemoBackend) -> Run {
    cx.update(mcsm_ui::init);
    cx.update(|cx| cx.set_reduce_motion(true));
    let backend = Rc::new(backend);
    let desktop = Rc::new(FakeDesktop::default());
    let model = cx.update(|cx| {
        let model = AppModel::launch(backend.clone(), desktop, cx);
        open_main_window(&model, cx);
        model
    });
    cx.run_until_parked();
    let run = Run { backend, model };
    if let Some(window) = run.window(cx) {
        cx.update_window(window, |_, window, _| window.activate_window())
            .unwrap();
        cx.run_until_parked();
    }
    run
}

impl Run {
    fn window(&self, cx: &mut TestAppContext) -> Option<AnyWindowHandle> {
        let window = cx.read(|cx| self.model.read(cx).window());
        window.filter(|window| cx.windows().contains(window))
    }

    fn open(&self, cx: &mut TestAppContext) -> AnyWindowHandle {
        self.window(cx).expect("the window is open")
    }

    fn step<R>(&self, cx: &mut TestAppContext, f: impl FnOnce(&mut Window, &mut App) -> R) -> R {
        let window = self.open(cx);
        let result = cx
            .update_window(window, |_, window, cx| {
                window.render_frame(cx);
                f(window, cx)
            })
            .unwrap();
        cx.run_until_parked();
        if self.window(cx).is_some() {
            cx.update_window(window, |_, window, cx| window.render_frame(cx))
                .unwrap();
        }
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

    fn click_id(&self, cx: &mut TestAppContext, id: &'static str) {
        self.step(cx, |window, cx| window.click(id, cx));
    }

    fn has_id(&self, cx: &mut TestAppContext, id: &str) -> bool {
        let id = gpui_kit::SharedString::from(id.to_string());
        self.step(cx, |window, _| window.try_find(id).is_some())
    }

    fn has_row(&self, cx: &mut TestAppContext, server_id: &str) -> bool {
        self.has_id(cx, &format!("home-row-{server_id}"))
    }

    fn has_group(&self, cx: &mut TestAppContext, group_id: &str) -> bool {
        self.has_id(cx, &format!("home-group-{group_id}"))
    }

    fn press(&self, cx: &mut TestAppContext, key: &str) {
        self.step(cx, |window, cx| window.press(key, cx));
    }

    fn type_text(&self, cx: &mut TestAppContext, text: &str) {
        self.step(cx, |window, cx| window.input(text, cx));
    }

    fn focused(&self, cx: &mut TestAppContext, name: &str) -> bool {
        self.step(cx, |window, _| {
            window
                .try_find_by_label(name)
                .is_some_and(|node| node.focused() == Some(true))
        })
    }

    fn tab_to(&self, cx: &mut TestAppContext, name: &str) {
        for _ in 0..40 {
            self.press(cx, "tab");
            if self.focused(cx, name) {
                return;
            }
        }
        panic!("Tab does not reach {name}");
    }

    fn tab_to_id(&self, cx: &mut TestAppContext, id: &'static str) {
        for _ in 0..40 {
            self.press(cx, "tab");
            if self.step(cx, |window, _| window.find(id).focused() == Some(true)) {
                return;
            }
        }
        panic!("Tab does not reach {id}");
    }

    fn tree(&self, cx: &mut TestAppContext) -> Value {
        let window = self.open(cx);
        VisualTestContext::from_window(window, cx).simulate_accessibility_activation();
        cx.run_until_parked();
        self.step(cx, |window, _| {
            serde_json::from_str(&window.debug_a11y_tree_json().unwrap()).unwrap()
        })
    }

    fn names(&self, cx: &mut TestAppContext) -> Vec<String> {
        let mut names = Vec::new();
        collect(&self.tree(cx), &mut names);
        names
    }

    fn shows(&self, cx: &mut TestAppContext, text: &str) -> bool {
        self.names(cx).iter().any(|name| name.contains(text))
    }

    fn node(&self, cx: &mut TestAppContext, name: &str) -> Value {
        fn find<'a>(value: &'a Value, name: &str) -> Option<&'a Value> {
            match value {
                Value::Object(map) => {
                    let aria = map.get("aria");
                    if aria.and_then(|aria| aria.get("label")) == Some(&Value::from(name)) {
                        return aria;
                    }
                    map.values().find_map(|value| find(value, name))
                }
                Value::Array(list) => list.iter().find_map(|value| find(value, name)),
                _ => None,
            }
        }
        let tree = self.tree(cx);
        find(&tree, name)
            .unwrap_or_else(|| panic!("nothing is called {name}"))
            .clone()
    }

    fn disabled(&self, cx: &mut TestAppContext, name: &str) -> bool {
        self.step(cx, |window, _| {
            window.find_by_label(name).disabled() == Some(true)
        })
    }

    fn close(&self, cx: &mut TestAppContext) {
        let window = self.open(cx);
        cx.update_window(window, |_, window, cx| {
            self.model
                .update(cx, |model, cx| model.close_requested(window, cx));
        })
        .unwrap();
        cx.run_until_parked();
    }

    fn layout_servers(&self, cx: &mut TestAppContext) -> Vec<String> {
        cx.read(|cx| {
            self.model
                .read(cx)
                .layout()
                .servers()
                .into_iter()
                .map(str::to_string)
                .collect()
        })
    }

    fn server_ids(&self, cx: &mut TestAppContext) -> Vec<String> {
        cx.read(|cx| {
            self.model
                .read(cx)
                .servers()
                .iter()
                .map(|s| s.id.clone())
                .collect()
        })
    }

    fn change(&self, cx: &mut TestAppContext, change: LayoutChange) {
        cx.update(|cx| {
            self.model
                .update(cx, |model, cx| model.change_layout(change, cx));
        });
    }
}

#[gpui_kit::test]
fn a_layout_that_cannot_be_saved_goes_back(cx: &mut TestAppContext) {
    let backend = DemoBackend::new()
        .with_server("a", "하나")
        .with_server("b", "둘")
        .with_server("c", "셋");
    let run = launch(cx, backend);
    assert_eq!(run.layout_servers(cx), ["a", "b", "c"]);

    // Hold saves and queue two changes: the first will fail, the second succeeds.
    run.backend.hold_layout_saves();
    run.backend
        .fail_next_layout_change(Error::DiskFull { need: None });

    run.change(
        cx,
        LayoutChange::Move {
            id: "a".to_string(),
            to: Spot::Last,
        },
    );
    // Shown at once before the save finishes.
    assert_eq!(run.layout_servers(cx), ["b", "c", "a"]);
    cx.run_until_parked();
    assert_eq!(run.layout_servers(cx), ["b", "c", "a"]);

    run.change(
        cx,
        LayoutChange::Move {
            id: "b".to_string(),
            to: Spot::Last,
        },
    );
    assert_eq!(run.layout_servers(cx), ["c", "a", "b"]);
    cx.run_until_parked();
    assert_eq!(run.layout_servers(cx), ["c", "a", "b"]);

    // First save fails: only the first change reverts, the second stays pending and saves.
    run.backend.release_next_layout_save();
    cx.run_until_parked();
    assert_eq!(run.layout_servers(cx), ["a", "c", "b"]);

    let question = cx.read(|cx| run.model.read(cx).question().map(|(_, q)| q.clone()));
    let Some(Question::Failed { title, .. }) = question else {
        panic!("expected Question::Failed, got {question:?}");
    };
    assert_eq!(title, "순서를 저장하지 못했습니다");

    // Second save succeeds and confirms the remaining change.
    run.backend.release_next_layout_save();
    cx.run_until_parked();
    assert_eq!(run.layout_servers(cx), ["a", "c", "b"]);
    // `AppModel::servers()` order is unchanged.
    assert_eq!(run.server_ids(cx), ["a", "b", "c"]);
}

#[gpui_kit::test]
fn a_layout_follows_changes_to_the_server_list(cx: &mut TestAppContext) {
    let backend = DemoBackend::new()
        .with_server("a", "하나")
        .with_server("b", "둘");
    let run = launch(cx, backend);

    run.change(cx, LayoutChange::new_group("b"));
    cx.run_until_parked();

    // A newly added server appears at the end.
    run.backend.add_server("c", "셋");
    cx.update(|cx| run.model.update(cx, |model, cx| model.reload(cx)));
    cx.run_until_parked();
    assert_eq!(run.layout_servers(cx), ["a", "b", "c"]);

    // Removing the only server of a group removes the group too.
    run.backend.forget_quietly("b");
    cx.update(|cx| run.model.update(cx, |model, cx| model.reload(cx)));
    cx.run_until_parked();
    let items = cx.read(|cx| run.model.read(cx).layout().items.clone());
    assert_eq!(
        items,
        vec![Item::Server("a".to_string()), Item::Server("c".to_string())]
    );
}

#[gpui_kit::test]
fn the_many_demo_has_thirty_servers_and_three_folders(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::many());
    assert_eq!(run.server_ids(cx).len(), 30);
    assert_eq!(run.layout_servers(cx).len(), 30);
    let groups = cx.read(|cx| {
        run.model
            .read(cx)
            .layout()
            .items
            .iter()
            .filter(|item| matches!(item, Item::Group(_)))
            .count()
    });
    assert_eq!(groups, 3);
}

#[gpui_kit::test]
fn a_folder_made_and_renamed_while_held_keeps_its_new_name(cx: &mut TestAppContext) {
    let backend = DemoBackend::new()
        .with_server("a", "하나")
        .with_server("b", "둘")
        .with_server("c", "셋");
    let run = launch(cx, backend);

    run.backend.hold_layout_saves();
    run.change(cx, LayoutChange::new_group("a"));
    // Let the first save start and block in the backend.
    cx.run_until_parked();
    let gid = match &cx.read(|cx| run.model.read(cx).layout().items.clone())[0] {
        Item::Group(g) => g.id.clone(),
        other => panic!("expected group, got {other:?}"),
    };
    run.change(
        cx,
        LayoutChange::Rename {
            group: gid.clone(),
            name: "생존".to_string(),
        },
    );
    let shown = cx.read(|cx| run.model.read(cx).layout().items.clone());
    let Item::Group(g) = &shown[0] else {
        panic!("expected group, got {shown:?}");
    };
    assert_eq!(g.id, gid);
    assert_eq!(g.name, "생존");

    // Also when a folder is made by moving one server onto another, then renamed while held.
    run.change(cx, LayoutChange::move_into("b", "c"));
    let gid2 = match &cx.read(|cx| run.model.read(cx).layout().items.clone())[1] {
        Item::Group(g) => g.id.clone(),
        other => panic!("expected group, got {other:?}"),
    };
    run.change(
        cx,
        LayoutChange::Rename {
            group: gid2.clone(),
            name: "모드".to_string(),
        },
    );

    for _ in 0..4 {
        run.backend.release_next_layout_save();
        cx.run_until_parked();
    }

    let final_items = cx.read(|cx| run.model.read(cx).layout().items.clone());
    let Item::Group(g1) = &final_items[0] else {
        panic!("expected group, got {final_items:?}");
    };
    assert_eq!(g1.id, gid);
    assert_eq!(g1.name, "생존");
    let Item::Group(g2) = &final_items[1] else {
        panic!("expected group, got {final_items:?}");
    };
    assert_eq!(g2.id, gid2);
    assert_eq!(g2.name, "모드");
    assert_eq!(run.backend.layout_now().items, final_items);
}

fn collect(value: &Value, names: &mut Vec<String>) {
    match value {
        Value::Object(map) => {
            let own = map.get("aria").and_then(|aria| aria.get("label"));
            if let Some(own) = own.and_then(Value::as_str) {
                names.push(own.to_string());
            }
            map.values().for_each(|value| collect(value, names));
        }
        Value::Array(list) => list.iter().for_each(|value| collect(value, names)),
        _ => {}
    }
}

fn running_for(minutes: u64) -> RunState {
    RunState::Running {
        since: SystemTime::now() - Duration::from_secs(minutes * 60),
    }
}

#[gpui_kit::test]
fn home_lists_all_servers_in_the_order_of_the_layout(cx: &mut TestAppContext) {
    let backend = DemoBackend::new()
        .with_server_kind("a", "참나무 마을", ServerKind::Paper, "26.4.1")
        .with_server_kind("b", "모드 실험실", ServerKind::NeoForge, "1.21.1")
        .with_server_kind("c", "생존 1기", ServerKind::Paper, "1.20.1")
        .with_server_kind("d", "생존 2기", ServerKind::Paper, "1.21.4")
        .with_server_kind("e", "시험 서버", ServerKind::Vanilla, "26.4.1");
    backend.set_state("c", running_for(41));
    backend.set_layout(Layout {
        items: vec![
            Item::Server("e".to_string()),
            Item::Group(Group {
                id: "group-closed".to_string(),
                name: "지난 시즌".to_string(),
                open: false,
                servers: vec!["d".to_string(), "c".to_string()],
            }),
            Item::Server("a".to_string()),
            Item::Group(Group {
                id: "group-open".to_string(),
                name: "모드팩".to_string(),
                open: true,
                servers: vec!["b".to_string()],
            }),
        ],
    });
    let run = launch(cx, backend);

    // Home is not the initial page.
    assert_eq!(cx.read(|cx| run.model.read(cx).page()), Page::Overview);

    // Clicking the house button opens Page::Home.
    run.click(cx, "홈");
    assert_eq!(cx.read(|cx| run.model.read(cx).page()), Page::Home);
    assert!(run.shows(cx, "5개, 켜짐 1"));

    // All servers appear in layout() order, including those in closed folders,
    // with folder names as headings.
    let names = run.names(cx);
    let pos = |needle: &str| {
        names
            .iter()
            .position(|name| name == needle)
            .unwrap_or_else(|| panic!("missing {needle:?} in {names:?}"))
    };
    let expected = [
        pos("시험 서버"),
        pos("지난 시즌"),
        pos("생존 2기"),
        pos("생존 1기"),
        pos("참나무 마을"),
        pos("모드팩"),
        pos("모드 실험실"),
    ];
    assert!(
        expected.windows(2).all(|w| w[0] < w[1]),
        "wrong order: {expected:?} in {names:?}"
    );

    // Clicking a row opens that server's overview.
    run.click_id(cx, "home-row-b");
    assert_eq!(cx.read(|cx| run.model.read(cx).page()), Page::Overview);
    assert_eq!(
        cx.read(|cx| run.model.read(cx).selected().map(|s| s.id.clone())),
        Some("b".to_string())
    );
}

#[gpui_kit::test]
fn home_finds_by_name_kind_and_version(cx: &mut TestAppContext) {
    let backend = DemoBackend::new()
        .with_server_kind("s1", "생존 1기", ServerKind::Paper, "1.20.1")
        .with_server_kind("s2", "생존 2기", ServerKind::Paper, "1.21.4")
        .with_server_kind("s3", "모험 서버", ServerKind::Forge, "1.20.1")
        .with_server_kind("s4", "참나무 마을", ServerKind::Fabric, "26.4.1");
    backend.set_layout(Layout {
        items: vec![
            Item::Group(Group {
                id: "group-past".to_string(),
                name: "지난 시즌".to_string(),
                open: false,
                servers: vec!["s1".to_string(), "s2".to_string()],
            }),
            Item::Server("s3".to_string()),
            Item::Server("s4".to_string()),
        ],
    });
    let run = launch(cx, backend);
    run.click(cx, "홈");

    let search = |query: &str, cx: &mut TestAppContext| {
        run.click(cx, "서버 찾기");
        run.press(cx, "ctrl-a");
        run.press(cx, "backspace");
        if !query.is_empty() {
            run.type_text(cx, query);
        }
    };

    search("생존", cx);
    assert!(run.has_row(cx, "s1"));
    assert!(run.has_row(cx, "s2"));
    assert!(run.has_group(cx, "group-past"));
    assert!(!run.has_row(cx, "s3"));
    assert!(!run.has_row(cx, "s4"));

    search("forge", cx);
    assert!(run.has_row(cx, "s3"));
    assert!(!run.has_row(cx, "s1"));
    assert!(!run.has_group(cx, "group-past"));

    search("1.20", cx);
    assert!(run.has_row(cx, "s1"));
    assert!(run.has_row(cx, "s3"));
    assert!(!run.has_row(cx, "s2"));
    assert!(!run.has_row(cx, "s4"));

    search("생존1기", cx);
    assert!(run.has_row(cx, "s1"));
    assert!(!run.has_row(cx, "s2"));

    search("없는서버", cx);
    assert!(run.shows(cx, "찾는 서버가 없습니다"));
    assert!(!run.has_row(cx, "s1"));
}

#[gpui_kit::test]
fn home_shows_only_those_that_run(cx: &mut TestAppContext) {
    let backend = DemoBackend::new()
        .with_server("a", "참나무 마을")
        .with_server("b", "모드 서버")
        .with_server("c", "겨울 서버")
        .with_server("d", "미니게임");
    backend.set_state("a", running_for(60));
    backend.set_state(
        "c",
        RunState::Starting {
            since: SystemTime::now(),
        },
    );
    backend.set_state(
        "d",
        RunState::Crashed {
            code: Some(1),
            report: None,
        },
    );
    let run = launch(cx, backend);
    run.click(cx, "홈");

    assert!(run.has_row(cx, "a"));
    assert!(run.has_row(cx, "b"));
    assert!(run.has_row(cx, "c"));
    assert!(run.has_row(cx, "d"));

    run.click(cx, "켜짐");
    assert!(run.has_row(cx, "a"));
    assert!(run.has_row(cx, "c"));
    assert!(!run.has_row(cx, "b"));
    assert!(!run.has_row(cx, "d"));

    run.click(cx, "전체");
    assert!(run.has_row(cx, "b"));
    assert!(run.has_row(cx, "d"));
}

#[gpui_kit::test]
fn home_never_asks_for_the_overview_of_a_server_that_is_off(cx: &mut TestAppContext) {
    let backend = DemoBackend::new()
        .with_server("run1", "참나무 마을")
        .with_server("off1", "모드 서버")
        .with_server("off2", "미니게임")
        .with_server("run2", "바다 마을");
    backend.set_state("run1", running_for(120));
    backend.set_overview(
        "run1",
        Overview {
            usage: Some(Usage {
                cpu: 15.0,
                memory_mb: 2048,
                net: None,
            }),
            players: Players {
                online: 3,
                max: 20,
                names: vec![],
            },
            ..Overview::default()
        },
    );
    backend.set_state(
        "off2",
        RunState::Crashed {
            code: Some(1),
            report: None,
        },
    );
    backend.set_state("run2", running_for(15));
    let run = launch(cx, backend);

    run.click(cx, "홈");
    assert!(run.shows(cx, "3 / 20"));
    assert!(run.shows(cx, "2.0 GB"));

    let asked = run.backend.overview_calls();
    assert!(asked.iter().any(|id| id == "run1"), "{asked:?}");
    assert!(asked.iter().any(|id| id == "run2"), "{asked:?}");
    assert!(!asked.iter().any(|id| id == "off1"), "{asked:?}");
    assert!(!asked.iter().any(|id| id == "off2"), "{asked:?}");
    assert!(run.backend.is_watched("run1"));
    assert!(run.backend.is_watched("run2"));
    assert!(!run.backend.is_watched("off1"));
    assert!(!run.backend.is_watched("off2"));

    // Leaving Home drops all Home overview watches.
    run.click_id(cx, "home-add-server");
    assert!(!run.backend.is_watched("run1"));
    assert!(!run.backend.is_watched("run2"));

    // Back on Home watches running servers again, still never off servers.
    run.click(cx, "홈");
    assert!(run.backend.is_watched("run1"));
    assert!(run.backend.is_watched("run2"));
    let asked = run.backend.overview_calls();
    assert!(!asked.iter().any(|id| id == "off1"), "{asked:?}");
    assert!(!asked.iter().any(|id| id == "off2"), "{asked:?}");

    // Hiding the window drops all overview watches.
    run.close(cx);
    assert!(run.window(cx).is_none());
    assert!(!run.backend.is_watched("run1"));
    assert!(!run.backend.is_watched("run2"));
}

#[gpui_kit::test]
fn a_row_starts_and_stops_its_own_server(cx: &mut TestAppContext) {
    let backend = DemoBackend::new()
        .with_server("a", "하나")
        .with_server("b", "둘")
        .with_server("c", "셋")
        .with_server("d", "넷")
        .with_server("e", "다섯");
    backend.set_state("c", running_for(10));
    backend.set_state("d", RunState::Unknown);
    backend.set_state(
        "e",
        RunState::Stopping {
            since: SystemTime::now(),
            overdue: false,
        },
    );
    let run = launch(cx, backend);
    // "a" is the chosen server.
    assert_eq!(
        cx.read(|cx| run.model.read(cx).selected().map(|s| s.id.clone())),
        Some("a".to_string())
    );
    run.click(cx, "홈");

    // Starting "b" starts "b", not the selected server "a".
    run.click(cx, "둘 켜기");
    assert!(
        run.backend
            .calls()
            .contains(&Call::Start("b".into(), false))
    );
    assert!(
        !run.backend
            .calls()
            .contains(&Call::Start("a".into(), false))
    );

    // EULA prompt on "b" agrees for "b".
    run.backend
        .fail_next_start(StartError::Problems(vec![Problem::EulaNotAccepted]));
    run.click(cx, "둘 켜기");
    assert!(matches!(
        cx.read(|cx| run.model.read(cx).question().map(|(_, q)| q.clone())),
        Some(Question::Eula { ref id, .. }) if id == "b"
    ));
    cx.executor().advance_clock(Duration::from_millis(600));
    run.click(cx, "동의하고 켜기");
    assert!(
        run.backend
            .calls()
            .contains(&Call::StartAgreeing("b".into(), false))
    );

    // Low memory prompt on "b" retries "b" with ignore_low_memory = true.
    run.backend
        .fail_next_start(StartError::Problems(vec![Problem::LowMemory {
            need_mb: 8192,
            free_mb: 1024,
        }]));
    run.click(cx, "둘 켜기");
    run.click(cx, "그래도 켜기");
    assert!(run.backend.calls().contains(&Call::Start("b".into(), true)));

    // Port conflict names "둘", not "하나".
    run.backend
        .fail_next_start(StartError::Problems(vec![Problem::PortBusy {
            port: 25565,
        }]));
    run.click(cx, "둘 켜기");
    assert!(run.shows(cx, "'둘'을 켜지 않았습니다"));
    run.click_id(cx, "dialog-cancel");

    // Stopping "c" stops "c".
    run.click(cx, "셋 끄기");
    assert!(run.backend.calls().contains(&Call::Stop("c".into())));

    // Unknown and Stopping rows have disabled buttons with reasons.
    assert!(run.disabled(cx, "넷 켜기"));
    assert!(
        run.node(cx, "넷 켜기")["description"]
            .as_str()
            .is_some_and(|s| !s.is_empty())
    );
    assert!(run.disabled(cx, "다섯 끄기"));
    assert!(
        run.node(cx, "다섯 끄기")["description"]
            .as_str()
            .is_some_and(|s| !s.is_empty())
    );
}

#[gpui_kit::test]
fn an_unreadable_server_has_a_row_with_the_reason(cx: &mut TestAppContext) {
    let backend = DemoBackend::new()
        .with_server("ok", "참나무 마을")
        .with_server("missing", "사라진 서버")
        .with_server("bad", "깨진 서버");
    backend.break_server("missing", BrokenWhy::Missing);
    backend.break_server("bad", BrokenWhy::Unreadable);
    let run = launch(cx, backend);
    run.click(cx, "홈");

    assert!(run.shows(cx, "사라진 서버"));
    assert!(run.shows(cx, "서버 폴더를 찾을 수 없습니다."));
    assert!(run.shows(cx, "깨진 서버"));
    assert!(run.shows(cx, "서버 정보 파일(server.json)을 읽을 수 없습니다."));

    assert!(run.disabled(cx, "사라진 서버 켜기"));
    assert!(
        run.node(cx, "사라진 서버 켜기")["description"]
            .as_str()
            .is_some_and(|s| s.contains("서버 폴더를 찾을 수 없습니다"))
    );

    // Clicking the unreadable row opens its recovery screen.
    run.click_id(cx, "home-row-missing");
    assert_eq!(cx.read(|cx| run.model.read(cx).page()), Page::Overview);
    assert_eq!(
        cx.read(|cx| run.model.read(cx).selected().map(|s| s.id.clone())),
        Some("missing".to_string())
    );
}

#[gpui_kit::test]
fn home_works_with_the_keyboard(cx: &mut TestAppContext) {
    let backend = DemoBackend::new()
        .with_server("a", "참나무 마을")
        .with_server("b", "모드 서버");
    backend.set_state("a", running_for(30));
    let run = launch(cx, backend);
    run.click(cx, "홈");

    // Search via keyboard and clear with Escape.
    run.tab_to(cx, "서버 찾기");
    run.type_text(cx, "모드");
    assert!(run.has_row(cx, "b"));
    assert!(!run.has_row(cx, "a"));
    run.press(cx, "escape");
    assert!(run.has_row(cx, "a"));
    assert!(run.has_row(cx, "b"));

    // Filter via keyboard arrows.
    run.tab_to(cx, "전체");
    run.press(cx, "right");
    assert!(run.has_row(cx, "a"));
    assert!(!run.has_row(cx, "b"));
    run.press(cx, "left");
    assert!(run.has_row(cx, "b"));

    // Start a server via its row button with Enter.
    run.tab_to(cx, "모드 서버 켜기");
    run.press(cx, "enter");
    assert!(
        run.backend
            .calls()
            .contains(&Call::Start("b".into(), false))
    );

    // Open a server's overview from its row with Enter.
    run.tab_to_id(cx, "home-row-b");
    run.press(cx, "enter");
    assert_eq!(cx.read(|cx| run.model.read(cx).page()), Page::Overview);
    assert_eq!(
        cx.read(|cx| run.model.read(cx).selected().map(|s| s.id.clone())),
        Some("b".to_string())
    );
}
