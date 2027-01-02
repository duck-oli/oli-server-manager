//! The order of the servers and their folders in `AppModel`.

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    time::{Duration, SystemTime},
};

use gpui_kit::{
    AnyWindowHandle, App, AppContext as _, Background, Bounds, Entity, Hsla, Modifiers,
    MouseButton, MouseDownEvent, MouseUpEvent, Pixels, PlatformInput, Point, ScaledPixels,
    ScrollDelta, SharedString, TestAppContext, VisualTestContext, Window, WindowVisibility, point,
    px, size,
    test::{TestEventExt as _, TestQueryExt as _, TestWindowExt as _},
};
use mcsm_core::{
    Error,
    backup::{BackupJob, Stage, Work},
    files::RelPath,
    jobs::JobState,
    layout::{Group, Item, Layout, LayoutChange, Spot},
    metrics::{Overview, Usage},
    model::ServerKind,
    ping::Players,
    run::{Problem, RunState, StartError},
};
use mcsm_manager::{
    AppModel, BrokenWhy, Desktop, Notification, Page, Place, Question,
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
    desktop: Rc<FakeDesktop>,
    backend: Rc<DemoBackend>,
    model: Entity<AppModel>,
}

fn launch(cx: &mut TestAppContext, backend: DemoBackend) -> Run {
    cx.update(mcsm_ui::init);
    cx.update(|cx| cx.set_reduce_motion(true));
    let backend = Rc::new(backend);
    let desktop = Rc::new(FakeDesktop::default());
    let model = cx.update(|cx| {
        let model = AppModel::launch(backend.clone(), desktop.clone(), cx);
        // As one who has gone to a server: the app itself starts at home.
        model.update(cx, |model, cx| model.open(Page::Overview, cx));
        open_main_window(&model, cx);
        model
    });
    cx.run_until_parked();
    let run = Run {
        desktop,
        backend,
        model,
    };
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

    fn right_click(&self, cx: &mut TestAppContext, id: &str) {
        let id = gpui_kit::SharedString::from(id.to_string());
        self.step(cx, |window, cx| window.right_click(id, cx));
    }

    fn has_label(&self, cx: &mut TestAppContext, name: &str) -> bool {
        self.step(cx, |window, _| window.try_find_by_label(name).is_some())
    }

    fn renames(&self) -> Vec<String> {
        let calls = self.backend.calls().into_iter();
        calls
            .filter_map(|call| match call {
                Call::Update(id) => Some(id),
                _ => None,
            })
            .collect()
    }

    fn name_of(&self, cx: &mut TestAppContext, id: &str) -> String {
        cx.read(|cx| self.model.read(cx).name_of(id))
    }

    /// What is in the field that has the name.
    fn value(&self, cx: &mut TestAppContext, name: &str) -> String {
        self.node(cx, name)["value"]
            .as_str()
            .unwrap_or_else(|| panic!("{name} has no value"))
            .to_string()
    }

    /// Types over all that is in the focused field.
    fn retype(&self, cx: &mut TestAppContext, text: &str) {
        self.press(cx, "ctrl-a");
        self.press(cx, "backspace");
        if !text.is_empty() {
            self.type_text(cx, text);
        }
    }

    /// Presses it at once, without the time it takes to look.
    fn click_id_of_answer(&self, cx: &mut TestAppContext, number: usize) {
        self.step(cx, |window, cx| window.click(("dialog-action", number), cx));
    }

    /// Presses the answer of this number of the window that asks.
    fn answer(&self, cx: &mut TestAppContext, number: usize) {
        cx.executor().advance_clock(Duration::from_millis(600));
        self.step(cx, |window, cx| window.click(("dialog-action", number), cx));
    }

    /// What the window that asks is called.
    fn title(&self, cx: &mut TestAppContext) -> Option<String> {
        if !self.has_id(cx, "dialog-title") {
            return None;
        }
        let mut names = self.names(cx);
        names.retain(|name| name.ends_with('?'));
        names.pop()
    }

    fn set_state(&self, cx: &mut TestAppContext, id: &str, state: RunState) {
        self.backend.set_state(id, state);
        cx.run_until_parked();
    }

    /// Whether an entry of the open menu is dimmed, and why.
    fn entry(&self, cx: &mut TestAppContext, id: &'static str) -> (String, Option<String>) {
        self.tree(cx);
        let (name, dimmed) = self.step(cx, |window, _| {
            let found = window.find(id);
            let name = found.label().unwrap_or_default().to_string();
            (name, found.disabled() == Some(true))
        });
        let why = self.node(cx, &name)["description"]
            .as_str()
            .map(str::to_string);
        assert_eq!(dimmed, why.is_some(), "{name}: {why:?}");
        (name, why)
    }

    /// What was asked of the servers.
    fn orders(&self) -> Vec<Call> {
        let calls = self.backend.calls().into_iter();
        calls
            .filter(|call| {
                matches!(
                    call,
                    Call::Start(..)
                        | Call::Stop(_)
                        | Call::Restart(_)
                        | Call::Forget(_)
                        | Call::Trash(_)
                )
            })
            .collect()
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

/// Another window comes to the front, and this one is left again.
fn go_to_another_window(run: &Run, cx: &mut TestAppContext) {
    let window = run.open(cx);
    VisualTestContext::from_window(window, cx).deactivate_window();
    cx.run_until_parked();
    // The loss of the front is seen when the window is drawn.
    run.step(cx, |_, _| {});
}

/// A press and release of the right button at a point of the window.
fn right_click_at(window: &mut Window, position: Point<Pixels>, cx: &mut App) {
    let modifiers = Modifiers::default();
    window.dispatch_event(
        PlatformInput::MouseDown(MouseDownEvent {
            button: MouseButton::Right,
            position,
            modifiers,
            click_count: 1,
            first_mouse: false,
        }),
        cx,
    );
    window.dispatch_event(
        PlatformInput::MouseUp(MouseUpEvent {
            button: MouseButton::Right,
            position,
            modifiers,
            click_count: 1,
        }),
        cx,
    );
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

/// At the start it is not found out at once whether one was left on.
#[gpui_kit::test]
fn what_is_on_is_counted_only_if_all_is_known(cx: &mut TestAppContext) {
    let run = launch(
        cx,
        rowed(&[("g", "지난 시즌", false, &["a", "b"]), alone("c")]),
    );
    run.click(cx, "홈");
    let counted = |cx: &mut TestAppContext| {
        let names = run.names(cx);
        names.into_iter().find(|name| name.starts_with("3개"))
    };
    run.set_state(cx, "a", running_for(3));
    assert_eq!(counted(cx).as_deref(), Some("3개, 켜짐 1"));
    run.set_state(cx, "b", RunState::Unknown);
    assert_eq!(counted(cx).as_deref(), Some("3개"));
    assert!(run.has_label(cx, "지난 시즌 폴더, 서버 2개"));
    let since = SystemTime::now();
    run.set_state(cx, "b", RunState::Left { since });
    assert_eq!(counted(cx).as_deref(), Some("3개, 켜짐 2"));
    assert!(run.has_label(cx, "지난 시즌 폴더, 서버 2개, 켜짐 2"));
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

/// Nothing else happens by which the page would be drawn again.
#[gpui_kit::test]
fn a_row_at_home_lights_up_as_the_pointer_comes_and_goes(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::new().with_server("b", "모드 실험실"));
    run.model.update(cx, |model, cx| model.open(Page::Home, cx));
    let window = run.open(cx);
    let on = run.step(cx, |window, _| window.find("home-row-b").bounds().center());
    // As it was drawn last: a frame that is asked for would be drawn with the colour. The
    // whole window lies on the same colour.
    let lit = |cx: &mut TestAppContext| {
        let lit = cx.update_window(window, |_, window, _| {
            let scale = window.scale_factor();
            let rail: Background = mcsm_ui::tokens::color::RAIL.into();
            window.painted_quads().iter().any(|quad| {
                let bounds = quad.bounds.map(|part| px(part.0 / scale));
                quad.background == rail && bounds.size.height < px(100.) && bounds.contains(&on)
            })
        });
        lit.unwrap()
    };
    let point_at = |cx: &mut TestAppContext, at| {
        let mut mouse = VisualTestContext::from_window(window, cx);
        mouse.simulate_mouse_move(at, None, Modifiers::default());
        cx.run_until_parked();
    };
    let away = point(on.x, px(2.));
    point_at(cx, away);
    assert!(!lit(cx));
    point_at(cx, on);
    assert!(lit(cx));
    point_at(cx, away);
    assert!(!lit(cx));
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
    // The way out of it stands with the words.
    run.step(cx, |window, cx| window.click("found-none-clear", cx));
    assert!(run.has_row(cx, "s1"));
    assert!(!run.shows(cx, "찾는 서버가 없습니다"));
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
    assert_eq!(
        run.title(cx).as_deref(),
        Some("'둘' · Minecraft EULA에 동의하시겠어요?")
    );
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
    assert_eq!(
        run.title(cx).as_deref(),
        Some("메모리가 부족한데 '둘'을 켤까요?")
    );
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

/// It comes by itself once its drive answers.
#[gpui_kit::test]
fn a_server_whose_drive_hangs_is_read_again_until_it_answers(cx: &mut TestAppContext) {
    let backend = DemoBackend::new()
        .with_server("ok", "참나무 마을")
        .with_server("far", "먼 서버");
    backend.break_server("far", BrokenWhy::Hangs);
    let run = launch(cx, backend);
    run.click(cx, "홈");
    assert!(run.shows(cx, "참나무 마을"));
    assert!(run.shows(cx, "서버 폴더가 응답하지 않습니다."));
    let wait = |cx: &mut TestAppContext| {
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(6));
        cx.run_until_parked();
    };
    wait(cx);
    assert!(run.shows(cx, "서버 폴더가 응답하지 않습니다."));
    run.backend.mend_server("far");
    wait(cx);
    assert!(!run.shows(cx, "서버 폴더가 응답하지 않습니다."));
    assert!(run.shows(cx, "먼 서버"));
}

/// Also where it is still shown as it was before.
#[gpui_kit::test]
fn a_server_that_is_shown_from_before_is_read_again_too(cx: &mut TestAppContext) {
    let backend = DemoBackend::new().with_server("far", "먼 서버");
    backend.set_list_late(true);
    let run = launch(cx, backend);
    run.click(cx, "홈");
    assert!(run.shows(cx, "먼 서버"));
    let wait = |cx: &mut TestAppContext| {
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(6));
        cx.run_until_parked();
    };
    run.backend.break_server("far", BrokenWhy::Missing);
    run.backend.set_list_late(false);
    wait(cx);
    assert!(run.shows(cx, "서버 폴더를 찾을 수 없습니다."));
    // It came back, and is left alone from then on.
    run.backend.mend_server("far");
    wait(cx);
    assert!(run.shows(cx, "서버 폴더를 찾을 수 없습니다."));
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

    // The menu by ⋯, by the menu key and by Shift+F10: the arrows move in it,
    // Escape closes it, and the focus is back where it was.
    let menu_focus = |cx: &mut TestAppContext, id: &'static str| {
        run.step(cx, |window, _| window.find(id).focused() == Some(true))
    };
    run.tab_to(cx, "모드 서버 메뉴");
    run.press(cx, "enter");
    assert!(menu_focus(cx, "menu-start"));
    run.press(cx, "down");
    assert!(menu_focus(cx, "menu-address"));
    run.press(cx, "up");
    run.press(cx, "up");
    assert!(menu_focus(cx, "menu-delete"));
    run.press(cx, "home");
    assert!(menu_focus(cx, "menu-start"));
    run.press(cx, "end");
    assert!(menu_focus(cx, "menu-delete"));
    run.press(cx, "escape");
    assert!(!run.has_id(cx, "menu-start"));
    assert!(run.focused(cx, "모드 서버 메뉴"));
    for key in ["menu", "shift-f10"] {
        run.press(cx, key);
        assert!(run.has_id(cx, "menu-start"), "{key}");
        run.press(cx, "tab");
        assert!(!run.has_id(cx, "menu-start"), "{key}");
        assert!(run.focused(cx, "모드 서버 메뉴"), "{key}");
    }

    // Enter uses the entry, and a name is changed with no mouse at all.
    run.press(cx, "enter");
    while !menu_focus(cx, "menu-rename") {
        run.press(cx, "down");
    }
    run.press(cx, "enter");
    assert!(run.focused(cx, "서버 이름"));
    run.retype(cx, "모드 마을");
    run.press(cx, "enter");
    assert_eq!(run.name_of(cx, "b"), "모드 마을");
    assert!(run.focused(cx, "모드 마을 메뉴"), "the focus is lost");
    assert!(!run.has_id(cx, "menu-start"), "Enter pressed ⋯ again");

    // A folder, by its heading.
    run.change(cx, LayoutChange::new_group("b"));
    cx.run_until_parked();
    let group = match &run.backend.layout_now().items[1] {
        Item::Group(group) => group.id.clone(),
        other => panic!("expected a folder, got {other:?}"),
    };
    for _ in 0..40 {
        run.press(cx, "tab");
        if run.focused(cx, "새 폴더") {
            break;
        }
    }
    assert!(run.focused(cx, "새 폴더"), "Tab does not reach the heading");
    run.press(cx, "shift-f10");
    assert!(menu_focus(cx, "menu-rename"));
    run.press(cx, "down");
    assert!(menu_focus(cx, "menu-ungroup"));
    run.press(cx, "escape");
    assert!(run.focused(cx, "새 폴더"));
    assert!(run.has_group(cx, &group));

    // A tile of the row of servers.
    run.tab_to(cx, "참나무 마을, 켜짐");
    run.press(cx, "menu");
    assert!(menu_focus(cx, "menu-stop"));
    run.press(cx, "escape");
    assert!(run.focused(cx, "참나무 마을, 켜짐"));

    // Open a server's overview from its row with Enter.
    run.tab_to_id(cx, "home-row-b");
    run.press(cx, "enter");
    assert_eq!(cx.read(|cx| run.model.read(cx).page()), Page::Overview);
    assert_eq!(
        cx.read(|cx| run.model.read(cx).selected().map(|s| s.id.clone())),
        Some("b".to_string())
    );
}

#[gpui_kit::test]
fn a_name_is_changed_in_its_row(cx: &mut TestAppContext) {
    let backend = DemoBackend::new()
        .with_server("a", "하나")
        .with_server("b", "둘");
    let run = launch(cx, backend);
    run.click(cx, "홈");

    // Enter saves, trimmed, and only of the row it was asked in.
    run.click(cx, "둘 메뉴");
    run.click(cx, "이름 바꾸기");
    assert_eq!(run.value(cx, "서버 이름"), "둘");
    assert!(run.focused(cx, "서버 이름"));
    run.retype(cx, "  새 이름  ");
    run.press(cx, "enter");
    assert_eq!(run.renames(), ["b"]);
    assert_eq!(run.name_of(cx, "b"), "새 이름");
    assert_eq!(run.name_of(cx, "a"), "하나");
    assert!(!run.has_label(cx, "서버 이름"));

    // Leaving the field saves.
    run.click(cx, "하나 메뉴");
    run.click(cx, "이름 바꾸기");
    run.retype(cx, "첫째");
    run.click_id(cx, "home-count");
    assert_eq!(run.renames(), ["b", "a"]);
    assert_eq!(run.name_of(cx, "a"), "첫째");
    assert!(!run.has_label(cx, "서버 이름"));

    // Esc does not.
    run.click(cx, "첫째 메뉴");
    run.click(cx, "이름 바꾸기");
    run.retype(cx, "버릴 이름");
    run.press(cx, "escape");
    assert_eq!(run.renames(), ["b", "a"]);
    assert_eq!(run.name_of(cx, "a"), "첫째");
    assert!(!run.has_label(cx, "서버 이름"));

    // Nothing but the same name is nothing to save.
    run.click(cx, "첫째 메뉴");
    run.click(cx, "이름 바꾸기");
    run.press(cx, "enter");
    assert_eq!(run.renames(), ["b", "a"]);

    // A blank name and one of 65 characters are refused with the reason of the
    // settings of a server, and the field stays for them.
    run.click(cx, "첫째 메뉴");
    run.click(cx, "이름 바꾸기");
    run.retype(cx, "   ");
    run.press(cx, "enter");
    assert!(run.shows(cx, "이름을 적어 주세요"));
    assert!(run.has_label(cx, "서버 이름"));
    run.retype(cx, &"가".repeat(65));
    run.press(cx, "enter");
    assert!(run.shows(cx, "이름은 64자까지 적을 수 있습니다"));
    // Leaving a field with such a name saves nothing.
    run.press(cx, "tab");
    assert!(!run.has_label(cx, "서버 이름"));
    assert_eq!(run.renames(), ["b", "a"]);
    assert_eq!(run.name_of(cx, "a"), "첫째");

    // Leaving with the keyboard saves as well.
    run.click(cx, "첫째 메뉴");
    run.click(cx, "이름 바꾸기");
    run.retype(cx, "첫째 서버");
    run.press(cx, "tab");
    assert_eq!(run.name_of(cx, "a"), "첫째 서버");
    assert!(!run.has_label(cx, "서버 이름"));

    // 64 characters are a name.
    run.click(cx, "첫째 서버 메뉴");
    run.click(cx, "이름 바꾸기");
    run.retype(cx, &"가".repeat(64));
    run.press(cx, "enter");
    assert_eq!(run.name_of(cx, "a"), "가".repeat(64));
}

#[gpui_kit::test]
fn a_folder_is_renamed_and_undone_from_its_heading(cx: &mut TestAppContext) {
    let backend = DemoBackend::new()
        .with_server("a", "하나")
        .with_server("b", "둘");
    backend.set_layout(Layout {
        items: vec![Item::Group(Group {
            id: "group-old".to_string(),
            name: "지난 시즌".to_string(),
            open: false,
            servers: vec!["a".to_string(), "b".to_string()],
        })],
    });
    let run = launch(cx, backend);
    run.click(cx, "홈");
    let folder = || match run.backend.layout_now().items.first() {
        Some(Item::Group(group)) => Some(group.name.clone()),
        _ => None,
    };

    run.right_click(cx, "home-group-group-old");
    assert!(run.has_label(cx, "폴더 삭제"));
    assert!(!run.has_label(cx, "삭제"));
    run.click(cx, "이름 바꾸기");
    assert_eq!(run.value(cx, "폴더 이름"), "지난 시즌");
    run.retype(cx, "올해");
    run.press(cx, "enter");
    assert_eq!(folder().as_deref(), Some("올해"));
    assert!(run.renames().is_empty());

    run.right_click(cx, "home-group-group-old");
    run.click(cx, "이름 바꾸기");
    run.retype(cx, &"가".repeat(65));
    run.press(cx, "enter");
    assert!(run.shows(cx, "이름은 64자까지 적을 수 있습니다"));
    run.press(cx, "escape");
    assert_eq!(folder().as_deref(), Some("올해"));

    run.right_click(cx, "home-group-group-old");
    run.click(cx, "폴더 삭제");
    assert_eq!(folder(), None);
    assert!(!run.has_group(cx, "group-old"));
    assert_eq!(run.layout_servers(cx), ["a", "b"]);
}

#[gpui_kit::test]
fn a_name_is_changed_beside_its_tile(cx: &mut TestAppContext) {
    let backend = DemoBackend::new()
        .with_server("a", "하나")
        .with_server("b", "둘");
    let run = launch(cx, backend);

    // Also of a server that is not the chosen one.
    run.right_click(cx, "server-b");
    run.click(cx, "이름 바꾸기");
    assert_eq!(run.value(cx, "서버 이름"), "둘");
    assert!(run.focused(cx, "서버 이름"));
    run.retype(cx, "다른 이름");
    run.press(cx, "enter");
    assert_eq!(run.renames(), ["b"]);
    assert_eq!(run.name_of(cx, "b"), "다른 이름");
    assert_eq!(run.name_of(cx, "a"), "하나");
    assert!(!run.has_label(cx, "서버 이름"));
    assert_eq!(
        cx.read(|cx| run.model.read(cx).selected().map(|s| s.id.clone())),
        Some("a".to_string())
    );

    // A press elsewhere leaves the field, which saves.
    run.right_click(cx, "server-b");
    run.click(cx, "이름 바꾸기");
    run.retype(cx, "또 다른 이름");
    run.click_id(cx, "server-a");
    assert_eq!(run.name_of(cx, "b"), "또 다른 이름");
    assert_eq!(run.name_of(cx, "a"), "하나");
    assert!(!run.has_label(cx, "서버 이름"));

    run.right_click(cx, "server-b");
    run.click(cx, "이름 바꾸기");
    run.retype(cx, "버릴 이름");
    run.press(cx, "escape");
    assert_eq!(run.name_of(cx, "b"), "또 다른 이름");
    assert!(!run.has_label(cx, "서버 이름"));
}

#[gpui_kit::test]
fn a_server_that_goes_while_it_is_renamed_changes_no_other(cx: &mut TestAppContext) {
    let backend = DemoBackend::new()
        .with_server("a", "하나")
        .with_server("b", "둘")
        .with_server("c", "셋");
    let run = launch(cx, backend);
    let reload = |cx: &mut TestAppContext| {
        cx.update(|cx| run.model.update(cx, |model, cx| model.reload(cx)));
        cx.run_until_parked();
    };

    // In its row.
    run.click(cx, "홈");
    run.click(cx, "둘 메뉴");
    run.click(cx, "이름 바꾸기");
    run.retype(cx, "남의 이름");
    run.backend.forget_quietly("b");
    reload(cx);
    assert!(!run.has_label(cx, "서버 이름"));
    run.press(cx, "enter");
    assert!(run.renames().is_empty());
    assert_eq!(run.name_of(cx, "a"), "하나");
    assert_eq!(run.name_of(cx, "c"), "셋");

    // Beside its tile.
    run.right_click(cx, "server-c");
    run.click(cx, "이름 바꾸기");
    run.retype(cx, "남의 이름");
    run.backend.forget_quietly("c");
    reload(cx);
    assert!(!run.has_label(cx, "서버 이름"));
    run.press(cx, "enter");
    assert!(run.renames().is_empty());
    assert_eq!(run.name_of(cx, "a"), "하나");

    // A page that changes by itself.
    run.click(cx, "하나 메뉴");
    run.click(cx, "이름 바꾸기");
    run.retype(cx, "남의 이름");
    cx.update(|cx| {
        run.model
            .update(cx, |model, cx| model.open(Page::AppSettings, cx));
    });
    cx.run_until_parked();
    assert!(!run.has_label(cx, "서버 이름"));
    assert!(run.renames().is_empty());
    run.click(cx, "홈");
    assert!(!run.has_label(cx, "서버 이름"), "the field came back");

    run.right_click(cx, "server-a");
    run.click(cx, "이름 바꾸기");
    run.retype(cx, "남의 이름");
    cx.update(|cx| {
        run.model
            .update(cx, |model, cx| model.open(Page::AppSettings, cx));
    });
    cx.run_until_parked();
    assert!(!run.has_label(cx, "서버 이름"));
    assert!(run.renames().is_empty());
    assert_eq!(run.name_of(cx, "a"), "하나");
}

#[gpui_kit::test]
fn the_menu_looks_at_the_state_again_when_it_is_used(cx: &mut TestAppContext) {
    let backend = DemoBackend::new()
        .with_server("a", "하나")
        .with_server("b", "둘");
    backend.set_state("a", running_for(10));
    let run = launch(cx, backend);
    run.click(cx, "홈");
    let open = |cx: &mut TestAppContext, name: &str| run.click(cx, name);
    let used = |cx: &mut TestAppContext, entry: &'static str| {
        run.click_id(cx, entry);
        assert!(!run.has_id(cx, entry), "the menu stayed");
    };

    // Stopped after the menu opened: [끄기] neither stops nor starts it.
    open(cx, "하나 메뉴");
    assert_eq!(run.entry(cx, "menu-stop"), ("끄기".to_string(), None));
    assert!(!run.has_id(cx, "menu-start"));
    run.set_state(cx, "a", RunState::Stopped);
    used(cx, "menu-stop");
    assert_eq!(run.orders(), []);

    // Started after it opened: [켜기] does nothing, and neither does deleting.
    open(cx, "하나 메뉴");
    run.set_state(cx, "a", running_for(0));
    used(cx, "menu-start");
    assert_eq!(run.orders(), []);
    run.set_state(cx, "a", RunState::Stopped);
    open(cx, "하나 메뉴");
    run.set_state(cx, "a", running_for(0));
    used(cx, "menu-delete");
    assert_eq!(run.title(cx), None);

    open(cx, "하나 메뉴");
    run.set_state(cx, "a", RunState::Stopped);
    used(cx, "menu-restart");
    assert_eq!(run.orders(), []);

    // What still fits is done, to the server of the menu.
    open(cx, "둘 메뉴");
    used(cx, "menu-start");
    assert_eq!(run.orders(), [Call::Start("b".into(), false)]);
    run.set_state(cx, "b", running_for(1));
    open(cx, "둘 메뉴");
    used(cx, "menu-restart");
    assert_eq!(run.orders().last(), Some(&Call::Restart("b".into())));
    open(cx, "둘 메뉴");
    used(cx, "menu-stop");
    assert_eq!(run.orders().last(), Some(&Call::Stop("b".into())));
}

#[gpui_kit::test]
fn what_cannot_be_done_now_is_dimmed_with_its_reason(cx: &mut TestAppContext) {
    let backend = DemoBackend::new()
        .with_server("on", "켜진 서버")
        .with_server("unknown", "모르는 서버")
        .with_server("left", "남은 서버")
        .with_server("broken", "깨진 서버")
        .with_server("going", "가는 서버");
    backend.set_state("on", running_for(5));
    backend.set_state("unknown", RunState::Unknown);
    backend.leave_running("left", SystemTime::now());
    backend.break_server("broken", BrokenWhy::Unreadable);
    let run = launch(cx, backend);
    // What becomes of the server that was left running is asked first.
    run.click_id(cx, "dialog-cancel");
    run.click(cx, "홈");
    let why = |cx: &mut TestAppContext, entry: &'static str| run.entry(cx, entry).1;
    let said = |text: &str| Some(text.to_string());

    run.right_click(cx, "home-row-on");
    for entry in ["menu-stop", "menu-restart", "menu-address", "menu-rename"] {
        assert_eq!(why(cx, entry), None, "{entry}");
    }
    assert_eq!(
        why(cx, "menu-delete"),
        said("서버를 끈 뒤에 삭제할 수 있습니다")
    );
    // A dimmed one is reached by the arrows, to be heard, and does nothing.
    run.press(cx, "end");
    assert!(run.step(cx, |window, _| {
        window.find("menu-delete").focused() == Some(true)
    }));
    run.press(cx, "enter");
    assert_eq!(run.title(cx), None);
    assert!(run.has_id(cx, "menu-delete"));
    run.press(cx, "escape");

    run.right_click(cx, "home-row-unknown");
    let checking = said("서버가 켜져 있는지 확인하고 있습니다");
    assert_eq!(
        run.entry(cx, "menu-start"),
        ("켜기".to_string(), checking.clone())
    );
    assert!(!run.has_id(cx, "menu-restart"));
    assert_eq!(why(cx, "menu-delete"), checking);
    run.press(cx, "escape");

    run.right_click(cx, "home-row-left");
    let left = said("매니저 밖에서 켜져 있습니다");
    assert_eq!(
        run.entry(cx, "menu-stop"),
        ("끄기".to_string(), left.clone())
    );
    assert_eq!(why(cx, "menu-restart"), left);
    assert!(why(cx, "menu-delete").is_some());
    run.press(cx, "escape");

    // One that cannot be read can only be opened and deleted.
    run.right_click(cx, "home-row-broken");
    for entry in [
        "menu-start",
        "menu-address",
        "menu-rename",
        "menu-new-folder",
    ] {
        let why = why(cx, entry).unwrap_or_default();
        assert!(why.contains("server.json"), "{entry}: {why}");
    }
    assert_eq!(why(cx, "menu-explorer"), None);
    assert_eq!(why(cx, "menu-delete"), None);
    // A dimmed one does nothing.
    run.click_id(cx, "menu-start");
    assert_eq!(run.orders(), []);
    run.press(cx, "escape");

    run.backend.hold_trash();
    run.right_click(cx, "home-row-going");
    run.click_id(cx, "menu-delete");
    run.answer(cx, 1);
    assert_eq!(run.title(cx), None);
    run.right_click(cx, "home-row-going");
    let going = said("서버를 삭제하고 있습니다");
    for entry in [
        "menu-start",
        "menu-address",
        "menu-rename",
        "menu-explorer",
        "menu-new-folder",
        "menu-delete",
    ] {
        assert_eq!(why(cx, entry), going, "{entry}");
    }
}

#[gpui_kit::test]
fn the_menu_copies_the_address_opens_the_folder_and_moves_between_folders(cx: &mut TestAppContext) {
    let backend = DemoBackend::new()
        .with_server("a", "하나")
        .with_server("b", "둘");
    let run = launch(cx, backend);
    run.click(cx, "홈");

    run.right_click(cx, "home-row-b");
    run.click_id(cx, "menu-address");
    let copied = cx.read_from_clipboard().and_then(|item| item.text());
    assert_eq!(copied.as_deref(), Some("192.168.0.12:25565"));
    assert!(run.shows(cx, "같은 네트워크 주소를 복사했습니다"));

    run.right_click(cx, "home-row-b");
    run.click_id(cx, "menu-explorer");
    let opened = Call::Open("b".into(), Place::Folder(RelPath::root()));
    assert!(run.backend.calls().contains(&opened));

    run.right_click(cx, "home-row-a");
    assert_eq!(run.entry(cx, "menu-new-folder").0, "새 폴더에 넣기");
    run.click_id(cx, "menu-new-folder");
    let items = run.backend.layout_now().items;
    let Item::Group(group) = &items[0] else {
        panic!("expected a folder, got {items:?}");
    };
    assert_eq!(group.servers, ["a"]);

    run.right_click(cx, "home-row-a");
    assert_eq!(run.entry(cx, "menu-leave-folder").0, "폴더에서 빼기");
    run.click_id(cx, "menu-leave-folder");
    assert_eq!(run.layout_servers(cx), ["a", "b"]);
    assert!(
        run.backend
            .layout_now()
            .items
            .iter()
            .all(|item| matches!(item, Item::Server(_)))
    );
}

#[gpui_kit::test]
fn deleting_from_the_menu_asks_as_the_settings_do(cx: &mut TestAppContext) {
    let backend = DemoBackend::new()
        .with_server("a", "하나")
        .with_server("b", "둘")
        .with_server("c", "셋");
    let folder = backend.settings_now().servers_dir.join("둘");
    let run = launch(cx, backend);
    run.click(cx, "홈");

    // One window with the folder of the server and both ways.
    run.click(cx, "둘 메뉴");
    run.click_id(cx, "menu-delete");
    assert_eq!(run.title(cx).as_deref(), Some("'둘'을 삭제할까요?"));
    assert!(run.shows(cx, &folder.display().to_string()));
    for answer in ["취소", "목록에서 빼기", "휴지통으로 보내기"] {
        assert!(run.has_label(cx, answer), "{answer}");
    }
    // Nothing is deleted by Enter, which the focus gives to [취소] at most, and
    // nothing by a press elsewhere, which leaves the window where it is.
    run.press(cx, "enter");
    assert_eq!(run.orders(), []);
    if run.title(cx).is_none() {
        run.click(cx, "둘 메뉴");
        run.click_id(cx, "menu-delete");
    }
    run.click_id(cx, "home-count");
    assert_eq!(run.title(cx).as_deref(), Some("'둘'을 삭제할까요?"));
    assert_eq!(run.orders(), []);
    run.click_id(cx, "dialog-cancel");
    assert_eq!(run.title(cx), None);
    assert_eq!(run.orders(), []);

    // One answer does it: no other question comes. Not one that was pressed
    // before the window had been there to be seen.
    run.click(cx, "둘 메뉴");
    run.click_id(cx, "menu-delete");
    run.click_id_of_answer(cx, 0);
    assert_eq!(run.orders(), []);
    run.answer(cx, 0);
    assert_eq!(run.title(cx), None);
    assert_eq!(run.orders(), [Call::Forget("b".into())]);
    assert_eq!(run.server_ids(cx), ["a", "c"]);
    assert_eq!(cx.read(|cx| run.model.read(cx).page()), Page::Home);

    run.click(cx, "하나 메뉴");
    run.click_id(cx, "menu-delete");
    run.answer(cx, 1);
    assert_eq!(run.title(cx), None);
    assert_eq!(run.orders().last(), Some(&Call::Trash("a".into())));
    assert_eq!(run.server_ids(cx), ["c"]);
}

#[gpui_kit::test]
fn settings_that_are_not_saved_are_asked_about_before_deleting(cx: &mut TestAppContext) {
    let backend = DemoBackend::new()
        .with_server("a", "하나")
        .with_server("b", "둘");
    let run = launch(cx, backend);
    cx.update(|cx| {
        run.model
            .update(cx, |model, cx| model.open(Page::Settings, cx));
    });
    cx.run_until_parked();
    run.click(cx, "서버 실행");
    run.tab_to(cx, "서버 이름");
    run.retype(cx, "새 이름");
    let unsaved = "저장하지 않은 항목이 1개 있습니다. 저장할까요?";

    // Another server takes nothing of this one with it.
    run.right_click(cx, "server-b");
    run.click_id(cx, "menu-delete");
    assert_eq!(run.title(cx).as_deref(), Some("'둘'을 삭제할까요?"));
    run.click_id(cx, "dialog-cancel");

    // Of this one it is asked before the window that deletes opens.
    run.right_click(cx, "server-a");
    run.click_id(cx, "menu-delete");
    assert_eq!(run.title(cx).as_deref(), Some(unsaved));
    run.click_id(cx, "dialog-cancel");
    assert_eq!(run.title(cx), None);
    assert_eq!(run.orders(), []);

    run.right_click(cx, "server-a");
    run.click_id(cx, "menu-delete");
    run.answer(cx, 0);
    assert_eq!(run.title(cx).as_deref(), Some("'하나'를 삭제할까요?"));
    assert_eq!(run.orders(), []);
    run.answer(cx, 1);
    assert_eq!(run.title(cx), None);
    assert_eq!(run.orders().last(), Some(&Call::Trash("a".into())));
    assert_eq!(cx.read(|cx| run.model.read(cx).page()), Page::Overview);
    assert_eq!(run.server_ids(cx), ["b"]);
}

#[gpui_kit::test]
fn the_field_of_a_name_keeps_the_menu_of_its_row_away(cx: &mut TestAppContext) {
    let backend = DemoBackend::new().with_server("a", "하나");
    let run = launch(cx, backend);
    run.click(cx, "홈");
    run.click(cx, "하나 메뉴");
    run.click(cx, "이름 바꾸기");
    run.retype(cx, "아직 적는 중");

    for key in ["menu", "shift-f10"] {
        run.press(cx, key);
        assert!(!run.has_id(cx, "menu-rename"), "{key}");
    }
    run.step(cx, |window, cx| {
        let field = window.find_by_label("서버 이름").bounds();
        right_click_at(window, field.center(), cx);
    });
    assert!(!run.has_id(cx, "menu-rename"));
    assert!(run.renames().is_empty());
    assert_eq!(run.value(cx, "서버 이름"), "아직 적는 중");
}

#[gpui_kit::test]
fn what_no_longer_fits_the_page_or_the_server_does_nothing(cx: &mut TestAppContext) {
    let backend = DemoBackend::new()
        .with_server("a", "하나")
        .with_server("b", "둘");
    let run = launch(cx, backend);
    run.click(cx, "홈");

    // [이름 바꾸기] of a row, once another page is shown.
    run.click(cx, "하나 메뉴");
    cx.update(|cx| {
        run.model
            .update(cx, |model, cx| model.open(Page::AppSettings, cx));
    });
    cx.run_until_parked();
    run.click_id(cx, "menu-rename");
    run.click(cx, "홈");
    assert!(!run.has_label(cx, "서버 이름"));

    // Started while the window for deleting was open: nothing more is asked.
    run.click(cx, "둘 메뉴");
    run.click_id(cx, "menu-delete");
    run.set_state(cx, "b", running_for(0));
    run.answer(cx, 1);
    assert_eq!(run.title(cx), None);
    assert_eq!(run.orders(), []);
}

#[gpui_kit::test]
fn another_window_in_front_leaves_the_name_being_typed(cx: &mut TestAppContext) {
    let backend = DemoBackend::new().with_server("a", "하나");
    let run = launch(cx, backend);
    run.click(cx, "홈");
    run.click(cx, "하나 메뉴");
    run.click(cx, "이름 바꾸기");
    run.retype(cx, "아직 적는 중");

    go_to_another_window(&run, cx);
    assert!(run.renames().is_empty());
    assert_eq!(run.value(cx, "서버 이름"), "아직 적는 중");
}

#[gpui_kit::test]
fn an_order_that_is_not_saved_yet_holds_quitting_and_the_update(cx: &mut TestAppContext) {
    let backend = DemoBackend::new()
        .with_server("a", "하나")
        .with_server("b", "둘");
    let run = launch(cx, backend);
    run.backend.hold_layout_saves();
    run.change(cx, LayoutChange::new_group("a"));
    run.change(cx, LayoutChange::new_group("b"));
    cx.run_until_parked();
    let held = cx.read(|cx| run.model.read(cx).holds_update(cx));
    assert_eq!(held, Some("잠시 뒤 바꿉니다"));

    cx.update(|cx| run.model.update(cx, |model, cx| model.quit_from_tray(cx)));
    cx.run_until_parked();
    assert_eq!(run.desktop.quits.get(), 0);
    run.backend.release_next_layout_save();
    cx.run_until_parked();
    assert_eq!(run.desktop.quits.get(), 0, "one is still on the way");
    run.backend.release_next_layout_save();
    cx.run_until_parked();
    assert_eq!(run.desktop.quits.get(), 1);
    let folders = run.backend.layout_now().items;
    assert!(folders.iter().all(|item| matches!(item, Item::Group(_))));
}

#[gpui_kit::test]
fn nothing_is_moved_before_the_saved_order_is_read(cx: &mut TestAppContext) {
    let backend = DemoBackend::new()
        .with_server("a", "하나")
        .with_server("b", "둘")
        .with_server("c", "셋");
    let saved = Layout {
        items: vec![
            Item::Group(Group {
                id: "group-g".to_string(),
                name: "모드".to_string(),
                open: true,
                servers: vec!["b".to_string()],
            }),
            Item::Server("a".to_string()),
            Item::Server("c".to_string()),
        ],
    };
    backend.set_layout(saved.clone());
    let read = backend.hold_layout_read();
    let run = launch(cx, backend);
    let after_b = LayoutChange::Move {
        id: "a".to_string(),
        to: Spot::After("b".to_string()),
    };

    // Shown loose, a and b would look like neighbors, which they are not.
    run.change(cx, after_b.clone());
    run.change(cx, LayoutChange::new_group("c"));
    cx.run_until_parked();
    assert_eq!(run.layout_servers(cx), ["a", "b", "c"]);
    let _ = read.send(());
    cx.run_until_parked();
    assert_eq!(run.backend.layout_now(), saved);
    assert_eq!(
        cx.read(|cx| run.model.read(cx).layout().clone()),
        saved,
        "what was done before is not done later"
    );

    run.change(cx, after_b);
    cx.run_until_parked();
    assert_eq!(run.layout_servers(cx), ["b", "a", "c"]);
}

#[gpui_kit::test]
fn a_folder_name_with_a_line_break_is_refused_in_korean(cx: &mut TestAppContext) {
    let backend = DemoBackend::new().with_server("a", "하나");
    let run = launch(cx, backend);
    run.change(cx, LayoutChange::new_group("a"));
    cx.run_until_parked();
    let Item::Group(group) = run.backend.layout_now().items.remove(0) else {
        panic!("no folder");
    };
    run.change(
        cx,
        LayoutChange::Rename {
            group: group.id,
            name: "두\u{2028}줄".to_string(),
        },
    );
    cx.run_until_parked();
    assert!(run.shows(cx, "폴더 이름으로 쓸 수 없습니다"));
    assert!(!run.shows(cx, "group_name"));
}

/// The left button goes down, or comes up, at a point of the window.
fn left_button(window: &mut Window, position: Point<Pixels>, down: bool, cx: &mut App) {
    let (button, modifiers) = (MouseButton::Left, Modifiers::default());
    let event = if down {
        PlatformInput::MouseDown(MouseDownEvent {
            button,
            position,
            modifiers,
            click_count: 1,
            first_mouse: false,
        })
    } else {
        PlatformInput::MouseUp(MouseUpEvent {
            button,
            position,
            modifiers,
            click_count: 1,
        })
    };
    window.dispatch_event(event, cx);
}

#[gpui_kit::test]
fn a_press_on_the_power_button_does_only_what_it_said(cx: &mut TestAppContext) {
    let backend = DemoBackend::new().with_server("a", "하나");
    backend.set_state("a", running_for(10));
    let run = launch(cx, backend);
    run.click(cx, "홈");
    let press = |cx: &mut TestAppContext, name: &str, then: RunState| {
        let at = run.step(cx, |window, cx| {
            let at = window.find_by_label(name).bounds().center();
            left_button(window, at, true, cx);
            at
        });
        run.set_state(cx, "a", then);
        run.step(cx, |window, cx| left_button(window, at, false, cx));
    };

    press(cx, "하나 끄기", RunState::Stopped);
    assert_eq!(run.orders(), []);
    press(cx, "하나 켜기", running_for(0));
    assert_eq!(run.orders(), []);

    // A press that nothing came between does what it says.
    run.click(cx, "하나 끄기");
    assert_eq!(run.orders(), [Call::Stop("a".into())]);

    // The keyboard stays on the button while it becomes another.
    run.tab_to(cx, "하나 끄기");
    run.set_state(cx, "a", RunState::Stopped);
    assert!(run.focused(cx, "하나 켜기"));
}

#[gpui_kit::test]
fn home_stops_watching_on_a_job_and_while_minimized(cx: &mut TestAppContext) {
    let backend = DemoBackend::new().with_server("a", "하나");
    backend.set_state("a", running_for(10));
    let run = launch(cx, backend);
    run.click(cx, "홈");
    assert!(run.backend.is_watched("a"));

    let window = run.open(cx);
    cx.simulate_window_visibility_change(window, WindowVisibility::Hidden);
    cx.run_until_parked();
    assert!(!run.backend.is_watched("a"));
    // Also one that starts while no one sees it.
    run.set_state(cx, "a", RunState::Stopped);
    run.set_state(cx, "a", running_for(0));
    assert!(!run.backend.is_watched("a"));
    cx.simulate_window_visibility_change(window, WindowVisibility::Visible);
    cx.run_until_parked();
    assert!(run.backend.is_watched("a"));

    cx.update(|cx| run.model.update(cx, |model, cx| model.watch_job(1, cx)));
    cx.run_until_parked();
    assert!(!run.backend.is_watched("a"));
}

#[gpui_kit::test]
fn tab_scrolls_the_home_list_to_what_has_the_focus(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::many());
    let window = run.open(cx);
    cx.simulate_window_resize(window, size(px(940.), px(600.)));
    run.click(cx, "홈");
    let order = run.layout_servers(cx);
    let (first, last) = (order[0].clone(), order[order.len() - 1].clone());

    let reach = |cx: &mut TestAppContext, key: &str, id: String| {
        let id = SharedString::from(id);
        for _ in 0..200 {
            run.press(cx, key);
            let found = run.step(cx, |window, _| {
                let node = window.try_find(id.clone())?;
                (node.focused() == Some(true)).then(|| node.bounds())
            });
            if let Some(found) = found {
                return found;
            }
        }
        panic!("{key} does not reach {id}");
    };
    let top = run.step(cx, |window, _| {
        window.find_by_label("서버 찾기").bounds().bottom()
    });
    for (key, id) in [("tab", &last), ("shift-tab", &first)] {
        let row = reach(cx, key, format!("home-row-{id}"));
        assert!(
            row.top() >= top && row.bottom() <= px(600.),
            "{key}: {row:?} under {top:?}"
        );
    }
}

// The row of servers

/// A backend with these servers and folders, in this order. A folder is
/// `(id, name, open, servers)`; a server alone is `("", id, false, &[])`.
fn rowed(items: &[(&str, &str, bool, &[&str])]) -> DemoBackend {
    let mut backend = DemoBackend::new();
    let mut layout = Layout::default();
    for &(folder, name, open, servers) in items {
        if folder.is_empty() {
            backend = backend.with_server(name, name);
            layout.items.push(Item::Server(name.to_string()));
            continue;
        }
        for &id in servers {
            backend = backend.with_server(id, id);
        }
        layout.items.push(Item::Group(Group {
            id: folder.to_string(),
            name: name.to_string(),
            open,
            servers: servers.iter().map(|id| id.to_string()).collect(),
        }));
    }
    backend.set_layout(layout);
    backend
}

fn alone(id: &str) -> (&str, &str, bool, &[&str]) {
    ("", id, false, &[])
}

/// Where on a tile: in the middle, in its upper part and in its lower part.
const MIDDLE: f32 = 0.5;
const UPPER: f32 = 0.1;
const LOWER: f32 = 0.9;

fn folder_tile_id(id: &str) -> String {
    format!("folder-{id}")
}

impl Run {
    /// The order of the row: a folder is its name and what is in it, in
    /// brackets, with a `-` if it is closed.
    fn shape(&self, cx: &mut TestAppContext) -> String {
        cx.read(|cx| {
            let items = &self.model.read(cx).layout().items;
            let item = |item: &Item| match item {
                Item::Server(id) => id.clone(),
                Item::Group(group) => {
                    let closed = if group.open { "" } else { "-" };
                    format!("{closed}{}[{}]", group.name, group.servers.join(" "))
                }
            };
            items.iter().map(item).collect::<Vec<_>>().join(" ")
        })
    }

    fn bounds(&self, cx: &mut TestAppContext, id: &str) -> Bounds<Pixels> {
        let id = gpui_kit::SharedString::from(id.to_string());
        self.step(cx, |window, _| window.find(id).bounds())
    }

    /// The point `part` of the way down the middle of an element.
    fn on(&self, cx: &mut TestAppContext, id: &str, part: f32) -> Point<Pixels> {
        let bounds = self.bounds(cx, id);
        point(bounds.center().x, bounds.top() + bounds.size.height * part)
    }

    /// Takes the tile `id` and drags it to `to`.
    fn drag(&self, cx: &mut TestAppContext, id: &str, to: Point<Pixels>) {
        let from = self.on(cx, id, MIDDLE);
        self.step(cx, |window, cx| window.drag(from, to, cx));
    }

    /// Presses on the tile `id` and moves to `to`, without letting go.
    fn hold(&self, cx: &mut TestAppContext, id: &str, to: Point<Pixels>) {
        let from = self.on(cx, id, MIDDLE);
        self.step(cx, |window, cx| {
            window.pointer_move(from, None, cx);
            window.pointer_down(from, MouseButton::Left, cx);
        });
        self.move_to(cx, to);
    }

    fn move_to(&self, cx: &mut TestAppContext, to: Point<Pixels>) {
        self.step(cx, |window, cx| {
            window.pointer_move(to, Some(MouseButton::Left), cx);
        });
    }

    fn let_go(&self, cx: &mut TestAppContext, at: Point<Pixels>) {
        self.step(cx, |window, cx| {
            window.pointer_up(at, MouseButton::Left, cx)
        });
    }

    fn page(&self, cx: &mut TestAppContext) -> Page {
        cx.read(|cx| self.model.read(cx).page())
    }

    fn chosen(&self, cx: &mut TestAppContext) -> Option<String> {
        cx.read(|cx| self.model.read(cx).selected().map(|item| item.id.clone()))
    }
}

#[gpui_kit::test]
fn dragging_changes_the_order_and_never_opens_or_starts_a_server(cx: &mut TestAppContext) {
    let run = launch(cx, rowed(&[alone("a"), alone("b"), alone("c")]));
    run.click(cx, "홈");

    let to = run.on(cx, "server-a", UPPER);
    run.drag(cx, "server-c", to);
    assert_eq!(run.shape(cx), "c a b");
    assert_eq!(run.backend.layout_now().items.len(), 3);
    assert_eq!(run.page(cx), Page::Home);

    let to = run.on(cx, "server-b", LOWER);
    run.drag(cx, "server-c", to);
    assert_eq!(run.shape(cx), "a b c");

    // Dragged and brought back: neither moved nor pressed.
    let home = run.on(cx, "server-b", MIDDLE);
    run.hold(cx, "server-b", point(home.x, home.y + px(60.)));
    run.move_to(cx, home);
    run.let_go(cx, home);
    assert_eq!(run.shape(cx), "a b c");
    assert_eq!(run.page(cx), Page::Home);
    assert_eq!(run.orders(), Vec::new());
    assert!(run.renames().is_empty());

    // Up to six pixels it is a press.
    let at = run.on(cx, "server-b", MIDDLE);
    let near = point(at.x, at.y + px(6.));
    run.hold(cx, "server-b", near);
    run.let_go(cx, near);
    assert_eq!(run.shape(cx), "a b c");
    assert_eq!(run.page(cx), Page::Overview);
    assert_eq!(run.chosen(cx).as_deref(), Some("b"));
    assert_eq!(run.orders(), Vec::new());

    // And the next press is one, whatever was dragged before.
    run.click_id(cx, "server-c");
    assert_eq!(run.chosen(cx).as_deref(), Some("c"));
}

#[gpui_kit::test]
fn dropping_in_the_middle_makes_a_folder(cx: &mut TestAppContext) {
    let run = launch(cx, rowed(&[alone("a"), alone("b"), alone("c"), alone("d")]));

    let to = run.on(cx, "server-b", MIDDLE);
    run.drag(cx, "server-d", to);
    assert_eq!(run.shape(cx), "a 새 폴더[b d] c");
    assert!(run.has_label(cx, "새 폴더 폴더, 서버 2개, 켜짐 0"));
    assert_eq!(run.backend.layout_now().items.len(), 3);

    // In the middle of the folder: at its end.
    let folder = cx.read(|cx| match &run.model.read(cx).layout().items[1] {
        Item::Group(group) => group.id.clone(),
        other => panic!("{other:?}"),
    });
    let to = run.on(cx, &folder_tile_id(&folder), MIDDLE);
    run.drag(cx, "server-a", to);
    assert_eq!(run.shape(cx), "새 폴더[b d a] c");
    assert_eq!(run.orders(), Vec::new());
}

#[gpui_kit::test]
fn a_server_is_dragged_into_and_out_of_a_folder(cx: &mut TestAppContext) {
    let backend = rowed(&[
        alone("a"),
        ("g", "열림", true, &["b", "c"]),
        ("h", "닫힘", false, &["e"]),
        alone("d"),
    ]);
    let run = launch(cx, backend);

    // Into an open folder, between its servers, by halves.
    let to = run.on(cx, "server-b", 0.6);
    run.drag(cx, "server-a", to);
    assert_eq!(run.shape(cx), "열림[b a c] -닫힘[e] d");
    let to = run.on(cx, "server-b", 0.4);
    run.drag(cx, "server-d", to);
    assert_eq!(run.shape(cx), "열림[d b a c] -닫힘[e]");

    // Into a closed one, which stays closed.
    let to = run.on(cx, &folder_tile_id("h"), MIDDLE);
    run.drag(cx, "server-d", to);
    assert_eq!(run.shape(cx), "열림[b a c] -닫힘[e d]");

    // Out, above the folder.
    let to = run.on(cx, &folder_tile_id("g"), UPPER);
    run.drag(cx, "server-a", to);
    assert_eq!(run.shape(cx), "a 열림[b c] -닫힘[e d]");

    // Out, below a folder that is the last thing of the row.
    let to = run.on(cx, &folder_tile_id("h"), UPPER);
    run.drag(cx, &folder_tile_id("g"), to);
    let to = run.on(cx, "server-a", UPPER);
    run.drag(cx, &folder_tile_id("h"), to);
    assert_eq!(run.shape(cx), "-닫힘[e d] a 열림[b c]");
    let last = run.bounds(cx, "server-c");
    let below = point(last.center().x, last.bottom() + px(30.));
    run.drag(cx, "server-b", below);
    assert_eq!(run.shape(cx), "-닫힘[e d] a 열림[c] b");

    // The last server takes its folder with it.
    let to = run.on(cx, "server-a", UPPER);
    run.drag(cx, "server-c", to);
    assert_eq!(run.shape(cx), "-닫힘[e d] c a b");
}

#[gpui_kit::test]
fn a_folder_is_dragged_as_a_whole(cx: &mut TestAppContext) {
    let backend = rowed(&[
        alone("a"),
        ("g", "열림", true, &["b", "c"]),
        alone("d"),
        ("h", "닫힘", false, &["e", "f"]),
    ]);
    let run = launch(cx, backend);

    let to = run.on(cx, "server-a", UPPER);
    run.drag(cx, &folder_tile_id("g"), to);
    assert_eq!(run.shape(cx), "열림[b c] a d -닫힘[e f]");

    // There is no folder in a folder: the middle is above or below.
    let to = run.on(cx, "server-a", 0.4);
    run.drag(cx, &folder_tile_id("h"), to);
    assert_eq!(run.shape(cx), "열림[b c] -닫힘[e f] a d");
    let to = run.on(cx, &folder_tile_id("g"), 0.4);
    run.drag(cx, &folder_tile_id("h"), to);
    assert_eq!(run.shape(cx), "-닫힘[e f] 열림[b c] a d");

    // Below the whole of an open folder, not into it.
    let to = run.on(cx, "server-c", LOWER);
    run.drag(cx, &folder_tile_id("h"), to);
    assert_eq!(run.shape(cx), "열림[b c] -닫힘[e f] a d");
    assert_eq!(run.orders(), Vec::new());
}

#[gpui_kit::test]
fn a_drag_that_is_given_up_changes_nothing(cx: &mut TestAppContext) {
    let run = launch(cx, rowed(&[alone("a"), alone("b"), alone("c")]));
    run.click(cx, "홈");
    let to = run.on(cx, "server-a", UPPER);

    // Escape, and the press that is still held is none either.
    run.hold(cx, "server-c", to);
    run.press(cx, "escape");
    run.let_go(cx, to);
    assert_eq!(run.shape(cx), "a b c");
    let own = run.on(cx, "server-c", MIDDLE);
    run.hold(cx, "server-c", to);
    run.press(cx, "escape");
    run.move_to(cx, own);
    run.let_go(cx, own);
    assert_eq!(run.page(cx), Page::Home);

    // Let go far from the row.
    let far = point(to.x + px(140.), to.y);
    run.drag(cx, "server-c", far);
    assert_eq!(run.shape(cx), "a b c");
    // Ninety pixels past the row and no further.
    run.drag(cx, "server-c", point(px(64. + 91.), to.y));
    assert_eq!(run.shape(cx), "a b c");

    // Another window in front.
    run.hold(cx, "server-c", to);
    go_to_another_window(&run, cx);
    run.let_go(cx, to);
    assert_eq!(run.shape(cx), "a b c");
    assert_eq!(run.page(cx), Page::Home);
    assert_eq!(run.backend.layout_now().items.len(), 3);
    assert_eq!(run.orders(), Vec::new());

    // What comes next is as ever.
    run.click_id(cx, "server-b");
    assert_eq!(run.chosen(cx).as_deref(), Some("b"));
    run.drag(cx, "server-c", point(px(64. + 80.), to.y));
    assert_eq!(run.shape(cx), "c a b");
}

#[gpui_kit::test]
fn a_list_that_changes_during_a_drag_loses_no_server(cx: &mut TestAppContext) {
    let backend = rowed(&[alone("a"), alone("b"), alone("c"), alone("d")]);
    let run = launch(cx, backend);
    let reload = |cx: &mut TestAppContext| {
        cx.update(|cx| run.model.update(cx, |model, cx| model.reload(cx)));
        cx.run_until_parked();
    };

    // One is added.
    let to = run.on(cx, "server-a", UPPER);
    run.hold(cx, "server-c", to);
    run.backend.add_server("e", "e");
    reload(cx);
    run.let_go(cx, to);
    assert_eq!(run.shape(cx), "c a b d e");

    // The one it was to go beside is gone: nothing changes, and the row has
    // what is left.
    let to = run.on(cx, "server-b", MIDDLE);
    run.hold(cx, "server-d", to);
    run.backend.forget_quietly("b");
    reload(cx);
    let at = run.on(cx, "server-d", MIDDLE);
    run.let_go(cx, at);
    assert_eq!(run.shape(cx), "c a d e");

    // The one that is dragged is gone.
    let to = run.on(cx, "server-c", UPPER);
    run.hold(cx, "server-e", to);
    run.backend.forget_quietly("e");
    reload(cx);
    run.let_go(cx, to);
    assert_eq!(run.shape(cx), "c a d");
    assert_eq!(run.layout_servers(cx), ["c", "a", "d"]);
}

#[gpui_kit::test]
fn a_closed_folder_shows_no_state(cx: &mut TestAppContext) {
    let run = launch(cx, rowed(&[("g", "지난 시즌", false, &["a", "b", "c"])]));
    let dot = |cx: &mut TestAppContext| {
        let of = ["run", "wait", "fail", "off"];
        of.into_iter()
            .filter(|kind| run.has_id(cx, &format!("folder-g-dot-{kind}")))
            .collect::<Vec<_>>()
    };
    assert!(dot(cx).is_empty());
    assert!(run.has_label(cx, "지난 시즌 폴더, 서버 3개, 켜짐 0"));

    run.set_state(cx, "a", running_for(3));
    assert!(dot(cx).is_empty());
    assert!(run.has_label(cx, "지난 시즌 폴더, 서버 3개, 켜짐 1"));

    let since = SystemTime::now();
    run.set_state(cx, "b", RunState::Starting { since });
    assert!(dot(cx).is_empty());
    let crashed = RunState::Crashed {
        code: Some(1),
        report: None,
    };
    run.set_state(cx, "c", crashed);
    assert!(dot(cx).is_empty());
    run.set_state(cx, "c", RunState::Stopped);
    let stopping = RunState::Stopping {
        since,
        overdue: false,
    };
    run.set_state(cx, "b", stopping);
    assert!(dot(cx).is_empty());
    run.set_state(cx, "b", RunState::Stopped);
    assert!(dot(cx).is_empty());

    // A press opens it, which is remembered, and closes it again.
    assert!(!run.has_id(cx, "server-a"));
    run.click_id(cx, "folder-g");
    assert!(run.has_id(cx, "server-a"));
    assert!(dot(cx).is_empty());
    assert!(matches!(&run.backend.layout_now().items[0], Item::Group(g) if g.open));
    run.click_id(cx, "folder-g");
    assert!(!run.has_id(cx, "server-a"));
    assert_eq!(run.shape(cx), "-지난 시즌[a b c]");
}

#[gpui_kit::test]
fn an_open_folder_shows_the_state_at_each_of_its_servers(cx: &mut TestAppContext) {
    let run = launch(cx, rowed(&[("g", "지난 시즌", true, &["a", "b", "c"])]));
    let dots = |cx: &mut TestAppContext| {
        ["a", "b", "c"].map(|id| {
            let of = ["run", "wait", "fail", "off"];
            of.into_iter()
                .filter(|kind| run.has_id(cx, &format!("server-{id}-dot-{kind}")))
                .collect::<Vec<_>>()
        })
    };
    assert_eq!(dots(cx), [["off"], ["off"], ["off"]]);
    run.set_state(cx, "a", running_for(3));
    let since = SystemTime::now();
    run.set_state(cx, "b", RunState::Starting { since });
    let crashed = RunState::Crashed {
        code: Some(1),
        report: None,
    };
    run.set_state(cx, "c", crashed);
    assert_eq!(dots(cx), [["run"], ["wait"], ["fail"]]);
}

#[gpui_kit::test]
fn removing_a_folder_says_to_a_screen_reader_that_the_servers_stay(cx: &mut TestAppContext) {
    let run = launch(cx, rowed(&[("g", "지난 시즌", false, &["a", "b"])]));
    run.step(cx, |window, cx| window.right_click("folder-g", cx));
    let (said, off) = run.step(cx, |window, _| {
        let entry = window.find("menu-ungroup");
        let said = entry.description().unwrap_or_default().to_string();
        (said, entry.disabled() == Some(true))
    });
    assert_eq!(said, "서버는 그대로 남습니다");
    assert!(!off);
    run.click_id(cx, "menu-ungroup");
    assert_eq!(run.shape(cx), "a b");
}

#[gpui_kit::test]
fn the_mark_is_on_the_folder_that_hides_the_chosen_server(cx: &mut TestAppContext) {
    let backend = rowed(&[alone("a"), ("g", "지난 시즌", false, &["b", "c"])]);
    let run = launch(cx, backend);
    assert!(run.has_id(cx, "server-a-mark"));
    assert!(!run.has_id(cx, "folder-g-mark"));

    cx.update(|cx| run.model.update(cx, |model, cx| model.select("c", cx)));
    cx.run_until_parked();
    assert!(run.has_id(cx, "folder-g-mark"));
    assert!(!run.has_id(cx, "server-a-mark"));
    assert_eq!(run.bounds(cx, "folder-g-mark").left(), px(0.));
    let of = run.node(cx, "지난 시즌 폴더, 서버 2개, 켜짐 0");
    assert_eq!(of["description"], "고른 서버");

    // Open, the mark is on the server itself.
    run.click_id(cx, "folder-g");
    assert!(run.has_id(cx, "server-c-mark"));
    assert!(!run.has_id(cx, "folder-g-mark"));
    // At the window's edge in a folder too, and the tile in the middle.
    assert_eq!(run.bounds(cx, "server-c-mark").left(), px(0.));
    assert_eq!(run.bounds(cx, "server-c").center().x, px(32.));
    assert_eq!(run.bounds(cx, "server-a").center().x, px(32.));

    // A page of no server has no chosen one.
    run.click(cx, "홈");
    assert!(!run.has_id(cx, "server-c-mark"));
    run.click_id(cx, "folder-g");
    assert!(!run.has_id(cx, "folder-g-mark"));
}

#[gpui_kit::test]
fn a_folder_opens_what_is_below_glides_and_its_servers_can_be_pressed(cx: &mut TestAppContext) {
    let backend = rowed(&[("g", "지난 시즌", false, &["b", "c"]), alone("a")]);
    let run = launch(cx, backend);
    let closed = run.bounds(cx, "server-a");
    run.click_id(cx, "folder-g");
    let (open, inside) = (run.bounds(cx, "server-a"), run.bounds(cx, "server-c"));
    run.click_id(cx, "folder-g");
    assert_eq!(run.bounds(cx, "server-a"), closed);

    cx.update(|cx| cx.set_reduce_motion(false));
    let wait = |cx: &mut TestAppContext, ms| {
        let passed = std::time::Duration::from_millis(ms);
        cx.executor().advance_clock(passed);
        cx.run_until_parked();
    };
    run.click_id(cx, "folder-g");
    wait(cx, 60);
    let between = run.bounds(cx, "server-a").top();
    assert!(
        between > closed.top() && between < open.top(),
        "{between:?}"
    );
    run.click_id(cx, "server-b");
    assert!(run.has_id(cx, "server-b-mark"), "chosen on its way");
    wait(cx, 200);
    assert_eq!(run.bounds(cx, "server-a"), open);
    assert_eq!(run.bounds(cx, "server-c"), inside);

    run.click_id(cx, "folder-g");
    wait(cx, 60);
    assert!(run.has_id(cx, "server-c"), "seen going");
    wait(cx, 120);
    assert!(!run.has_id(cx, "server-c"));
    assert_eq!(run.bounds(cx, "server-a"), closed);
}

#[gpui_kit::test]
fn home_and_the_buttons_below_never_scroll_away(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::many());
    let window = run.open(cx);
    cx.simulate_window_resize(window, size(px(940.), px(600.)));
    cx.run_until_parked();

    let fixed = ["home", "add-server", "downloads", "app-settings"];
    let places = |cx: &mut TestAppContext| fixed.map(|id| run.bounds(cx, id));
    let before = places(cx);
    for (id, at) in fixed.iter().zip(before) {
        assert!(
            at.top() >= px(36.) && at.bottom() <= px(600.),
            "{id}: {at:?}"
        );
    }
    // Each below the one before.
    assert!(before.windows(2).all(|two| two[0].bottom() <= two[1].top()));
    let seen = |cx: &mut TestAppContext, id: &str| {
        let id = gpui_kit::SharedString::from(id.to_string());
        run.step(cx, |window, _| window.find(id).visible())
    };
    assert!(seen(cx, "server-s0"));
    assert!(!seen(cx, "server-s29"));

    run.step(cx, |window, cx| {
        let down = ScrollDelta::Pixels(point(px(0.), px(-4000.)));
        window.scroll("servers", down, cx);
    });
    assert!(seen(cx, "server-s29"));
    assert!(!seen(cx, "server-s0"));
    assert_eq!(places(cx), before);
    let (list, add) = (run.bounds(cx, "servers"), run.bounds(cx, "add-server"));
    assert!(list.bottom() <= add.top(), "{list:?} {add:?}");
}

/// Nothing is done to a server that is not seen.
#[gpui_kit::test]
fn a_menu_by_the_keyboard_brings_its_server_into_view(cx: &mut TestAppContext) {
    for (list, id, key, entry) in [
        ("servers", "server-s0", "shift-f10", "menu-delete"),
        ("servers", "folder-group-mods", "menu", "menu-rename"),
        ("home-list", "home-more-s0", "shift-f10", "menu-delete"),
        ("home-list", "home-more-s0", "enter", "menu-delete"),
        (
            "home-list",
            "home-group-group-past",
            "shift-f10",
            "menu-rename",
        ),
    ] {
        let run = launch(cx, DemoBackend::many());
        let window = run.open(cx);
        cx.simulate_window_resize(window, size(px(940.), px(600.)));
        cx.run_until_parked();
        run.click(cx, "홈");
        for _ in 0..90 {
            if run.step(cx, |window, _| window.find(id).focused() == Some(true)) {
                break;
            }
            run.press(cx, "tab");
        }
        let seen = |cx: &mut TestAppContext| {
            let (list, at) = (run.bounds(cx, list), run.bounds(cx, id));
            at.top() >= list.top() && at.bottom() <= list.bottom()
        };
        let reached = run.step(cx, |window, _| window.find(id).focused() == Some(true));
        assert!(reached && seen(cx), "{id}: Tab brings it into view");
        for by in [-4000., 4000.] {
            if seen(cx) {
                run.step(cx, |window, cx| {
                    let by = ScrollDelta::Pixels(point(px(0.), px(by)));
                    window.scroll(list, by, cx);
                });
            }
        }
        assert!(!seen(cx), "{id}: it was scrolled away");
        run.press(cx, key);
        assert!(run.has_id(cx, entry), "{id} by {key}");
        assert!(seen(cx), "{id} by {key}");
        // Beside its tile or under its row, as far as the window has room: by
        // one of the first entries, below two at most, and by the last.
        let (first, room) = match entry {
            "menu-delete" => ("menu-address", 130.),
            _ => (entry, 40.),
        };
        let (first, last) = (run.bounds(cx, first), run.bounds(cx, entry));
        let at = run.bounds(cx, id);
        let beside = first.top() <= at.bottom() + px(room) && last.bottom() >= at.top();
        assert!(beside, "{id} by {key}: {first:?} {last:?} {at:?}");
        run.press(cx, "escape");
        let is_there = run.step(cx, |window, _| window.find(id).focused() == Some(true));
        assert!(is_there, "{id}: the focus is where it was");
    }
}

#[gpui_kit::test]
fn a_drag_near_an_end_of_the_row_scrolls_it(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::many());
    let list = run.bounds(cx, "servers");
    let first = run.bounds(cx, "server-s1").top();
    let tick = |cx: &mut TestAppContext| {
        for _ in 0..10 {
            cx.executor().advance_clock(Duration::from_millis(20));
            cx.run_until_parked();
        }
    };

    let low = point(list.center().x, list.bottom() - px(10.));
    run.hold(cx, "server-s0", low);
    tick(cx);
    let moved = run.bounds(cx, "server-s1").top();
    assert!(moved < first, "{moved:?} {first:?}");

    // In the middle it stays.
    run.move_to(cx, list.center());
    let still = run.bounds(cx, "server-s1").top();
    tick(cx);
    assert_eq!(run.bounds(cx, "server-s1").top(), still);

    // And back near the upper end.
    run.move_to(cx, point(list.center().x, list.top() + px(10.)));
    tick(cx);
    assert!(run.bounds(cx, "server-s1").top() > still);

    // Given up, nothing moves any more.
    run.press(cx, "escape");
    let still = run.bounds(cx, "server-s1").top();
    tick(cx);
    assert_eq!(run.bounds(cx, "server-s1").top(), still);
    run.let_go(cx, list.center());

    // What is let go after the row moved on goes to where the mouse is by then.
    run.hold(cx, "server-s0", low);
    for _ in 0..20 {
        tick(cx);
    }
    run.let_go(cx, low);
    assert_eq!(
        run.layout_servers(cx).last().map(String::as_str),
        Some("s0")
    );
}

#[gpui_kit::test]
fn the_order_is_changed_with_the_keyboard(cx: &mut TestAppContext) {
    let backend = rowed(&[
        alone("a"),
        ("g", "열림", true, &["b", "c"]),
        alone("d"),
        ("h", "닫힘", false, &["e"]),
        alone("f"),
    ]);
    let run = launch(cx, backend);
    run.click(cx, "홈");
    run.tab_to(cx, "a, 꺼짐");
    // Already at the top.
    run.press(cx, "alt-up");
    assert_eq!(run.shape(cx), "a 열림[b c] d -닫힘[e] f");

    // Into the open folder, through it and out at its end.
    let steps = [
        "열림[a b c] d -닫힘[e] f",
        "열림[b a c] d -닫힘[e] f",
        "열림[b c a] d -닫힘[e] f",
        "열림[b c] a d -닫힘[e] f",
        "열림[b c] d a -닫힘[e] f",
        // Past the closed one.
        "열림[b c] d -닫힘[e] a f",
    ];
    for after in steps {
        run.press(cx, "alt-down");
        assert_eq!(run.shape(cx), after);
        assert!(run.focused(cx, "a, 꺼짐"), "{after}");
    }
    for after in steps.iter().rev().skip(1) {
        run.press(cx, "alt-up");
        assert_eq!(run.shape(cx), *after);
        assert!(run.focused(cx, "a, 꺼짐"), "{after}");
    }
    run.press(cx, "alt-up");
    assert_eq!(run.shape(cx), "a 열림[b c] d -닫힘[e] f");
    assert_eq!(run.page(cx), Page::Home);
    assert_eq!(run.backend.layout_now().items.len(), 5);

    // A folder moves as one, past an open one as well.
    run.tab_to(cx, "닫힘 폴더, 서버 1개, 켜짐 0");
    run.press(cx, "alt-up");
    run.press(cx, "alt-up");
    assert_eq!(run.shape(cx), "a -닫힘[e] 열림[b c] d f");
    assert!(run.focused(cx, "닫힘 폴더, 서버 1개, 켜짐 0"));
    // Enter opens it and arrows alone move nothing.
    run.press(cx, "enter");
    assert_eq!(run.shape(cx), "a 닫힘[e] 열림[b c] d f");
    run.press(cx, "down");
    assert_eq!(run.shape(cx), "a 닫힘[e] 열림[b c] d f");
    assert_eq!(run.orders(), Vec::new());
}

#[gpui_kit::test]
fn what_the_keyboard_reaches_in_the_row_is_scrolled_into_view(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::many());
    run.click(cx, "홈");
    let seen = |cx: &mut TestAppContext, id: &'static str| {
        let (node, list) = run.step(cx, |window, _| {
            (window.find(id).bounds(), window.find("servers").bounds())
        });
        node.top() >= list.top() && node.bottom() <= list.bottom()
    };
    assert!(!seen(cx, "server-s28"));
    run.tab_to(cx, "주말 농장, 꺼짐");
    assert!(seen(cx, "server-s28"));

    // Moving it keeps it in view.
    for _ in 0..12 {
        run.press(cx, "alt-up");
        run.step(cx, |_, _| {});
    }
    assert!(seen(cx, "server-s28"));
}

#[gpui_kit::test]
fn a_folder_tile_has_its_menu_and_the_field_of_its_name(cx: &mut TestAppContext) {
    let run = launch(cx, rowed(&[("g", "지난 시즌", false, &["a", "b"])]));

    run.right_click(cx, "folder-g");
    run.click(cx, "이름 바꾸기");
    assert_eq!(run.value(cx, "폴더 이름"), "지난 시즌");
    run.retype(cx, "옛 서버");
    run.press(cx, "enter");
    assert_eq!(run.shape(cx), "-옛 서버[a b]");

    run.tab_to(cx, "옛 서버 폴더, 서버 2개, 켜짐 0");
    run.press(cx, "shift-f10");
    run.click(cx, "폴더 삭제");
    assert_eq!(run.shape(cx), "a b");
}

#[gpui_kit::test]
fn the_focus_goes_from_an_undone_folder_to_its_first_server(cx: &mut TestAppContext) {
    let of_folder: &[&str] = &["a", "b"];
    let folders = [alone("c"), ("g", "지난 시즌", false, of_folder), alone("d")];
    let run = launch(cx, rowed(&folders));
    let undo = |cx: &mut TestAppContext| {
        run.press(cx, "shift-f10");
        run.press(cx, "end");
        run.press(cx, "enter");
        assert_eq!(run.shape(cx), "c a b d");
    };
    let focused = |cx: &mut TestAppContext, id: &'static str| {
        run.step(cx, |window, _| {
            window.try_find(id).and_then(|part| part.focused()) == Some(true)
        })
    };
    run.tab_to(cx, "지난 시즌 폴더, 서버 2개, 켜짐 0");
    undo(cx);
    assert!(focused(cx, "server-a"));

    // From its heading on home.
    let run = launch(cx, rowed(&folders));
    run.click(cx, "홈");
    let undo = |cx: &mut TestAppContext| {
        run.press(cx, "shift-f10");
        run.press(cx, "end");
        run.press(cx, "enter");
        assert_eq!(run.shape(cx), "c a b d");
    };
    run.tab_to_id(cx, "home-group-g");
    undo(cx);
    let row = run.step(cx, |window, _| window.find("home-row-a").focused());
    assert_eq!(row, Some(true));
}

/// All in the folder go from the page while its menu is open.
#[gpui_kit::test]
fn the_focus_goes_to_the_neighbour_of_a_folder_with_nothing_shown(cx: &mut TestAppContext) {
    let of_folder: &[&str] = &["g1", "g2"];
    let folders = [
        alone("a"),
        alone("b"),
        ("g", "폴더", true, of_folder),
        alone("c"),
    ];
    let run = launch(cx, rowed(&folders));
    for id in ["a", "b", "g1", "g2", "c"] {
        run.set_state(cx, id, running_for(3));
    }
    run.click(cx, "홈");
    run.click(cx, "켜짐");
    run.tab_to_id(cx, "home-group-g");
    run.press(cx, "shift-f10");
    run.press(cx, "end");
    run.set_state(cx, "g1", RunState::Stopped);
    run.set_state(cx, "g2", RunState::Stopped);
    assert!(!run.has_id(cx, "home-group-g"));
    run.press(cx, "enter");
    assert_eq!(run.shape(cx), "a b g1 g2 c");
    let row = run.step(cx, |window, _| window.find("home-row-c").focused());
    assert_eq!(row, Some(true));
}

/// The one that is shown of it leaves the list while the menu is open. Another stays in the
/// folder, which is not shown.
#[gpui_kit::test]
fn the_focus_goes_to_the_neighbour_of_a_folder_that_lost_what_was_shown(cx: &mut TestAppContext) {
    let folders = [
        alone("a"),
        alone("b"),
        ("g", "폴더", true, &["g1", "g2"] as &[&str]),
        alone("c"),
        alone("d"),
    ];
    let run = launch(cx, rowed(&folders));
    for id in ["a", "b", "g1", "c", "d"] {
        run.set_state(cx, id, running_for(3));
    }
    run.click(cx, "홈");
    run.click(cx, "켜짐");
    run.tab_to_id(cx, "home-group-g");
    run.press(cx, "shift-f10");
    run.press(cx, "end");
    // One that runs stays in the list.
    run.set_state(cx, "g1", RunState::Stopped);
    run.backend.forget_quietly("g1");
    cx.update(|cx| run.model.update(cx, |model, cx| model.reload(cx)));
    cx.run_until_parked();
    assert!(!run.has_id(cx, "home-group-g"));
    run.press(cx, "enter");
    assert_eq!(run.shape(cx), "a b g2 c d");
    let row = run.step(cx, |window, _| window.find("home-row-c").focused());
    assert_eq!(row, Some(true));
}

/// The mouse can be let go where it was not heard of before.
#[gpui_kit::test]
fn a_drop_is_where_the_button_is_let_go(cx: &mut TestAppContext) {
    let run = launch(cx, rowed(&[alone("a"), alone("b"), alone("c"), alone("d")]));
    let to = run.on(cx, "server-a", UPPER);
    run.hold(cx, "server-d", to);
    run.let_go(cx, point(px(64. + 91.), to.y));
    assert_eq!(run.shape(cx), "a b c d");
    run.hold(cx, "server-d", to);
    let other = run.on(cx, "server-b", LOWER);
    run.let_go(cx, other);
    assert_eq!(run.shape(cx), "a b d c");
}

#[gpui_kit::test]
fn a_folder_name_with_a_line_break_is_told_in_its_field(cx: &mut TestAppContext) {
    let run = launch(cx, rowed(&[("g", "지난 시즌", false, &["a", "b"])]));
    run.right_click(cx, "folder-g");
    run.click(cx, "이름 바꾸기");
    run.retype(cx, "두\u{2028}줄");
    run.press(cx, "enter");
    assert!(run.shows(cx, "줄 바꿈 없이 64자까지 적어 주세요"));
    assert!(run.focused(cx, "폴더 이름"));
    run.press(cx, "escape");
    assert_eq!(run.shape(cx), "-지난 시즌[a b]");
}

#[gpui_kit::test]
fn a_server_with_a_backup_at_work_is_not_deleted(cx: &mut TestAppContext) {
    let backend = DemoBackend::new()
        .with_server("a", "하나")
        .with_server("b", "둘");
    let run = launch(cx, backend);
    run.click(cx, "홈");
    let job = |state: JobState| {
        vec![BackupJob {
            id: 1,
            server_id: "a".to_string(),
            work: Work::Export,
            stage: Stage::Copying,
            done: 0,
            total: None,
            state,
        }]
    };
    let why = Some("백업 작업이 끝난 뒤에 삭제할 수 있습니다".to_string());

    // One that begins while the window of deleting is open.
    run.right_click(cx, "home-row-a");
    run.click_id(cx, "menu-delete");
    run.backend.set_backup_jobs(job(JobState::Active));
    cx.run_until_parked();
    run.answer(cx, 0);
    assert_eq!(run.orders(), []);

    run.right_click(cx, "home-row-a");
    assert_eq!(run.entry(cx, "menu-delete").1, why);
    run.press(cx, "escape");
    run.right_click(cx, "home-row-b");
    assert_eq!(run.entry(cx, "menu-delete").1, None);
    run.press(cx, "escape");

    cx.update(|cx| {
        run.model
            .update(cx, |model, cx| model.open(Page::Settings, cx));
    });
    cx.run_until_parked();
    run.click(cx, "서버 실행");
    for button in ["목록에서 빼기", "휴지통으로 보내기"] {
        assert!(run.disabled(cx, button), "{button}");
    }
    assert!(run.shows(cx, why.as_deref().unwrap()));

    run.backend.set_backup_jobs(job(JobState::Done));
    cx.run_until_parked();
    assert!(!run.disabled(cx, "목록에서 빼기"));
}

#[gpui_kit::test]
fn the_window_of_deleting_does_not_open_for_one_that_has_started(cx: &mut TestAppContext) {
    let backend = DemoBackend::new()
        .with_server("a", "하나")
        .with_server("b", "둘");
    let run = launch(cx, backend);
    cx.update(|cx| {
        run.model
            .update(cx, |model, cx| model.open(Page::Settings, cx));
    });
    cx.run_until_parked();
    run.click(cx, "서버 실행");
    run.tab_to(cx, "서버 이름");
    run.retype(cx, "새 이름");

    run.right_click(cx, "server-a");
    run.click_id(cx, "menu-delete");
    // It is started while what is not saved is asked about.
    run.set_state(cx, "a", running_for(0));
    run.answer(cx, 0);
    assert_eq!(run.title(cx), None);
}

#[gpui_kit::test]
fn the_keyboard_opens_the_menu_at_its_button(cx: &mut TestAppContext) {
    let backend = DemoBackend::new()
        .with_server("a", "하나")
        .with_server("b", "둘");
    let run = launch(cx, backend);
    run.click(cx, "홈");
    for key in ["enter", "space"] {
        run.tab_to(cx, "둘 메뉴");
        let button = run.step(cx, |window, _| window.find_by_label("둘 메뉴").bounds());
        run.press(cx, key);
        let entry = run.step(cx, |window, _| window.find("menu-start").bounds());
        assert!(
            (entry.top() - button.bottom()).abs() < px(20.),
            "{key}: {entry:?} is not at {button:?}"
        );
        run.press(cx, "escape");
    }
}

#[gpui_kit::test]
fn no_field_of_a_folder_name_opens_while_the_app_ends(cx: &mut TestAppContext) {
    let backend = DemoBackend::new().with_server("a", "하나");
    let run = launch(cx, backend);
    run.change(cx, LayoutChange::new_group("a"));
    cx.run_until_parked();
    let Item::Group(group) = run.backend.layout_now().items.remove(0) else {
        panic!("no folder");
    };
    // Its tile in the row of servers: a field beside it is above every page.
    run.right_click(cx, &format!("folder-{}", group.id));
    cx.update(|cx| run.model.update(cx, |model, cx| model.quit_from_tray(cx)));
    cx.run_until_parked();
    run.click_id(cx, "menu-rename");
    assert!(!run.has_label(cx, "폴더 이름"));
}

#[gpui_kit::test]
fn the_window_of_deleting_does_not_open_while_the_app_ends(cx: &mut TestAppContext) {
    let backend = DemoBackend::new()
        .with_server("a", "하나")
        .with_server("b", "둘");
    backend.set_state("b", running_for(5));
    let run = launch(cx, backend);
    cx.update(|cx| {
        run.model
            .update(cx, |model, cx| model.open(Page::Settings, cx));
    });
    cx.run_until_parked();
    run.click(cx, "서버 실행");
    run.tab_to(cx, "서버 이름");
    run.retype(cx, "새 이름");

    run.right_click(cx, "server-a");
    run.click_id(cx, "menu-delete");
    // Windows ends the session while what is not saved is asked about.
    cx.update(|cx| {
        run.model.update(cx, |model, cx| model.session_ending(cx));
    });
    cx.run_until_parked();
    run.answer(cx, 0);
    assert_eq!(run.title(cx), None);
}

#[gpui_kit::test]
fn below_the_middle_of_an_open_folders_head_is_before_its_first_server(cx: &mut TestAppContext) {
    let backend = rowed(&[
        alone("a"),
        ("g", "열림", true, &["b", "c"]),
        ("h", "하나", true, &["d"]),
    ]);
    let run = launch(cx, backend);

    let to = run.on(cx, &folder_tile_id("g"), LOWER);
    run.drag(cx, "server-a", to);
    assert_eq!(run.shape(cx), "열림[a b c] 하나[d]");
    // Also between the head and the first server.
    let head = run.bounds(cx, &folder_tile_id("g"));
    let gap = point(head.center().x, head.bottom() + px(2.));
    run.drag(cx, "server-c", gap);
    assert_eq!(run.shape(cx), "열림[c a b] 하나[d]");

    // With no other server in it, the one there is stays in it.
    let to = run.on(cx, &folder_tile_id("h"), LOWER);
    run.drag(cx, "server-d", to);
    assert_eq!(run.shape(cx), "열림[c a b] 하나[d]");
}

#[gpui_kit::test]
fn a_drop_goes_where_the_mark_was_or_nowhere(cx: &mut TestAppContext) {
    let backend = rowed(&[alone("a"), alone("b"), alone("c"), alone("d"), alone("e")]);
    let run = launch(cx, backend);
    let gone = |cx: &mut TestAppContext, id: &str| {
        run.backend.forget_quietly(id);
        cx.update(|cx| run.model.update(cx, |model, cx| model.reload(cx)));
        cx.run_until_parked();
    };

    // The target goes, and it was not next to what is held: nothing changes.
    let to = run.on(cx, "server-b", UPPER);
    run.hold(cx, "server-e", to);
    gone(cx, "b");
    run.let_go(cx, to);
    assert_eq!(run.shape(cx), "a c d e");

    // One above goes: the drop is beside the same server, wherever it is now.
    let to = run.on(cx, "server-d", UPPER);
    run.hold(cx, "server-e", to);
    gone(cx, "a");
    run.let_go(cx, to);
    assert_eq!(run.shape(cx), "c e d");

    // The target is in another folder than it was: nothing changes.
    let to = run.on(cx, "server-d", UPPER);
    run.hold(cx, "server-c", to);
    run.change(cx, LayoutChange::new_group("d"));
    cx.run_until_parked();
    run.let_go(cx, to);
    assert_eq!(run.shape(cx), "c e 새 폴더[d]");

    // Until the mouse moves again.
    let to = run.on(cx, "server-e", UPPER);
    run.hold(cx, "server-c", to);
    gone(cx, "e");
    let to = run.on(cx, "server-d", LOWER);
    run.move_to(cx, to);
    run.let_go(cx, to);
    assert_eq!(run.shape(cx), "새 폴더[d c]");
}

#[gpui_kit::test]
fn a_dialog_or_the_end_of_the_app_gives_a_drag_up(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::many());
    let list = run.bounds(cx, "servers");
    let low = point(list.center().x, list.bottom() - px(10.));
    let order = run.layout_servers(cx);

    // A question comes up while the row is scrolling.
    run.hold(cx, "server-s0", low);
    run.backend
        .fail_next_layout_change(Error::DiskFull { need: None });
    let change = LayoutChange::Open {
        group: "group-past".to_string(),
        open: true,
    };
    run.change(cx, change);
    cx.run_until_parked();
    run.step(cx, |_, _| {});
    assert!(run.has_id(cx, "dialog-title"));
    let still = run.bounds(cx, "server-s1").top();
    for _ in 0..10 {
        cx.executor().advance_clock(Duration::from_millis(20));
        cx.run_until_parked();
    }
    assert_eq!(run.bounds(cx, "server-s1").top(), still);
    // Escape is the question's again.
    run.press(cx, "escape");
    assert!(!run.has_id(cx, "dialog-title"));
    run.let_go(cx, low);
    assert_eq!(run.layout_servers(cx), order);

    // The app is about to end, and then it does not.
    let to = run.on(cx, "server-s0", UPPER);
    run.hold(cx, "server-s2", to);
    cx.update(|cx| run.model.update(cx, |model, cx| model.session_ending(cx)));
    cx.run_until_parked();
    run.step(cx, |_, _| {});
    assert!(!run.has_id(cx, "servers"));
    cx.update(|cx| {
        run.model
            .update(cx, |model, cx| model.session_cancelled(cx))
    });
    cx.run_until_parked();
    run.step(cx, |_, _| {});
    run.let_go(cx, to);
    assert_eq!(run.layout_servers(cx), order);
}

/// The box around what can be seen of the marks of a drag: left, top, right
/// and bottom. A mark is painted as several quads.
fn marks_seen(run: &Run, cx: &mut TestAppContext) -> Option<[f32; 4]> {
    let bar: Background = mcsm_ui::tokens::color::BAR.into();
    let line: Hsla = mcsm_ui::tokens::color::BAR.into();
    run.step(cx, |window, _| {
        let scale = window.scale_factor();
        let at = |value: ScaledPixels| value.as_f32() / scale;
        let quads = window.painted_quads().into_iter();
        quads
            .filter(|quad| quad.background == bar || quad.border_color == line)
            .map(|quad| quad.bounds.intersect(&quad.content_mask.bounds))
            .filter(|seen| at(seen.size.width) > 0. && at(seen.size.height) > 0.)
            .map(|seen| [seen.left(), seen.top(), seen.right(), seen.bottom()].map(at))
            // Only those of the row: the page beside it has blue of its own.
            .filter(|seen| seen[0] < 64.)
            .reduce(|a, b| {
                [
                    a[0].min(b[0]),
                    a[1].min(b[1]),
                    a[2].max(b[2]),
                    a[3].max(b[3]),
                ]
            })
    })
}

#[gpui_kit::test]
fn the_marks_of_a_drag_end_where_the_list_does(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::many());
    let list = run.bounds(cx, "servers");

    // Before the first and after the last the bar is whole.
    let first = run.on(cx, "server-s0", UPPER);
    run.hold(cx, "server-s3", first);
    let whole = marks_seen(&run, cx).expect("a bar");
    assert_eq!((whole[2] - whole[0], whole[3] - whole[1]), (40., 3.));
    run.press(cx, "escape");
    run.let_go(cx, first);

    run.step(cx, |window, cx| {
        let down = ScrollDelta::Pixels(point(px(0.), px(-10.)));
        window.scroll("servers", down, cx);
    });
    let (top, x) = (f32::from(list.top()), list.center().x);

    // Above a tile that is half out of view: the bar would be over home.
    run.hold(cx, "server-s3", point(x, list.top() + px(3.)));
    let above = marks_seen(&run, cx);
    assert!(above.is_none_or(|mark| mark[1] >= top), "{above:?} {top}");

    // Into it: the line is cut above, and whole at the sides.
    run.move_to(cx, point(x, list.top() + px(16.)));
    let into = marks_seen(&run, cx).expect("a line");
    assert_eq!((into[0], into[1], into[2]), (6., top, 58.), "{into:?}");
}

#[gpui_kit::test]
fn a_folder_of_one_server_is_stepped_over_and_out_of_with_the_keyboard(cx: &mut TestAppContext) {
    let backend = rowed(&[alone("a"), ("g", "하나", true, &["b"]), alone("c")]);
    let run = launch(cx, backend);
    run.click(cx, "홈");

    // The folder moves as one, open as it is.
    run.tab_to(cx, "하나 폴더, 서버 1개, 켜짐 0");
    run.press(cx, "alt-down");
    assert_eq!(run.shape(cx), "a c 하나[b]");
    run.press(cx, "alt-up");
    run.press(cx, "alt-up");
    assert_eq!(run.shape(cx), "하나[b] a c");

    // Its server leaves at either end, and the folder goes with the last one.
    run.tab_to(cx, "b, 꺼짐");
    run.press(cx, "alt-up");
    assert_eq!(run.shape(cx), "b a c");
    assert!(run.focused(cx, "b, 꺼짐"));
    run.change(cx, LayoutChange::new_group("b"));
    cx.run_until_parked();
    run.tab_to(cx, "b, 꺼짐");
    run.press(cx, "alt-down");
    assert_eq!(run.shape(cx), "b a c");
}

#[gpui_kit::test]
fn below_a_head_out_of_view_is_not_before_a_server_out_of_view(cx: &mut TestAppContext) {
    let ids: Vec<String> = (0..30).map(|n| format!("s{n}")).collect();
    let mut items = vec![("g", "열림", true, &["a", "b"][..])];
    items.extend(ids.iter().map(|id| alone(id)));
    let run = launch(cx, rowed(&items));

    // The head and the first of the folder are scrolled away.
    let list = run.bounds(cx, "servers");
    let up = run.bounds(cx, "server-a").bottom() - list.top() + px(1.);
    run.step(cx, |window, cx| {
        window.scroll("servers", ScrollDelta::Pixels(point(px(0.), -up)), cx);
    });
    let order = run.shape(cx);
    let to = run.on(cx, "server-b", LOWER);
    run.hold(cx, "server-b", to);
    run.let_go(cx, to);
    assert_eq!(run.shape(cx), order);
}

#[gpui_kit::test]
fn a_folder_closed_under_a_drag_takes_no_drop(cx: &mut TestAppContext) {
    let run = launch(cx, rowed(&[alone("a"), ("g", "열림", true, &["b", "c"])]));
    let to = run.on(cx, "server-b", UPPER);
    run.hold(cx, "server-a", to);
    assert!(marks_seen(&run, cx).is_some());
    let change = LayoutChange::Open {
        group: "g".to_string(),
        open: false,
    };
    run.change(cx, change);
    cx.run_until_parked();
    assert_eq!(marks_seen(&run, cx), None);
    run.let_go(cx, to);
    assert_eq!(run.shape(cx), "a -열림[b c]");
}

#[gpui_kit::test]
fn a_drop_whose_mark_is_cut_off_changes_nothing(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::many());
    let list = run.bounds(cx, "servers");
    run.step(cx, |window, cx| {
        let down = ScrollDelta::Pixels(point(px(0.), px(-10.)));
        window.scroll("servers", down, cx);
    });
    let order = run.layout_servers(cx);

    // Above a tile that is half out of view: none of the bar is in the list.
    let to = point(list.center().x, list.top() + px(3.));
    run.hold(cx, "server-s3", to);
    assert_eq!(marks_seen(&run, cx), None);
    run.let_go(cx, to);
    assert_eq!(run.layout_servers(cx), order);
}
