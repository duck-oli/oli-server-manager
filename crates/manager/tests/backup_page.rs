//! The page of backups: automatic and manual tabs, summary card, live job
//! progress and cancellation, creating a manual backup with a note, editing a
//! note, keeping/unkeeping, exporting, deleting, restoring (with safety checks),
//! page errors, and keyboard operation.

use std::{
    cell::Cell,
    collections::HashMap,
    rc::Rc,
    sync::Arc,
    time::{Duration, SystemTime},
};

use gpui_kit::{
    AnyWindowHandle, App, AppContext as _, Entity, Modifiers, MouseButton, TestAppContext,
    VisualTestContext, Window,
    test::{TestQueryExt as _, TestWindowExt as _},
};
use mcsm_core::{
    Error,
    backup::{
        BackupInfo, BackupJob, Cause, Listing, Overview as BackupOverview, Stage, Tab, What, Work,
        place::BadPlace,
    },
    jobs::JobState,
    model::ServerKind,
    plans::{AUTO_BACKUP, Plans, When},
    run::RunState,
    schedule::{Clock as _, Local, WindowsClock},
};
use mcsm_manager::{
    AppModel, Desktop, Notification, Page,
    demo::{Call, DemoBackend},
    open_main_window,
};

const OAK: &str = "oak";
const NAME: &str = "참나무 마을";
const MIB: u64 = 1024 * 1024;
const GIB: u64 = 1024 * MIB;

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
    let window = run.open(cx);
    cx.update_window(window, |_, window, _| window.activate_window())
        .unwrap();
    cx.run_until_parked();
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

    fn type_in(&self, cx: &mut TestAppContext, name: &str, text: &str) {
        self.click(cx, name);
        self.press(cx, "ctrl-a");
        self.press(cx, "backspace");
        let window = self.open(cx);
        let mut visual = VisualTestContext::from_window(window, cx);
        visual.simulate_input(text);
        cx.run_until_parked();
        self.step(cx, |_, _| ());
    }

    fn has(&self, cx: &mut TestAppContext, name: &str) -> bool {
        self.step(cx, |window, _| window.try_find_by_label(name).is_some())
    }

    fn disabled(&self, cx: &mut TestAppContext, name: &str) -> bool {
        self.step(cx, |window, _| {
            window.find_by_label(name).disabled() == Some(true)
        })
    }

    fn focused(&self, cx: &mut TestAppContext, name: &str) -> bool {
        self.step(cx, |window, _| {
            window.find_by_label(name).focused() == Some(true)
        })
    }

    fn names(&self, cx: &mut TestAppContext) -> Vec<String> {
        let window = self.open(cx);
        VisualTestContext::from_window(window, cx).simulate_accessibility_activation();
        cx.run_until_parked();
        self.step(cx, |window, _| {
            let mut names = Vec::new();
            collect(&a11y_tree(window), &mut names);
            names
        })
    }

    fn shows(&self, cx: &mut TestAppContext, text: &str) -> bool {
        self.names(cx).iter().any(|name| name.contains(text))
    }

    fn open_backups(&self, cx: &mut TestAppContext) {
        self.click(cx, "백업");
        assert_eq!(cx.read(|cx| self.model.read(cx).page()), Page::Backup);
    }

    fn tab_to(&self, cx: &mut TestAppContext, target: &str) {
        for _ in 0..120 {
            self.press(cx, "tab");
            if self.focused(cx, target) {
                return;
            }
        }
        panic!("could not reach {target} with Tab");
    }

    fn count(&self, call: &Call) -> usize {
        self.backend
            .calls()
            .iter()
            .filter(|other| *other == call)
            .count()
    }
}

fn a11y_tree(window: &Window) -> serde_json::Value {
    serde_json::from_str(&window.debug_a11y_tree_json().unwrap()).unwrap()
}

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

fn local_at(days_offset: i64, hour: u8, minute: u8) -> SystemTime {
    let now = SystemTime::now();
    let day = if days_offset >= 0 {
        now + Duration::from_secs(days_offset as u64 * 24 * 3600)
    } else {
        now - Duration::from_secs(days_offset.unsigned_abs() * 24 * 3600)
    };
    let local = Local {
        hour,
        minute,
        second: 0,
        ..WindowsClock.local(day)
    };
    WindowsClock.system(&local).unwrap_or(day)
}

fn auto_info(id: &str, at: SystemTime, cause: Cause, bytes: u64, kept: bool) -> BackupInfo {
    BackupInfo {
        id: id.into(),
        at,
        cause,
        note: String::new(),
        kind: ServerKind::Paper,
        game: "26.4.1".into(),
        new_bytes: bytes,
        whole_bytes: 1_500 * MIB,
        left_out: 0,
        kept,
    }
}

fn manual_info(id: &str, at: SystemTime, note: &str, bytes: u64, game: &str) -> BackupInfo {
    BackupInfo {
        id: id.into(),
        at,
        cause: Cause::Manual,
        note: note.into(),
        kind: ServerKind::Paper,
        game: game.into(),
        new_bytes: bytes,
        whole_bytes: bytes,
        left_out: 0,
        kept: false,
    }
}

fn sample_overview() -> BackupOverview {
    BackupOverview {
        auto: Listing {
            backups: vec![
                auto_info(
                    "a1",
                    local_at(0, 18, 0),
                    Cause::Every { minutes: 180 },
                    38 * MIB,
                    false,
                ),
                auto_info("a2", local_at(-1, 23, 48), Cause::OnStop, 64 * MIB, true),
                auto_info(
                    "a3",
                    local_at(-1, 21, 10),
                    Cause::BeforeRestore,
                    12 * MIB,
                    false,
                ),
            ],
            bytes: (1.6 * GIB as f64) as u64,
            unreadable: 0,
        },
        manual: Listing {
            backups: vec![
                manual_info(
                    "m1",
                    local_at(0, 13, 20),
                    "네더 원정 전",
                    (1.8 * GIB as f64) as u64,
                    "26.4.1",
                ),
                manual_info(
                    "m2",
                    local_at(-6, 20, 0),
                    "모드 바꾸기 전",
                    (1.7 * GIB as f64) as u64,
                    "26.4.1",
                ),
            ],
            bytes: (5.1 * GIB as f64) as u64,
            unreadable: 0,
        },
        free: Some(312 * GIB),
        limit: Some(20 * GIB),
    }
}

fn backend_with_backups() -> DemoBackend {
    let backend = DemoBackend::empty_mockup().with_server(OAK, NAME);
    let mut plans = Plans::default();
    plans.set_auto_backup(Some(When::Every { minutes: 180 }));
    backend.set_plans(OAK, plans);
    let mut next = HashMap::new();
    next.insert(AUTO_BACKUP.into(), local_at(0, 21, 0));
    backend.set_schedule_next(OAK, next);
    backend.set_backups(OAK, sample_overview());
    backend
}

#[gpui_kit::test]
fn the_two_tabs_show_their_own_backups(cx: &mut TestAppContext) {
    let run = launch(cx, backend_with_backups());
    run.open_backups(cx);

    // Auto tab is open by default: summary card + auto rows only.
    assert!(run.shows(cx, "마지막 백업 오늘 18:00"));
    assert!(run.shows(cx, "다음은 오늘 21:00"));
    assert!(run.shows(cx, "3개, 모두 1.6 GB"));
    assert!(run.shows(cx, "312 GB 남음"));
    assert!(run.shows(cx, "전체 6.7 / 20 GB"));
    assert!(run.has(cx, "전체 백업 용량 6.7 / 20 GB"));
    assert!(run.shows(cx, "오늘 18:00"));
    assert!(run.shows(cx, "3시간마다"));
    assert!(run.shows(cx, "어제 23:48"));
    assert!(run.shows(cx, "서버를 끌 때"));
    assert!(run.shows(cx, "되살리기 직전"));
    assert!(!run.shows(cx, "네더 원정 전"));

    // Switch to manual tab: manual summary + manual rows + [지금 백업].
    run.click(cx, "수동 백업");
    assert!(run.shows(cx, "2개, 모두 5.1 GB"));
    assert!(run.shows(cx, "전체 6.7 / 20 GB"));
    assert!(run.has(cx, "지금 백업"));
    assert!(run.shows(cx, "오늘 13:20"));
    assert!(run.shows(cx, "네더 원정 전"));
    assert!(run.shows(cx, "모드 바꾸기 전"));
    assert!(!run.shows(cx, "오늘 18:00"));

    // Create a manual backup with a note.
    run.click(cx, "지금 백업");
    run.type_in(cx, "메모 입력", "엔더 드래곤 전");
    run.click(cx, "백업하기");
    assert_eq!(
        run.count(&Call::BackUp(OAK.into(), "엔더 드래곤 전".into())),
        1
    );
    assert!(run.shows(cx, "엔더 드래곤 전"));

    // Edit note of an existing manual backup.
    run.click(cx, "오늘 13:20, 메모");
    run.type_in(cx, "메모 입력", "네더 요새 찾은 뒤");
    run.click(cx, "저장");
    assert_eq!(
        run.count(&Call::NoteBackup(
            OAK.into(),
            "m1".into(),
            "네더 요새 찾은 뒤".into()
        )),
        1
    );
    assert!(run.shows(cx, "네더 요새 찾은 뒤"));

    // Without a limit, no progress bar is shown.
    let mut no_limit = sample_overview();
    no_limit.limit = None;
    run.backend.set_backups(OAK, no_limit);
    cx.run_until_parked();
    assert!(run.shows(cx, "전체 6.7 GB"));
    assert!(!run.has(cx, "전체 백업 용량 6.7 / 20 GB"));

    // Over the limit shows the warning.
    let mut over = sample_overview();
    over.limit = Some(5 * GIB);
    run.backend.set_backups(OAK, over);
    cx.run_until_parked();
    assert!(run.shows(
        cx,
        "용량 제한을 넘었습니다. 필요 없는 백업을 지우거나 제한을 늘리세요"
    ));

    // Empty server shows the empty page with [지금 백업].
    run.backend.set_backups(OAK, BackupOverview::default());
    cx.run_until_parked();
    assert!(run.shows(cx, "아직 백업이 없습니다"));
    assert!(run.has(cx, "지금 백업"));
}

#[gpui_kit::test]
fn a_backup_shows_its_step_and_can_be_cancelled(cx: &mut TestAppContext) {
    let run = launch(cx, backend_with_backups());
    run.open_backups(cx);

    run.backend.set_backup_jobs(vec![BackupJob {
        id: 11,
        server_id: OAK.into(),
        work: Work::Auto,
        stage: Stage::Saving,
        done: 0,
        total: None,
        state: JobState::Active,
    }]);
    cx.run_until_parked();

    assert!(run.shows(cx, "서버가 월드를 저장하는 중"));
    assert!(run.has(cx, "취소"));
    assert!(!run.shows(cx, "마지막 백업 오늘 18:00"));

    run.backend.set_backup_jobs(vec![BackupJob {
        id: 11,
        server_id: OAK.into(),
        work: Work::Auto,
        stage: Stage::Copying,
        done: 18 * MIB,
        total: Some(38 * MIB),
        state: JobState::Active,
    }]);
    cx.run_until_parked();
    assert!(run.shows(cx, "담는 중, 18 / 38 MB"));

    run.click(cx, "취소");
    assert_eq!(run.count(&Call::CancelBackup(11)), 1);
    assert!(run.shows(cx, "마지막 백업 오늘 18:00"));
}

#[gpui_kit::test]
fn restoring_asks_and_names_the_backup(cx: &mut TestAppContext) {
    let backend = backend_with_backups();
    let started = SystemTime::now() - Duration::from_secs(3600);
    backend.set_state(OAK, RunState::Running { since: started });
    let run = launch(cx, backend);
    run.open_backups(cx);

    // 1. Automatic backup while running: names backup, no choice, button [끄고 되살리기].
    run.click(cx, "오늘 18:00, 되살리기");
    assert!(run.shows(cx, "오늘 18:00 백업으로 되살릴까요?"));
    assert!(run.shows(cx, "지금 상태는 먼저 백업합니다."));
    assert!(!run.has(cx, "월드만"));
    assert!(!run.has(cx, "서버 전체"));
    assert!(run.has(cx, "끄고 되살리기"));
    assert!(run.focused(cx, "취소"));

    // A single Enter or click outside its buttons does not restore.
    run.press(cx, "enter");
    assert_eq!(
        run.count(&Call::RestoreBackup(
            OAK.into(),
            Tab::Auto,
            "a1".into(),
            What::World
        )),
        0
    );

    // Reopen and click outside the dialog: nothing happens and dialog stays open.
    run.click(cx, "오늘 18:00, 되살리기");
    let window = run.open(cx);
    let mut visual = VisualTestContext::from_window(window, cx);
    visual.simulate_mouse_down(
        gpui_kit::point(gpui_kit::px(10.), gpui_kit::px(50.)),
        MouseButton::Left,
        Modifiers::none(),
    );
    visual.simulate_mouse_up(
        gpui_kit::point(gpui_kit::px(10.), gpui_kit::px(50.)),
        MouseButton::Left,
        Modifiers::none(),
    );
    cx.run_until_parked();
    assert!(run.shows(cx, "오늘 18:00 백업으로 되살릴까요?"));
    assert_eq!(
        run.count(&Call::RestoreBackup(
            OAK.into(),
            Tab::Auto,
            "a1".into(),
            What::World
        )),
        0
    );

    // Clicking the button itself restores.
    run.click(cx, "끄고 되살리기");
    assert_eq!(
        run.count(&Call::RestoreBackup(
            OAK.into(),
            Tab::Auto,
            "a1".into(),
            What::World
        )),
        1
    );

    // 2. Manual backup while stopped: two choices, button [되살리기].
    run.backend.set_state(OAK, RunState::Stopped);
    cx.run_until_parked();
    run.click(cx, "수동 백업");
    run.click(cx, "오늘 13:20, 되살리기");
    assert!(run.shows(cx, "오늘 13:20 백업으로 되살릴까요?"));
    assert!(run.has(cx, "월드만"));
    assert!(run.has(cx, "서버 전체"));
    assert!(run.has(cx, "되살리기"));
    assert!(!run.has(cx, "끄고 되살리기"));

    // Choosing "서버 전체" and pressing Enter does NOT trigger restore.
    run.click(cx, "서버 전체");
    run.press(cx, "enter");
    assert_eq!(
        run.count(&Call::RestoreBackup(
            OAK.into(),
            Tab::Manual,
            "m1".into(),
            What::Whole
        )),
        0
    );

    // If the server starts before clicking [되살리기], state is re-checked and
    // the dialog updates to [끄고 되살리기] instead of stopping silently.
    run.backend
        .set_state(OAK, RunState::Running { since: started });
    cx.run_until_parked();
    run.click(cx, "되살리기");
    assert_eq!(
        run.count(&Call::RestoreBackup(
            OAK.into(),
            Tab::Manual,
            "m1".into(),
            What::Whole
        )),
        0
    );
    assert!(run.has(cx, "끄고 되살리기"));
    run.click(cx, "끄고 되살리기");
    assert_eq!(
        run.count(&Call::RestoreBackup(
            OAK.into(),
            Tab::Manual,
            "m1".into(),
            What::Whole
        )),
        1
    );

    // 3. A backup from a newer game version warns that the world may not open.
    run.backend.set_versions(
        ServerKind::Vanilla,
        None,
        vec![
            mcsm_core::provider::GameVersion {
                id: "26.5".into(),
                stable: true,
            },
            mcsm_core::provider::GameVersion {
                id: "26.4.1".into(),
                stable: true,
            },
        ],
        SystemTime::now(),
    );
    let mut newer = sample_overview();
    newer.manual.backups[0].game = "26.5".into();
    run.backend.set_backups(OAK, newer);
    cx.run_until_parked();
    run.click(cx, "오늘 13:20, 되살리기");
    assert!(run.shows(cx, "월드가 열리지 않을 수 있습니다."));
    run.click(cx, "취소");
}

#[gpui_kit::test]
fn a_kept_backup_cannot_be_deleted(cx: &mut TestAppContext) {
    let run = launch(cx, backend_with_backups());
    run.open_backups(cx);

    // Kept backup a2 (어제 23:48) has disabled delete button.
    assert!(run.disabled(cx, "어제 23:48, 지우기"));
    run.click(cx, "어제 23:48, 지우기");
    assert!(!run.shows(cx, "백업을 지울까요?"));
    assert_eq!(
        run.count(&Call::DeleteBackup(OAK.into(), Tab::Auto, "a2".into())),
        0
    );

    // Unkeeping enables delete.
    run.click(cx, "어제 23:48, 지킴. 저절로 지우지 않습니다");
    assert_eq!(
        run.count(&Call::KeepBackup(OAK.into(), "a2".into(), false)),
        1
    );
    assert!(!run.disabled(cx, "어제 23:48, 지우기"));

    // Deleting asks first; cancelling leaves it alone.
    run.click(cx, "오늘 18:00, 지우기");
    assert!(run.shows(cx, "오늘 18:00 백업을 지울까요?"));
    run.click(cx, "취소");
    assert_eq!(
        run.count(&Call::DeleteBackup(OAK.into(), Tab::Auto, "a1".into())),
        0
    );

    // Confirming deletes it.
    run.click(cx, "오늘 18:00, 지우기");
    run.click(cx, "지우기");
    assert_eq!(
        run.count(&Call::DeleteBackup(OAK.into(), Tab::Auto, "a1".into())),
        1
    );
}

#[gpui_kit::test]
fn an_error_says_what_to_do(cx: &mut TestAppContext) {
    // 1. Missing backup drive/folder is shown on the page with what to do.
    let backend = DemoBackend::empty_mockup().with_server(OAK, NAME);
    backend.fail_next_backup(Error::BackupPlace(BadPlace::Missing));
    let run = launch(cx, backend);
    run.open_backups(cx);

    assert!(run.shows(cx, "백업 폴더를 찾을 수 없습니다."));
    assert!(run.shows(
        cx,
        "드라이브를 연결하거나 백업 설정에서 폴더를 다시 고르세요."
    ));

    // Retrying once the folder is back loads the page.
    run.backend.set_backups(OAK, sample_overview());
    run.click(cx, "다시 확인");
    assert!(run.shows(cx, "마지막 백업 오늘 18:00"));

    // 2. Failures of backup jobs (no room, saving may be off) are told by the
    // model once and not duplicated by the page.
    run.backend.set_backup_jobs(vec![BackupJob {
        id: 21,
        server_id: OAK.into(),
        work: Work::Manual,
        stage: Stage::Copying,
        done: 0,
        total: None,
        state: JobState::Failed(Arc::new(Error::NoRoom {
            need: 3 * GIB,
            free: GIB,
        })),
    }]);
    cx.run_until_parked();
    assert!(run.shows(cx, "백업에 3.0 GB가 필요한데 남은 공간이 1.0 GB입니다."));
    assert!(run.shows(cx, "공간을 비우거나 백업 폴더를 다른 드라이브로 바꾸세요."));
    run.press(cx, "escape");

    run.backend.set_not_saving(vec![OAK.into()]);
    cx.run_until_parked();
    assert!(run.shows(cx, "서버가 월드를 저장하지 않는 상태일 수 있습니다."));
    assert!(run.shows(cx, "서버를 다시 시작하세요."));
    run.press(cx, "escape");
}

#[gpui_kit::test]
fn everything_works_with_the_keyboard(cx: &mut TestAppContext) {
    let run = launch(cx, backend_with_backups());
    run.open_backups(cx);

    // Tab to the tab list and switch tabs with Right / Left arrows.
    run.tab_to(cx, "자동 백업");
    run.press(cx, "right");
    assert!(run.shows(cx, "네더 원정 전"));
    run.press(cx, "left");
    assert!(run.shows(cx, "오늘 18:00"));

    // Toggle keep with keyboard.
    run.tab_to(cx, "오늘 18:00, 지키기");
    run.press(cx, "enter");
    assert_eq!(
        run.count(&Call::KeepBackup(OAK.into(), "a1".into(), true)),
        1
    );

    // Open restore dialog with keyboard, Escape closes without restoring.
    run.tab_to(cx, "오늘 18:00, 되살리기");
    run.press(cx, "enter");
    assert!(run.shows(cx, "오늘 18:00 백업으로 되살릴까요?"));
    run.press(cx, "escape");
    assert!(!run.shows(cx, "오늘 18:00 백업으로 되살릴까요?"));
    assert_eq!(
        run.count(&Call::RestoreBackup(
            OAK.into(),
            Tab::Auto,
            "a1".into(),
            What::World
        )),
        0
    );

    // Open again, Tab from [취소] to [되살리기], and confirm with Enter.
    run.tab_to(cx, "오늘 18:00, 되살리기");
    run.press(cx, "enter");
    assert!(run.focused(cx, "취소"));
    run.press(cx, "tab");
    assert!(run.focused(cx, "되살리기"));
    run.press(cx, "enter");
    assert_eq!(
        run.count(&Call::RestoreBackup(
            OAK.into(),
            Tab::Auto,
            "a1".into(),
            What::World
        )),
        1
    );

    // Switch to manual tab, open [지금 백업] with keyboard, cancel with Escape.
    run.tab_to(cx, "자동 백업");
    run.press(cx, "right");
    run.tab_to(cx, "지금 백업");
    run.press(cx, "enter");
    assert!(run.shows(cx, "지금 백업"));
    run.press(cx, "escape");
    assert_eq!(
        run.backend
            .calls()
            .iter()
            .filter(|c| matches!(c, Call::BackUp(..)))
            .count(),
        0
    );
}
