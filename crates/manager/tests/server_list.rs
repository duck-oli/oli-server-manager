//! The order of the servers and their folders in `AppModel`.

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

use gpui_kit::{App, Entity, TestAppContext, Window};
use mcsm_core::{
    Error,
    layout::{Item, LayoutChange, Spot},
};
use mcsm_manager::{
    AppModel, Desktop, Notification, Question, demo::DemoBackend, open_main_window,
};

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
    Run { backend, model }
}

impl Run {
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
