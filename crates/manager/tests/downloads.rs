//! What the list of downloads says, against a backend that only remembers what
//! it was asked. Nothing here touches the disk, the network or a server.

use std::{rc::Rc, sync::Arc};

use gpui_kit::{
    AnyWindowHandle, App, AppContext as _, Background, Bounds, Pixels, Rgba, TestAppContext,
    VisualTestContext, Window, px,
    test::{TestQueryExt as _, TestWindowExt as _},
};
use mcsm_core::{
    Error,
    install::Step,
    jobs::{JobState, JobView},
};
use mcsm_manager::{AppModel, Desktop, Notification, demo::DemoBackend, open_main_window};
use mcsm_ui::tokens::color;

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

fn job(id: u64, state: JobState) -> JobView {
    JobView {
        id,
        title: format!("서버 {id}"),
        step: Step::Download,
        done: 1,
        total: Some(4),
        state,
        server_id: None,
        warnings: Vec::new(),
    }
}

/// The button that is called by a name beginning with `begins`, and what the
/// dot of `colour` covers within it.
fn dot_in(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    begins: &str,
    colour: Rgba,
) -> (Bounds<Pixels>, Option<Bounds<Pixels>>) {
    let name = names(cx, window)
        .into_iter()
        .find(|name| name.starts_with(begins))
        .unwrap_or_else(|| panic!("nothing is called {begins}"));
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        let button = window.find_by_label(&name).bounds();
        let scale = window.scale_factor();
        // A round dot is painted in pieces.
        let dot = window
            .painted_quads()
            .iter()
            .filter(|quad| quad.background == Background::from(colour))
            .map(|quad| quad.bounds.map(|part| px(part.0 / scale)))
            .filter(|at| {
                at.size.width <= px(10.)
                    && at.left() >= button.left()
                    && at.right() <= button.right()
                    && at.top() >= button.top()
                    && at.bottom() <= button.bottom()
            })
            .reduce(|one, other| one.union(&other));
        (button, dot)
    })
    .unwrap()
}

#[gpui_kit::test]
fn the_ring_of_a_download_and_a_dot_are_never_there_together(cx: &mut TestAppContext) {
    cx.update(mcsm_ui::init);
    cx.update(|cx| cx.set_reduce_motion(true));
    // A newer version is out, so that the button of the settings has its dot.
    let backend = Rc::new(DemoBackend::update_mockup());
    backend.set_jobs(Vec::new());
    let model = cx.update(|cx| {
        let model = AppModel::launch(backend.clone(), Rc::new(NoDesktop), cx);
        open_main_window(&model, cx);
        model
    });
    cx.run_until_parked();
    let window = cx.read(|cx| model.read(cx).window()).unwrap();
    for failed in [false, true] {
        let done = if failed {
            JobState::Failed(Arc::new(Error::Cancelled))
        } else {
            JobState::Done
        };
        let colour = if failed { color::FAIL } else { color::BAR };
        backend.set_jobs(vec![job(1, done.clone()), job(2, JobState::Active)]);
        cx.run_until_parked();
        let (_, dot) = dot_in(cx, window, "다운로드", colour);
        assert_eq!(
            dot, None,
            "failed: {failed}: the ring has the button to itself"
        );

        backend.set_jobs(vec![job(1, done)]);
        cx.run_until_parked();
        let (button, dot) = dot_in(cx, window, "다운로드", colour);
        let dot = dot.expect("the dot says what became of it");
        let (gear, news) = dot_in(cx, window, "구동기 설정", color::BAR);
        let news = news.expect("there is a newer version");
        // Where that of the button of the settings stands, by its button.
        assert_eq!(
            (dot.left() - button.left(), dot.top() - button.top()),
            (news.left() - gear.left(), news.top() - gear.top()),
            "failed: {failed}"
        );
        assert_eq!(dot.size, news.size, "failed: {failed}");
    }
}
