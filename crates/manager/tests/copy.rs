//! Copying a server: the window, what it asks and what comes of it. Against a
//! backend in memory: nothing here touches the disk, the network or a server.

use std::{
    cell::Cell,
    rc::Rc,
    time::{Duration, SystemTime},
};

use gpui_kit::{
    AnyWindowHandle, App, AppContext as _, Context, Entity, Modifiers, MouseButton, MouseDownEvent,
    MouseUpEvent, Pixels, PlatformInput, Point, TestAppContext, VisualTestContext, Window, px,
    size,
    test::{ElementSnapshot, TestQueryExt as _, TestWindowExt as _},
};
use mcsm_core::{
    Error,
    backup::{BackupJob, Stage, Work},
    copy::{CopyPick, CopyRequest},
    install::{InstallWarning, Step},
    jobs::{JobState, JobView},
    run::{Problem, RunState, StartError},
};
use mcsm_manager::{
    AppModel, Desktop, Notification, Page,
    demo::{Call, DemoBackend},
    explain_copy, open_main_window,
};

const OAK: &str = "oak";
const COPY: &str = "서버 복사";
const AGREE: &str = "동의하고 복사";
const EULA: &str = "Minecraft EULA에 동의하시겠어요?";
const NOTE: &str =
    "플러그인이 따로 저장한 자료(땅 보호 등)에는 예전 월드의 내용이 남을 수 있습니다.";
const PARTS: [&str; 7] = [
    "월드",
    "콘텐츠",
    "서버 설정",
    "관리자(OP)",
    "화이트리스트",
    "밴 목록",
    "백업 설정과 예약",
];
const LEFT: &str = "구동기 밖에서 켜져 있습니다";
const UNFINISHED: &str = "하던 일이 중간에 멈췄습니다. 구동기를 다시 켜세요";
const COPYING: &str = "복사하는 중입니다";
const FINISHING: &str = "복사를 마치는 중";
const CANCEL_DOWNLOADS: &str = "받는 중인 파일을 취소하고 끝낼까요?";
const BACKING_UP: &str = "백업 작업이 끝난 뒤에 복사할 수 있습니다";
const CHANGING_CORE: &str = "코어를 바꾼 뒤에 복사할 수 있습니다";

#[derive(Default)]
struct FakeDesktop {
    quits: Cell<usize>,
}

impl Desktop for FakeDesktop {
    fn quit(&self, _: &mut App) {
        self.quits.set(self.quits.get() + 1);
    }

    fn notify(&self, _: Notification) {}

    fn set_live(&self, _: usize) {}

    fn has_tray(&self) -> bool {
        true
    }

    fn minimize(&self, _: &mut Window) {}
}

/// What is called `name`, in the window that asks if it has one: the menu
/// behind it can call something the same.
fn named(window: &Window, name: &str) -> Option<ElementSnapshot> {
    let mut found = window.find_all_by_label(name);
    let asked = found
        .iter()
        .position(|found| format!("{:?}", found.path()).contains("dialog-"));
    match asked {
        Some(at) => Some(found.swap_remove(at)),
        None => {
            assert!(found.len() <= 1, "more than one is called {name}");
            found.pop()
        }
    }
}

struct Run {
    backend: Rc<DemoBackend>,
    desktop: Rc<FakeDesktop>,
    model: Entity<AppModel>,
}

/// The app on a backend, in a window tall enough to hold the whole page.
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
        backend,
        desktop,
        model,
    };
    let window = run.open(cx);
    cx.update_window(window, |_, window, _| window.activate_window())
        .unwrap();
    VisualTestContext::from_window(window, cx).simulate_resize(size(px(1100.), px(1600.)));
    cx.run_until_parked();
    run
}

/// The same, on the settings page of the first server.
fn settings(cx: &mut TestAppContext, backend: DemoBackend) -> Run {
    let run = launch(cx, backend);
    run.click(cx, "설정");
    run.click(cx, "서버 실행");
    run
}

/// The same, with the window of the copy open.
fn asked(cx: &mut TestAppContext) -> Run {
    let run = settings(cx, DemoBackend::copy_mockup());
    run.click(cx, COPY);
    run
}

impl Run {
    fn open(&self, cx: &mut TestAppContext) -> AnyWindowHandle {
        cx.read(|cx| self.model.read(cx).window())
            .expect("the window is open")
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
        cx.update_window(window, |_, window, cx| window.render_frame(cx))
            .unwrap();
        cx.run_until_parked();
        result
    }

    fn click(&self, cx: &mut TestAppContext, name: &str) {
        self.step(cx, |window, cx| {
            let found = named(window, name).unwrap_or_else(|| panic!("nothing is called {name}"));
            let bounds = found.bounds();
            click_at(window, bounds.center(), cx);
        });
    }

    /// Presses the answer of a dialog, whatever else is called like it.
    fn answer(&self, cx: &mut TestAppContext, label: &str) {
        self.step(cx, |window, cx| {
            let found = window
                .find_all_by_label(label)
                .into_iter()
                .find(|found| format!("{:?}", found.path()).contains("dialog-"))
                .unwrap_or_else(|| panic!("no answer is called {label}"));
            let bounds = found.bounds();
            click_at(window, bounds.center(), cx);
        });
    }

    /// Lets the answer that agrees become pressable.
    fn wait(&self, cx: &mut TestAppContext) {
        cx.executor().advance_clock(Duration::from_millis(600));
        cx.run_until_parked();
    }

    fn click_id(&self, cx: &mut TestAppContext, id: &'static str) {
        self.step(cx, |window, cx| window.click(id, cx));
    }

    fn right_click(&self, cx: &mut TestAppContext, name: &str) {
        self.step(cx, |window, cx| {
            let found = window
                .try_find_by_label(name)
                .unwrap_or_else(|| panic!("nothing is called {name}"));
            let at = found.bounds().center();
            right_click_at(window, at, cx);
        });
    }

    fn press(&self, cx: &mut TestAppContext, key: &str) {
        self.step(cx, |window, cx| window.press(key, cx));
    }

    fn type_text(&self, cx: &mut TestAppContext, text: &str) {
        self.step(cx, |window, cx| window.input(text, cx));
    }

    fn fill(&self, cx: &mut TestAppContext, name: &str, text: &str) {
        self.click(cx, name);
        self.press(cx, "ctrl-a");
        if text.is_empty() {
            self.press(cx, "backspace");
        } else {
            self.type_text(cx, text);
        }
    }

    fn has(&self, cx: &mut TestAppContext, name: &str) -> bool {
        self.step(cx, |window, _| !window.find_all_by_label(name).is_empty())
    }

    fn shows(&self, cx: &mut TestAppContext, text: &str) -> bool {
        let window = self.open(cx);
        VisualTestContext::from_window(window, cx).simulate_accessibility_activation();
        cx.run_until_parked();
        let tree = self.step(cx, |window, _| {
            window.debug_a11y_tree_json().expect("there is a tree")
        });
        tree.contains(text)
    }

    /// What the window that asks is called.
    fn title(&self, cx: &mut TestAppContext) -> Option<String> {
        self.step(cx, |window, _| {
            window
                .try_find("dialog-title")
                .map(|found| found.label().unwrap_or_default().to_string())
        })
    }

    fn value(&self, cx: &mut TestAppContext, name: &str) -> String {
        self.step(cx, |window, _| {
            let found = window.find_by_label(name);
            found.value().unwrap_or_default().to_string()
        })
    }

    fn checked(&self, cx: &mut TestAppContext, name: &str) -> bool {
        self.step(cx, |window, _| {
            named(window, name).and_then(|found| found.checked()) == Some(true)
        })
    }

    fn description(&self, cx: &mut TestAppContext, name: &str) -> String {
        self.step(cx, |window, _| {
            let found = named(window, name).unwrap_or_else(|| panic!("nothing is called {name}"));
            found.description().unwrap_or_default().to_string()
        })
    }

    fn disabled(&self, cx: &mut TestAppContext, name: &str) -> bool {
        self.step(cx, |window, _| {
            window.find_by_label(name).disabled() == Some(true)
        })
    }

    fn focused(&self, cx: &mut TestAppContext, name: &str) -> bool {
        self.step(cx, |window, _| {
            window
                .find_all_by_label(name)
                .iter()
                .any(|found| found.focused() == Some(true))
        })
    }

    fn model<R>(
        &self,
        cx: &mut TestAppContext,
        f: impl FnOnce(&mut AppModel, &mut Context<AppModel>) -> R,
    ) -> R {
        let result = cx.update(|cx| self.model.update(cx, f));
        cx.run_until_parked();
        result
    }

    /// [x] of the window.
    fn close(&self, cx: &mut TestAppContext) {
        let model = self.model.clone();
        self.step(cx, |window, cx| {
            model.update(cx, |model, cx| model.close_requested(window, cx));
        });
    }

    fn quits(&self) -> usize {
        self.desktop.quits.get()
    }

    fn copies(&self) -> Vec<CopyRequest> {
        self.backend.copies()
    }

    fn jobs(&self) -> Vec<JobView> {
        self.backend.jobs_now()
    }

    fn page(&self, cx: &mut TestAppContext) -> Page {
        cx.read(|cx| self.model.read(cx).page())
    }

    fn selected(&self, cx: &mut TestAppContext) -> String {
        cx.read(|cx| self.model.read(cx).selected().unwrap().id.clone())
    }

    fn servers(&self, cx: &mut TestAppContext) -> Vec<String> {
        cx.read(|cx| {
            let model = self.model.read(cx);
            model
                .servers()
                .iter()
                .map(|item| item.name.clone())
                .collect()
        })
    }

    /// Presses [복사] and agrees to the EULA.
    fn copy(&self, cx: &mut TestAppContext) {
        self.answer(cx, "복사");
        self.wait(cx);
        self.answer(cx, AGREE);
    }
}

fn click_at(window: &mut Window, position: Point<Pixels>, cx: &mut App) {
    mouse_at(window, position, MouseButton::Left, cx);
}

fn right_click_at(window: &mut Window, position: Point<Pixels>, cx: &mut App) {
    mouse_at(window, position, MouseButton::Right, cx);
}

fn mouse_at(window: &mut Window, position: Point<Pixels>, button: MouseButton, cx: &mut App) {
    let modifiers = Modifiers::default();
    window.dispatch_event(
        PlatformInput::MouseDown(MouseDownEvent {
            button,
            position,
            modifiers,
            click_count: 1,
            first_mouse: false,
        }),
        cx,
    );
    window.dispatch_event(
        PlatformInput::MouseUp(MouseUpEvent {
            button,
            position,
            modifiers,
            click_count: 1,
        }),
        cx,
    );
}

#[gpui_kit::test]
fn the_dialog_has_the_parts_and_what_is_ticked_first(cx: &mut TestAppContext) {
    let demo = DemoBackend::copy_mockup();
    demo.hold_copy_sizes();
    let run = settings(cx, demo);
    run.click(cx, COPY);

    assert_eq!(run.title(cx).as_deref(), Some(COPY));
    assert_eq!(run.value(cx, "이름"), "참나무 마을 (2)");
    for part in &PARTS[..6] {
        assert!(run.checked(cx, part), "{part}");
    }
    assert!(!run.checked(cx, PARTS[6]));
    // The world's size is left out while it is measured, and filled in after.
    assert_eq!(run.description(cx, "월드"), "인벤토리와 발전 과제 포함");
    assert_eq!(
        run.description(cx, "콘텐츠"),
        "모드, 플러그인과 그 설정, 데이터팩"
    );
    run.backend.release_copy_sizes();
    cx.run_until_parked();
    assert_eq!(
        run.description(cx, "월드"),
        "인벤토리와 발전 과제 포함, 2.4 GB"
    );
    assert!(!run.shows(cx, NOTE));
    // Nothing is made by looking.
    assert!(run.copies().is_empty());
}

#[gpui_kit::test]
fn the_menu_and_the_settings_open_the_same_dialog(cx: &mut TestAppContext) {
    let run = launch(cx, DemoBackend::copy_mockup());
    run.right_click(cx, "참나무 마을, 켜짐");
    run.click_id(cx, "menu-copy");
    assert_eq!(run.title(cx).as_deref(), Some(COPY));
    assert_eq!(run.value(cx, "이름"), "참나무 마을 (2)");
    // The menu that is gone does not take the focus back.
    assert!(run.focused(cx, "이름"));
    for part in PARTS {
        assert!(run.has(cx, part), "{part}");
    }
    run.press(cx, "escape");
    assert_eq!(run.title(cx), None);

    // Another server than the chosen one is copied from its own menu.
    run.right_click(cx, "건축 서버, 꺼짐");
    run.click_id(cx, "menu-copy");
    assert_eq!(run.value(cx, "이름"), "건축 서버 (2)");
    run.press(cx, "escape");

    // What is not saved is asked about first, and the copy is of what is saved.
    run.click(cx, "설정");
    run.click(cx, "서버 실행");
    run.fill(cx, "서버 이름", "떡갈나무 마을");
    run.click(cx, COPY);
    assert!(run.title(cx).unwrap().contains("저장하지 않은 항목이 1개"));
    run.answer(cx, "저장");
    assert_eq!(run.title(cx).as_deref(), Some(COPY));
    assert_eq!(run.value(cx, "이름"), "떡갈나무 마을 (2)");
    run.press(cx, "escape");

    // The menu of the same server asks in the same way.
    run.fill(cx, "서버 이름", "밤나무 마을");
    run.right_click(cx, "떡갈나무 마을, 켜짐");
    run.click_id(cx, "menu-copy");
    assert!(run.title(cx).unwrap().contains("저장하지 않은 항목이 1개"));
    run.answer(cx, "버리기");
    assert_eq!(run.title(cx).as_deref(), Some(COPY));
    assert_eq!(run.value(cx, "이름"), "떡갈나무 마을 (2)");
}

#[gpui_kit::test]
fn the_name_follows_the_rules_and_the_next_free_number(cx: &mut TestAppContext) {
    let demo = DemoBackend::copy_mockup();
    demo.add_server("again", "참나무 마을 (2)");
    demo.add_server("long", &"가".repeat(64));
    let run = launch(cx, demo);
    run.right_click(cx, "참나무 마을, 켜짐");
    run.click_id(cx, "menu-copy");
    assert_eq!(run.value(cx, "이름"), "참나무 마을 (3)");
    run.press(cx, "escape");

    // The front is cut for the number to fit.
    let long = format!("{}, 꺼짐", "가".repeat(64));
    run.right_click(cx, &long);
    run.click_id(cx, "menu-copy");
    assert_eq!(run.value(cx, "이름"), format!("{} (2)", "가".repeat(60)));
    run.press(cx, "escape");

    run.right_click(cx, "건축 서버, 꺼짐");
    run.click_id(cx, "menu-copy");
    run.fill(cx, "이름", "");
    assert!(run.shows(cx, "이름을 적어 주세요"));
    run.answer(cx, "복사");
    assert_eq!(run.title(cx).as_deref(), Some(COPY));
    run.fill(cx, "이름", &"나".repeat(65));
    assert!(run.shows(cx, "이름은 64자까지 적을 수 있습니다"));
    run.answer(cx, "복사");
    assert_eq!(run.title(cx).as_deref(), Some(COPY));

    run.fill(cx, "이름", "  새 건축  ");
    run.copy(cx);
    assert_eq!(run.copies()[0].name, "새 건축");
    assert_eq!(run.copies()[0].from, "build");

    // A server that is being made has taken its name already.
    let mut jobs = run.jobs();
    let mut coming = jobs[0].clone();
    coming.id = 7;
    coming.title = "참나무 마을 (3)".into();
    jobs.push(coming);
    run.backend.set_jobs(jobs);
    cx.run_until_parked();
    run.right_click(cx, "참나무 마을, 켜짐");
    run.click_id(cx, "menu-copy");
    assert_eq!(run.value(cx, "이름"), "참나무 마을 (4)");
}

#[gpui_kit::test]
fn leaving_the_world_out_warns_of_what_plugins_remember(cx: &mut TestAppContext) {
    let run = asked(cx);
    assert!(!run.shows(cx, NOTE));
    run.click(cx, "월드");
    assert!(!run.checked(cx, "월드"));
    assert!(run.shows(cx, NOTE));
    run.click(cx, "콘텐츠");
    assert!(!run.shows(cx, NOTE));
    run.click(cx, "콘텐츠");
    assert!(run.shows(cx, NOTE));
    run.click(cx, "월드");
    assert!(!run.shows(cx, NOTE));
}

#[gpui_kit::test]
fn nothing_is_copied_without_the_eula(cx: &mut TestAppContext) {
    let run = asked(cx);
    run.answer(cx, "복사");
    assert_eq!(run.title(cx).as_deref(), Some(EULA));
    assert!(run.copies().is_empty());
    run.press(cx, "escape");
    assert_eq!(run.title(cx), None);
    assert!(run.copies().is_empty());

    run.click(cx, COPY);
    run.click(cx, "화이트리스트");
    run.click(cx, "백업 설정과 예약");
    run.answer(cx, "복사");
    // Too soon after the window came: it is not a yes.
    run.answer(cx, AGREE);
    assert_eq!(run.title(cx).as_deref(), Some(EULA));
    assert!(run.copies().is_empty());
    run.wait(cx);
    run.answer(cx, AGREE);
    assert_eq!(run.title(cx), None);
    let pick = CopyPick {
        whitelist: false,
        plans: true,
        ..CopyPick::default()
    };
    // Where the settings said when it was asked for.
    let parent_dir = Some(run.backend.settings_now().servers_dir);
    assert_eq!(
        run.copies(),
        [CopyRequest {
            parent_dir,
            from: OAK.into(),
            name: "참나무 마을 (2)".into(),
            pick,
            eula_accepted: true,
        }]
    );
}

#[gpui_kit::test]
fn a_copy_is_shown_cancelled_and_ends_in_the_list(cx: &mut TestAppContext) {
    let run = asked(cx);
    run.copy(cx);
    // The app stays where it is.
    assert_eq!(run.page(cx), Page::Settings);
    let job = run.jobs()[0].id;
    const GB: u64 = 1024 * 1024 * 1024;
    run.backend.update_job(job, |job| {
        job.step = Step::Copy;
        job.done = 6 * GB / 5;
        job.total = Some(12 * GB / 5);
    });
    cx.run_until_parked();
    run.click(cx, "다운로드, 받는 중 50%");
    assert!(run.shows(cx, "복사하는 중, 1.2 / 2.4 GB"));
    assert!(run.has(cx, "참나무 마을 (2) 복사하는 중"));
    run.click(cx, "참나무 마을 (2) 취소");
    assert!(run.backend.calls().contains(&Call::CancelJob(job)));
    assert!(run.shows(cx, "취소했습니다"));

    // A new try is a copy still.
    run.click(cx, "참나무 마을 (2) 다시 시도");
    let again = run.jobs().last().unwrap().id;
    assert_ne!(again, job);
    run.backend.update_job(again, |job| job.step = Step::Copy);
    run.backend.fail_job(
        again,
        Error::Link {
            name: "libraries".into(),
        },
    );
    cx.run_until_parked();
    assert!(run.shows(cx, "libraries은(는) 바로가기라서 복사하지 못했습니다."));
    assert!(!run.shows(cx, "원본이 있는 폴더에서 여세요."));
    run.click(cx, "참나무 마을 (2) 다시 시도");

    let last = run.jobs().last().unwrap().id;
    let warnings = vec![
        InstallWarning::LinksLeftOut(2),
        InstallWarning::FilesLeftOut(3),
    ];
    run.backend.finish_job(last, warnings);
    cx.run_until_parked();
    assert!(run.shows(cx, "링크 2개를 빼고 복사했습니다."));
    assert!(run.shows(cx, "잠긴 파일 3개를 빼고 복사했습니다."));
    assert!(run.servers(cx).contains(&"참나무 마을 (2)".to_string()));
    // Neither chosen nor started by itself.
    assert_eq!(run.selected(cx), OAK);
    assert_eq!(run.page(cx), Page::Settings);
    assert!(!run.backend.calls().iter().any(|call| matches!(
        call,
        Call::Start(id, _) if id.starts_with("made-")
    )));
}

#[gpui_kit::test]
fn a_copy_that_is_watched_does_not_open_its_server(cx: &mut TestAppContext) {
    let run = asked(cx);
    run.copy(cx);
    let job = run.jobs()[0].id;
    run.backend.update_job(job, |job| job.step = Step::Copy);
    cx.update(|cx| run.model.update(cx, |model, cx| model.watch_job(job, cx)));
    cx.run_until_parked();
    // Nothing is installed: there is no record to look at.
    assert!(!run.has(cx, "설치 기록 보기"));
    run.backend.finish_job(job, Vec::new());
    cx.run_until_parked();
    assert_eq!(run.page(cx), Page::AddServer);
    assert_eq!(run.selected(cx), OAK);
    assert!(run.has(cx, "서버 보기"));
}

#[gpui_kit::test]
fn a_start_waits_for_the_copy_and_says_so(cx: &mut TestAppContext) {
    let demo = DemoBackend::copy_mockup();
    demo.set_state(OAK, RunState::Stopped);
    demo.hold_starts();
    let run = settings(cx, demo);
    run.click(cx, COPY);
    run.copy(cx);
    run.click(cx, "현황");
    run.click(cx, "켜기");
    assert!(run.shows(cx, "복사가 끝나면 켭니다"));
    assert!(!run.shows(cx, "백업이 끝나면 켭니다"));
    // The line of the server on the home page says the same.
    run.click(cx, "홈");
    assert!(run.shows(cx, "복사가 끝나면 켭니다"));
    let job = run.jobs()[0].id;
    run.backend.finish_job(job, Vec::new());
    cx.run_until_parked();
    assert!(!run.shows(cx, "복사가 끝나면 켭니다"));
}

#[gpui_kit::test]
fn the_button_is_off_where_a_copy_cannot_be_made(cx: &mut TestAppContext) {
    let demo = DemoBackend::copy_mockup();
    demo.set_state(
        OAK,
        RunState::Left {
            since: SystemTime::now(),
        },
    );
    let run = settings(cx, demo);
    let off = |cx: &mut TestAppContext, why: &str| {
        assert!(run.disabled(cx, COPY), "{why}");
        assert_eq!(run.description(cx, COPY), why);
        assert!(run.shows(cx, why));
        // The menu says the same.
        run.step(cx, |window, cx| window.right_click("server-oak", cx));
        run.step(cx, |window, _| {
            let entry = window.find("menu-copy");
            assert_eq!(entry.disabled(), Some(true), "{why}");
            assert_eq!(entry.description(), Some(why));
        });
        run.press(cx, "escape");
    };
    off(cx, LEFT);

    // Running is no reason.
    run.backend.set_state(
        OAK,
        RunState::Running {
            since: SystemTime::now(),
        },
    );
    cx.run_until_parked();
    assert!(!run.disabled(cx, COPY));

    let job = |work, state| BackupJob {
        id: 1,
        server_id: OAK.into(),
        work,
        stage: Stage::Copying,
        done: 0,
        total: None,
        state,
    };
    for work in [Work::Manual, Work::Restore] {
        run.backend
            .set_backup_jobs(vec![job(work, JobState::Active)]);
        cx.run_until_parked();
        off(cx, BACKING_UP);
    }
    // Another core is no backup, and is said as what it is.
    run.backend
        .set_backup_jobs(vec![job(Work::Core, JobState::Active)]);
    cx.run_until_parked();
    off(cx, CHANGING_CORE);
    run.backend
        .set_backup_jobs(vec![job(Work::Manual, JobState::Done)]);
    cx.run_until_parked();
    assert!(!run.disabled(cx, COPY));

    // A restore that left the folder half done.
    run.backend.set_restore_unfinished(OAK, true);
    let failed = JobState::Failed(std::sync::Arc::new(Error::RestoreUnfinished(OAK.into())));
    run.backend
        .set_backup_jobs(vec![job(Work::Restore, failed)]);
    cx.run_until_parked();
    run.press(cx, "escape");
    off(cx, UNFINISHED);
}

#[gpui_kit::test]
fn an_unfinished_restore_of_the_last_run_keeps_the_button_off(cx: &mut TestAppContext) {
    let demo = DemoBackend::copy_mockup();
    demo.set_recovered(vec![(
        OAK.to_string(),
        Err(Error::RestoreUnfinished(OAK.into())),
    )]);
    let run = launch(cx, demo);
    // It was told of when the app came up.
    run.press(cx, "escape");
    run.click(cx, "설정");
    run.click(cx, "서버 실행");
    assert!(run.disabled(cx, COPY));
    assert_eq!(run.description(cx, COPY), UNFINISHED);
}

/// The state is that of the server as it is now, not of what once failed.
#[gpui_kit::test]
fn the_button_comes_back_once_the_folder_is_whole_again(cx: &mut TestAppContext) {
    let run = settings(cx, DemoBackend::copy_mockup());
    let restore = |id, state| BackupJob {
        id,
        server_id: OAK.into(),
        work: Work::Restore,
        stage: Stage::Copying,
        done: 0,
        total: None,
        state,
    };
    let failed = |error| JobState::Failed(std::sync::Arc::new(error));
    let stops_half_done = |cx: &mut TestAppContext, id| {
        run.backend.set_restore_unfinished(OAK, true);
        let how = failed(Error::RestoreUnfinished(OAK.into()));
        run.backend.set_backup_jobs(vec![restore(id, how)]);
        cx.run_until_parked();
        run.press(cx, "escape");
        assert_eq!(run.description(cx, COPY), UNFINISHED);
    };

    // Another one that fails and leaves the folder as it was changes nothing.
    stops_half_done(cx, 1);
    let how = failed(Error::DiskFull { need: None });
    run.backend.set_backup_jobs(vec![restore(2, how)]);
    run.backend.set_restore_unfinished(OAK, true);
    cx.run_until_parked();
    run.press(cx, "escape");
    assert_eq!(run.description(cx, COPY), UNFINISHED);

    // One that is done.
    run.backend
        .set_backup_jobs(vec![restore(3, JobState::Done)]);
    run.backend.set_restore_unfinished(OAK, false);
    cx.run_until_parked();
    assert!(!run.disabled(cx, COPY));

    // One that failed for something else, but had mended the folder first.
    stops_half_done(cx, 4);
    let how = failed(Error::DiskFull { need: None });
    run.backend.set_backup_jobs(vec![restore(5, how)]);
    run.backend.set_restore_unfinished(OAK, false);
    cx.run_until_parked();
    run.press(cx, "escape");
    assert!(!run.disabled(cx, COPY));
}

/// What the start of the app found can be over by the time it is told: a
/// folder whose record is all that was left of a restore is told of once.
#[gpui_kit::test]
fn what_the_start_found_and_the_core_has_forgotten_keeps_nothing_off(cx: &mut TestAppContext) {
    let demo = DemoBackend::copy_mockup();
    demo.set_recovered(vec![(
        OAK.to_string(),
        Err(Error::RestoreUnfinished(OAK.into())),
    )]);
    demo.set_restore_unfinished(OAK, false);
    let run = launch(cx, demo);
    run.press(cx, "escape");
    run.click(cx, "설정");
    run.click(cx, "서버 실행");
    assert!(!run.disabled(cx, COPY));
}

#[gpui_kit::test]
fn a_server_that_is_copied_is_neither_copied_again_nor_deleted(cx: &mut TestAppContext) {
    const REMOVALS: [&str; 2] = ["목록에서 빼기", "휴지통으로 보내기"];
    let run = asked(cx);
    run.copy(cx);
    let job = run.jobs()[0].id;
    // Running or not, it is the copy that is in the way.
    for state in [
        RunState::Running {
            since: SystemTime::now(),
        },
        RunState::Stopped,
    ] {
        run.backend.set_state(OAK, state);
        cx.run_until_parked();
        assert!(run.disabled(cx, COPY));
        assert_eq!(run.description(cx, COPY), COPYING);
        for button in REMOVALS {
            assert!(run.disabled(cx, button), "{button}");
            assert_eq!(run.description(cx, button), COPYING);
        }
        run.step(cx, |window, cx| window.right_click("server-oak", cx));
        run.step(cx, |window, _| {
            for entry in ["menu-copy", "menu-delete"] {
                let entry = window.find(entry);
                assert_eq!(entry.disabled(), Some(true));
                assert_eq!(entry.description(), Some(COPYING));
            }
        });
        run.press(cx, "escape");
    }

    // Only the one that is read.
    run.step(cx, |window, cx| window.right_click("server-build", cx));
    run.step(cx, |window, _| {
        assert_ne!(window.find("menu-copy").disabled(), Some(true));
    });
    run.press(cx, "escape");

    run.backend.finish_job(job, Vec::new());
    cx.run_until_parked();
    assert!(!run.disabled(cx, COPY));
    for button in REMOVALS {
        assert!(!run.disabled(cx, button), "{button}");
    }
}

#[gpui_kit::test]
fn the_progress_page_speaks_of_a_copy(cx: &mut TestAppContext) {
    let run = asked(cx);
    run.copy(cx);
    let job = run.jobs()[0].id;
    run.model(cx, |model, cx| model.watch_job(job, cx));
    assert!(run.shows(cx, "서버를 복사하고 있습니다"));
    assert!(run.has(cx, "복사 취소"));
    assert!(!run.has(cx, "만들기 취소"));

    run.backend.fail_job(job, Error::DiskFull { need: None });
    cx.run_until_parked();
    assert!(run.shows(cx, "서버를 복사하지 못했습니다"));
    assert!(!run.shows(cx, "서버를 만들지 못했습니다"));

    run.click(cx, "다시 시도");
    let again = run.jobs().last().unwrap().id;
    run.model(cx, |model, cx| model.watch_job(again, cx));
    run.backend.finish_job(again, Vec::new());
    cx.run_until_parked();
    assert!(run.shows(cx, "서버를 복사했습니다"));
}

/// The same, with every server off and a copy under way.
fn copying_with_all_off(cx: &mut TestAppContext) -> (Run, u64) {
    let run = asked(cx);
    run.copy(cx);
    for id in run.model(cx, |model, _| model.live()) {
        run.backend.set_state(&id, RunState::Stopped);
    }
    cx.run_until_parked();
    let job = run.jobs()[0].id;
    (run, job)
}

fn cancelled(run: &Run) -> Vec<u64> {
    let calls = run.backend.calls();
    let ids = calls.iter().filter_map(|call| match call {
        Call::CancelJob(id) => Some(*id),
        _ => None,
    });
    ids.collect()
}

#[gpui_kit::test]
fn quitting_waits_for_the_copy_as_for_a_backup(cx: &mut TestAppContext) {
    let (run, job) = copying_with_all_off(cx);
    run.model(cx, |model, cx| model.quit_from_tray(cx));
    assert_eq!(run.quits(), 0, "the server is being read");
    assert!(!run.has(cx, CANCEL_DOWNLOADS));
    assert!(run.has(cx, FINISHING));
    // Nothing new is begun meanwhile.
    let request = run.copies()[0].clone();
    run.model(cx, |model, cx| model.start(OAK, false, cx));
    assert_eq!(run.copies(), [request]);

    run.backend.finish_job(job, Vec::new());
    cx.run_until_parked();
    assert_eq!(run.quits(), 1);
    assert_eq!(cancelled(&run), Vec::<u64>::new());
}

#[gpui_kit::test]
fn closing_the_window_waits_for_the_copy_as_for_a_backup(cx: &mut TestAppContext) {
    let (run, job) = copying_with_all_off(cx);
    run.close(cx);
    assert_eq!(run.quits(), 0);
    assert!(!run.has(cx, CANCEL_DOWNLOADS));
    assert!(run.has(cx, FINISHING));
    run.backend.finish_job(job, Vec::new());
    cx.run_until_parked();
    assert_eq!(run.quits(), 1);
    assert_eq!(cancelled(&run), Vec::<u64>::new());
}

#[gpui_kit::test]
fn cancelling_the_downloads_leaves_the_copy_to_its_end(cx: &mut TestAppContext) {
    const KEPT: &str = "복사는 마친 뒤에 끝냅니다.";
    let (run, job) = copying_with_all_off(cx);
    let mut jobs = run.jobs();
    let mut download = jobs[0].clone();
    download.id = 7;
    download.title = "새 서버".into();
    download.step = Step::Download;
    jobs.push(download);
    run.backend.set_jobs(jobs);
    cx.run_until_parked();

    run.model(cx, |model, cx| model.quit_from_tray(cx));
    assert!(run.has(cx, CANCEL_DOWNLOADS));
    assert!(run.shows(cx, KEPT));
    run.answer(cx, "취소하고 끝내기");
    assert_eq!(cancelled(&run), [7]);
    assert_eq!(run.quits(), 0);
    assert!(run.has(cx, FINISHING));
    run.backend.finish_job(job, Vec::new());
    cx.run_until_parked();
    assert_eq!(run.quits(), 1);
}

#[gpui_kit::test]
fn servers_that_stop_for_the_end_leave_the_copy_to_be_waited_for(cx: &mut TestAppContext) {
    let run = asked(cx);
    run.copy(cx);
    let job = run.jobs()[0].id;
    run.model(cx, |model, cx| model.quit_from_tray(cx));
    assert!(run.backend.calls().contains(&Call::Stop(OAK.into())));
    for id in run.model(cx, |model, _| model.live()) {
        run.backend.set_state(&id, RunState::Stopped);
    }
    cx.run_until_parked();
    assert_eq!(run.quits(), 0);
    assert!(run.has(cx, FINISHING));
    run.backend.finish_job(job, Vec::new());
    cx.run_until_parked();
    assert_eq!(run.quits(), 1);
}

#[gpui_kit::test]
fn windows_does_not_wait_for_a_copy(cx: &mut TestAppContext) {
    let run = asked(cx);
    run.copy(cx);
    assert!(!run.model(cx, |model, _| model.live()).is_empty());
    run.model(cx, |model, cx| model.session_ending(cx));
    for id in run.model(cx, |model, _| model.live()) {
        run.backend.set_state(&id, RunState::Stopped);
    }
    cx.run_until_parked();
    assert_eq!(run.quits(), 1);
    assert_eq!(
        cancelled(&run),
        Vec::<u64>::new(),
        "the next start takes away what is left"
    );
}

#[gpui_kit::test]
fn the_dialog_works_with_the_keyboard(cx: &mut TestAppContext) {
    let run = asked(cx);
    // The name has the focus, to be typed over.
    assert!(run.focused(cx, "이름"));
    for part in PARTS {
        run.press(cx, "tab");
        assert!(run.focused(cx, part), "{part}");
    }
    run.press(cx, "space");
    assert!(run.checked(cx, PARTS[6]));
    // Enter on a box is for the box, not for the window.
    run.press(cx, "enter");
    assert!(!run.checked(cx, PARTS[6]));
    assert_eq!(run.title(cx).as_deref(), Some(COPY));
    run.press(cx, "tab");
    assert!(run.focused(cx, "취소"));
    run.press(cx, "enter");
    assert_eq!(run.title(cx), None);
    // Back to what opened it.
    assert!(run.focused(cx, COPY));

    run.press(cx, "enter");
    assert_eq!(run.title(cx).as_deref(), Some(COPY));
    // Enter in the name is [복사].
    run.press(cx, "enter");
    assert_eq!(run.title(cx).as_deref(), Some(EULA));
    assert!(run.focused(cx, "취소"));
    run.wait(cx);
    run.press(cx, "tab");
    assert!(run.focused(cx, AGREE));
    run.press(cx, "enter");
    assert_eq!(run.title(cx), None);
    assert_eq!(run.copies().len(), 1);
}

/// One question about the EULA at a time: that of a start waits for the windows
/// of the copy, and comes once they are gone.
#[gpui_kit::test]
fn a_start_that_asks_meanwhile_is_asked_once_the_window_is_gone(cx: &mut TestAppContext) {
    const START: &str = "동의하고 켜기";
    for at_eula in [false, true] {
        let demo = DemoBackend::copy_mockup();
        demo.set_state(OAK, RunState::Stopped);
        demo.fail_next_start(StartError::Problems(vec![Problem::EulaNotAccepted]));
        let run = settings(cx, demo);
        run.click(cx, COPY);
        if at_eula {
            run.answer(cx, "복사");
        }
        cx.update(|cx| {
            run.model
                .update(cx, |model, cx| model.start(OAK, false, cx))
        });
        cx.run_until_parked();
        assert!(!run.has(cx, START), "{at_eula}");
        run.press(cx, "escape");
        assert!(run.has(cx, START), "{at_eula}");
        let window = run.open(cx);
        cx.update_window(window, |_, window, _| window.remove_window())
            .unwrap();
    }
}

#[test]
fn a_copy_that_fails_does_not_speak_of_a_backup() {
    let name = || "oak".to_string();
    for error in [
        Error::CannotPauseSaving(name()),
        Error::NotSaved(name()),
        Error::WorldIsLink(name()),
        Error::WorldChanging(name()),
        Error::Link { name: name() },
        Error::NameUnkept(name()),
    ] {
        let notice = explain_copy(&error);
        let both = format!("{} {}", notice.what, notice.fix);
        assert!(!both.contains("백업"), "{both}");
        assert!(notice.what.contains("복사"), "{both}");
        assert!(!notice.fix.contains("여세요"), "{both}");
    }
}
