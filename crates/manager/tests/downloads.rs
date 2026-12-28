//! What the list of downloads says, against a backend that only remembers what
//! it was asked. Nothing here touches the disk, the network or a server.

use std::rc::Rc;

use gpui_kit::{
    AnyWindowHandle, App, AppContext as _, TestAppContext, VisualTestContext, Window,
    test::{TestQueryExt as _, TestWindowExt as _},
};
use mcsm_core::{
    install::Step,
    jobs::{JobState, JobView},
};
use mcsm_manager::{AppModel, Desktop, Notification, demo::DemoBackend, open_main_window};

struct NoDesktop;

impl Desktop for NoDesktop {
    fn quit(&self, _: &mut App) {}

    fn notify(&self, _: Notification) {}

    fn set_live(&self, _: usize) {}

    fn has_tray(&self) -> bool {
        true
    }

    fn minimize(&self, _: &mut Window) {}
}

/// Every accessible name on a freshly drawn window.
fn names(cx: &mut TestAppContext, window: AnyWindowHandle) -> Vec<String> {
    fn collect(value: &serde_json::Value, names: &mut Vec<String>) {
        use serde_json::Value;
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
    VisualTestContext::from_window(window, cx).simulate_accessibility_activation();
    cx.run_until_parked();
    let tree = cx
        .update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.debug_a11y_tree_json().unwrap()
        })
        .unwrap();
    let mut names = Vec::new();
    collect(&serde_json::from_str(&tree).unwrap(), &mut names);
    names
}

#[gpui_kit::test]
fn the_downloads_tell_that_a_kept_core_is_used(cx: &mut TestAppContext) {
    cx.update(mcsm_ui::init);
    // Nothing moves, so that a frame shows the end of every change.
    cx.update(|cx| cx.set_reduce_motion(true));
    let backend = Rc::new(DemoBackend::new().with_server("oak", "참나무 마을"));
    let model = cx.update(|cx| {
        let model = AppModel::launch(backend.clone(), Rc::new(NoDesktop), cx);
        open_main_window(&model, cx);
        model
    });
    cx.run_until_parked();
    let window = cx.read(|cx| model.read(cx).window()).unwrap();
    backend.set_jobs(vec![JobView {
        id: 1,
        title: "여름 서버".to_string(),
        step: Step::Kept,
        done: 0,
        // Nothing of the core is downloaded, so there is nothing to count.
        total: None,
        state: JobState::Active,
        server_id: None,
        warnings: Vec::new(),
    }]);
    cx.run_until_parked();

    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        let button = window.find_by_label("다운로드, 받는 중");
        let id = button.path().last().unwrap().clone();
        window.click(id, cx);
    })
    .unwrap();
    cx.run_until_parked();

    let names = names(cx, window);
    assert!(
        names.iter().any(|name| name == "보관한 코어를 쓰는 중"),
        "{names:?}"
    );
}
