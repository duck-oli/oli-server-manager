//! The page of backups: automatic and manual tabs, summary card, live job
//! progress and cancellation, creating a manual backup with a note, editing a
//! note, keeping/unkeeping, exporting, deleting, restoring (with safety checks),
//! page errors, and keyboard operation.

mod common;

use std::{
    cell::Cell,
    collections::HashMap,
    path::PathBuf,
    rc::Rc,
    sync::Arc,
    time::{Duration, SystemTime},
};

use gpui_kit::{
    AnyWindowHandle, App, AppContext as _, Entity, Modifiers, MouseButton, Pixels, TestAppContext,
    VisualTestContext, Window,
    test::{TestQueryExt as _, TestWindowExt as _},
};
use mcsm_core::{
    Error,
    backup::{
        BackupInfo, BackupJob, Cause, Chosen, Listing, MayStop, Overview as BackupOverview, Stage,
        Tab, What, Work, keep::Doomed, place::BadPlace,
    },
    jobs::JobState,
    model::ServerKind,
    plans::{AUTO_BACKUP, BackupPlan, Plans, TimeOfDay, When},
    rights::Use,
    run::RunState,
    schedule::{Clock as _, Local, WindowsClock},
};
use mcsm_manager::{
    AppModel, Desktop, Notification, OpenError, Page,
    backend::{ParentFolder, ScheduleChange},
    demo::{Call, DemoBackend},
    open_main_window,
};
use mcsm_ui::tokens::{color, motion};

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
        // As one who has gone to a server: the app itself starts at home.
        model.update(cx, |model, cx| model.open(Page::Overview, cx));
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

    /// Presses the button of this name of the dialog in front, once that has
    /// been there long enough to have been seen.
    fn answer(&self, cx: &mut TestAppContext, label: &str) {
        seen(cx);
        self.answer_at_once(cx, label);
    }

    /// The same, as a press that was on its way when the dialog came.
    fn answer_at_once(&self, cx: &mut TestAppContext, label: &str) {
        self.step(cx, |window, cx| {
            let found = window
                .find_all_by_label(label)
                .into_iter()
                .find(|found| format!("{:?}", found.path()).contains("dialog-"))
                .unwrap_or_else(|| panic!("no answer is called {label}"));
            let id = found.path().last().unwrap().clone();
            window.click(id, cx);
        });
    }

    fn checked(&self, cx: &mut TestAppContext, name: &str) -> bool {
        self.step(cx, |window, _| {
            window.find_by_label(name).checked() == Some(true)
        })
    }

    fn value(&self, cx: &mut TestAppContext, name: &str) -> String {
        self.step(cx, |window, _| {
            window
                .find_by_label(name)
                .value()
                .unwrap_or_default()
                .to_string()
        })
    }

    /// Opens the menu of the backup made at `at`, as the line says it.
    fn menu(&self, cx: &mut TestAppContext, at: &str) {
        self.click(cx, &format!("{at} 메뉴"));
    }

    /// Uses the entry `entry` of the menu of the backup made at `at`.
    fn of_menu(&self, cx: &mut TestAppContext, at: &str, entry: &str) {
        self.menu(cx, at);
        self.click(cx, entry);
    }

    /// Whether the dialog in front says exactly this.
    fn in_dialog(&self, cx: &mut TestAppContext, text: &str) -> bool {
        self.step(cx, |window, _| {
            window
                .find_all_by_label(text)
                .iter()
                .any(|found| format!("{:?}", found.path()).contains("dialog-"))
        })
    }

    /// Whether something of the dialog in front has this in what it says.
    fn shows_in_dialog(&self, cx: &mut TestAppContext, part: &str) -> bool {
        let names = self.names(cx);
        names
            .iter()
            .filter(|name| name.contains(part))
            .any(|name| self.in_dialog(cx, name))
    }

    fn description(&self, cx: &mut TestAppContext, name: &str) -> String {
        let window = self.open(cx);
        VisualTestContext::from_window(window, cx).simulate_accessibility_activation();
        cx.run_until_parked();
        self.step(cx, |window, _| {
            window
                .find_by_label(name)
                .description()
                .unwrap_or_default()
                .to_string()
        })
    }

    fn open_settings(&self, cx: &mut TestAppContext) {
        self.open_backups(cx);
        self.click(cx, "백업 설정");
    }

    /// Picks `dir` in the dialog of Windows that [바꾸기] opens.
    fn choose_folder(&self, cx: &mut TestAppContext, dir: &str) {
        self.click(cx, "백업 폴더 바꾸기");
        let dir = PathBuf::from(dir);
        cx.simulate_path_prompt_response(move |options| {
            assert!(options.directories && !options.files && !options.multiple);
            Some(vec![dir])
        });
        cx.run_until_parked();
    }

    /// Every plan that was asked to be saved, with what was said about the
    /// backups there are.
    fn saved_plans(&self) -> Vec<(BackupPlan, bool)> {
        self.backend
            .calls()
            .into_iter()
            .filter_map(|call| match call {
                Call::SetBackupPlan(_, plan, take_along) => Some((plan, take_along)),
                _ => None,
            })
            .collect()
    }

    fn intervals(&self) -> Vec<Option<When>> {
        self.backend
            .calls()
            .into_iter()
            .filter_map(|call| match call {
                Call::ChangeSchedules(_, ScheduleChange::SetInterval(when)) => Some(when),
                _ => None,
            })
            .collect()
    }
}

/// Lets a dialog be there long enough to have been seen.
fn seen(cx: &mut TestAppContext) {
    cx.executor()
        .advance_clock(motion::ARM + Duration::from_millis(1));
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
    common::stay_within_a_day();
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
        stamp: format!("stamp of {id}"),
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
        stamp: format!("stamp of {id}"),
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

    // Edit note of the older one. The new one gets a time of its own: the clock can have
    // the minute of the other just now.
    let mut both = sample_overview();
    let new = local_at(0, 14, 5);
    let new = manual_info("new", new, "엔더 드래곤 전", MIB, "26.4.1");
    both.manual.backups.insert(0, new);
    run.backend.set_backups(OAK, both);
    cx.run_until_parked();
    assert!(run.has(cx, "오늘 14:05 메뉴"));
    run.of_menu(cx, "오늘 13:20", "메모");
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
            What::World,
            true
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
            What::World,
            true
        )),
        0
    );

    // Clicking the button itself restores.
    run.answer(cx, "끄고 되살리기");
    assert_eq!(
        run.count(&Call::RestoreBackup(
            OAK.into(),
            Tab::Auto,
            "a1".into(),
            What::World,
            true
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
            What::Whole,
            false
        )),
        0
    );

    // If the server starts before clicking [되살리기], a dialog with
    // [끄고 되살리기] takes its place, with the same choice.
    run.backend
        .set_state(OAK, RunState::Running { since: started });
    cx.run_until_parked();
    assert!(!run.has(cx, "되살리기"));
    assert!(run.has(cx, "끄고 되살리기"));
    run.answer(cx, "끄고 되살리기");
    assert_eq!(
        run.count(&Call::RestoreBackup(
            OAK.into(),
            Tab::Manual,
            "m1".into(),
            What::Whole,
            true
        )),
        1
    );

    // 3. A backup from a newer game version warns that the world may not open.
    run.backend.set_newer_games(&["26.5"]);
    let mut newer = sample_overview();
    newer.manual.backups[0].game = "26.5".into();
    run.backend.set_backups(OAK, newer);
    cx.run_until_parked();
    run.click(cx, "오늘 13:20, 되살리기");
    assert!(run.shows(cx, "월드가 열리지 않을 수 있습니다."));
    run.click(cx, "취소");
}

/// The lock goes with the keeping: the keyboard stays on its line.
#[gpui_kit::test]
fn the_focus_of_a_lock_that_goes_stays_on_its_line(cx: &mut TestAppContext) {
    let run = launch(cx, backend_with_backups());
    run.open_backups(cx);
    run.tab_to(cx, "어제 23:48, 지킴 해제");
    run.press(cx, "enter");
    assert!(!run.has(cx, "어제 23:48, 지킴 해제"));
    assert!(run.focused(cx, "어제 23:48, 되살리기"));
}

#[gpui_kit::test]
fn a_kept_backup_cannot_be_deleted(cx: &mut TestAppContext) {
    let run = launch(cx, backend_with_backups());
    run.open_backups(cx);

    // Kept backup a2 (어제 23:48) says so, and why it cannot be deleted.
    run.menu(cx, "어제 23:48");
    assert!(run.has(cx, "지킴 해제"));
    assert!(!run.has(cx, "지키기"));
    assert!(run.disabled(cx, "지우기"));
    assert_eq!(
        run.description(cx, "지우기"),
        "지킨 백업입니다. 지킴을 해제하면 지울 수 있습니다."
    );
    run.click(cx, "지우기");
    assert!(!run.shows(cx, "백업을 지울까요?"));
    run.press(cx, "escape");
    assert_eq!(
        run.count(&Call::DeleteBackup(OAK.into(), Tab::Auto, "a2".into())),
        0
    );

    // The lock that stands where it is on takes it off, and enables delete.
    assert_eq!(run.description(cx, "어제 23:48, 지킴 해제"), "지킨 백업");
    run.click(cx, "어제 23:48, 지킴 해제");
    assert_eq!(
        run.count(&Call::KeepBackup(OAK.into(), "a2".into(), false)),
        1
    );
    assert!(!run.has(cx, "어제 23:48, 지킴 해제"));
    run.menu(cx, "어제 23:48");
    assert!(!run.disabled(cx, "지우기"));
    run.press(cx, "escape");

    // Deleting asks first; cancelling leaves it alone.
    run.of_menu(cx, "오늘 18:00", "지우기");
    assert!(run.shows(cx, "오늘 18:00 백업을 지울까요?"));
    run.click(cx, "취소");
    assert_eq!(
        run.count(&Call::DeleteBackup(OAK.into(), Tab::Auto, "a1".into())),
        0
    );

    // Confirming deletes it.
    run.of_menu(cx, "오늘 18:00", "지우기");
    run.answer(cx, "지우기");
    assert_eq!(
        run.count(&Call::DeleteBackup(OAK.into(), Tab::Auto, "a1".into())),
        1
    );
}

#[gpui_kit::test]
fn a_backup_has_its_ways_by_name_in_the_menu_of_its_line(cx: &mut TestAppContext) {
    let run = launch(cx, backend_with_backups());
    run.open_backups(cx);

    // No buttons without words on a line, but the lock where it is on.
    for gone in ["지키기", "zip으로 내보내기", "지우기"] {
        assert!(!run.has(cx, &format!("오늘 18:00, {gone}")), "{gone}");
    }
    assert!(!run.has(cx, "오늘 18:00, 지킴 해제"));
    assert!(run.has(cx, "어제 23:48, 지킴 해제"));

    run.menu(cx, "오늘 18:00");
    for entry in ["지키기", "zip으로 내보내기", "지우기"] {
        assert!(run.has(cx, entry), "{entry}");
    }
    run.click(cx, "지키기");
    assert_eq!(
        run.count(&Call::KeepBackup(OAK.into(), "a1".into(), true)),
        1
    );

    run.click(cx, "수동 백업");
    run.menu(cx, "오늘 13:20");
    for entry in ["탐색기에서 보기", "메모", "지우기"] {
        assert!(run.has(cx, entry), "{entry}");
    }
    assert!(!run.has(cx, "zip으로 내보내기"));
    run.press(cx, "escape");

    // As in the other lists, the right button of the mouse opens the same.
    run.step(cx, |window, cx| {
        let line = window.find_by_label("네더 원정 전");
        let id = line.path().last().unwrap().clone();
        window.right_click(id, cx);
    });
    assert!(run.has(cx, "탐색기에서 보기"));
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

    // Toggle keep with keyboard: the first of the menu of its line.
    run.tab_to(cx, "오늘 18:00 메뉴");
    run.press(cx, "enter");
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
            What::World,
            false
        )),
        0
    );

    // Open again, Tab from [취소] to [되살리기], and confirm with Enter.
    run.tab_to(cx, "오늘 18:00, 되살리기");
    run.press(cx, "enter");
    assert!(run.focused(cx, "취소"));
    run.press(cx, "tab");
    assert!(run.focused(cx, "되살리기"));
    seen(cx);
    run.press(cx, "enter");
    assert_eq!(
        run.count(&Call::RestoreBackup(
            OAK.into(),
            Tab::Auto,
            "a1".into(),
            What::World,
            false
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

/// The plans of [`backend_with_backups`] with the backups in this folder.
fn plans_in(dir: &str) -> Plans {
    let mut plans = Plans::default();
    plans.set_auto_backup(Some(When::Every { minutes: 180 }));
    plans.backup.dir = Some(dir.into());
    plans
}

const ONE_DRIVE: &str = "OneDrive 안의 폴더는 월드가 손상될 수 있어 다른 폴더를 권합니다";

#[gpui_kit::test]
fn the_folder_of_the_backups_is_opened_from_its_settings(cx: &mut TestAppContext) {
    let backend = backend_with_backups();
    backend.set_plans(OAK, plans_in(r"D:\old"));
    let run = launch(cx, backend);
    run.open_settings(cx);

    run.click(cx, "백업 폴더 열기");
    assert_eq!(run.count(&Call::OpenBackupFolder(OAK.into())), 1);
    run.tab_to(cx, "백업 폴더 열기");
    run.press(cx, "enter");
    assert_eq!(run.count(&Call::OpenBackupFolder(OAK.into())), 2);

    for (error, said) in [
        (OpenError::Gone, "파일을 찾을 수 없습니다."),
        (OpenError::Link, "바로가기라서 열지 않았습니다."),
    ] {
        run.backend.fail_next_open(error);
        run.click(cx, "백업 폴더 열기");
        assert!(run.shows(cx, said), "{:?}", run.names(cx));
        run.answer(cx, "닫기");
    }
}

#[gpui_kit::test]
fn there_is_no_folder_to_open_before_there_is_one(cx: &mut TestAppContext) {
    let backend = backend_with_backups();
    let mut plans = plans_in(r"D:\old");
    plans.backup.dir = None;
    backend.set_plans(OAK, plans);
    let run = launch(cx, backend);
    run.open_settings(cx);
    assert!(run.has(cx, "백업 폴더 바꾸기"));
    assert!(!run.has(cx, "백업 폴더 열기"));
}

#[gpui_kit::test]
fn the_settings_save_each_change_at_once(cx: &mut TestAppContext) {
    let backend = backend_with_backups();
    backend.set_plans(OAK, plans_in(r"D:\minecraft-backup\참나무 마을"));
    let run = launch(cx, backend);
    run.open_settings(cx);

    assert!(run.shows(cx, "자동 백업 간격"));
    assert!(run.shows(cx, r"D:\minecraft-backup\참나무 마을"));
    assert!(run.checked(cx, "3시간, 자동 백업 간격"));
    assert!(!run.shows(cx, "예약에서 정함"));
    assert!(!run.checked(cx, "서버를 끌 때 백업"));
    assert!(run.checked(cx, "14일, 오래된 자동 백업 지우기"));
    assert_eq!(run.value(cx, "전체 용량 제한, GB"), "20");
    assert!(run.checked(cx, "전체 용량 제한 켜기"));

    // The folder is not sent along: it stays as it is, also while it is moved.
    run.click(cx, "서버를 끌 때 백업");
    let on_stop = BackupPlan {
        on_stop: true,
        ..BackupPlan::default()
    };
    assert_eq!(run.saved_plans(), [(on_stop.clone(), false)]);
    assert!(run.checked(cx, "서버를 끌 때 백업"));

    // Keeping longer deletes nothing, so nothing is asked.
    run.click(cx, "안 지움, 오래된 자동 백업 지우기");
    let kept = BackupPlan {
        keep_days: None,
        ..on_stop.clone()
    };
    assert_eq!(run.saved_plans().last(), Some(&(kept.clone(), false)));
    assert!(run.checked(cx, "안 지움, 오래된 자동 백업 지우기"));

    run.click(cx, "전체 용량 제한 켜기");
    assert_eq!(run.saved_plans().last().unwrap().0.limit_gb, None);
    assert!(!run.checked(cx, "전체 용량 제한 켜기"));

    run.click(cx, "백업 설정 닫기");
    assert!(run.shows(cx, "마지막 백업 오늘 18:00"));
    assert!(!run.shows(cx, "자동 백업 간격"));
}

#[gpui_kit::test]
fn the_settings_work_with_the_keyboard(cx: &mut TestAppContext) {
    let run = launch(cx, backend_with_backups());
    run.open_backups(cx);
    run.tab_to(cx, "백업 설정");
    run.press(cx, "enter");
    assert!(run.focused(cx, "백업 설정 닫기"));

    run.press(cx, "tab");
    assert!(run.focused(cx, "3시간, 자동 백업 간격"));
    run.press(cx, "right");
    assert_eq!(run.intervals(), [Some(When::Every { minutes: 360 })]);
    run.tab_to(cx, "서버를 끌 때 백업");
    run.press(cx, "space");
    assert_eq!(run.saved_plans().len(), 1);
    run.tab_to(cx, "14일, 오래된 자동 백업 지우기");
    run.tab_to(cx, "전체 용량 제한, GB");
    run.tab_to(cx, "전체 용량 제한 켜기");
    run.tab_to(cx, "백업 폴더 바꾸기");

    run.tab_to(cx, "백업 설정 닫기");
    run.press(cx, "enter");
    assert!(run.focused(cx, "백업 설정"));
    assert!(run.shows(cx, "마지막 백업 오늘 18:00"));
}

#[gpui_kit::test]
fn a_setting_that_cannot_be_saved_goes_back_and_is_told_once(cx: &mut TestAppContext) {
    let run = launch(cx, backend_with_backups());
    run.open_settings(cx);
    run.backend
        .fail_next_backup(Error::BackupPlace(BadPlace::NotWritable));
    run.click(cx, "서버를 끌 때 백업");

    let title = "백업 설정을 바꾸지 못했습니다";
    let told = |names: Vec<String>| names.iter().filter(|name| *name == title).count();
    assert_eq!(told(run.names(cx)), 1);
    run.press(cx, "escape");
    assert_eq!(told(run.names(cx)), 0);
    assert!(!run.checked(cx, "서버를 끌 때 백업"));
}

#[gpui_kit::test]
fn lowering_the_limit_asks_how_many_go(cx: &mut TestAppContext) {
    let backend = backend_with_backups();
    backend.set_plan_deletes(3);
    let run = launch(cx, backend);
    run.open_settings(cx);
    let question = "자동 백업 3개가 지워집니다. 바꿀까요?";

    // Fewer days: how many go is asked of the plan as it is about to be.
    run.click(cx, "7일, 오래된 자동 백업 지우기");
    assert!(run.shows(cx, question));
    let week = BackupPlan {
        keep_days: Some(7),
        ..BackupPlan::default()
    };
    assert_eq!(
        run.count(&Call::BackupPlanDeletes(OAK.into(), week.clone())),
        1
    );
    assert_eq!(run.saved_plans(), []);
    run.answer(cx, "취소");
    assert!(run.checked(cx, "14일, 오래된 자동 백업 지우기"));
    assert_eq!(run.saved_plans(), []);
    run.click(cx, "7일, 오래된 자동 백업 지우기");
    run.answer(cx, "지우고 줄이기");
    assert_eq!(run.saved_plans(), [(week.clone(), false)]);
    assert!(run.checked(cx, "7일, 오래된 자동 백업 지우기"));

    // A lower limit, typed. One that is given up goes back.
    run.type_in(cx, "전체 용량 제한, GB", "5");
    run.press(cx, "enter");
    assert!(run.shows(cx, question));
    run.answer(cx, "취소");
    assert_eq!(run.value(cx, "전체 용량 제한, GB"), "20");
    assert_eq!(run.saved_plans().len(), 1);
    run.type_in(cx, "전체 용량 제한, GB", "5");
    run.press(cx, "enter");
    // A stray Enter does not delete.
    run.press(cx, "enter");
    assert_eq!(run.saved_plans().len(), 1);
    run.type_in(cx, "전체 용량 제한, GB", "5");
    run.press(cx, "enter");
    run.answer(cx, "지우고 줄이기");
    let lower = BackupPlan {
        limit_gb: Some(5),
        ..week
    };
    assert_eq!(run.saved_plans().last(), Some(&(lower, false)));
    assert_eq!(run.value(cx, "전체 용량 제한, GB"), "5");

    // A higher one deletes nothing more.
    run.type_in(cx, "전체 용량 제한, GB", "40");
    run.press(cx, "enter");
    assert!(!run.shows(cx, question));
    assert_eq!(run.saved_plans().last().unwrap().0.limit_gb, Some(40));

    // Switching the limit off asks nothing, and on again it does.
    run.click(cx, "전체 용량 제한 켜기");
    assert_eq!(run.saved_plans().last().unwrap().0.limit_gb, None);
    run.click(cx, "전체 용량 제한 켜기");
    assert!(run.shows(cx, question));
    run.answer(cx, "지우고 줄이기");
    assert_eq!(run.saved_plans().last().unwrap().0.limit_gb, Some(40));

    // Where nothing would go, a lower limit is just saved.
    run.backend.set_plan_deletes(0);
    run.type_in(cx, "전체 용량 제한, GB", "30");
    run.press(cx, "enter");
    assert!(!run.shows(cx, "지워집니다"));
    assert_eq!(run.saved_plans().last().unwrap().0.limit_gb, Some(30));

    // What is no number of GB is not saved.
    let before = run.saved_plans().len();
    run.type_in(cx, "전체 용량 제한, GB", "0");
    run.press(cx, "enter");
    assert!(run.shows(cx, "1 이상의 숫자로 적어 주세요"));
    assert_eq!(run.saved_plans().len(), before);
}

#[gpui_kit::test]
fn what_a_lower_limit_deletes_is_seen_and_asked_again_when_it_changes(cx: &mut TestAppContext) {
    let doomed = |day: u8| {
        let local = Local {
            year: 2025,
            month: 1,
            day,
            hour: 3,
            minute: 0,
            second: 0,
            weekday: 0,
        };
        Doomed {
            server: OAK.to_string(),
            id: format!("a{day}"),
            at: WindowsClock.system(&local).expect("a time there is"),
        }
    };
    let backend = backend_with_backups();
    backend.set_plan_doomed(vec![doomed(5), doomed(6)]);
    let run = launch(cx, backend);
    run.open_settings(cx);
    run.click(cx, "7일, 오래된 자동 백업 지우기");
    assert!(run.shows(cx, "자동 백업 2개가 지워집니다. 바꿀까요?"));
    assert!(!run.has(cx, "2025년 1월 5일 03:00"));
    run.click(cx, "지울 백업 보기");
    assert!(run.in_dialog(cx, "2025년 1월 5일 03:00"));
    assert!(run.in_dialog(cx, "2025년 1월 6일 03:00"));

    run.backend
        .set_plan_doomed(vec![doomed(5), doomed(6), doomed(7)]);
    run.answer(cx, "지우고 줄이기");
    assert_eq!(run.saved_plans(), [], "not what was agreed to");
    assert!(run.shows(cx, "그사이 지울 백업이 바뀌었습니다."));
    assert!(run.shows(cx, "자동 백업 3개가 지워집니다. 바꿀까요?"));
    assert!(run.in_dialog(cx, "2025년 1월 7일 03:00"));
    run.answer(cx, "지우고 줄이기");
    assert_eq!(run.saved_plans().len(), 1);
    assert!(!run.shows(cx, "지워집니다"));
}

#[gpui_kit::test]
fn a_manual_backup_over_the_limit_asks_first(cx: &mut TestAppContext) {
    let mut over = sample_overview();
    over.limit = Some(5 * GIB);
    let backend = backend_with_backups();
    backend.set_backups(OAK, over);
    let run = launch(cx, backend);
    run.open_backups(cx);
    run.click(cx, "수동 백업");
    let warning = "용량 제한을 넘을 수 있습니다.";
    let backed_up = |run: &Run| {
        let calls = run.backend.calls();
        calls
            .iter()
            .filter(|call| matches!(call, Call::BackUp(..)))
            .count()
    };

    run.click(cx, "지금 백업");
    assert!(run.shows(cx, warning));
    assert_eq!(backed_up(&run), 0);
    run.answer(cx, "취소");
    assert_eq!(backed_up(&run), 0);
    run.click(cx, "지금 백업");
    run.answer(cx, "백업하기");
    assert_eq!(backed_up(&run), 1);

    run.backend.set_backups(OAK, sample_overview());
    cx.run_until_parked();
    run.click(cx, "지금 백업");
    assert!(!run.shows(cx, warning));
}

#[gpui_kit::test]
fn the_interval_and_the_schedule_show_the_same(cx: &mut TestAppContext) {
    let run = launch(cx, backend_with_backups());
    run.open_settings(cx);
    let option = |label: &str| format!("{label}, 자동 백업 간격");

    run.click(cx, &option("1시간"));
    assert_eq!(run.intervals(), [Some(When::Every { minutes: 60 })]);
    assert!(run.checked(cx, &option("1시간")));
    run.click(cx, "예약");
    assert!(run.shows(cx, "1시간마다"));

    // A time that is none of the choices is said to be set with the schedules.
    let daily = When::Daily {
        at: TimeOfDay { hour: 4, minute: 0 },
    };
    let mut plans = run.backend.plans_now(OAK);
    plans.set_auto_backup(Some(daily));
    run.backend.set_plans(OAK, plans);
    run.click(cx, "백업");
    assert!(run.shows(cx, "예약에서 정함"));
    for label in ["1시간", "3시간", "6시간", "안 함"] {
        assert!(!run.checked(cx, &option(label)), "{label}");
    }

    run.click(cx, &option("안 함"));
    assert_eq!(run.intervals().last(), Some(&None));
    assert!(run.checked(cx, &option("안 함")));
    assert!(!run.shows(cx, "예약에서 정함"));
    run.click(cx, "예약");
    assert!(!run.shows(cx, "매일 4:00"));
}

#[gpui_kit::test]
fn a_new_folder_asks_whether_the_backups_move(cx: &mut TestAppContext) {
    let backend = backend_with_backups();
    backend.set_plans(OAK, plans_in(r"D:\old"));
    let run = launch(cx, backend);
    run.open_settings(cx);
    let question = "이미 있는 백업도 옮길까요?";
    let to = |run: &Run| {
        let (plan, take_along) = run.saved_plans().pop().unwrap();
        (plan.dir.unwrap(), take_along)
    };

    run.choose_folder(cx, r"E:\new");
    assert!(run.shows(cx, question));
    assert_eq!(run.saved_plans(), []);
    run.answer(cx, "취소");
    assert_eq!(run.saved_plans(), []);
    run.choose_folder(cx, r"E:\new");
    run.answer(cx, "옮기기");
    assert_eq!(to(&run), (PathBuf::from(r"E:\new"), true));
    assert!(run.shows(cx, r"E:\new"));
    run.choose_folder(cx, r"E:\other");
    run.answer(cx, "그대로 두기");
    assert_eq!(to(&run), (PathBuf::from(r"E:\other"), false));

    // The folder that is in use already changes nothing.
    run.choose_folder(cx, r"E:\other");
    assert!(!run.shows(cx, question));
    assert_eq!(run.saved_plans().len(), 2);

    // Without a backup there is nothing to ask about.
    run.backend.set_backups(OAK, BackupOverview::default());
    cx.run_until_parked();
    run.choose_folder(cx, r"E:\empty");
    assert!(!run.shows(cx, question));
    assert_eq!(to(&run), (PathBuf::from(r"E:\empty"), false));
}

#[gpui_kit::test]
fn a_folder_inside_one_drive_is_told(cx: &mut TestAppContext) {
    let inside = r"C:\Users\me\OneDrive\백업";
    let backend = backend_with_backups();
    backend.set_plans(OAK, plans_in(r"D:\old"));
    backend.set_parent(
        inside,
        ParentFolder {
            writable: true,
            one_drive: true,
            own: false,
            rights: mcsm_core::rights::Need::Nothing,
        },
    );
    let run = launch(cx, backend);
    run.open_settings(cx);
    assert!(!run.shows(cx, ONE_DRIVE));

    run.choose_folder(cx, inside);
    assert!(run.shows(cx, ONE_DRIVE));
    run.answer(cx, "그대로 두기");
    // It stays said beside the folder.
    assert!(run.shows(cx, ONE_DRIVE));
}

#[gpui_kit::test]
fn links_a_manual_backup_could_not_hold_are_told(cx: &mut TestAppContext) {
    let backend = backend_with_backups();
    backend.set_links_left_out(2);
    let run = launch(cx, backend);
    run.open_backups(cx);
    run.click(cx, "수동 백업");
    run.click(cx, "지금 백업");
    run.answer(cx, "백업하기");
    assert!(run.shows(cx, "바로가기 2개는 담지 않았습니다."));
}

#[gpui_kit::test]
fn where_the_backups_are_is_told_after_a_server_is_removed(cx: &mut TestAppContext) {
    let dir = r"D:\minecraft-backup\참나무 마을";
    let title = "'참나무 마을'의 백업은 남아 있습니다";
    for (button, call) in [
        ("목록에서 빼기", Call::Forget(OAK.into())),
        ("휴지통으로 보내기", Call::Trash(OAK.into())),
    ] {
        let backend = backend_with_backups();
        backend.set_plans(OAK, plans_in(dir));
        let run = launch(cx, backend);
        run.click(cx, "설정");
        run.click(cx, "서버 실행");
        run.click(cx, button);
        assert!(!run.shows(cx, title));
        run.answer(cx, button);
        assert_eq!(run.count(&call), 1);
        assert!(run.shows(cx, title), "{button}");
        assert!(run.shows(cx, dir), "{button}");
    }

    // A server without backups has none to tell of.
    let backend = backend_with_backups();
    backend.set_backups(OAK, BackupOverview::default());
    let run = launch(cx, backend);
    run.click(cx, "설정");
    run.click(cx, "서버 실행");
    run.click(cx, "목록에서 빼기");
    run.answer(cx, "목록에서 빼기");
    assert!(!run.shows(cx, "백업은 남아 있습니다"));
}

#[gpui_kit::test]
fn automatic_backups_are_turned_on_from_the_empty_page(cx: &mut TestAppContext) {
    let backend = DemoBackend::empty_mockup().with_server(OAK, NAME);
    let run = launch(cx, backend);
    run.open_backups(cx);
    assert!(run.has(cx, "지금 백업"));

    run.click(cx, "자동 백업 켜기");
    // As a server that is made here starts.
    assert_eq!(run.intervals(), [Some(When::Every { minutes: 180 })]);
    let on = BackupPlan {
        on_stop: true,
        ..BackupPlan::default()
    };
    assert_eq!(run.saved_plans(), [(on, false)]);
    assert!(!run.has(cx, "자동 백업 켜기"));
    assert!(run.has(cx, "지금 백업"));

    // The settings are there also before the first backup.
    run.click(cx, "백업 설정");
    assert!(run.checked(cx, "서버를 끌 때 백업"));
}

#[gpui_kit::test]
fn a_manual_backup_is_shown_in_explorer(cx: &mut TestAppContext) {
    let run = launch(cx, backend_with_backups());
    run.open_backups(cx);
    run.menu(cx, "오늘 18:00");
    assert!(!run.has(cx, "탐색기에서 보기"));
    run.press(cx, "escape");
    run.click(cx, "수동 백업");
    run.of_menu(cx, "오늘 13:20", "탐색기에서 보기");
    assert_eq!(run.count(&Call::ShowBackup(OAK.into(), "m1".into())), 1);

    run.backend.fail_next_open(OpenError::Gone);
    run.of_menu(cx, "오늘 13:20", "탐색기에서 보기");
    assert!(run.shows(cx, "파일을 찾을 수 없습니다."));
}

#[gpui_kit::test]
fn whether_a_backup_is_newer_is_asked_of_the_core(cx: &mut TestAppContext) {
    let mut overview = sample_overview();
    overview.manual.backups[0].game = "99.1".into();
    let backend = backend_with_backups();
    backend.set_backups(OAK, overview);
    backend.set_newer_games(&["99.1"]);
    let run = launch(cx, backend);
    run.open_backups(cx);
    run.click(cx, "수동 백업");
    let warning = "월드가 열리지 않을 수 있습니다.";

    run.click(cx, "오늘 13:20, 되살리기");
    assert!(run.shows(cx, warning));
    let now = "26.4.1".to_string();
    assert_eq!(run.count(&Call::NewerGame("99.1".into(), now)), 1);
    run.answer(cx, "취소");

    let other = run.names(cx);
    let other = other.iter().find(|name| name.ends_with("20:00, 되살리기"));
    run.click(cx, other.expect("the second manual backup"));
    assert!(run.shows(cx, "백업으로 되살릴까요?"));
    assert!(!run.shows(cx, warning));
}

#[gpui_kit::test]
fn backups_that_cannot_be_read_are_told_in_the_summary(cx: &mut TestAppContext) {
    let run = launch(cx, backend_with_backups());
    run.open_backups(cx);
    assert!(!run.shows(cx, "읽을 수 없는 백업"));

    let mut unreadable = sample_overview();
    unreadable.auto.unreadable = 1;
    unreadable.manual.unreadable = 1;
    run.backend.set_backups(OAK, unreadable);
    cx.run_until_parked();
    assert!(run.shows(cx, "읽을 수 없는 백업 2개"));
    run.click(cx, "수동 백업");
    assert!(run.shows(cx, "읽을 수 없는 백업 2개"));

    // Also where none can be read: the page is not the empty one.
    let mut none = BackupOverview::default();
    none.manual.unreadable = 1;
    run.backend.set_backups(OAK, none);
    cx.run_until_parked();
    assert!(run.shows(cx, "읽을 수 없는 백업 1개"));
}

/// The bar is there while the scrolled part is longer than what the bar lies
/// over, which stops short of the list's place by the padding around it.
#[gpui_kit::test]
fn no_scroll_bar_is_seen_where_nothing_scrolls(cx: &mut TestAppContext) {
    let run = launch(cx, backend_with_backups());
    run.open_backups(cx);
    let (place, list) = run.step(cx, |window, _| {
        (
            window.find("backup-list-place").bounds().size.height,
            window.find("backup-list").bounds().size.height,
        )
    });
    let around = gpui_kit::px(2. * 8.);
    assert!(list <= place - around, "{list:?} in {place:?}");
}

// The looks of 1.0

#[gpui_kit::test]
fn a_backup_is_made_now_from_either_tab(cx: &mut TestAppContext) {
    let run = launch(cx, backend_with_backups());
    run.open_backups(cx);
    let beside = |run: &Run, cx: &mut TestAppContext| {
        run.step(cx, |window, _| {
            let now = window.find_by_label("지금 백업").bounds();
            let settings = window.find_by_label("백업 설정").bounds();
            assert_eq!(now.top(), settings.top());
            assert!(now.right() < settings.left(), "{now:?} {settings:?}");
            now
        })
    };
    let on_auto = beside(&run, cx);
    run.click(cx, "지금 백업");
    assert!(run.has(cx, "메모 입력"));
    run.press(cx, "escape");
    run.click(cx, "수동 백업");
    assert_eq!(beside(&run, cx), on_auto, "it stays where it is");

    // While something is done with the backups it waits, and says for what.
    run.backend.set_backup_jobs(vec![BackupJob {
        id: 51,
        server_id: OAK.into(),
        work: Work::Export,
        stage: Stage::Copying,
        done: 0,
        total: None,
        state: JobState::Active,
    }]);
    cx.run_until_parked();
    assert!(run.disabled(cx, "지금 백업"));
    assert_eq!(run.description(cx, "지금 백업"), "백업 내보내기 중입니다");
}

/// The card of the list ends after its last line.
#[gpui_kit::test]
fn the_list_of_backups_is_as_high_as_its_lines(cx: &mut TestAppContext) {
    let run = launch(cx, backend_with_backups());
    run.open_backups(cx);
    let high = |run: &Run, cx: &mut TestAppContext| {
        run.step(cx, |window, _| {
            window.find("backup-list-place").bounds().size.height
        })
    };
    assert_eq!(high(&run, cx), gpui_kit::px(3. * 56. + 2. * 8.));
    run.click(cx, "수동 백업");
    assert_eq!(high(&run, cx), gpui_kit::px(2. * 56. + 2. * 8.));

    // With more than there is room for, it takes the room and scrolls.
    let mut many = sample_overview();
    many.manual.backups = (0..30)
        .map(|n| manual_info(&format!("m{n}"), local_at(-n, 12, 0), "", MIB, "26.4.1"))
        .collect();
    run.backend.set_backups(OAK, many);
    cx.run_until_parked();
    let room = high(&run, cx);
    assert!(room < gpui_kit::px(30. * 56.), "{room:?}");
    assert!(room > gpui_kit::px(5. * 56.), "{room:?}");
}

/// Two backups of one minute are told apart, in the line and in the window
/// that asks about one, which says the note the line says.
#[gpui_kit::test]
fn a_question_names_the_backup_as_its_line_does(cx: &mut TestAppContext) {
    let mut overview = sample_overview();
    let minute = local_at(0, 13, 20);
    overview.manual.backups[0].at = minute + Duration::from_secs(4);
    overview.manual.backups.push(manual_info(
        "m3",
        minute + Duration::from_secs(40),
        "네더 원정 뒤",
        MIB,
        "26.4.1",
    ));
    let backend = backend_with_backups();
    backend.set_backups(OAK, overview);
    let run = launch(cx, backend);
    run.open_backups(cx);
    run.click(cx, "수동 백업");
    assert!(run.shows(cx, "오늘 13:20:04"));
    assert!(run.shows(cx, "오늘 13:20:40"));

    run.click(cx, "오늘 13:20:04, 되살리기");
    assert!(run.shows(cx, "오늘 13:20:04 백업으로 되살릴까요?"));
    assert!(run.in_dialog(cx, "네더 원정 전"));
    assert!(!run.in_dialog(cx, "네더 원정 뒤"));
    run.answer(cx, "취소");

    run.of_menu(cx, "오늘 13:20:40", "지우기");
    assert!(run.shows(cx, "오늘 13:20:40 백업을 지울까요?"));
    assert!(run.in_dialog(cx, "네더 원정 뒤"));
    run.answer(cx, "취소");

    // One alone in its minute is written to the minute, and an automatic one
    // says what it was made for.
    run.click(cx, "자동 백업");
    run.click(cx, "오늘 18:00, 되살리기");
    assert!(run.shows(cx, "오늘 18:00 백업으로 되살릴까요?"));
    assert!(run.in_dialog(cx, "3시간마다"));
}

#[gpui_kit::test]
fn what_a_backup_does_not_hold_is_told_before_all_is_put_back(cx: &mut TestAppContext) {
    const SAID: &str = "이 백업에 빠진 파일 2개는 되살리지 않습니다.";
    let mut overview = sample_overview();
    overview.manual.backups[0].left_out = 2;
    let backend = backend_with_backups();
    backend.set_backups(OAK, overview);
    let run = launch(cx, backend);
    run.open_backups(cx);
    run.click(cx, "수동 백업");

    run.click(cx, "오늘 13:20, 되살리기");
    // The note alone, without the count that stands behind it in the line.
    assert!(run.in_dialog(cx, "네더 원정 전"));
    assert!(
        !run.shows_in_dialog(cx, "파일 2개"),
        "the worlds are asked for"
    );
    run.click(cx, "서버 전체");
    assert!(run.in_dialog(cx, SAID));
    run.click(cx, "월드만");
    assert!(!run.in_dialog(cx, SAID));
    run.answer(cx, "취소");

    let second = run.names(cx);
    let second = second.iter().find(|name| name.ends_with("20:00, 되살리기"));
    run.click(cx, second.expect("the second manual backup"));
    run.click(cx, "서버 전체");
    assert!(
        !run.shows_in_dialog(cx, "빠진 파일"),
        "nothing is left out of it"
    );
}

/// How far it is from the line that says `top` to the buttons of its question.
fn height_of_question(run: &Run, cx: &mut TestAppContext, top: &str) -> Pixels {
    run.step(cx, |window, _| {
        window.find_by_label("취소").bounds().bottom() - window.find_by_label(top).bounds().top()
    })
}

/// Lets `ms` of the movements go by.
fn wait(cx: &mut TestAppContext, ms: u64) {
    cx.executor().advance_clock(Duration::from_millis(ms));
    cx.run_until_parked();
}

/// With motion on, what `choose` adds to a question opens and does not jump.
fn opens_gradually(run: &Run, cx: &mut TestAppContext, top: &str, choose: &str, back: &str) {
    let closed = height_of_question(run, cx, top);
    run.click(cx, choose);
    let open = height_of_question(run, cx, top);
    assert!(open > closed, "{choose}: {open:?}");
    run.click(cx, back);

    cx.update(|cx| cx.set_reduce_motion(false));
    wait(cx, 300);
    run.click(cx, choose);
    wait(cx, 40);
    let between = height_of_question(run, cx, top);
    assert!(
        between > closed && between < open,
        "{choose}: {closed:?} {between:?} {open:?}"
    );
    wait(cx, 300);
    assert_eq!(height_of_question(run, cx, top), open, "{choose}");
}

#[gpui_kit::test]
fn what_is_left_out_opens_in_its_question(cx: &mut TestAppContext) {
    let mut overview = sample_overview();
    overview.manual.backups[0].left_out = 2;
    let backend = backend_with_backups();
    backend.set_backups(OAK, overview);
    let run = launch(cx, backend);
    run.open_backups(cx);
    run.click(cx, "수동 백업");
    run.click(cx, "오늘 13:20, 되살리기");
    let top = "지금 상태는 먼저 백업합니다.";
    opens_gradually(&run, cx, top, "서버 전체", "월드만");
}

#[gpui_kit::test]
fn what_goes_opens_in_its_question(cx: &mut TestAppContext) {
    let backend = backend_with_backups();
    backend.set_plan_deletes(3);
    let run = launch(cx, backend);
    run.open_settings(cx);
    run.click(cx, "7일, 오래된 자동 백업 지우기");
    let top = "자동 백업 3개가 지워집니다. 바꿀까요?";
    opens_gradually(&run, cx, top, "지울 백업 보기", "지울 백업 보기");
}

fn restores(run: &Run) -> Vec<(String, bool)> {
    let calls = run.backend.calls().into_iter();
    calls
        .filter_map(|call| match call {
            Call::RestoreBackup(_, _, backup, _, may_stop) => Some((backup, may_stop)),
            _ => None,
        })
        .collect()
}

/// The server can be on before the screen has heard of it: the backend says
/// so, and then stopping it is asked about.
#[gpui_kit::test]
fn a_server_that_is_on_by_then_is_asked_about_again(cx: &mut TestAppContext) {
    let run = launch(cx, backend_with_backups());
    run.open_backups(cx);
    run.click(cx, "오늘 18:00, 되살리기");
    run.backend
        .fail_next_backup(Error::AlreadyRunning(OAK.into()));
    run.answer(cx, "되살리기");
    assert_eq!(restores(&run), [("a1".to_string(), false)]);
    assert!(run.shows(cx, "오늘 18:00 백업으로 되살릴까요?"));
    // Nobody has told yet that it is on: the button says what its yes does.
    assert!(!run.has(cx, "끄고 되살리기"));
    let since = SystemTime::now();
    run.backend.set_state(OAK, RunState::Running { since });
    cx.run_until_parked();
    run.answer(cx, "끄고 되살리기");
    assert_eq!(restores(&run).last(), Some(&("a1".to_string(), true)));
    assert!(!run.shows(cx, "백업으로 되살릴까요?"));

    // Where the core says it as a job that failed, it is not told beside that.
    run.backend.set_backup_jobs(vec![BackupJob {
        id: 31,
        server_id: OAK.into(),
        work: Work::Restore,
        stage: Stage::Waiting,
        done: 0,
        total: None,
        state: JobState::Failed(Arc::new(Error::AlreadyRunning(OAK.into()))),
    }]);
    cx.run_until_parked();
    assert!(!run.shows(cx, "되살리지 못했습니다"));
}

#[gpui_kit::test]
fn a_restore_stops_only_the_run_that_was_shown(cx: &mut TestAppContext) {
    let running = || RunState::Running {
        since: SystemTime::now(),
    };
    let backend = backend_with_backups();
    backend.set_state(OAK, running());
    let run = launch(cx, backend);
    run.open_backups(cx);
    let starts_again = |cx: &mut TestAppContext| {
        run.backend.set_state(OAK, RunState::Stopped);
        cx.run_until_parked();
        run.backend.set_state(OAK, running());
        cx.run_until_parked();
    };
    let question = "오늘 18:00 백업으로 되살릴까요?";

    // It is started again while the question is there: another takes its
    // place, which a press on the one before does not answer.
    run.click(cx, "오늘 18:00, 되살리기");
    seen(cx);
    starts_again(cx);
    assert!(run.shows(cx, question));
    run.answer_at_once(cx, "끄고 되살리기");
    assert!(restores(&run).is_empty());

    // And before its turn comes.
    run.backend.hold_backup_answers();
    run.answer(cx, "끄고 되살리기");
    assert!(!run.shows(cx, question));
    starts_again(cx);
    run.backend.release_backup_answers();
    cx.run_until_parked();
    assert!(run.shows(cx, question), "{:?}", run.names(cx));
    assert_eq!(restores(&run).len(), 1);
    run.answer(cx, "끄고 되살리기");
    assert!(!run.shows(cx, question));
    let leaves = run.backend.leaves_to_stop();
    assert!(
        matches!(leaves[..], [MayStop::Run(first), MayStop::Run(then)] if then == first + 1),
        "{leaves:?}"
    );
}

#[gpui_kit::test]
fn a_refused_restore_is_asked_about_as_the_server_is_by_then(cx: &mut TestAppContext) {
    let since = SystemTime::now();
    let question = "오늘 18:00 백업으로 되살릴까요?";
    let refused = |cx: &mut TestAppContext| {
        let backend = backend_with_backups();
        backend.set_state(OAK, RunState::Running { since });
        let run = launch(cx, backend);
        run.open_backups(cx);
        run.click(cx, "오늘 18:00, 되살리기");
        run.backend.hold_backup_answers();
        run.backend.fail_next_backup(Error::RunSince(OAK.into()));
        run.answer(cx, "끄고 되살리기");
        run
    };
    // The other run is over as well.
    let run = refused(cx);
    run.backend.set_state(OAK, RunState::Stopped);
    run.backend.release_backup_answers();
    cx.run_until_parked();
    assert!(run.shows(cx, question), "{:?}", run.names(cx));
    assert!(!run.has(cx, "끄고 되살리기"));
    run.answer(cx, "되살리기");
    assert_eq!(run.backend.leaves_to_stop().last(), Some(&MayStop::No));

    // The settings of the backups are in front, or the other list.
    let other: [fn(&Run, &mut TestAppContext); 2] = [
        |run, cx| run.click(cx, "백업 설정"),
        |run, cx| run.click(cx, "수동 백업"),
    ];
    for goes_to in other {
        let run = refused(cx);
        goes_to(&run, cx);
        run.backend.release_backup_answers();
        cx.run_until_parked();
        assert!(!run.shows(cx, question), "{:?}", run.names(cx));
        assert_eq!(common::told(&run.model, cx).len(), 1);
    }

    // The window is gone: it is told, once.
    let run = refused(cx);
    common::to_the_tray(&run.model, cx);
    run.backend.release_backup_answers();
    cx.run_until_parked();
    assert_eq!(common::told(&run.model, cx).len(), 1);

    // It goes right after it was decided there to ask in it.
    common::gone_at_each_turn(cx, question, |cx| {
        let run = refused(cx);
        run.backend.release_backup_answers();
        run.model
    });

    // Another question is in the way: it is told.
    let run = refused(cx);
    run.step(cx, |window, cx| mcsm_ui::dialog("다른 것").open(window, cx));
    run.backend.release_backup_answers();
    cx.run_until_parked();
    assert!(!run.shows(cx, question));
    assert!(run.shows(cx, REFUSED), "{:?}", run.names(cx));
}

#[gpui_kit::test]
fn the_bar_of_the_space_is_that_of_its_server(cx: &mut TestAppContext) {
    let backend = backend_with_backups().with_server("lab", "모드 실험실");
    backend.set_backups("lab", sample_overview());
    let run = launch(cx, backend);
    run.open_backups(cx);
    let bars = |cx: &mut TestAppContext| {
        [OAK, "lab"].map(|server| {
            let id = format!("backup-usage-bar-{server}");
            run.step(cx, |window, _| window.try_find(id).is_some())
        })
    };
    assert_eq!(bars(cx), [true, false]);

    // Another bar, so that it does not fill from what the one before held.
    cx.update(|cx| run.model.update(cx, |model, cx| model.select("lab", cx)));
    cx.run_until_parked();
    assert_eq!(bars(cx), [false, true]);
}

#[gpui_kit::test]
fn a_question_closes_with_its_server_or_its_backup(cx: &mut TestAppContext) {
    let backend = backend_with_backups().with_server("lab", "모드 실험실");
    backend.set_backups("lab", sample_overview());
    let run = launch(cx, backend);
    run.open_backups(cx);
    let without_the_first = || {
        let mut overview = sample_overview();
        overview.auto.backups.remove(0);
        overview.manual.backups.remove(0);
        overview
    };
    let select = |cx: &mut TestAppContext, id: &str| {
        cx.update(|cx| run.model.update(cx, |model, cx| model.select(id, cx)));
        cx.run_until_parked();
    };

    let restore: fn(&Run, &mut TestAppContext) = |run, cx| run.click(cx, "오늘 18:00, 되살리기");
    let delete: fn(&Run, &mut TestAppContext) = |run, cx| run.of_menu(cx, "오늘 18:00", "지우기");
    for (ask, question) in [
        (restore, "오늘 18:00 백업으로 되살릴까요?"),
        (delete, "오늘 18:00 백업을 지울까요?"),
    ] {
        // Another server is in front.
        ask(&run, cx);
        assert!(run.shows(cx, question));
        select(cx, "lab");
        assert!(!run.shows(cx, question), "{question}");
        select(cx, OAK);
        assert!(!run.shows(cx, question), "{question}");

        // The backup is gone.
        ask(&run, cx);
        assert!(run.shows(cx, question));
        run.backend.set_backups(OAK, without_the_first());
        cx.run_until_parked();
        assert!(!run.shows(cx, question), "{question}");
        run.backend.set_backups(OAK, sample_overview());
        cx.run_until_parked();
    }

    // The note of one, and a question about no one backup.
    run.click(cx, "수동 백업");
    run.of_menu(cx, "오늘 13:20", "메모");
    run.backend.set_backups(OAK, without_the_first());
    cx.run_until_parked();
    assert!(!run.has(cx, "메모 입력"));
    run.backend.set_backups(OAK, sample_overview());
    cx.run_until_parked();
    run.click(cx, "지금 백업");
    assert!(run.has(cx, "메모 입력"));
    select(cx, "lab");
    assert!(!run.has(cx, "메모 입력"));
    let calls = run.backend.calls();
    assert!(restores(&run).is_empty(), "{calls:?}");
    assert!(
        !calls
            .iter()
            .any(|call| matches!(call, Call::DeleteBackup(..)))
    );
}

/// A backup that comes in above does not take over the focus, or a press that
/// is under way, of the one that was there.
#[gpui_kit::test]
fn the_controls_of_a_row_stay_with_its_backup(cx: &mut TestAppContext) {
    let run = launch(cx, backend_with_backups());
    run.open_backups(cx);
    let mut newer = sample_overview();
    newer.auto.backups.insert(
        0,
        auto_info("a0", local_at(0, 19, 0), Cause::OnStop, MIB, false),
    );

    run.tab_to(cx, "오늘 18:00 메뉴");
    run.backend.set_backups(OAK, newer.clone());
    cx.run_until_parked();
    assert!(run.focused(cx, "오늘 18:00 메뉴"));

    run.backend.set_backups(OAK, sample_overview());
    cx.run_until_parked();
    let at = run.step(cx, |window, _| {
        window
            .find_by_label("오늘 18:00, 되살리기")
            .bounds()
            .center()
    });
    let window = run.open(cx);
    let mut visual = VisualTestContext::from_window(window, cx);
    visual.simulate_mouse_down(at, MouseButton::Left, Modifiers::none());
    run.backend.set_backups(OAK, newer);
    cx.run_until_parked();
    run.step(cx, |_, _| ());
    visual.simulate_mouse_up(at, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    assert!(!run.shows(cx, "오늘 19:00 백업으로 되살릴까요?"));
}

#[gpui_kit::test]
fn a_press_on_its_way_does_not_restore_or_delete(cx: &mut TestAppContext) {
    let run = launch(cx, backend_with_backups());
    run.open_backups(cx);
    let started = SystemTime::now() - Duration::from_secs(3600);

    run.of_menu(cx, "오늘 18:00", "지우기");
    run.answer_at_once(cx, "지우기");
    assert!(run.shows(cx, "오늘 18:00 백업을 지울까요?"));
    run.press(cx, "escape");

    // The question that comes in the place of another: a press meant for that
    // one is not its answer.
    run.click(cx, "오늘 18:00, 되살리기");
    run.backend
        .set_state(OAK, RunState::Running { since: started });
    cx.run_until_parked();
    assert!(run.has(cx, "끄고 되살리기"));
    run.answer_at_once(cx, "끄고 되살리기");
    assert!(restores(&run).is_empty());
    run.answer(cx, "끄고 되살리기");
    assert_eq!(restores(&run), [("a1".to_string(), true)]);
}

/// From the first file that is moved on, a restore goes to its end or back.
#[gpui_kit::test]
fn a_restore_offers_to_be_given_up_until_it_moves_files(cx: &mut TestAppContext) {
    let run = launch(cx, backend_with_backups());
    run.open_backups(cx);
    for (stage, can) in [
        (Stage::Stopping, true),
        (Stage::Copying, true),
        (Stage::Swapping, false),
        (Stage::Tidying, false),
    ] {
        run.backend.set_backup_jobs(vec![BackupJob {
            id: 42,
            server_id: OAK.into(),
            work: Work::Restore,
            stage,
            done: 0,
            total: None,
            state: JobState::Active,
        }]);
        cx.run_until_parked();
        assert_eq!(run.has(cx, "취소"), can, "{stage:?}");
    }
}

#[gpui_kit::test]
fn what_goes_on_is_shown_also_without_the_list(cx: &mut TestAppContext) {
    let saving = BackupJob {
        id: 41,
        server_id: OAK.into(),
        work: Work::Auto,
        stage: Stage::Saving,
        done: 0,
        total: None,
        state: JobState::Active,
    };
    let shown = |run: &Run, cx: &mut TestAppContext| {
        assert!(run.shows(cx, "서버가 월드를 저장하는 중"));
        assert!(run.has(cx, "취소"));
        // A bar that says no part of the whole.
        let part = run.step(cx, |window, _| {
            window.find_by_label("자동 백업 진행").numeric_value()
        });
        assert_eq!(part, None);
    };

    // The list is being read.
    let backend = backend_with_backups();
    backend.hold_backup_listing();
    backend.set_backup_jobs(vec![saving.clone()]);
    let run = launch(cx, backend);
    run.open_backups(cx);
    shown(&run, cx);
    run.backend.release_backup_listing();
    cx.run_until_parked();
    assert!(run.shows(cx, "3시간마다"));

    // It cannot be read.
    let backend = backend_with_backups();
    backend.fail_next_backup(Error::BackupPlace(BadPlace::Missing));
    backend.set_backup_jobs(vec![saving]);
    let run = launch(cx, backend);
    run.open_backups(cx);
    assert!(run.shows(cx, "백업 폴더를 찾을 수 없습니다."));
    shown(&run, cx);
    run.click(cx, "취소");
    assert_eq!(run.count(&Call::CancelBackup(41)), 1);
}

const REFUSED: &str = "'참나무 마을'을 되살리지 못했습니다";

fn without_a1() -> BackupOverview {
    let mut overview = sample_overview();
    overview.auto.backups.remove(0);
    overview
}

/// The user agreed to stop the server, and it is on all the same: one that
/// nothing can be typed to, say.
#[gpui_kit::test]
fn a_restore_that_may_stop_the_server_and_is_refused_is_told(cx: &mut TestAppContext) {
    let backend = backend_with_backups();
    let since = SystemTime::now();
    backend.set_state(OAK, RunState::Running { since });
    let run = launch(cx, backend);
    run.open_backups(cx);
    run.click(cx, "오늘 18:00, 되살리기");
    run.backend
        .fail_next_backup(Error::AlreadyRunning(OAK.into()));
    run.answer(cx, "끄고 되살리기");
    assert_eq!(restores(&run), [("a1".to_string(), true)]);
    assert!(run.shows(cx, REFUSED), "{:?}", run.names(cx));
    assert!(!run.shows(cx, "백업으로 되살릴까요?"));
}

/// Without the server being allowed to stop, the page of its backups asks
/// again. Where that cannot be, the restore fails as any other does.
#[gpui_kit::test]
fn a_refused_restore_that_cannot_be_asked_anew_is_told(cx: &mut TestAppContext) {
    let run = launch(cx, backend_with_backups());
    run.open_backups(cx);
    let refused = |run: &Run, cx: &mut TestAppContext| {
        run.click(cx, "오늘 18:00, 되살리기");
        run.backend.hold_backup_answers();
        run.backend
            .fail_next_backup(Error::AlreadyRunning(OAK.into()));
        run.answer(cx, "되살리기");
    };

    // Another page is in front.
    refused(&run, cx);
    run.click(cx, "현황");
    run.backend.release_backup_answers();
    cx.run_until_parked();
    assert!(
        !run.shows(cx, "백업으로 되살릴까요?"),
        "{:?}",
        run.names(cx)
    );
    assert!(run.shows(cx, REFUSED), "{:?}", run.names(cx));
    run.answer(cx, "닫기");

    // The backup is gone.
    run.open_backups(cx);
    refused(&run, cx);
    run.backend.set_backups(OAK, without_a1());
    cx.run_until_parked();
    run.backend.release_backup_answers();
    cx.run_until_parked();
    assert!(
        !run.shows(cx, "백업으로 되살릴까요?"),
        "{:?}",
        run.names(cx)
    );
    assert!(run.shows(cx, REFUSED), "{:?}", run.names(cx));
}

/// The server started while the question was open, and another one is in front
/// by the time it is asked anew.
#[gpui_kit::test]
fn a_restore_is_not_asked_about_for_another_server(cx: &mut TestAppContext) {
    let backend = backend_with_backups().with_server("lab", "모드 실험실");
    backend.set_backups("lab", sample_overview());
    let run = launch(cx, backend);
    run.open_backups(cx);
    run.click(cx, "오늘 18:00, 되살리기");
    let since = SystemTime::now();
    run.backend.set_state(OAK, RunState::Running { since });
    cx.run_until_parked();

    seen(cx);
    let model = run.model.clone();
    run.step(cx, |window, cx| {
        model.update(cx, |model, cx| model.select("lab", cx));
        let found = window
            .find_all_by_label("끄고 되살리기")
            .into_iter()
            .find(|found| format!("{:?}", found.path()).contains("dialog-"))
            .expect("the question is open");
        window.click(found.path().last().unwrap().clone(), cx);
    });
    cx.run_until_parked();
    assert!(
        !run.shows(cx, "백업으로 되살릴까요?"),
        "{:?}",
        run.names(cx)
    );
    assert!(restores(&run).is_empty());
}

#[gpui_kit::test]
fn switching_the_limit_on_takes_what_is_in_the_field(cx: &mut TestAppContext) {
    let backend = backend_with_backups();
    let mut plans = plans_in(r"D:\old");
    plans.backup.limit_gb = None;
    backend.set_plans(OAK, plans);
    let run = launch(cx, backend);
    run.open_settings(cx);

    // Typed, and switched on without Enter.
    run.type_in(cx, "전체 용량 제한, GB", "50");
    run.click(cx, "전체 용량 제한 켜기");
    assert_eq!(run.saved_plans().last().unwrap().0.limit_gb, Some(50));
    assert_eq!(run.value(cx, "전체 용량 제한, GB"), "50");

    // What is no limit is refused, not replaced by an older number.
    run.click(cx, "전체 용량 제한 켜기");
    let saved = run.saved_plans().len();
    run.type_in(cx, "전체 용량 제한, GB", "0");
    run.click(cx, "전체 용량 제한 켜기");
    assert_eq!(run.saved_plans().len(), saved);
    assert!(run.shows(cx, "1 이상의 숫자로 적어 주세요"));
    assert!(!run.checked(cx, "전체 용량 제한 켜기"));
}

#[gpui_kit::test]
fn a_limit_that_was_not_saved_is_not_left_in_the_field(cx: &mut TestAppContext) {
    let backend = backend_with_backups();
    backend.set_plans(OAK, plans_in(r"D:\old"));
    backend.set_plan_deletes(3);
    let run = launch(cx, backend);
    run.open_settings(cx);

    // Another question overtakes the count of what would go.
    run.backend.hold_backup_answers();
    run.type_in(cx, "전체 용량 제한, GB", "5");
    run.press(cx, "enter");
    run.choose_folder(cx, r"D:\old");
    run.backend.release_backup_answers();
    cx.run_until_parked();
    assert_eq!(run.value(cx, "전체 용량 제한, GB"), "20");
    assert!(run.saved_plans().is_empty());

    // Opening the settings sets the field and its fault anew.
    run.type_in(cx, "전체 용량 제한, GB", "0");
    run.press(cx, "enter");
    assert!(run.shows(cx, "1 이상의 숫자로 적어 주세요"));
    run.click(cx, "백업 설정 닫기");
    run.click(cx, "백업 설정");
    assert_eq!(run.value(cx, "전체 용량 제한, GB"), "20");
    assert!(!run.shows(cx, "1 이상의 숫자로 적어 주세요"));
}

#[gpui_kit::test]
fn leaving_the_field_after_the_server_changed_does_nothing(cx: &mut TestAppContext) {
    let backend = backend_with_backups().with_server("lab", "모드 실험실");
    backend.set_backups("lab", sample_overview());
    let mut off = plans_in(r"D:\lab");
    off.backup.limit_gb = None;
    backend.set_plans("lab", off);
    let run = launch(cx, backend);
    run.open_settings(cx);
    run.type_in(cx, "전체 용량 제한, GB", "50");

    // The plans of the other server are not read yet when the field is left.
    run.backend.fail_next_plans(Error::Cancelled);
    cx.update(|cx| run.model.update(cx, |model, cx| model.select("lab", cx)));
    cx.run_until_parked();
    run.click(cx, "백업 설정");
    cx.update(|cx| {
        run.model
            .update(cx, |model, cx| model.load_schedules("lab", cx))
    });
    cx.run_until_parked();
    assert_eq!(run.value(cx, "전체 용량 제한, GB"), "20");
    assert!(run.saved_plans().is_empty());
}

/// A schedule is being saved meanwhile, and the plans are not read until that
/// is over.
#[gpui_kit::test]
fn a_plan_that_cannot_be_saved_goes_back_while_a_schedule_is_saved(cx: &mut TestAppContext) {
    let run = launch(cx, backend_with_backups());
    run.open_settings(cx);
    run.backend.hold_schedule_saves();
    run.click(cx, "1시간, 자동 백업 간격");
    run.backend
        .fail_next_backup(Error::BackupPlace(BadPlace::NotWritable));
    run.click(cx, "서버를 끌 때 백업");
    run.press(cx, "escape");
    assert!(!run.checked(cx, "서버를 끌 때 백업"));
    assert!(run.checked(cx, "1시간, 자동 백업 간격"));
    run.backend.release_next_schedule_save();
    cx.run_until_parked();
    assert!(!run.checked(cx, "서버를 끌 때 백업"));
}

#[gpui_kit::test]
fn the_plans_of_a_server_are_written_one_after_the_other(cx: &mut TestAppContext) {
    let run = launch(cx, backend_with_backups());
    run.open_settings(cx);
    let days = "안 지움, 오래된 자동 백업 지우기";

    run.backend.hold_backup_answers();
    run.click(cx, "서버를 끌 때 백업");
    run.click(cx, days);
    assert_eq!(run.saved_plans().len(), 1);
    assert!(run.checked(cx, "서버를 끌 때 백업"));
    assert!(run.checked(cx, days));
    run.backend.release_backup_answers();
    cx.run_until_parked();
    let last = run.saved_plans().pop().unwrap().0;
    assert_eq!(run.saved_plans().len(), 2);
    assert_eq!((last.on_stop, last.keep_days), (true, None));

    // One that was made on top of one that failed is not written.
    run.backend.hold_backup_answers();
    run.backend
        .fail_next_backup(Error::BackupPlace(BadPlace::NotWritable));
    run.click(cx, "서버를 끌 때 백업");
    run.click(cx, "전체 용량 제한 켜기");
    run.backend.release_backup_answers();
    cx.run_until_parked();
    assert_eq!(run.saved_plans().len(), 3);
    run.press(cx, "escape");
    assert!(run.checked(cx, "서버를 끌 때 백업"));
    assert!(run.checked(cx, "전체 용량 제한 켜기"));
}

#[gpui_kit::test]
fn settings_that_could_not_be_read_are_asked_for_again(cx: &mut TestAppContext) {
    let backend = backend_with_backups();
    backend.fail_next_plans(Error::Cancelled);
    let run = launch(cx, backend);
    // The page reads them once more when it is opened.
    run.backend.fail_next_plans(Error::Cancelled);
    run.open_settings(cx);
    assert!(!run.shows(cx, "서버를 끌 때 백업"), "{:?}", run.names(cx));
    run.click(cx, "다시 확인");
    assert!(run.shows(cx, "서버를 끌 때 백업"));
}

#[gpui_kit::test]
fn the_app_does_not_end_while_a_plan_waits_to_be_written(cx: &mut TestAppContext) {
    cx.update(mcsm_ui::init);
    let backend = Rc::new(backend_with_backups());
    let desktop = Rc::new(FakeDesktop::default());
    let model = cx.update(|cx| AppModel::launch(backend.clone(), desktop.clone(), cx));
    cx.run_until_parked();

    backend.hold_backup_answers();
    cx.update(|cx| {
        model.update(cx, |model, cx| {
            for on_stop in [true, false] {
                let plan = BackupPlan {
                    on_stop,
                    ..BackupPlan::default()
                };
                model.set_backup_plan(OAK, plan, false, cx);
            }
            model.quit_from_tray(cx);
        })
    });
    cx.run_until_parked();
    assert_eq!(desktop.quits.get(), 0);
    backend.release_backup_answers();
    cx.run_until_parked();
    assert_eq!(desktop.quits.get(), 1);
    let calls = backend.calls();
    let written = calls
        .iter()
        .filter(|call| matches!(call, Call::SetBackupPlan(..)))
        .count();
    assert_eq!(written, 2);
}

/// The settings of a server with a limit of 30 GB, with the counting of what
/// would go held back.
fn counting(cx: &mut TestAppContext) -> Run {
    let backend = backend_with_backups();
    let mut plans = plans_in(r"D:\old");
    plans.backup.limit_gb = Some(30);
    backend.set_plans(OAK, plans);
    let run = launch(cx, backend);
    run.open_settings(cx);
    run.backend.hold_backup_answers();
    run
}

/// Lets the count end, and gives the last plan that was saved.
fn counted(run: &Run, cx: &mut TestAppContext) -> BackupPlan {
    run.backend.release_backup_answers();
    cx.run_until_parked();
    run.saved_plans().pop().expect("a plan was saved").0
}

#[gpui_kit::test]
fn a_looser_choice_of_days_holds_over_a_count_under_way(cx: &mut TestAppContext) {
    let run = counting(cx);
    let never = "안 지움, 오래된 자동 백업 지우기";
    run.click(cx, "7일, 오래된 자동 백업 지우기");
    run.click(cx, never);
    assert_eq!(counted(&run, cx).keep_days, None);
    assert!(run.checked(cx, never));
}

#[gpui_kit::test]
fn the_days_that_are_on_chosen_again_hold_over_a_count_under_way(cx: &mut TestAppContext) {
    let run = counting(cx);
    let saved = "14일, 오래된 자동 백업 지우기";
    run.click(cx, "7일, 오래된 자동 백업 지우기");
    run.click(cx, saved);
    assert_eq!(counted(&run, cx).keep_days, Some(14));
    assert!(run.checked(cx, saved));
}

#[gpui_kit::test]
fn a_looser_limit_holds_over_a_count_under_way(cx: &mut TestAppContext) {
    let run = counting(cx);
    run.type_in(cx, "전체 용량 제한, GB", "5");
    run.press(cx, "enter");
    run.type_in(cx, "전체 용량 제한, GB", "40");
    run.press(cx, "enter");
    assert_eq!(counted(&run, cx).limit_gb, Some(40));
    assert_eq!(run.value(cx, "전체 용량 제한, GB"), "40");
}

/// The number that was typed is not shown as if it were the limit: the field
/// keeps the one there was.
#[gpui_kit::test]
fn a_limit_switched_off_stays_off_whatever_a_count_says(cx: &mut TestAppContext) {
    let run = counting(cx);
    run.backend.set_plan_deletes(3);
    run.type_in(cx, "전체 용량 제한, GB", "5");

    // With the mouse the field is left, which begins the count, as the switch
    // is pressed, and the switch changes as it is let go.
    let at = run.step(cx, |window, _| {
        let switch = window.find_by_label("전체 용량 제한 켜기");
        switch.bounds().center()
    });
    let window = run.open(cx);
    let mut visual = VisualTestContext::from_window(window, cx);
    visual.simulate_mouse_down(at, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    run.step(cx, |_, _| ());
    let counts = run.backend.calls();
    let counts = counts
        .iter()
        .filter(|call| matches!(call, Call::BackupPlanDeletes(..)))
        .count();
    assert_eq!(counts, 1, "the press leaves the field");
    visual.simulate_mouse_up(at, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    assert_eq!(counted(&run, cx).limit_gb, None);
    assert!(!run.shows(cx, "지워집니다"));
    assert!(!run.checked(cx, "전체 용량 제한 켜기"));
    assert_eq!(run.value(cx, "전체 용량 제한, GB"), "30");
}

// What is seen, what moves and what is waited for

fn resize(run: &Run, cx: &mut TestAppContext, width: f32, height: f32) {
    let window = run.open(cx);
    VisualTestContext::from_window(window, cx)
        .simulate_resize(gpui_kit::size(gpui_kit::px(width), gpui_kit::px(height)));
    cx.run_until_parked();
}

/// The one of `names` that has the keyboard.
fn focused_of<'a>(run: &Run, cx: &mut TestAppContext, names: &'a [String]) -> Option<&'a String> {
    run.step(cx, |window, _| {
        names.iter().find(|name| {
            let found = window.try_find_by_label(name.as_str());
            found.is_some_and(|found| found.focused() == Some(true))
        })
    })
}

/// The button of this name is wholly in the part of the list that is seen.
fn in_sight(run: &Run, cx: &mut TestAppContext, name: &str) -> bool {
    run.step(cx, |window, _| {
        let view = window.find("backup-list").bounds();
        let at = window.find_by_label(name).bounds();
        at.top() >= view.top() && at.bottom() <= view.bottom()
    })
}

#[gpui_kit::test]
fn the_keyboard_brings_the_backup_it_is_on_into_sight(cx: &mut TestAppContext) {
    let mut overview = sample_overview();
    overview.auto.backups = (0..16)
        .map(|n| {
            let id = format!("m{n}");
            auto_info(&id, local_at(-n, 12, 0), Cause::OnStop, MIB, false)
        })
        .collect();
    let backend = backend_with_backups();
    backend.set_backups(OAK, overview);
    let run = launch(cx, backend);
    run.open_backups(cx);
    resize(&run, cx, 940., 600.);
    let mut names = run.names(cx);
    names.retain(|name| name.ends_with(", 되살리기"));
    names.dedup();
    assert_eq!(names.len(), 16, "{names:?}");

    let mut reached = 0;
    for key in ["tab", "shift-tab"] {
        for _ in 0..45 {
            run.press(cx, key);
            if let Some(at) = focused_of(&run, cx, &names) {
                reached += 1;
                assert!(in_sight(&run, cx, at), "{key}: {at}");
            }
        }
    }
    assert!(reached >= 24, "{reached}");

    // It is the keyboard that moves the list: scrolled away by the wheel, it
    // stays where it was put.
    let last = &names[15];
    run.tab_to(cx, last);
    assert!(in_sight(&run, cx, last));
    run.step(cx, |window, cx| {
        let up = gpui_kit::point(gpui_kit::px(0.), gpui_kit::px(4000.));
        window.scroll("backup-list", gpui_kit::ScrollDelta::Pixels(up), cx);
    });
    run.step(cx, |window, _| window.refresh());
    assert!(!in_sight(&run, cx, last));
}

/// Where the list of the backups begins.
fn list_top(run: &Run, cx: &mut TestAppContext) -> Pixels {
    run.step(cx, |window, _| {
        window.find("backup-list-place").bounds().top()
    })
}

fn manual_job() -> BackupJob {
    BackupJob {
        id: 7,
        server_id: OAK.into(),
        work: Work::Manual,
        stage: Stage::Copying,
        done: 1,
        total: Some(4),
        state: JobState::Active,
    }
}

/// Lets `ms` of the movements go by, and draws.
fn passes(run: &Run, cx: &mut TestAppContext, ms: u64) {
    wait(cx, ms);
    run.step(cx, |window, _| window.refresh());
}

#[gpui_kit::test]
fn the_card_of_a_job_takes_its_place_by_its_height(cx: &mut TestAppContext) {
    let run = launch(cx, backend_with_backups());
    run.open_backups(cx);
    let jobs = |cx: &mut TestAppContext, jobs: Vec<BackupJob>| {
        run.backend.set_backup_jobs(jobs);
        cx.run_until_parked();
    };
    let without = list_top(&run, cx);
    jobs(cx, vec![manual_job()]);
    let with = list_top(&run, cx);
    assert_ne!(with, without);
    jobs(cx, Vec::new());
    assert_eq!(list_top(&run, cx), without);

    cx.update(|cx| cx.set_reduce_motion(false));
    let between = |at: Pixels| at > without.min(with) && at < without.max(with);
    for (to, shown) in [(with, vec![manual_job()]), (without, Vec::new())] {
        jobs(cx, shown);
        passes(&run, cx, 40);
        let at = list_top(&run, cx);
        assert!(between(at), "{without:?} {at:?} {with:?}");
        passes(&run, cx, 300);
        assert_eq!(list_top(&run, cx), to);
    }
}

#[gpui_kit::test]
fn the_word_on_one_drive_opens_and_does_not_jump(cx: &mut TestAppContext) {
    let inside = r"C:\Users\me\OneDrive\백업";
    let backend = backend_with_backups();
    backend.set_plans(OAK, plans_in(r"D:\old"));
    backend.set_parent(
        inside,
        ParentFolder {
            writable: true,
            one_drive: true,
            own: false,
            rights: mcsm_core::rights::Need::Nothing,
        },
    );
    let run = launch(cx, backend);
    run.open_settings(cx);
    let at = |cx: &mut TestAppContext| {
        run.step(cx, |window, _| {
            window.find_by_label("백업 폴더 바꾸기").bounds().top()
        })
    };
    let closed = at(cx);
    cx.update(|cx| cx.set_reduce_motion(false));
    run.choose_folder(cx, inside);
    run.answer(cx, "그대로 두기");
    passes(&run, cx, 40);
    let between = at(cx);
    passes(&run, cx, 300);
    let open = at(cx);
    assert!(run.shows(cx, ONE_DRIVE));
    assert_ne!(open, closed);
    assert!(
        between > closed.min(open) && between < closed.max(open),
        "{closed:?} {between:?} {open:?}"
    );

    // What is there with the page stands at once.
    run.click(cx, "백업 설정 닫기");
    passes(&run, cx, 300);
    run.click(cx, "백업 설정");
    passes(&run, cx, 210);
    assert_eq!(at(cx), open);
}

#[gpui_kit::test]
fn a_ring_is_there_until_the_backups_are_read(cx: &mut TestAppContext) {
    let backend = backend_with_backups();
    backend.hold_backup_listing();
    let run = launch(cx, backend);
    run.open_backups(cx);
    assert!(run.has(cx, "백업을 불러오는 중"));
    run.backend.release_backup_listing();
    cx.run_until_parked();
    assert!(!run.has(cx, "백업을 불러오는 중"));
    assert!(run.has(cx, "지금 백업"));
}

#[gpui_kit::test]
fn an_empty_tab_says_so_in_the_middle_of_its_room(cx: &mut TestAppContext) {
    let mut overview = sample_overview();
    overview.manual.backups.clear();
    let backend = backend_with_backups();
    backend.set_backups(OAK, overview);
    let run = launch(cx, backend);
    run.open_backups(cx);
    run.click(cx, "수동 백업");
    run.step(cx, |window, _| {
        let said = window.find_by_label("아직 백업이 없습니다").bounds();
        let tabs = window.find_by_label("백업 종류").bounds();
        let settings = window.find_by_label("백업 설정").bounds();
        let middle = (tabs.left() + settings.right()) / 2.;
        let off = (said.center().x - middle).abs();
        assert!(off < gpui_kit::px(2.), "{said:?} {middle:?}");
        // As wide as its words, not as a card.
        assert!(said.size.width < gpui_kit::px(400.), "{said:?}");
        // The button above is not there a second time.
        assert_eq!(window.find_all_by_label("지금 백업").len(), 1);
    });
}

/// Whether the button of this id has the blue ground.
fn blue(run: &Run, cx: &mut TestAppContext, id: &'static str) -> bool {
    run.step(cx, |window, _| {
        let at = window.find(id).bounds();
        let scale = window.scale_factor();
        let accent = gpui_kit::Background::from(color::ACCENT);
        window.painted_quads().iter().any(|quad| {
            let quad_at = quad.bounds.map(|part| gpui_kit::px(part.0 / scale));
            quad.background == accent && at.contains(&quad_at.center())
        })
    })
}

#[gpui_kit::test]
fn the_start_in_the_head_is_not_blue_beside_that_of_the_page(cx: &mut TestAppContext) {
    let backend = backend_with_backups().with_server("lab", "모드 실험실");
    backend.set_state(OAK, RunState::Stopped);
    let run = launch(cx, backend);
    assert!(blue(&run, cx, "power"), "on the first page");
    run.open_backups(cx);
    assert!(!blue(&run, cx, "power"));
    assert!(blue(&run, cx, "backup-now"));
    // The settings have no blue button of their own.
    run.click(cx, "백업 설정");
    assert!(blue(&run, cx, "power"));
    run.click(cx, "백업 설정 닫기");
    assert!(!blue(&run, cx, "power"));
    run.click(cx, "예약");
    assert!(!blue(&run, cx, "power"));
    assert!(blue(&run, cx, "add-schedule"));
    run.click(cx, "현황");
    assert!(blue(&run, cx, "power"));
}

#[gpui_kit::test]
fn the_word_on_one_drive_is_of_the_folder_that_is_shown(cx: &mut TestAppContext) {
    let (inside, plain) = (r"C:\Users\me\OneDrive\백업", r"D:\new");
    let backend = backend_with_backups();
    backend.set_plans(OAK, plans_in(r"D:\old"));
    backend.set_parent(
        inside,
        ParentFolder {
            writable: true,
            one_drive: true,
            own: false,
            rights: mcsm_core::rights::Need::Nothing,
        },
    );
    let run = launch(cx, backend);
    run.open_settings(cx);
    // The second look at a folder that was chosen does not come back yet: what
    // the choice found out is said of it.
    for (dir, told) in [(inside, true), (plain, false)] {
        run.choose_folder(cx, dir);
        run.backend.hold_check(dir);
        run.answer(cx, "그대로 두기");
        assert!(run.shows(cx, dir), "{dir} is shown");
        assert_eq!(run.shows(cx, ONE_DRIVE), told, "{dir}");
        run.backend.release_check(dir);
        cx.run_until_parked();
        assert_eq!(run.shows(cx, ONE_DRIVE), told, "{dir}");
    }
}

/// Grey only while the blue button of the page can be pressed.
#[gpui_kit::test]
fn the_start_in_the_head_is_blue_while_that_of_the_page_waits(cx: &mut TestAppContext) {
    let backend = backend_with_backups();
    backend.set_state(OAK, RunState::Stopped);
    backend.set_plans(OAK, plans_in(r"D:\old"));
    backend.need_rights(r"D:\old", Use::Backups);
    let run = launch(cx, backend);
    run.open_backups(cx);
    assert!(!blue(&run, cx, "power"));
    // While something else is done with the backups.
    run.backend.set_backup_jobs(vec![manual_job()]);
    cx.run_until_parked();
    assert!(run.disabled(cx, "지금 백업"));
    assert!(blue(&run, cx, "power"));
    run.backend.set_backup_jobs(Vec::new());
    cx.run_until_parked();
    assert!(!blue(&run, cx, "power"));
    // While Windows is asked for the rights of a backup.
    run.backend.hold_rights();
    run.click(cx, "지금 백업");
    run.answer(cx, "백업하기");
    assert!(blue(&run, cx, "power"));
    run.backend.release_rights();
}

/// The core says that something waits for the files that go: the question of the
/// pack is asked, and only its yes goes on.
#[gpui_kit::test]
fn what_waits_is_asked_about_before_a_restore(cx: &mut TestAppContext) {
    let run = launch(cx, backend_with_backups());
    run.open_backups(cx);
    let question = "'참나무 마을'에 다음에 켤 때 바뀔 콘텐츠가 있습니다.";
    let refused = |cx: &mut TestAppContext| {
        run.backend
            .fail_next_backup(Error::ContentWaits(OAK.into()));
        run.click(cx, "오늘 18:00, 되살리기");
        run.answer(cx, "되살리기");
        // As the core has it beside the answer.
        run.backend.set_backup_jobs(vec![BackupJob {
            id: 31,
            server_id: OAK.into(),
            work: Work::Restore,
            stage: Stage::Waiting,
            done: 0,
            total: None,
            state: JobState::Failed(Arc::new(Error::ContentWaits(OAK.into()))),
        }]);
        cx.run_until_parked();
        assert!(run.shows(cx, question), "{:?}", run.names(cx));
    };
    refused(cx);
    run.answer(cx, "취소");
    assert_eq!(restores(&run).len(), 1);
    refused(cx);
    run.answer(cx, "버리고 되살리기");
    assert_eq!(restores(&run).len(), 3);
    // Each time that very one, not whichever has its name by then.
    let chosen = Chosen::from(&sample_overview().auto.backups[0]);
    assert!(chosen.stamp.is_some());
    assert_eq!(run.backend.chosen_backups(), vec![chosen; 3]);
    assert!(!run.shows(cx, question));
    assert!(!run.shows(cx, "되살리지 못했습니다"), "{:?}", run.names(cx));
}

/// Where the user is at something else by then it is only told.
#[gpui_kit::test]
fn what_waits_is_not_asked_about_over_another_page(cx: &mut TestAppContext) {
    let run = launch(cx, backend_with_backups());
    run.open_backups(cx);
    run.click(cx, "오늘 18:00, 되살리기");
    run.backend.hold_backup_answers();
    run.backend
        .fail_next_backup(Error::ContentWaits(OAK.into()));
    run.answer(cx, "되살리기");
    cx.update(|cx| {
        run.model
            .update(cx, |model, cx| model.open(Page::Users, cx))
    });
    run.backend.release_backup_answers();
    cx.run_until_parked();
    assert!(run.shows(cx, "되살리지 못했습니다"), "{:?}", run.names(cx));
    assert!(!run.has(cx, "버리고 되살리기"));
    assert_eq!(restores(&run).len(), 1);
}

#[gpui_kit::test]
fn what_waits_is_asked_about_only_where_the_backup_was_chosen(cx: &mut TestAppContext) {
    let refused = |cx: &mut TestAppContext| {
        let backend = backend_with_backups().with_server("lab", "모드 실험실");
        backend.set_backups("lab", sample_overview());
        // The window goes without the app.
        let since = SystemTime::now();
        backend.set_state("lab", RunState::Running { since });
        let run = launch(cx, backend);
        run.open_backups(cx);
        run.backend.hold_backup_answers();
        run.backend
            .fail_next_backup(Error::ContentWaits(OAK.into()));
        run.click(cx, "오늘 18:00, 되살리기");
        run.answer(cx, "되살리기");
        common::Refused {
            model: run.model,
            backend: run.backend,
            comes: |backend| backend.release_backup_answers(),
            done: |backend| {
                let calls = backend.calls();
                let restores = |call: &&Call| matches!(call, Call::RestoreBackup(..));
                calls.iter().filter(restores).count()
            },
        }
    };
    let gone: fn(&DemoBackend) = |backend| backend.set_backups(OAK, without_a1());
    let yes = "버리고 되살리기";
    common::asked_only_where_it_belongs(cx, yes, REFUSED, refused, Some(gone));
}
