//! The work behind [플레이], over managers and hands that only remember what was asked
//! of them.

#[path = "work/fake.rs"]
mod fake;

use std::{path::PathBuf, sync::Arc, time::Duration};

use fake::*;
use mcsm_launcher::{
    Error,
    account::Out,
    backend::{Added, Reach},
    choices::Choices,
    desk::{Desk as _, Moved},
    fit::{self, Ask, Web},
    hands::Came,
    line::{Act, Big, Mark},
    shown::{Failed, Files, Goto, Login, Own, Shown, Stage, Step},
    start::Ended,
};
use mcsm_link::{NetError, Place, State};
use tokio::time::{Instant, sleep};

const GET: Big = Big::Get { early: false };
const EARLY: Big = Big::Get { early: true };

fn step(shown: &Shown) -> Option<Step> {
    shown.doing.as_ref().map(|doing| doing.step)
}

#[tokio::test(start_paused = true)]
async fn playing_does_one_thing_after_another_up_to_the_game() {
    let world = world().await;
    world.press("lab");
    world.called("go oli_friend").await;
    let calls = [
        "session",
        "pack lab",
        "plan lab",
        "sizes lab",
        "fit lab",
        "way lab",
        "loader lab",
        "ready lab to 127.0.0.1:5123",
        // Anew, right before the game.
        "session",
        "go oli_friend",
    ];
    assert_eq!(world.fake.took(), calls);
    world.rest().await;
    // Until its window is there it is being started, and nothing stops it.
    let line = world.line("lab");
    assert_eq!(line.big, Big::Busy("켜는 중"));
    assert!(line.acts.is_empty());
    assert!(world.now().playing.is_none());

    world.game(|look| look.window = true);
    let shown = world.until(|shown| shown.plays(&id("lab"))).await;
    assert_eq!(shown.doing, None);
    assert_eq!(world.line("lab").big, Big::Busy("게임 중"));
    assert_eq!(world.text("oak"), "‘모드 실험실’에서 게임 중");
    assert_eq!(shown.last, Some(id("lab")));
    world.rest().await;
    let choices = Choices::open(&world.paths).unwrap();
    assert_eq!(choices.last(), Some(&id("lab")));
}

#[tokio::test(start_paused = true)]
async fn the_game_starts_in_the_turn_of_its_folder() {
    let world = world().await;
    let folder = world.paths.games.join("lab");
    let turn = fit::turn(&folder).await;
    world.press("lab");
    world.called("ready lab to 127.0.0.1:5123").await;
    world.rest().await;
    assert!(!world.fake.calls().contains(&"go oli_friend".into()));
    drop(turn);
    world.fake.hold("go");
    world.called("go oli_friend").await;
    // And nobody else gets it until the game runs.
    let other = tokio::time::timeout(Duration::from_secs(1), fit::turn(&folder)).await;
    assert!(other.is_err());
    world.fake.let_on();
    fit::turn(&folder).await;
}

#[tokio::test(start_paused = true)]
async fn what_is_stopped_at_any_step_goes_on_nowhere() {
    for point in [
        "session", "pack", "plan", "sizes", "fit", "way", "loader", "ready",
    ] {
        let world = world().await;
        world.fake.hold(point);
        world.press("lab");
        let of = match point {
            "session" => "session".to_string(),
            "ready" => "ready lab to 127.0.0.1:5123".to_string(),
            point => format!("{point} lab"),
        };
        world.called(&of).await;
        world.rest().await;
        assert_eq!(world.line("lab").acts, [Act::Cancel], "{point}");
        world.work.act(&id("lab"), &Act::Cancel);
        assert_eq!(world.now().doing, None, "{point}");
        world.fake.let_on();
        sleep(Duration::from_secs(300)).await;
        let calls = world.fake.calls();
        assert!(
            !calls.contains(&"go oli_friend".into()),
            "{point}: {calls:?}"
        );
        let shown = world.now();
        assert!(shown.doing.is_none() && shown.playing.is_none(), "{point}");
        assert_eq!(world.line("lab").big, Big::Play, "{point}");
        assert_eq!(shown.of[&id("lab")].failed, None, "{point}");
        // It can be begun again.
        world.plays("lab").await;
    }
}

#[tokio::test(start_paused = true)]
async fn the_last_wait_before_the_game_can_be_stopped_too() {
    let world = world().await;
    let turn = fit::turn(&world.paths.games.join("lab")).await;
    world.press("lab");
    world.called("ready lab to 127.0.0.1:5123").await;
    world.rest().await;
    world.work.cancel();
    drop(turn);
    sleep(Duration::from_secs(60)).await;
    assert!(!world.fake.calls().contains(&"go oli_friend".into()));
    assert_eq!(Arc::strong_count(&world.fake.door), 1, "the door is shut");
}

#[tokio::test(start_paused = true)]
async fn stopping_before_the_game_is_told() {
    let world = world().await;
    world.fake.hold("plan");
    world.press("lab");
    world.called("plan lab").await;
    world.work.cancel();
    assert_eq!(world.notices(), ["게임 켜기를 취소했습니다"]);
    // Nothing is left to be stopped, and nothing more is told.
    world.work.cancel();
    assert_eq!(world.notices().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_game_that_is_being_started_is_not_stopped() {
    let world = world().await;
    world.fake.hold("go");
    world.press("lab");
    world.called("go oli_friend").await;
    world.work.cancel();
    assert_eq!(step(&world.now()), Some(Step::Starting));
    world.fake.let_on();
    world.game(|look| look.window = true);
    world.until(|shown| shown.plays(&id("lab"))).await;
    world.work.cancel();
    assert!(world.now().playing.is_some());
    assert!(world.notices().is_empty());
}

#[tokio::test(start_paused = true)]
async fn one_thing_is_done_at_a_time_and_a_second_press_is_none() {
    let world = world().await;
    let play = world.line("lab").big;
    world.fake.hold("fit");
    world.press("lab");
    // Of a double click, and of another server's button before it is drawn anew.
    world.work.press(&id("lab"), play);
    world.work.press(&id("oak"), play);
    world.called("fit lab").await;
    let line = world.line("oak");
    assert_eq!(line.text, "‘모드 실험실’ 받는 중");
    assert_eq!(line.acts, [Act::OpenServer(id("lab"))]);
    world.press("oak");
    world.fake.let_on();
    world.called("go oli_friend").await;
    let calls = world.fake.calls();
    assert_eq!(calls.iter().filter(|it| *it == "fit lab").count(), 1);
    assert!(!calls.iter().any(|call| call.ends_with("oak")), "{calls:?}");
}

#[tokio::test(start_paused = true)]
async fn the_first_time_is_agreed_to_and_told_with_its_whole_size() {
    let world = world_with(two(), |told| {
        let first = plan(Ask::First, 100 * MB, vec![[1; 64]]);
        told.plans.insert("lab".into(), first);
    })
    .await;
    assert_eq!(world.text("lab"), "파일 크기 확인 중");
    world.fake.hold("sizes");
    world.work.look(&id("lab"));
    world.called("sizes lab").await;
    let sent = "1개는 서버 주인이 보냄, ";
    let line = world.line("lab");
    assert_eq!(line.big, GET);
    assert_eq!(line.aside, format!("{sent}파일 크기 확인 중"));
    world.fake.let_on();
    world.rest().await;
    assert_eq!(world.line("lab").aside, format!("{sent}모두 528 MB"));
    // Nothing is fetched before.
    assert!(world.fake.told(|told| told.fits.is_empty()));

    world.fake.hold("fit");
    world.press("lab");
    world.called("fit lab").await;
    world.rest().await;
    let line = world.line("lab");
    assert_eq!(
        (line.big, &*line.text),
        (Big::Busy("받는 중"), "50 / 528 MB")
    );
    world.fake.let_on();
    world.fake.hold("ready");
    world.called("ready lab to 127.0.0.1:5123").await;
    world.rest().await;
    assert_eq!(world.text("lab"), "308 / 528 MB");
    world.fake.let_on();
    world.called("go oli_friend").await;
    assert_eq!(
        world.fake.told(|told| told.fits[0].from_host.clone()),
        [[1; 64]]
    );
    assert_eq!(world.now().fetched, [id("lab")]);
    world.work.saw_fetched();
    assert!(world.now().fetched.is_empty());
}

#[tokio::test(start_paused = true)]
async fn new_files_of_the_owners_are_asked_about_before_they_come() {
    let world = world().await;
    let new = plan(
        Ask::NewFromHost(vec!["눈싸움.jar".into()]),
        0,
        vec![[9; 64]],
    );
    world
        .fake
        .told(|told| told.plans.insert("lab".into(), new.clone()));
    // It was not known when [플레이] was pressed.
    assert_eq!(world.line("lab").big, Big::Play);
    world.press("lab");
    world.until(|shown| shown.doing.is_none()).await;
    world.rest().await;
    assert_eq!(
        (world.line("lab").big, &*world.text("lab")),
        (GET, "새 모드 1개")
    );
    assert!(world.fake.told(|told| told.fits.is_empty()));

    // Another one came in the meantime: that is not agreed to.
    let more = plan(new.ask.clone(), 0, vec![[9; 64], [8; 64]]);
    world
        .fake
        .told(|told| told.plans.insert("lab".into(), more));
    world.press("lab");
    world.until(|shown| shown.doing.is_none()).await;
    world.rest().await;
    assert!(world.fake.told(|told| told.fits.is_empty()));
    world.press("lab");
    world.called("go oli_friend").await;
}

#[tokio::test(start_paused = true)]
async fn a_press_on_a_button_that_is_another_by_now_is_no_answer() {
    let world = world_with(two(), |told| {
        told.plans.insert("lab".into(), plan(Ask::First, 0, vec![]));
    })
    .await;
    world.work.look(&id("lab"));
    world.rest().await;
    world.work.press(&id("lab"), Big::Play);
    world.work.press(&id("lab"), EARLY);
    assert_eq!(world.now().doing, None);
}

#[tokio::test(start_paused = true)]
async fn a_manager_that_cannot_tell_the_list_now_is_asked_again() {
    let world = world().await;
    let not_now = || vec![NetError::NotThere, NetError::NotThere];
    world.fake.told(|told| told.packs = not_now().into());
    world.press("lab");
    world.called("go oli_friend").await;
    let calls = world.fake.calls();
    assert_eq!(calls.iter().filter(|it| *it == "pack lab").count(), 3);
}

#[tokio::test(start_paused = true)]
async fn an_answer_belongs_to_the_server_it_was_asked_for() {
    let world = world_with(two(), |told| {
        told.plans
            .insert("lab".into(), plan(Ask::First, MB, vec![]));
        told.plans
            .insert("oak".into(), plan(Ask::First, 2 * MB, vec![]));
    })
    .await;
    world.fake.hold("pack");
    world.work.look(&id("lab"));
    world.called("pack lab").await;
    world.work.look(&id("oak"));
    world.fake.let_on();
    world.rest().await;
    assert_eq!(world.line("lab").aside, "모두 429 MB");
    assert_eq!(world.line("oak").aside, "모두 430 MB");
    // The same for what goes wrong with the work.
    world.fake.told(|told| {
        told.refusals
            .insert("fit", Box::new(|| mcsm_core::Error::Offline.into()));
    });
    world.press("lab");
    world.work.look(&id("oak"));
    world.until(|shown| shown.doing.is_none()).await;
    assert_eq!(world.text("lab"), "받다가 끊겼습니다");
    assert_eq!(world.text("oak"), "처음 받는 서버입니다");
}

#[tokio::test(start_paused = true)]
async fn an_older_look_does_not_write_over_a_newer_one() {
    let world = world_with(two(), |told| {
        told.kept = Some(pack());
        told.plans
            .insert("lab".into(), plan(Ask::First, MB, vec![]));
    })
    .await;
    world.fake.hold("sizes");
    world.work.look(&id("lab"));
    world.called("sizes lab").await;
    let nothing = plan(Ask::Nothing, 0, vec![]);
    world
        .fake
        .told(|told| told.plans.insert("lab".into(), nothing));
    world.work.look(&id("lab"));
    world.rest().await;
    world.fake.let_on();
    world.rest().await;
    assert_eq!(world.line("lab").big, Big::Play);
}

#[tokio::test(start_paused = true)]
async fn who_was_signed_out_meanwhile_signs_in_and_goes_on() {
    let world = world().await;
    world
        .fake
        .told(|told| told.sessions.push_back(Out::Expired));
    world.press("lab");
    world.until(|shown| shown.login != Login::In).await;
    let line = world.line("lab");
    assert_eq!(line.big, Big::SignIn);
    assert_eq!(line.text, "마이크로소프트 계정으로 로그인하세요");
    assert!(!world.fake.calls().contains(&"fit lab".into()));
    world.press("lab");
    // Without another press.
    world.called("go oli_friend").await;
    assert_eq!(world.notices(), ["oli_friend로 로그인했습니다"]);
    assert!(world.now().notices[0].front);
}

#[tokio::test(start_paused = true)]
async fn signing_in_for_another_server_starts_nothing() {
    let world = world().await;
    world
        .fake
        .told(|told| told.sessions.push_back(Out::Expired));
    world.press("lab");
    world.until(|shown| shown.login != Login::In).await;
    world.press("oak");
    world.until(|shown| shown.login == Login::In).await;
    world.rest().await;
    assert_eq!(world.now().doing, None);
}

#[tokio::test(start_paused = true)]
async fn an_account_that_cannot_be_asked_is_asked_again() {
    let world = world().await;
    world.fake.told(|told| told.sessions.push_back(Out::NoNet));
    world.press("lab");
    world.until(|shown| shown.doing.is_none()).await;
    assert_eq!(world.text("lab"), "로그인을 확인할 수 없습니다");
    world.work.act(&id("lab"), &Act::Again);
    world.called("go oli_friend").await;
}

#[tokio::test(start_paused = true)]
async fn the_managers_are_told_who_plays() {
    let world = world_with(two(), |told| told.player = None).await;
    assert_eq!(world.managers.took(), ["me nobody"]);
    assert_eq!(world.line("lab").big, Big::SignIn);
    world.press("lab");
    world.until(|shown| shown.login == Login::In).await;
    assert_eq!(world.managers.took(), ["me oli_friend"]);

    // The owner lets them in, and the line changes by itself.
    world
        .managers
        .change("lab", |server| server.let_in = Some(false));
    world.rest().await;
    assert!(world.text("lab").contains("화이트리스트"));
    world.work.act(&id("lab"), &Act::AskAgain);
    assert_eq!(world.managers.took(), ["me oli_friend"]);
    world
        .managers
        .change("lab", |server| server.let_in = Some(true));
    world.rest().await;
    assert!(!world.text("lab").contains("화이트리스트"));

    world.work.sign_out();
    let shown = world.until(|shown| shown.login == Login::Out(None)).await;
    assert_eq!(shown.player, None);
    assert_eq!(world.managers.took(), ["me nobody"]);
}

#[tokio::test(start_paused = true)]
async fn signing_in_can_be_stopped_and_begun_anew() {
    let world = world_with(two(), |told| told.player = None).await;
    world.fake.hold("sign_in");
    world.press("lab");
    world.called("sign_in").await;
    assert_eq!(world.now().login, Login::Asking);
    world.work.act(&id("lab"), &Act::StopSignIn);
    world.rest().await;
    assert_eq!(world.now().login, Login::Out(None));
    // Of two only the newer one is heard.
    world.press("lab");
    world.rest().await;
    world.work.act(&id("lab"), &Act::OpenBrowser);
    world.rest().await;
    assert_eq!(world.now().login, Login::Asking);
    world.fake.let_on();
    world.until(|shown| shown.login == Login::In).await;
    assert_eq!(world.notices().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn what_the_account_lacks_leads_to_its_page() {
    let world = world_with(two(), |told| {
        told.player = None;
        told.signs = [Err(Out::NoName), Err(Out::XboxRefused)].into();
    })
    .await;
    world.press("lab");
    world
        .until(|shown| shown.login == Login::Out(Some(Out::NoName)))
        .await;
    world.work.act(&id("lab"), &Act::OpenProfile);
    assert!(
        world
            .fake
            .took()
            .last()
            .unwrap()
            .starts_with("browse https://")
    );
    assert_eq!(world.line("lab").big, Big::SignIn);
    world.press("lab");
    world
        .until(|shown| shown.login == Login::Out(Some(Out::XboxRefused)))
        .await;
    // The page of another reason was not opened yet.
    assert_eq!(world.line("lab").big, Big::Dead);
}

#[tokio::test(start_paused = true)]
async fn nobody_signs_out_under_a_game() {
    let world = world().await;
    world.plays("lab").await;
    world.work.sign_out();
    world.rest().await;
    assert_eq!(world.now().login, Login::In);
}

#[tokio::test(start_paused = true)]
async fn how_a_game_ended_is_told_and_its_door_shut() {
    let world = world().await;
    world.plays("lab").await;
    assert_eq!(Arc::strong_count(&world.fake.door), 2, "the door is open");
    let report = Some(PathBuf::from("crash.txt"));
    world.ends(Ended::Failed { report }).await;
    assert_eq!(Arc::strong_count(&world.fake.door), 1);
    assert_eq!(world.text("lab"), "게임이 오류로 끝났습니다");
    assert_eq!(world.text("oak"), "3 / 20");
    let log = world.work.log(&id("lab")).await;
    assert_eq!(log, r#"lab Some("crash.txt") true"#);
    assert_eq!(world.work.log(&id("oak")).await, "oak None false");
    // The next one that ends well leaves nothing.
    world.fake.took();
    world.plays("lab").await;
    world.ends(Ended::Fine).await;
    assert_eq!(world.text("lab"), "3 / 20");
}

#[tokio::test(start_paused = true)]
async fn a_game_that_did_not_get_in_is_tried_again() {
    let world = world().await;
    world.plays("lab").await;
    world.game(|look| look.shut_out = Some(true));
    world.rest().await;
    assert_eq!(world.text("lab"), "서버에 들어가지 못했습니다");
    // One game at a time.
    world.fake.took();
    world.work.act(&id("lab"), &Act::Again);
    world.rest().await;
    assert!(world.fake.calls().is_empty());
    world.game(|look| look.shut_out = None);
    world.ends(Ended::Fine).await;
    assert_eq!(world.line("lab").acts, [Act::Again]);
    world.fake.took();
    world.work.act(&id("lab"), &Act::Again);
    world.called("go oli_friend").await;
}

#[tokio::test(start_paused = true)]
async fn a_server_that_goes_off_under_a_game_is_told() {
    let world = world().await;
    world.plays("lab").await;
    world.managers.change("lab", |server| {
        server.card.as_mut().unwrap().state = State::Off;
    });
    world.rest().await;
    assert_eq!(world.text("lab"), "서버가 꺼졌습니다");
}

#[tokio::test(start_paused = true)]
async fn a_port_of_another_program_is_told_by_its_name() {
    let world = world().await;
    world
        .fake
        .told(|told| told.taken = Some(Some("Discord.exe".into())));
    world.plays("lab").await;
    let line = world.line("lab");
    assert_eq!(line.text, "음성 채팅이 안 될 수 있습니다");
    assert_eq!(line.aside, "Discord.exe");
}

#[tokio::test(start_paused = true)]
async fn a_game_of_before_is_known_by_its_folder() {
    let world = world_with(two(), |told| {
        told.earlier = Some("oak".into());
    })
    .await;
    assert!(world.now().plays(&id("oak")));
    world.ends(Ended::Fine).await;
    assert_eq!(world.now().playing, None);
}

#[tokio::test(start_paused = true)]
async fn files_of_a_server_that_is_off_are_had_early() {
    let world = world_with(two(), |told| {
        told.plans
            .insert("lab".into(), plan(Ask::First, MB, vec![]));
    })
    .await;
    let set = |state| {
        world
            .managers
            .change("lab", |server| server.card.as_mut().unwrap().state = state);
    };
    set(State::Off);
    world.work.look(&id("lab"));
    world.rest().await;
    assert_eq!(world.line("lab").big, EARLY);
    world.press("lab");
    world.called("ready lab to nowhere").await;
    world.rest().await;
    assert_eq!(world.now().doing, None);
    assert!(!world.fake.calls().iter().any(|it| it.starts_with("go ")));
    assert_eq!(world.text("lab"), "서버가 꺼져 있습니다");
    // It is on: the button changes by itself.
    set(State::On);
    world.rest().await;
    assert_eq!(world.line("lab").big, Big::Play);
}

#[tokio::test(start_paused = true)]
async fn a_server_that_went_off_while_its_files_came_is_not_played_on() {
    let world = world().await;
    world.fake.hold("fit");
    world.press("lab");
    world.called("fit lab").await;
    world.managers.change("lab", |server| {
        server.card.as_mut().unwrap().state = State::Off;
    });
    world.rest().await;
    world.fake.let_on();
    world.until(|shown| shown.doing.is_none()).await;
    assert!(!world.fake.calls().contains(&"go oli_friend".into()));
    assert_eq!(world.text("lab"), "서버가 꺼져 있습니다");
}

#[tokio::test(start_paused = true)]
async fn under_a_game_only_the_files_of_the_server_come() {
    let world = world_with(two(), |told| {
        told.fitted = vec!["oak".into()];
        told.plans
            .insert("lab".into(), plan(Ask::First, MB, vec![]));
    })
    .await;
    world.plays("oak").await;
    world.fake.took();
    world.work.look(&id("lab"));
    world.rest().await;
    assert_eq!(world.line("lab").big, EARLY);
    world.press("lab");
    world.until(|shown| shown.doing.is_none()).await;
    world.rest().await;
    let calls = world.fake.took();
    assert!(calls.contains(&"fit lab".into()), "{calls:?}");
    assert!(!calls.iter().any(|it| it.starts_with("ready")), "{calls:?}");
    assert!(world.now().plays(&id("oak")));
    assert_eq!(world.text("lab"), "‘참나무 마을’에서 게임 중");
}

#[tokio::test(start_paused = true)]
async fn what_goes_wrong_is_told_by_its_kind() {
    use mcsm_core::Error as Core;
    type Case = (&'static str, fn() -> Error, fn(&Failed) -> bool);
    let cases: [Case; 11] = [
        (
            "fit",
            || Core::Offline.into(),
            |it| matches!(it, Failed::Broken(bytes) if bytes.total == 429 * MB),
        ),
        (
            "ready",
            || Core::HttpStatus(500).into(),
            |it| matches!(it, Failed::Broken(bytes) if bytes.done > 200 * MB),
        ),
        (
            "fit",
            || Core::DiskFull { need: Some(5) }.into(),
            |it| *it == Failed::Disk(Some(5)),
        ),
        (
            "fit",
            || Core::Exists { name: "x".into() }.into(),
            |it| *it == Failed::Files,
        ),
        (
            "loader",
            || Error::LoaderTooOld,
            |it| *it == Failed::LoaderTooOld,
        ),
        (
            "loader",
            || Error::LoaderDiffers("a.jar".into()),
            |it| *it == Failed::Differs("a.jar".into()),
        ),
        ("ready", || Error::BadFolder, |it| *it == Failed::Folder),
        ("go", || Error::TooLong, |it| *it == Failed::TooLong),
        ("go", || Error::GameOpen, |it| *it == Failed::GameOpen),
        ("way", || Error::Closed, |it| *it == Failed::Away),
        ("plan", || Core::BadPack.into(), |it| *it == Failed::Files),
    ];
    for (point, refuse, is_right) in cases {
        let world = world_with(two(), |told| {
            told.plans
                .insert("lab".into(), plan(Ask::First, MB, vec![]));
        })
        .await;
        world.work.look(&id("lab"));
        world.rest().await;
        world.fake.told(|told| {
            told.refusals.insert(point, Box::new(refuse));
        });
        world.press("lab");
        world.until(|shown| shown.doing.is_none()).await;
        world.rest().await;
        let failed = world.now().of[&id("lab")].failed.clone();
        let failed = failed.unwrap_or_else(|| panic!("nothing is told of {point}"));
        assert!(is_right(&failed), "{point}: {failed:?}");
        assert_eq!(world.line("lab").mark, Mark::Fail);
        // Pressed again it is tried again, and the room is looked at again.
        world.fake.told(|told| told.refusals.clear());
        if world.line("lab").acts == [Act::Again] {
            world.work.act(&id("lab"), &Act::Again);
            world.rest().await;
        }
        world.press("lab");
        world.called("go oli_friend").await;
    }
}

fn boss() -> Web {
    Web {
        title: "BossArena".into(),
        page: "https://www.curseforge.com/boss".into(),
        sha512: [7; 64],
        size: 30,
        must: true,
    }
}

async fn by_hand() -> World {
    let world = world_with(two(), |told| {
        told.fitted = vec!["lab".into(), "oak".into()];
        let mut plan = plan(Ask::Nothing, 0, vec![]);
        plan.by_hand.push(boss());
        told.plans.insert("lab".into(), plan);
        told.right.push("X:/right.jar".into());
    })
    .await;
    world.work.look(&id("lab"));
    world.rest().await;
    world
}

fn stage(world: &World) -> Option<Stage> {
    let hand = world.now().of[&id("lab")].hand.clone();
    hand.map(|hand| hand.stage)
}

fn came(path: &str, size: u64) -> Came {
    Came {
        path: path.into(),
        size,
    }
}

#[tokio::test(start_paused = true)]
async fn a_file_by_hand_is_told_only_once_it_is_the_right_one() {
    let world = by_hand().await;
    world.work.act(&id("lab"), &Act::OpenPage);
    world.called("browse https://www.curseforge.com/boss").await;
    assert_eq!(stage(&world), Some(Stage::Waiting));
    // Whichever server is looked at by then.
    world.work.look(&id("oak"));
    sleep(Duration::from_secs(5)).await;
    assert_eq!(stage(&world), Some(Stage::Waiting));
    // Another file of the same size.
    world
        .fake
        .told(|told| told.came.push(came("X:/other.jar", 30)));
    sleep(Duration::from_secs(3)).await;
    assert_eq!(stage(&world), Some(Stage::Missing));
    // It is looked for still.
    world
        .fake
        .told(|told| told.came.push(came("X:/right.jar", 30)));
    sleep(Duration::from_secs(3)).await;
    assert_eq!(stage(&world), Some(Stage::Came("X:/right.jar".into())));
    assert!(world.now().of[&id("oak")].hand.is_none());

    world.work.act(&id("lab"), &Act::PutIn);
    world.rest().await;
    assert_eq!(stage(&world), None);
    assert_eq!(world.line("lab").big, Big::Play);
}

#[tokio::test(start_paused = true)]
async fn a_file_by_hand_that_does_not_come_can_be_picked() {
    let world = by_hand().await;
    world.work.act(&id("lab"), &Act::OpenPage);
    sleep(Duration::from_secs(70)).await;
    assert_eq!(world.text("lab"), "받은 파일을 찾을 수 없습니다");
    world.work.put_in(&id("lab"), Some("X:/wrong.jar".into()));
    world.rest().await;
    assert_eq!(stage(&world), Some(Stage::Missing));
    world.work.put_in(&id("lab"), Some("X:/right.jar".into()));
    world.rest().await;
    assert_eq!(world.line("lab").big, Big::Play);
}

#[tokio::test(start_paused = true)]
async fn a_list_that_changes_under_the_page_is_looked_at_again() {
    let world = world().await;
    world.work.look(&id("lab"));
    world.rest().await;
    assert_eq!(world.line("lab").big, Big::Play);
    let new = plan(
        Ask::NewFromHost(vec!["눈싸움.jar".into()]),
        0,
        vec![[9; 64]],
    );
    world.fake.told(|told| told.plans.insert("lab".into(), new));
    world
        .managers
        .change("lab", |server| server.card.as_mut().unwrap().list = 2);
    world.rest().await;
    assert_eq!(world.text("lab"), "새 모드 1개");
}

#[tokio::test(start_paused = true)]
async fn what_is_turned_off_is_kept_and_counted_at_once() {
    let world = world_with(two(), |told| {
        let first = plan(Ask::First, 10 * MB, vec![]);
        told.plans.insert("lab".into(), first);
    })
    .await;
    world.work.look(&id("lab"));
    world.rest().await;
    assert_eq!(world.line("lab").aside, "모두 438 MB");
    let less = plan(Ask::First, 4 * MB, vec![]);
    world
        .fake
        .told(|told| told.plans.insert("lab".into(), less));
    world.fake.took();
    world.work.turn(&id("lab"), Place::Shader, "a.zip", false);
    assert!(
        world.now().of[&id("lab")]
            .own
            .is_off(Place::Shader, "a.zip")
    );
    world.rest().await;
    assert_eq!(world.line("lab").aside, "모두 432 MB");
    // Without asking the manager or the publishers again.
    assert_eq!(world.fake.took(), ["plan lab"]);
    let choices = Choices::open(&world.paths).unwrap();
    assert!(choices.of(&id("lab")).is_off(Place::Shader, "a.zip"));
    world.work.turn(&id("lab"), Place::Shader, "a.zip", true);
    assert_eq!(world.now().of[&id("lab")].own, Own::default());
}

#[tokio::test(start_paused = true)]
async fn what_is_turned_under_a_game_counts_from_the_next() {
    let world = world().await;
    world.plays("lab").await;
    world.work.turn(&id("lab"), Place::Mod, "a.jar", false);
    assert_eq!(world.notices(), ["다음 플레이부터 적용됩니다"]);
    world.work.turn(&id("oak"), Place::Mod, "a.jar", false);
    assert_eq!(world.notices().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn another_folder_has_to_be_empty_and_the_old_one_stays() {
    let world = world().await;
    let lab = id("lab");
    let set = |to: &str| world.work.set_folder(&lab, to.into());
    assert_eq!(set("X:/full").await, Moved::No);
    assert_eq!(world.now().of[&id("lab")].own.folder, None);
    assert_eq!(set("X:/new").await, Moved::LeftSome);
    assert_eq!(world.now().of[&id("lab")].folder, PathBuf::from("X:/new"));
    assert_eq!(set("X:/newer").await, Moved::Done);
    world.plays("lab").await;
    assert_eq!(set("X:/newest").await, Moved::No, "a game runs from it");
}

#[tokio::test(start_paused = true)]
async fn a_server_that_is_taken_out_can_be_put_back() {
    let world = world().await;
    world.work.take_out(&id("lab"), false);
    assert!(world.now().find(&id("lab")).is_none());
    assert!(world.now().find(&id("oak")).is_some());
    sleep(Duration::from_secs(60)).await;
    assert!(
        world
            .managers
            .took()
            .iter()
            .all(|it| !it.starts_with("remove"))
    );
    world.work.put_back(&id("lab"));
    assert!(world.now().find(&id("lab")).is_some());
    let order: Vec<_> = world.now().servers().map(|(id, ..)| id).collect();
    assert_eq!(order, [id("lab"), id("oak")]);
}

#[tokio::test(start_paused = true)]
async fn the_last_server_that_is_taken_out_takes_its_manager_along() {
    let world = world().await;
    world.managers.took();
    world.work.take_out(&id("lab"), false);
    world.work.take_out(&id("oak"), false);
    sleep(Duration::from_secs(5)).await;
    assert!(
        world.managers.took().is_empty(),
        "it can be taken back still"
    );
    sleep(Duration::from_secs(20)).await;
    assert_eq!(world.managers.took(), ["remove 1"]);
    world.rest().await;
    // The link brings all of them back.
    let choices = Choices::open(&world.paths).unwrap();
    assert!(!choices.of(&id("lab")).hidden);
}

#[tokio::test(start_paused = true)]
async fn a_launcher_that_ended_before_forgets_the_manager_the_next_time() {
    let world = world_after(
        two(),
        |_| {},
        |choices| {
            for name in ["lab", "oak"] {
                let hidden = Own {
                    hidden: true,
                    ..Own::default()
                };
                choices.set(&id(name), hidden);
            }
        },
    )
    .await;
    assert!(world.managers.took().contains(&"remove 1".to_string()));
}

#[tokio::test(start_paused = true)]
async fn a_folder_goes_to_the_bin_before_its_server_does() {
    let world = world().await;
    world.fake.told(|told| {
        let refuse = || Error::NotWritten;
        told.refusals.insert("to_bin", Box::new(refuse));
    });
    world.work.take_out(&id("lab"), true);
    world.rest().await;
    assert!(world.now().find(&id("lab")).is_some(), "it is there still");
    assert_eq!(
        world.notices(),
        ["게임 폴더를 휴지통으로 보내지 못했습니다"]
    );
    world.fake.told(|told| told.refusals.clear());
    world.work.take_out(&id("lab"), true);
    world.rest().await;
    assert!(world.now().find(&id("lab")).is_none());
    assert_eq!(world.notices()[1], "게임 폴더를 휴지통으로 보냈습니다");
}

#[tokio::test(start_paused = true)]
async fn a_server_that_is_played_on_stays() {
    let world = world().await;
    world.plays("lab").await;
    for bin in [false, true] {
        world.work.take_out(&id("lab"), bin);
    }
    world.rest().await;
    assert!(world.now().find(&id("lab")).is_some());
    assert!(!world.fake.calls().contains(&"to_bin lab".into()));
}

#[tokio::test(start_paused = true)]
async fn a_link_tells_what_came_of_it() {
    let world = world().await;
    let last = || world.now().notices.last().cloned().unwrap();
    let answers = |added| *world.managers.added.lock().unwrap() = added;
    answers(Added::Changed);
    world.work.add(invite(1, 2)).await.unwrap();
    assert_eq!(last().text, "초대 링크를 바꿨습니다");
    answers(Added::Same);
    world.work.add(invite(1, 2)).await.unwrap();
    assert_eq!((&*last().text, last().open), ("이미 있는 서버입니다", None));
    // The very link brings back what was taken out.
    world.work.take_out(&id("lab"), false);
    world.work.add(invite(1, 2)).await.unwrap();
    assert_eq!(last().text, "서버 1개를 추가했습니다");
    assert_eq!(last().open, Some(Goto::Server(id("lab"))));

    // That of another PC is told of once its servers are known.
    answers(Added::New);
    world.work.add(invite(2, 2)).await.unwrap();
    let count = world.now().notices.len();
    let mut other = manager(2, Vec::new());
    other.reach = Reach::Connecting;
    world.managers.list.send_modify(|list| list.push(other));
    world.rest().await;
    assert_eq!(world.now().notices.len(), count);
    let servers = || {
        vec![
            server("sky", "하늘섬", State::On),
            server("sea", "바다", State::On),
        ]
    };
    world
        .managers
        .list
        .send_modify(|list| list[1] = manager(2, servers()));
    world.rest().await;
    assert_eq!(last().text, "서버 2개를 추가했습니다");
    assert_eq!(last().open, Some(Goto::Home));
}

#[tokio::test(start_paused = true)]
async fn a_manager_that_is_away_is_looked_for_again() {
    let world = world().await;
    world.managers.took();
    let away = || {
        world.managers.list.send_modify(|list| {
            list[0].reach = Reach::Away;
            for server in &mut list[0].servers {
                server.card = None;
            }
        });
    };
    world.fake.told(|told| told.offline = true);
    away();
    world.rest().await;
    assert_eq!(world.text("lab"), "인터넷에 연결되어 있지 않습니다");
    world.fake.told(|told| told.offline = false);
    sleep(Duration::from_secs(10)).await;
    assert_eq!(world.text("lab"), "서버 주인의 PC에 연결할 수 없습니다");
    world.work.act(&id("lab"), &Act::Again);
    world.rest().await;
    assert_eq!(world.managers.took(), ["again 1"]);
}

#[tokio::test(start_paused = true)]
async fn the_door_of_a_game_is_not_shut_by_looking_again() {
    let world = world().await;
    world.plays("lab").await;
    world.managers.took();
    world
        .managers
        .list
        .send_modify(|list| list[0].reach = Reach::Away);
    world.rest().await;
    for server in ["lab", "oak"] {
        world.work.act(&id(server), &Act::Again);
    }
    world.rest().await;
    assert!(world.managers.took().is_empty());
}

#[tokio::test(start_paused = true)]
async fn the_time_that_is_left_is_told_after_a_while() {
    let world = world_with(two(), |told| {
        told.plans.insert("lab".into(), plan(Ask::First, 0, vec![]));
    })
    .await;
    world.work.look(&id("lab"));
    world.rest().await;
    let began = Instant::now();
    world.fake.hold("loader");
    world.press("lab");
    world.called("loader lab").await;
    sleep(Duration::from_secs(20)).await;
    world.fake.let_on();
    world.fake.hold("ready");
    world.called("ready lab to 127.0.0.1:5123").await;
    world.rest().await;
    let Some(Step::Fetching(bytes)) = step(&world.now()) else {
        panic!("{:?}", world.now().doing);
    };
    assert_eq!((bytes.done, bytes.total), (208 * MB, 428 * MB));
    let left = bytes.left.unwrap().as_secs_f64();
    let expected = began.elapsed().as_secs_f64() * 220. / 208.;
    assert!((left - expected).abs() < 3., "{left} of {expected}");
}

#[tokio::test(start_paused = true)]
async fn the_end_of_the_launcher_stops_the_work_and_no_game() {
    let world = world().await;
    world.fake.hold("fit");
    world.press("lab");
    world.called("fit lab").await;
    world.work.turn(&id("oak"), Place::Mod, "a.jar", false);
    world.work.close().await;
    world.fake.let_on();
    world.rest().await;
    assert!(!world.fake.calls().contains(&"way lab".into()));
    let choices = Choices::open(&world.paths).unwrap();
    assert!(choices.of(&id("oak")).is_off(Place::Mod, "a.jar"));
}

#[tokio::test(start_paused = true)]
async fn what_is_kept_of_a_list_is_there_before_its_manager_is() {
    let world = world_with(two(), |told| {
        told.kept = Some(pack());
        told.fitted = vec!["lab".into()];
    })
    .await;
    let of = world.now().of[&id("lab")].clone();
    assert!(of.pack.is_some() && of.fitted);
    assert_eq!(of.files, Files::Unknown);
    assert_eq!(world.line("lab").big, Big::Play);
}
