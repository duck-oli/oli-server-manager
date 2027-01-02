//! Backups as the app goes about them: what waits for one, what is told when one
//! fails, and what the start of the app finds.

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    sync::Arc,
    time::Duration,
};

use gpui_kit::{
    App, AppContext as _, Entity, TestAppContext, Window,
    test::{TestQueryExt as _, TestWindowExt as _},
};
use mcsm_core::{
    Error,
    backup::{BackupJob, MayStop, Overview, Stage, Tab, What, Work},
    jobs::JobState,
    plans::BackupPlan,
    run::RunState,
};
use mcsm_manager::{
    AppModel, BrokenWhy, Desktop, Notification, Page,
    demo::{Call, DemoBackend},
    open_main_window,
};

const OAK: &str = "oak";
const NAME: &str = "참나무 마을";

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
    desktop: Rc<FakeDesktop>,
    model: Entity<AppModel>,
}

/// One server that is off and does as it is told.
fn one_server() -> DemoBackend {
    DemoBackend::empty_mockup().with_server(OAK, NAME)
}

fn launch(cx: &mut TestAppContext, backend: DemoBackend, window: bool) -> Run {
    cx.update(mcsm_ui::init);
    cx.update(|cx| cx.set_reduce_motion(true));
    let backend = Rc::new(backend);
    let desktop = Rc::new(FakeDesktop::default());
    let model = cx.update(|cx| {
        let model = AppModel::launch(backend.clone(), desktop.clone(), cx);
        // As one who has gone to a server: the app itself starts at home.
        model.update(cx, |model, cx| model.open(Page::Overview, cx));
        if window {
            open_main_window(&model, cx);
        } else {
            model.update(cx, |model, cx| model.started_hidden(cx));
        }
        model
    });
    cx.run_until_parked();
    Run {
        backend,
        desktop,
        model,
    }
}

impl Run {
    fn has_window(&self, cx: &mut TestAppContext) -> bool {
        cx.read(|cx| self.model.read(cx).window()).is_some()
    }

    fn step<R>(&self, cx: &mut TestAppContext, f: impl FnOnce(&mut Window, &mut App) -> R) -> R {
        let window = cx.read(|cx| self.model.read(cx).window()).unwrap();
        let result = cx
            .update_window(window, |_, window, cx| {
                window.render_frame(cx);
                f(window, cx)
            })
            .unwrap();
        cx.run_until_parked();
        result
    }

    fn has(&self, cx: &mut TestAppContext, name: &str) -> bool {
        self.step(cx, |window, _| window.try_find_by_label(name).is_some())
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

    fn model<R>(
        &self,
        cx: &mut TestAppContext,
        f: impl FnOnce(&mut AppModel, &mut gpui_kit::Context<AppModel>) -> R,
    ) -> R {
        let result = cx.update(|cx| self.model.update(cx, f));
        cx.run_until_parked();
        result
    }

    fn close(&self, cx: &mut TestAppContext) {
        let window = cx.read(|cx| self.model.read(cx).window()).unwrap();
        cx.update_window(window, |_, window, cx| {
            self.model
                .update(cx, |model, cx| model.close_requested(window, cx));
        })
        .unwrap();
        cx.run_until_parked();
    }

    fn set_jobs(&self, cx: &mut TestAppContext, jobs: Vec<BackupJob>) {
        self.backend.set_backup_jobs(jobs);
        cx.run_until_parked();
    }

    fn count(&self, call: &Call) -> usize {
        let calls = self.backend.calls();
        calls.iter().filter(|other| *other == call).count()
    }

    fn state(&self) -> RunState {
        use mcsm_manager::Backend as _;
        self.backend.state(OAK).borrow().state.clone()
    }

    fn notices(&self) -> Vec<Notification> {
        self.desktop.notices.borrow().clone()
    }

    /// What the user is asked or told, by its title.
    fn told(&self, cx: &mut TestAppContext) -> Option<String> {
        use mcsm_manager::Question;
        cx.read(|cx| match self.model.read(cx).question() {
            Some((_, Question::Failed { title, .. })) => Some(title.clone()),
            _ => None,
        })
    }

    fn dismiss(&self, cx: &mut TestAppContext) {
        self.model(cx, |model, cx| {
            let asked = model.question().map(|(number, _)| number);
            model.answer(asked.unwrap(), false, cx);
        });
    }
}

fn job(id: u64, work: Work, state: JobState) -> BackupJob {
    BackupJob {
        id,
        server_id: OAK.into(),
        work,
        stage: Stage::Copying,
        done: 3 * 1024 * 1024,
        total: Some(12 * 1024 * 1024),
        state,
    }
}

fn failed(error: Error) -> JobState {
    JobState::Failed(Arc::new(error))
}

#[gpui_kit::test]
fn the_app_ends_only_after_the_last_backup(cx: &mut TestAppContext) {
    let run = launch(cx, one_server(), true);
    run.set_jobs(cx, vec![job(1, Work::Auto, JobState::Active)]);
    run.model(cx, |model, cx| model.quit_from_tray(cx));
    assert_eq!(run.desktop.quits.get(), 0, "a world is being copied");
    assert!(run.has(cx, "백업을 마치는 중"));
    // Nothing new is begun meanwhile.
    run.model(cx, |model, cx| model.back_up(OAK, String::new(), cx));
    assert_eq!(run.count(&Call::BackUp(OAK.into(), String::new())), 0);

    run.set_jobs(cx, vec![job(1, Work::Auto, JobState::Done)]);
    assert_eq!(run.desktop.quits.get(), 1);
}

#[gpui_kit::test]
fn the_end_of_the_app_waits_for_what_follows_a_stop(cx: &mut TestAppContext) {
    // A server that does not end by itself when it is told to.
    let run = launch(cx, DemoBackend::new().with_server(OAK, NAME), true);
    let since = std::time::SystemTime::now();
    run.backend.set_state(OAK, RunState::Running { since });
    cx.run_until_parked();
    run.model(cx, |model, cx| model.quit_from_tray(cx));
    assert_eq!(run.count(&Call::Stop(OAK.into())), 1);
    assert_eq!(run.desktop.quits.get(), 0);

    // It has ended, and nothing says yet whether it is backed up for that.
    run.backend.hold_settling();
    run.backend.set_state(OAK, RunState::Stopped);
    cx.run_until_parked();
    assert_eq!(
        run.desktop.quits.get(),
        0,
        "its backup may be about to begin"
    );
    assert!(run.has(cx, "백업을 마치는 중"));
    // It is, and by the time that is known the backup has begun.
    run.backend
        .set_backup_jobs(vec![job(1, Work::Auto, JobState::Active)]);
    run.backend.release_settling();
    cx.run_until_parked();
    assert_eq!(run.desktop.quits.get(), 0);
    run.set_jobs(cx, vec![job(1, Work::Auto, JobState::Done)]);
    assert_eq!(run.desktop.quits.get(), 1);
}

#[gpui_kit::test]
fn starting_during_a_backup_waits_and_then_starts(cx: &mut TestAppContext) {
    let run = launch(cx, one_server(), true);
    run.set_jobs(cx, vec![job(1, Work::Manual, JobState::Active)]);
    run.model(cx, |model, cx| model.start(OAK, false, cx));
    assert_eq!(run.count(&Call::Start(OAK.into(), false)), 1);
    assert_eq!(run.state(), RunState::Stopped);
    assert!(run.has(cx, "백업이 끝나면 켭니다"));
    assert!(cx.read(|cx| run.model.read(cx).waits_for_backup(OAK)));

    run.set_jobs(cx, vec![job(1, Work::Manual, JobState::Done)]);
    assert!(matches!(run.state(), RunState::Running { .. }));
    assert!(!run.has(cx, "백업이 끝나면 켭니다"));
    assert_eq!(run.count(&Call::Start(OAK.into(), false)), 1);
}

#[gpui_kit::test]
fn a_failure_is_told_in_the_tray_only_without_a_window(cx: &mut TestAppContext) {
    let run = launch(cx, one_server(), true);
    run.set_jobs(cx, vec![job(1, Work::Auto, failed(Error::NoWorld))]);
    assert!(run.has(cx, "'참나무 마을'을 백업하지 못했습니다"));
    assert!(run.has(cx, "백업할 월드가 없습니다."));
    assert!(run.notices().is_empty(), "the window is there to tell it");
    // Told once, however often the list of jobs changes.
    run.dismiss(cx);
    run.set_jobs(cx, vec![job(1, Work::Auto, failed(Error::NoWorld))]);
    assert_eq!(run.told(cx), None);
    // What the user gave up is no failure.
    run.set_jobs(cx, vec![job(2, Work::Manual, JobState::Cancelled)]);
    assert_eq!(run.told(cx), None);

    // The window is closed, and the app stays for a schedule.
    run.backend.set_schedules_keep_app(true);
    run.close(cx);
    assert!(!run.has_window(cx));
    assert_eq!(run.notices(), [Notification::StaysForSchedules]);

    run.set_jobs(
        cx,
        vec![job(3, Work::Restore, failed(Error::NoWorldInBackup))],
    );
    assert!(!run.has_window(cx), "no window is opened for it");
    assert_eq!(run.notices()[1..], [Notification::BackupFailed]);
    assert_eq!(run.desktop.quits.get(), 0);

    // It waits for whoever opens the window.
    run.model(cx, |model, cx| model.show_window(cx));
    assert!(run.has(cx, "'참나무 마을'을 되살리지 못했습니다"));
}

#[gpui_kit::test]
fn a_failure_is_told_also_if_the_next_backup_has_begun_by_then(cx: &mut TestAppContext) {
    let run = launch(cx, one_server(), true);
    // The list of the jobs has only the next one when the screen looks.
    let first = job(1, Work::Auto, failed(Error::NoWorld));
    run.backend.set_backup_jobs(vec![first]);
    run.set_jobs(cx, vec![job(2, Work::Auto, JobState::Active)]);
    assert!(run.has(cx, "'참나무 마을'을 백업하지 못했습니다"));
    run.dismiss(cx);
    run.set_jobs(cx, vec![job(2, Work::Auto, JobState::Done)]);
    assert_eq!(run.told(cx), None);
}

#[gpui_kit::test]
fn what_the_start_of_the_app_found_is_told(cx: &mut TestAppContext) {
    let backend = one_server().with_server("lab", "실험실");
    backend.set_recovered(vec![
        (OAK.to_string(), Ok(Vec::new())),
        (
            "lab".to_string(),
            Err(Error::RestoreUnfinished("lab".into())),
        ),
    ]);
    let run = launch(cx, backend, true);
    assert_eq!(
        run.told(cx).as_deref(),
        Some("'참나무 마을'의 백업을 되살리다 멈췄습니다")
    );
    assert!(run.has(cx, "서버 폴더를 되살리기 전으로 돌려놓았습니다."));
    run.dismiss(cx);
    assert_eq!(
        run.told(cx).as_deref(),
        Some("'실험실'의 백업을 되살리다 멈췄습니다")
    );
    assert!(run.has(
        cx,
        "하던 일이 중간에 멈춰 서버 폴더를 처음 상태로 돌려놓지 못했습니다."
    ));
    run.dismiss(cx);

    // A backup could not tell a server to save again.
    run.backend.set_not_saving(vec![OAK.to_string()]);
    cx.run_until_parked();
    assert_eq!(
        run.told(cx).as_deref(),
        Some("'참나무 마을'의 월드 저장을 확인하세요")
    );
    assert!(run.has(cx, "서버가 월드를 저장하지 않는 상태일 수 있습니다."));
    run.dismiss(cx);
    // Once, as long as it is so.
    run.backend.set_not_saving(vec![OAK.to_string()]);
    cx.run_until_parked();
    assert_eq!(run.told(cx), None);
    run.backend.set_not_saving(Vec::new());
    cx.run_until_parked();
    run.backend.set_not_saving(vec![OAK.to_string()]);
    cx.run_until_parked();
    assert!(run.told(cx).is_some(), "it is so again");
}

#[gpui_kit::test]
fn a_change_of_the_core_that_was_taken_back_is_told_as_one(cx: &mut TestAppContext) {
    let backend = one_server().with_server("lab", "실험실");
    backend.set_core_recovered(vec![
        (OAK.to_string(), Ok(Vec::new())),
        (
            "lab".to_string(),
            Err(Error::RestoreUnfinished("lab".into())),
        ),
    ]);
    let run = launch(cx, backend, true);
    assert_eq!(
        run.told(cx).as_deref(),
        Some("'참나무 마을'의 코어를 바꾸다 멈췄습니다")
    );
    // True of a change and of one that was being taken back.
    assert!(run.has(cx, "코어를 바꾸다 멈춰 하기 전으로 돌려놓았습니다."));
    // No backup is named, as none was being put back.
    assert!(!run.has(cx, "서버 폴더를 되살리기 전으로 돌려놓았습니다."));
    run.dismiss(cx);
    assert_eq!(
        run.told(cx).as_deref(),
        Some("'실험실'의 코어를 바꾸다 멈췄습니다")
    );
    assert!(run.has(
        cx,
        "하던 일이 중간에 멈춰 서버 폴더를 처음 상태로 돌려놓지 못했습니다."
    ));
    run.dismiss(cx);
    assert_eq!(run.told(cx), None);
}

#[gpui_kit::test]
fn what_was_taken_back_is_told_also_if_it_is_known_before_the_servers_are(cx: &mut TestAppContext) {
    let backend = one_server().with_server("lab", "실험실");
    backend.set_recovered(vec![(OAK.to_string(), Ok(Vec::new()))]);
    backend.set_core_recovered(vec![
        (OAK.to_string(), Ok(Vec::new())),
        (
            "lab".to_string(),
            Err(Error::RestoreUnfinished("lab".into())),
        ),
    ]);
    // What the start found is there before the list of servers is.
    backend.hold_list();
    let run = launch(cx, backend, true);
    assert!(!cx.read(|cx| run.model.read(cx).loaded()));
    assert_eq!(run.told(cx), None);

    run.backend.release_list();
    cx.run_until_parked();

    // Each of them once, with the name of its server.
    let mut told = Vec::new();
    while let Some(title) = run.told(cx) {
        told.push(title);
        run.dismiss(cx);
    }
    told.sort();
    assert_eq!(
        told,
        [
            "'실험실'의 코어를 바꾸다 멈췄습니다",
            "'참나무 마을'의 백업을 되살리다 멈췄습니다",
            "'참나무 마을'의 코어를 바꾸다 멈췄습니다",
        ]
    );
}

#[gpui_kit::test]
fn what_was_kept_beside_a_core_that_was_taken_back_is_named(cx: &mut TestAppContext) {
    let backend = one_server();
    let kept = ["libraries.edited", "server.jar.edited"].map(String::from);
    backend.set_core_recovered(vec![(OAK.to_string(), Ok(kept.to_vec()))]);
    let run = launch(cx, backend, true);
    assert_eq!(
        run.told(cx).as_deref(),
        Some("'참나무 마을'의 코어를 바꾸다 멈췄습니다")
    );
    // With the words of the notice of a backup that was taken back.
    assert!(run.has(
        cx,
        "코어를 바꾸다 멈춰 하기 전으로 돌려놓았습니다. 그 뒤에 바뀐 것은 libraries.edited, server.jar.edited로 남겨 두었습니다."
    ));
    assert!(run.has(cx, "서버 설정에서 다시 할 수 있습니다."));
}

#[gpui_kit::test]
fn what_was_kept_beside_is_named_when_a_folder_is_as_it_was_again(cx: &mut TestAppContext) {
    let backend = one_server();
    // The world was played on after the backup came, and the settings written.
    let kept = ["world.edited", "server.properties.edited-2"].map(String::from);
    backend.set_recovered(vec![(OAK.to_string(), Ok(kept.to_vec()))]);
    let run = launch(cx, backend, true);
    assert_eq!(
        run.told(cx).as_deref(),
        Some("'참나무 마을'의 백업을 되살리다 멈췄습니다")
    );
    assert!(run.has(
        cx,
        "서버 폴더를 되살리기 전으로 돌려놓았습니다. 그 뒤에 바뀐 것은 world.edited, server.properties.edited-2로 남겨 두었습니다."
    ));
    assert!(run.has(cx, "백업 화면에서 다시 되살릴 수 있습니다."));
}

#[gpui_kit::test]
fn a_start_in_the_notification_area_has_no_window(cx: &mut TestAppContext) {
    let backend = one_server();
    backend.set_recovered(vec![(OAK.to_string(), Ok(Vec::new()))]);
    let run = launch(cx, backend, false);
    assert!(!run.has_window(cx));
    assert!(cx.read(|cx| run.model.read(cx).loaded()));
    // Nor is one opened for what there is to tell.
    assert_eq!(run.notices(), [Notification::BackupFailed]);
    assert!(!run.has_window(cx));
    assert!(!run.backend.is_watched(OAK), "no one sees what it uses");

    run.model(cx, |model, cx| model.show_window(cx));
    assert!(run.has_window(cx));
    assert!(run.has(cx, "'참나무 마을'의 백업을 되살리다 멈췄습니다"));
}

#[gpui_kit::test]
fn what_is_done_with_the_backups_is_in_the_list_of_downloads(cx: &mut TestAppContext) {
    let run = launch(cx, one_server(), true);
    run.set_jobs(cx, vec![job(7, Work::Auto, JobState::Active)]);
    run.click(cx, "다운로드, 백업 중");
    assert!(run.has(cx, "담는 중, 3 / 12 MB"));
    run.click(cx, "참나무 마을 자동 백업 취소");
    assert_eq!(run.count(&Call::CancelBackup(7)), 1);
    assert!(!run.has(cx, "담는 중, 3 / 12 MB"), "it is over");
}

#[gpui_kit::test]
fn a_change_reads_only_the_backups_on_the_screen_again(cx: &mut TestAppContext) {
    const BIRCH: &str = "birch";
    let run = launch(cx, one_server().with_server(BIRCH, "자작나무 숲"), true);
    let read = |id: &str| run.backend.backups_read(id);
    let has = |cx: &mut TestAppContext, id: &str| {
        cx.read(|cx| run.model.read(cx).backups_of(id).is_some())
    };
    // The backups of both were looked at, those of the first one last.
    run.model(cx, |model, cx| {
        model.select(BIRCH, cx);
        model.open(Page::Backup, cx);
    });
    run.model(cx, |model, cx| model.select(OAK, cx));
    assert_eq!((read(OAK), read(BIRCH)), (1, 1));

    run.backend.set_total_backup_bytes(1);
    cx.run_until_parked();
    assert_eq!((read(OAK), read(BIRCH)), (2, 1));
    // What is not shown is not kept either: it is read when it is looked at.
    assert!(has(cx, OAK) && !has(cx, BIRCH));
    run.model(cx, |model, cx| model.select(BIRCH, cx));
    assert_eq!((read(OAK), read(BIRCH)), (2, 2));

    // Nothing is read for a page that does not show them.
    run.model(cx, |model, cx| model.open(Page::Overview, cx));
    run.backend.set_total_backup_bytes(2);
    cx.run_until_parked();
    assert_eq!((read(OAK), read(BIRCH)), (2, 2));
    run.model(cx, |model, cx| model.open(Page::Backup, cx));
    assert_eq!((read(OAK), read(BIRCH)), (2, 3));
}

/// While a drive hangs the list of the servers is read again and again, and the one of
/// the backups may be on that drive.
#[gpui_kit::test]
fn backups_that_are_not_read_yet_are_not_asked_for_beside_it(cx: &mut TestAppContext) {
    const BIRCH: &str = "birch";
    let run = launch(cx, one_server().with_server(BIRCH, "자작나무 숲"), true);
    run.backend.break_server(BIRCH, BrokenWhy::Hangs);
    run.model(cx, |model, cx| {
        model.reload(cx);
        model.open(Page::Backup, cx);
    });
    let again = |cx: &mut TestAppContext| {
        cx.executor().advance_clock(Duration::from_secs(6));
        cx.run_until_parked();
    };
    let read = || run.backend.backups_read(OAK);
    run.backend.hold_backup_listing();
    again(cx);
    let asked = read();
    again(cx);
    again(cx);
    assert_eq!(read(), asked, "one is under way");
    // Nor for a change, however many there are. What was read before them is not the last.
    for bytes in [1, 2] {
        run.backend.set_total_backup_bytes(bytes);
        cx.run_until_parked();
    }
    assert_eq!(read(), asked);
    run.backend.release_backup_listing();
    cx.run_until_parked();
    assert_eq!(read(), asked + 1);
    again(cx);
    assert!(read() > asked + 1, "it is read by itself again");
}

/// The drive of the folder before hangs, and that is why there is another.
#[gpui_kit::test]
fn a_new_folder_of_the_backups_does_not_wait_for_the_one_before(cx: &mut TestAppContext) {
    let with = |free: u64| Overview {
        free: Some(free),
        ..Overview::default()
    };
    let run = launch(cx, one_server(), true);
    run.backend.set_backups(OAK, with(1));
    run.model(cx, |model, cx| model.open(Page::Backup, cx));
    let free = |cx: &mut TestAppContext| {
        cx.read(|cx| run.model.read(cx).backups_of(OAK).and_then(|of| of.free))
    };
    assert_eq!(free(cx), Some(1));

    run.backend.hold_backup_listing();
    run.model(cx, |model, cx| model.load_backups(OAK, cx));
    let before = run.backend.keep_held_backup_listings();
    run.backend.hold_backup_listing();
    let plan = BackupPlan {
        dir: Some("E:/backups".into()),
        ..BackupPlan::default()
    };
    run.model(cx, |model, cx| model.set_backup_plan(OAK, plan, false, cx));
    assert_eq!(free(cx), None, "what was in the folder before");

    run.backend.set_backups(OAK, with(2));
    run.backend.release_backup_listing();
    cx.run_until_parked();
    assert_eq!(free(cx), Some(2));
    let read = run.backend.backups_read(OAK);
    before.send_replace(false);
    cx.run_until_parked();
    assert_eq!(free(cx), Some(2), "the folder before is answered");
    assert_eq!(run.backend.backups_read(OAK), read);
}

#[gpui_kit::test]
fn the_backups_of_a_server_are_read_and_changed(cx: &mut TestAppContext) {
    let run = launch(cx, one_server(), true);
    let listed = |cx: &mut TestAppContext, tab: Tab| {
        cx.read(|cx| {
            let model = run.model.read(cx);
            let overview = model.backups_of(OAK).cloned().unwrap_or_default();
            let listing = match tab {
                Tab::Auto => overview.auto,
                Tab::Manual => overview.manual,
            };
            listing.backups
        })
    };
    run.model(cx, |model, cx| model.open(Page::Backup, cx));
    assert!(listed(cx, Tab::Manual).is_empty());

    // What changes is read again by itself.
    run.model(cx, |model, cx| {
        model.back_up(OAK, "네더 원정 전".into(), cx)
    });
    let made = listed(cx, Tab::Manual);
    assert_eq!(made.len(), 1);
    assert_eq!(made[0].note, "네더 원정 전");
    let id = made[0].id.clone();
    run.model(cx, |model, cx| {
        model.note_backup(OAK, &id, "원정 뒤".into(), cx);
    });
    assert_eq!(listed(cx, Tab::Manual)[0].note, "원정 뒤");
    run.model(cx, |model, cx| {
        model
            .restore_backup(
                OAK,
                (Tab::Manual, &id),
                What::World,
                MayStop::No,
                |_| true,
                cx,
            )
            .detach();
    });
    let restored = Call::RestoreBackup(OAK.into(), Tab::Manual, id.clone(), What::World, false);
    assert_eq!(run.count(&restored), 1);

    // One that cannot be changed is told.
    run.backend.fail_next_backup(Error::BackupKept);
    run.model(cx, |model, cx| {
        model.delete_backup(OAK, Tab::Manual, &id, cx);
    });
    assert_eq!(run.told(cx).as_deref(), Some("백업을 지우지 못했습니다"));
    run.dismiss(cx);
    run.model(cx, |model, cx| {
        model.delete_backup(OAK, Tab::Manual, &id, cx);
    });
    assert!(listed(cx, Tab::Manual).is_empty());

    // Folders that cannot be read say why, and show nothing old.
    run.backend.fail_next_backup(Error::NoWorld);
    run.model(cx, |model, cx| model.load_backups(OAK, cx));
    assert!(cx.read(|cx| run.model.read(cx).backups_error(OAK).is_some()));
}
