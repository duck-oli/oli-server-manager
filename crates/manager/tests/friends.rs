//! The end of the app while friends are on: they are cut off by it, so it is
//! asked about once.

use std::{cell::Cell, rc::Rc, time::Duration};

use gpui_kit::{
    App, AppContext as _, Entity, MouseButton, MouseDownEvent, MouseUpEvent, PlatformInput,
    TestAppContext, Window,
    test::{TestQueryExt as _, TestWindowExt as _},
};
use mcsm_core::{
    Error,
    install::Step,
    jobs::{JobState, JobView},
    run::RunState,
    store::CloseBehavior,
};
use mcsm_manager::{
    AppModel, Backend as _, Desktop, Notification, Question,
    demo::{Call, DemoBackend},
    open_main_window,
};

const OAK: &str = "oak";
/// By when an open question has looked again who plays.
const LOOKS: Duration = Duration::from_millis(300);
const TITLE: &str = "매니저를 끝낼까요?";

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
    desktop: Rc<FakeDesktop>,
    model: Entity<AppModel>,
}

fn one_server() -> DemoBackend {
    DemoBackend::empty_mockup().with_server(OAK, "참나무 마을")
}

fn launch(cx: &mut TestAppContext, backend: DemoBackend) -> Run {
    cx.update(mcsm_ui::init);
    cx.update(|cx| cx.set_reduce_motion(true));
    let backend = Rc::new(backend);
    let desktop = Rc::new(FakeDesktop::default());
    let model = cx.update(|cx| {
        let model = AppModel::launch(backend.clone(), desktop.clone(), cx);
        // As one who has gone to a server: the app itself starts at home.
        model.update(cx, |model, cx| model.open(mcsm_manager::Page::Overview, cx));
        open_main_window(&model, cx);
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
    fn quits(&self) -> usize {
        self.desktop.quits.get()
    }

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

    /// The second click of a double click.
    fn click_second(&self, cx: &mut TestAppContext, name: &str) {
        self.step(cx, |window, cx| {
            let position = window.find_by_label(name).bounds().center();
            let down = MouseDownEvent {
                button: MouseButton::Left,
                position,
                click_count: 2,
                ..Default::default()
            };
            let up = MouseUpEvent {
                button: MouseButton::Left,
                position,
                click_count: 2,
                ..Default::default()
            };
            window.dispatch_event(PlatformInput::MouseDown(down), cx);
            window.dispatch_event(PlatformInput::MouseUp(up), cx);
        });
    }

    /// The close button of the window.
    fn close(&self, cx: &mut TestAppContext) {
        let window = cx.read(|cx| self.model.read(cx).window()).unwrap();
        cx.update_window(window, |_, window, cx| {
            self.model
                .update(cx, |model, cx| model.close_requested(window, cx));
        })
        .unwrap();
        cx.run_until_parked();
    }

    /// "완전히 끝내기" of the notification area.
    fn quit_from_tray(&self, cx: &mut TestAppContext) {
        cx.update(|cx| self.model.update(cx, |model, cx| model.quit_from_tray(cx)));
        cx.run_until_parked();
    }

    fn question(&self, cx: &mut TestAppContext) -> Option<Question> {
        cx.read(|cx| {
            let question = self.model.read(cx).question();
            question.map(|(_, question)| question.clone())
        })
    }

    fn start(&self, cx: &mut TestAppContext) {
        let since = std::time::SystemTime::now();
        self.backend.set_state(OAK, RunState::Running { since });
        cx.run_until_parked();
    }

    /// So many play now, as an open question has seen by then.
    fn plays(&self, cx: &mut TestAppContext, friends: usize) {
        self.backend.set_playing(friends);
        cx.executor().advance_clock(LOOKS);
        cx.run_until_parked();
    }

    fn stops(&self) -> usize {
        let calls = self.backend.calls();
        let stop = Call::Stop(OAK.into());
        calls.iter().filter(|call| **call == stop).count()
    }

    fn set_jobs(&self, cx: &mut TestAppContext, state: JobState) {
        let job = JobView {
            id: 1,
            title: "참나무".into(),
            step: Step::Download,
            done: 1,
            total: Some(2),
            state,
            server_id: None,
            warnings: Vec::new(),
        };
        self.backend.set_jobs(vec![job]);
        cx.run_until_parked();
    }
}

#[gpui_kit::test]
fn closing_the_window_asks_first_and_no_leaves_the_app(cx: &mut TestAppContext) {
    let run = launch(cx, one_server());
    run.backend.set_playing(3);

    run.close(cx);

    assert_eq!(run.question(cx), Some(Question::Friends(3)));
    assert!(run.has(cx, TITLE));
    assert!(run.has(cx, "3명의 접속이 끊깁니다."));
    assert_eq!(run.quits(), 0);
    run.click(cx, "취소");
    assert_eq!(run.question(cx), None);
    assert_eq!(run.quits(), 0);

    // And asked again the next time.
    run.close(cx);
    run.close(cx);
    run.click(cx, "끝내기");
    assert_eq!(run.quits(), 1);
    assert_eq!(run.question(cx), None, "asked once");
}

#[gpui_kit::test]
fn ending_from_the_tray_asks_before_the_servers_are_stopped(cx: &mut TestAppContext) {
    let run = launch(cx, one_server());
    run.start(cx);
    run.backend.set_playing(1);

    run.quit_from_tray(cx);

    assert_eq!(run.question(cx), Some(Question::Friends(1)));
    assert!(run.has(cx, "1명의 접속이 끊깁니다."));
    assert_eq!(run.stops(), 0, "not before the answer");
    run.click(cx, "끝내기");
    assert_eq!(run.stops(), 1);
}

#[gpui_kit::test]
fn a_close_that_stops_the_servers_asks_first(cx: &mut TestAppContext) {
    let backend = one_server();
    let mut settings = backend.settings_now();
    settings.close = CloseBehavior::StopServers;
    drop(backend.save_settings(settings));
    let run = launch(cx, backend);
    run.start(cx);
    run.backend.set_playing(2);

    run.close(cx);

    assert_eq!(run.question(cx), Some(Question::Friends(2)));
    assert_eq!(run.stops(), 0);
    run.click(cx, "끝내기");
    assert_eq!(run.stops(), 1);
}

#[gpui_kit::test]
fn staying_in_the_notification_area_asks_nothing(cx: &mut TestAppContext) {
    let run = launch(cx, one_server());
    run.start(cx);
    run.backend.set_playing(2);

    run.close(cx);

    assert!(!run.has_window(cx), "it stays as before");
    assert_eq!(run.question(cx), None);
    assert_eq!(run.quits(), 0);
}

#[gpui_kit::test]
fn without_friends_nothing_is_asked(cx: &mut TestAppContext) {
    let run = launch(cx, one_server());

    run.close(cx);

    assert_eq!(run.question(cx), None);
    assert_eq!(run.quits(), 1);
}

#[gpui_kit::test]
fn the_question_of_the_downloads_is_the_only_one(cx: &mut TestAppContext) {
    let run = launch(cx, one_server());
    run.set_jobs(cx, JobState::Active);
    run.backend.set_playing(2);

    run.quit_from_tray(cx);
    assert_eq!(run.question(cx), Some(Question::CancelDownloads));
    assert!(run.has(cx, "2명의 접속이 끊깁니다."));
    run.click(cx, "취소하고 끝내기");

    assert_eq!(run.question(cx), None, "not one after another");
}

#[gpui_kit::test]
fn the_question_of_the_downloads_says_nothing_of_friends_where_none_is_on(cx: &mut TestAppContext) {
    let run = launch(cx, one_server());
    run.set_jobs(cx, JobState::Active);

    run.quit_from_tray(cx);

    assert!(run.has(cx, "새로 만들던 서버는 지웁니다."));
    assert!(!run.has(cx, "0명의 접속이 끊깁니다."));
}

#[gpui_kit::test]
fn who_comes_while_the_end_is_asked_about_is_told_of(cx: &mut TestAppContext) {
    let run = launch(cx, one_server());
    run.set_jobs(cx, JobState::Active);
    run.quit_from_tray(cx);

    run.plays(cx, 1);
    assert!(run.has(cx, "1명의 접속이 끊깁니다."));
    run.plays(cx, 2);
    assert!(run.has(cx, "2명의 접속이 끊깁니다."));

    // Long enough there to be read: it is not asked again.
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(2));
    run.click(cx, "취소하고 끝내기");
    assert_eq!(run.question(cx), None);
}

#[gpui_kit::test]
fn the_end_is_asked_about_once_more_if_a_friend_has_just_come(cx: &mut TestAppContext) {
    let run = launch(cx, one_server());
    run.set_jobs(cx, JobState::Active);
    run.quit_from_tray(cx);

    run.backend.set_playing(1);
    run.click(cx, "취소하고 끝내기");

    assert_eq!(run.question(cx), Some(Question::CancelDownloads));
    assert!(run.has(cx, "1명의 접속이 끊깁니다."));
    // What was pressed for the one before is no answer to this one.
    run.click_second(cx, "취소하고 끝내기");
    assert_eq!(run.question(cx), Some(Question::CancelDownloads));
    cx.executor().advance_clock(mcsm_ui::tokens::motion::ARM);
    run.click_second(cx, "취소하고 끝내기");
    assert_eq!(run.question(cx), Some(Question::CancelDownloads));
    run.click(cx, "취소하고 끝내기");
    assert_eq!(run.question(cx), None, "only once more");
}

/// The answer is about those who were shown: one more, or another in their place, is
/// asked about once more, with a time of its own to read it.
#[gpui_kit::test]
fn the_end_is_asked_about_once_more_if_anybody_else_is_cut_off(cx: &mut TestAppContext) {
    for after in [&["Steve", "Alex"][..], &["Alex"]] {
        let run = launch(cx, one_server());
        run.backend.set_players(&["Steve"]);
        run.close(cx);
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(5));
        cx.run_until_parked();

        run.backend.set_players(after);
        run.click(cx, "끝내기");

        assert_eq!(run.quits(), 0, "{after:?}");
        assert!(matches!(run.question(cx), Some(Question::Friends(_))));
        let line = format!("{}명의 접속이 끊깁니다.", after.len());
        assert!(run.has(cx, &line), "{after:?}");
        run.click_second(cx, "끝내기");
        assert_eq!(run.quits(), 0, "it was pressed for the one before");
        cx.executor().advance_clock(mcsm_ui::tokens::motion::ARM);
        run.click(cx, "끝내기");
        assert_eq!(run.quits(), 1);
    }
}

/// Also where the question has said so, but only since a moment ago.
#[gpui_kit::test]
fn who_has_come_a_moment_ago_beside_another_is_asked_about_once_more(cx: &mut TestAppContext) {
    let run = launch(cx, one_server());
    run.backend.set_players(&["Steve"]);
    run.close(cx);
    run.backend.set_players(&["Steve", "Alex"]);
    cx.executor().advance_clock(LOOKS);
    cx.run_until_parked();
    assert!(run.has(cx, "2명의 접속이 끊깁니다."));
    run.click(cx, "끝내기");
    assert_eq!(run.quits(), 0);

    // Who goes is no reason to ask again.
    run.backend.set_players(&["Alex"]);
    cx.executor().advance_clock(mcsm_ui::tokens::motion::ARM);
    run.click(cx, "끝내기");
    assert_eq!(run.quits(), 1);
}

/// Only who is still there counts: who came and went is no reason to ask again.
#[gpui_kit::test]
fn who_came_and_went_is_not_asked_about(cx: &mut TestAppContext) {
    let run = launch(cx, one_server());
    run.backend.set_players(&["Steve"]);
    run.close(cx);
    for on in [&["Steve", "Alex"][..], &["Steve"]] {
        run.backend.set_players(on);
        cx.executor().advance_clock(LOOKS);
        cx.run_until_parked();
    }
    run.click(cx, "끝내기");
    assert_eq!(run.quits(), 1);
}

/// A start that was let in counts before the server says so, and the doors are open
/// again as long as it is asked.
#[gpui_kit::test]
fn a_start_that_is_not_seen_yet_is_asked_about(cx: &mut TestAppContext) {
    let run = launch(cx, one_server());
    run.backend.set_players(&["Steve"]);
    run.quit_from_tray(cx);
    run.backend.set_starting(OAK);

    run.click(cx, "끝내기");

    assert_eq!((run.quits(), run.stops()), (0, 0));
    assert!(run.question(cx).is_some());
    assert!(run.has(cx, "켜져 있는 서버 1개도 끕니다."));
    assert!(run.backend.lets_games_in() && !run.backend.refuses_starts());
    cx.executor().advance_clock(mcsm_ui::tokens::motion::ARM);
    run.click(cx, "끝내기");
    assert!(!run.backend.lets_games_in() && run.backend.refuses_starts());
}

/// The window is closed and servers are to run on: whatever starts meanwhile does, and
/// the app stays for it.
#[gpui_kit::test]
fn an_end_that_lets_servers_run_on_stops_none(cx: &mut TestAppContext) {
    for seen in [false, true] {
        for asked in [false, true] {
            let run = launch(cx, one_server());
            if asked {
                run.backend.set_players(&["Steve"]);
                run.close(cx);
                assert_eq!(run.question(cx), Some(Question::Friends(1)));
            }
            match seen {
                true => run.start(cx),
                false => run.backend.set_starting(OAK),
            }
            match asked {
                true => run.click(cx, "끝내기"),
                false => run.close(cx),
            }
            cx.run_until_parked();
            assert_eq!((run.quits(), run.stops()), (0, 0), "{seen} {asked}");
            assert_eq!(run.question(cx), None, "{seen} {asked}");
            assert!(!run.has_window(cx), "{seen} {asked}");
            assert!(run.backend.lets_games_in() && !run.backend.refuses_starts());
        }
    }
}

/// A server that was off when the end was asked about is not stopped by that answer.
#[gpui_kit::test]
fn a_server_that_starts_while_the_end_is_asked_about_is_asked_about(cx: &mut TestAppContext) {
    for downloads in [false, true] {
        let run = launch(cx, one_server());
        let yes = match downloads {
            true => "취소하고 끝내기",
            false => "끝내기",
        };
        run.backend.set_players(&["Steve"]);
        if downloads {
            run.set_jobs(cx, JobState::Active);
        }
        run.quit_from_tray(cx);
        assert!(!run.has(cx, "켜져 있는 서버 1개도 끕니다."));

        run.start(cx);
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(5));
        cx.run_until_parked();
        run.click(cx, yes);

        assert_eq!(run.stops(), 0, "{downloads}");
        assert!(run.question(cx).is_some());
        assert!(run.has(cx, "켜져 있는 서버 1개도 끕니다."));
        cx.executor().advance_clock(mcsm_ui::tokens::motion::ARM);
        run.click(cx, yes);
        assert_eq!(run.stops(), 1, "{downloads}");
    }
}

#[gpui_kit::test]
fn an_end_that_waited_for_downloads_asks_when_it_comes(cx: &mut TestAppContext) {
    let run = launch(cx, one_server());
    run.set_jobs(cx, JobState::Active);
    run.close(cx);
    assert!(!run.has_window(cx), "it stays for the download");
    run.backend.set_playing(1);

    run.set_jobs(cx, JobState::Done);

    assert!(run.has_window(cx), "brought back to ask");
    assert_eq!(run.question(cx), Some(Question::Friends(1)));
    assert_eq!(run.quits(), 0);
    run.click(cx, "취소");
    assert_eq!(run.quits(), 0);
    run.close(cx);
    run.click(cx, "끝내기");
    assert_eq!(run.quits(), 1);
}

#[gpui_kit::test]
fn a_link_that_cannot_be_read_is_told_at_the_start(cx: &mut TestAppContext) {
    let backend = one_server();
    backend.set_link_trouble(Error::Json {
        path: Default::default(),
        source: serde_json::Error::io(std::io::ErrorKind::InvalidData.into()),
    });

    let run = launch(cx, backend);

    let Some(Question::Failed { title, notices }) = run.question(cx) else {
        panic!("nothing was told: {:?}", run.question(cx));
    };
    assert_eq!(title, "초대 링크를 읽지 못했습니다");
    assert_eq!(notices.len(), 1);
    assert!(run.has(cx, "매니저가 저장해 둔 정보 파일을 읽을 수 없습니다."));
}

/// A launcher that is open is no player: closing does what it does without friends.
#[gpui_kit::test]
fn closing_asks_nothing_about_a_launcher_that_is_only_open(cx: &mut TestAppContext) {
    let run = launch(cx, one_server());
    run.backend.set_friends(1);

    run.close(cx);

    assert_eq!(run.question(cx), None);
    assert_eq!(run.quits(), 1);
}

#[gpui_kit::test]
fn the_tray_asks_nothing_about_a_launcher_that_is_only_open(cx: &mut TestAppContext) {
    let run = launch(cx, one_server());
    run.start(cx);
    run.backend.set_friends(1);

    run.quit_from_tray(cx);

    assert_eq!(run.question(cx), None, "a server is on and nobody is in");
    assert_eq!(run.stops(), 1);
}

#[gpui_kit::test]
fn the_question_of_the_downloads_says_nothing_of_a_launcher_that_is_only_open(
    cx: &mut TestAppContext,
) {
    let run = launch(cx, one_server());
    run.set_jobs(cx, JobState::Active);
    run.backend.set_friends(1);

    run.quit_from_tray(cx);

    assert_eq!(run.question(cx), Some(Question::CancelDownloads));
    assert!(!run.has(cx, "1명의 접속이 끊깁니다."));
    // One that is opened now is not news, too.
    run.backend.set_friends(2);
    run.click(cx, "취소하고 끝내기");
    assert_eq!(run.question(cx), None);
}

#[gpui_kit::test]
fn the_line_goes_with_the_last_who_plays(cx: &mut TestAppContext) {
    let run = launch(cx, one_server());
    run.set_jobs(cx, JobState::Active);
    run.backend.set_playing(1);
    run.quit_from_tray(cx);
    assert!(run.has(cx, "1명의 접속이 끊깁니다."));

    // Their launcher stays open.
    run.plays(cx, 0);
    assert!(!run.has(cx, "1명의 접속이 끊깁니다."));

    // And who comes while it stands is told of before the end.
    run.backend.set_playing(1);
    run.click(cx, "취소하고 끝내기");
    assert_eq!(run.question(cx), Some(Question::CancelDownloads));
    assert!(run.has(cx, "1명의 접속이 끊깁니다."));
}

/// From the decision on nobody gets into a game that the end would cut off, also while
/// it is waited for what is written. As long as it is not decided they do.
#[gpui_kit::test]
fn nobody_gets_into_a_game_once_the_end_is_decided(cx: &mut TestAppContext) {
    let run = launch(cx, one_server());
    run.backend.set_playing(1);
    run.close(cx);
    assert_eq!(run.question(cx), Some(Question::Friends(1)));
    assert!(run.backend.lets_games_in(), "it is only asked");
    run.click(cx, "취소");
    assert!(run.backend.lets_games_in());

    run.backend.set_playing(0);
    run.backend.hold_saves();
    cx.update(|cx| run.model.update(cx, |model, cx| model.toggle_fold(cx)));
    run.quit_from_tray(cx);
    assert_eq!(run.quits(), 0, "it is still written");
    assert!(!run.backend.lets_games_in());
}

/// Someone gets in while the question stands, and it is asked once more: until that is
/// answered they get in.
#[gpui_kit::test]
fn a_question_that_comes_again_lets_games_in(cx: &mut TestAppContext) {
    let run = launch(cx, one_server());
    run.set_jobs(cx, JobState::Active);
    run.quit_from_tray(cx);
    run.backend.set_playing(1);

    run.click(cx, "취소하고 끝내기");

    assert_eq!(run.question(cx), Some(Question::CancelDownloads));
    assert!(run.backend.lets_games_in());
}

#[gpui_kit::test]
fn a_shutdown_of_windows_that_is_called_off_lets_games_in_again(cx: &mut TestAppContext) {
    let run = launch(cx, one_server());
    run.start(cx);
    // What is written holds the end up.
    run.backend.hold_saves();
    cx.update(|cx| run.model.update(cx, |model, cx| model.toggle_fold(cx)));
    cx.update(|cx| run.model.update(cx, |model, cx| model.session_ending(cx)));
    run.backend.set_state(OAK, RunState::Stopped);
    cx.run_until_parked();
    assert_eq!(run.quits(), 0);
    assert!(!run.backend.lets_games_in());

    cx.update(|cx| {
        run.model
            .update(cx, |model, cx| model.session_cancelled(cx))
    });
    cx.run_until_parked();
    assert!(run.backend.lets_games_in());
}
