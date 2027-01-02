//! The work behind [플레이], over managers and hands that only remember what was asked
//! of them.

#[expect(dead_code, reason = "the tests of the backend use the rest")]
mod common;
#[path = "work/fake.rs"]
mod fake;

use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, SystemTime},
};

use fake::*;
use mcsm_core::layout::{Item, Layout, LayoutChange, LayoutStore, Spot};
use mcsm_launcher::{
    Error,
    account::Out,
    backend::{Added, Backend as _, Manager, Reach, Real, Server},
    choices::Choices,
    desk::{Desk as _, Moved, OnDisk},
    fit::{self, Ask, Lacks, Web},
    hands::Tells,
    line::{Act, Big, Line, Mark, line},
    logs::Why as Reason,
    own::{At, Why},
    paths::Paths,
    shown::{Failed, Files, Goto, Id, Login, Own, Shown, Stage, Step},
    start::Ended,
    work::Work,
};
use mcsm_link::{Invite, Net, NetError, Place, State};
use mcsm_ui::web::Downloads as _;
use tokio::time::{Instant, sleep, timeout};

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
        "loader lab",
        "ready lab",
        // Anew, right before the game, and only then the way.
        "session",
        "way lab",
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
    assert_eq!(world.text("oak"), "'모드 실험실'에서 게임 중");
    assert_eq!(shown.last, Some(id("lab")));
    world.rest().await;
    let choices = Choices::open(&world.paths).unwrap();
    assert_eq!(choices.last(), Some(&id("lab")));
}

#[tokio::test(start_paused = true)]
async fn where_the_server_changed_nothing_the_folder_is_looked_at_once() {
    let settled = || fit::Plan {
        settled: true,
        ..fake::plan(Ask::Nothing, 0, Vec::new())
    };
    // Whether something was turned meanwhile, and whether the fit changed something.
    for (moved, same, fits, looks) in [(false, true, 0, 1), (true, true, 1, 1), (true, false, 1, 2)]
    {
        let world = world().await;
        world.fake.told(|told| {
            told.plans.insert("lab".into(), settled());
            (told.moved, told.same) = (moved, same);
        });
        world.press("lab");
        world.called("go oli_friend").await;
        let done = world.fake.told(|told| (told.fits.len(), told.followed));
        assert_eq!(done, (fits, looks), "{moved} {same}");
    }
}

#[tokio::test(start_paused = true)]
async fn the_settings_are_set_before_the_game_and_taken_once_it_has_ended() {
    let world = world().await;
    world.plays("lab").await;
    let around = || world.fake.told(|told| told.around.clone());
    assert_eq!(around(), ["before lab lab", "go"]);
    world.ends(Ended::Fine).await;
    assert_eq!(around(), ["before lab lab", "go", "ended"]);
}

#[tokio::test(start_paused = true)]
async fn the_settings_of_a_game_of_before_are_taken_too() {
    let world = world_with(two(), |told| {
        told.earlier = Some("oak".into());
    })
    .await;
    world.ends(Ended::Fine).await;
    assert_eq!(world.fake.told(|told| told.around.clone()), ["ended"]);
}

#[tokio::test(start_paused = true)]
async fn at_the_start_the_store_is_tidied_by_what_the_launcher_has() {
    let folder = PathBuf::from(r"D:\games\lab");
    let chosen = folder.clone();
    let choose = move |choices: &mut Choices| {
        let of_lab = Own {
            folder: Some(chosen),
            ..Own::default()
        };
        choices.set(&id("lab"), of_lab);
        let out = Own {
            hidden: true,
            ..Own::default()
        };
        choices.set(&id("oak"), out);
    };
    let world = world_after(two(), |_| {}, choose).await;
    let lab = id("lab").host;
    let had = fit::Had {
        kept: vec![(lab, "lab".to_string())],
        folders: vec![(lab, "lab".to_string(), folder)],
    };
    assert_eq!(world.fake.told(|told| told.tidied.clone()), [(had, false)]);
}

#[tokio::test(start_paused = true)]
async fn the_store_is_not_tidied_under_a_game_of_before() {
    let world = world_with(two(), |told| {
        told.earlier = Some("oak".into());
    })
    .await;
    let tidied = world.fake.told(|told| told.tidied.clone());
    assert!(tidied.iter().all(|(_, busy)| *busy), "{tidied:?}");
    assert_eq!(tidied.len(), 1);
}

#[tokio::test(start_paused = true)]
async fn the_game_starts_in_the_turn_of_its_folder() {
    let world = world().await;
    let folder = world.paths.games.join("lab");
    let turn = fit::turn(&folder).await;
    world.press("lab");
    world.called("ready lab").await;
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
    world.called("ready lab").await;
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
    world.work.press(&id("lab"), play, None);
    world.work.press(&id("oak"), play, None);
    world.called("fit lab").await;
    let line = world.line("oak");
    assert_eq!(line.text, "'모드 실험실' 받는 중");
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
    assert_eq!(
        line.big,
        Big::Sizing { early: false },
        "nobody agrees to a size that is not told"
    );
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
    world.called("ready lab").await;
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
    world.work.press(&id("lab"), Big::Play, None);
    world
        .work
        .press(&id("lab"), EARLY, world.now().consent(&id("lab")).as_ref());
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
    // The look at lab ended with its page.
    assert_eq!(world.line("lab").aside, "");
    assert_eq!(world.line("oak").aside, "모두 430 MB");
    world.work.look(&id("lab"));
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
    assert_eq!(line.text, "마인크래프트를 산 계정으로 로그인하세요");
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
    assert_eq!(
        world.text("lab"),
        "인터넷이 안 돼 로그인을 확인할 수 없습니다"
    );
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
    world.managers.change("lab", |server| {
        server.card.as_mut().unwrap().let_in = Some(false)
    });
    world.rest().await;
    assert!(world.text("lab").contains("들여보내지 않았습니다"));
    assert_eq!(world.line("lab").acts, [Act::CopyName]);
    world.managers.change("lab", |server| {
        server.card.as_mut().unwrap().let_in = Some(true)
    });
    world.rest().await;
    assert!(!world.text("lab").contains("들여보내지 않았습니다"));

    world.work.sign_out();
    let shown = world.until(|shown| shown.login == Login::Out(None)).await;
    assert_eq!(shown.player, None);
    assert_eq!(world.managers.took(), ["me nobody"]);
}

/// The friend took the last server out, and its manager is being forgotten as a link of
/// it comes from outside.
#[tokio::test(start_paused = true)]
async fn a_link_from_outside_does_not_bring_back_what_is_being_taken_out() {
    let servers = vec![server("lab", "모드 실험실", State::On)];
    let world = world_with(vec![manager(1, servers)], |_| ()).await;
    *world.managers.slow.lock().unwrap() = Duration::from_secs(5);
    assert!(world.work.take_out(&id("lab"), None));
    let removing = async {
        while !world
            .managers
            .calls
            .lock()
            .unwrap()
            .contains(&"remove 1".into())
        {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    };
    timeout(Duration::from_secs(600), removing).await.unwrap();
    assert!(!world.managers.list.borrow().is_empty());
    let known = timeout(Duration::from_secs(600), world.work.add_known(invite(1, 9))).await;
    assert!(!known.unwrap().unwrap(), "it was added without a yes");
    world.rest().await;
    assert!(world.work.shown().borrow().managers.is_empty());
}

/// What a manager said of one player is nothing it said of the next.
#[tokio::test(start_paused = true)]
async fn whether_one_is_let_in_is_not_known_of_another_player_until_it_is_told() {
    let world = world_with(two(), |told| {
        told.player = Some(player("oli_friend"));
        told.signs = [Ok(player("oli_other"))].into();
    })
    .await;
    let let_in = |let_in: bool| {
        world.managers.change("lab", |server| {
            server.card.as_mut().unwrap().let_in = Some(let_in)
        });
    };
    let known = || {
        let shown = world.work.shown().borrow().clone();
        let (_, server) = shown.find(&id("lab")).unwrap();
        server.card.as_ref().unwrap().let_in
    };
    let_in(false);
    world.rest().await;
    assert_eq!(known(), Some(false));

    world.work.sign_out();
    world.until(|shown| shown.login == Login::Out(None)).await;
    assert_eq!(known(), None);
    world.work.sign_in();
    world.until(|shown| shown.login == Login::In).await;
    assert_eq!(known(), None);
    // Something else of the manager changes: that is still told for the one before.
    world.managers.change("lab", |server| {
        server.card.as_mut().unwrap().online = 9;
    });
    world.rest().await;
    assert_eq!(known(), None);
    assert!(!world.text("lab").contains("들여보내지 않았습니다"));

    world.managers.list.send_modify(|list| {
        list[0].told_for = Some(player("oli_other"));
    });
    world.rest().await;
    assert_eq!(known(), Some(false));
}

/// What a manager tells by itself can be missed: it is asked anew whenever the friend
/// may want to know, and nothing is pressed for that.
#[tokio::test(start_paused = true)]
async fn the_managers_are_asked_anew_who_is_let_in_at_each_such_moment() {
    let world = world().await;
    let asked = || {
        let asked = world.managers.took();
        asked.iter().filter(|one| *one == "me oli_friend").count()
    };
    asked();
    // The page of a server is opened.
    world.work.look(&id("lab"));
    assert_eq!(asked(), 1, "a page");
    // The window comes to the front, from the tray or from behind another.
    world.work.window_shown();
    assert_eq!(asked(), 1, "the window is opened");
    world.work.fronted(true);
    assert_eq!(asked(), 1, "the window is in front");
    // [닉네임 복사]: the owner is about to be told the name.
    world.work.act(&id("lab"), &Act::CopyName);
    assert_eq!(asked(), 1, "the name is copied");
    // The PC has slept.
    let second = Duration::from_secs(1);
    world
        .fake
        .told(|told| told.clocks = (60 * second, 5 * second));
    sleep(6 * second).await;
    assert_eq!(asked(), 1, "the PC slept");
}

/// As long as the line is seen that says the friend is not let in.
#[tokio::test(start_paused = true)]
async fn while_the_friend_is_seen_not_to_be_let_in_it_is_asked_every_ten_seconds() {
    let world = world().await;
    let asked = || {
        let asked = world.managers.took();
        asked.iter().filter(|one| *one == "me oli_friend").count()
    };
    let let_in = |let_in: Option<bool>| {
        world.managers.change("lab", |server| {
            server.card.as_mut().unwrap().let_in = let_in
        });
    };
    world.work.fronted(true);
    world.work.look(&id("lab"));
    world.rest().await;
    asked();
    // Nothing stands in the way: nothing is asked.
    sleep(Duration::from_secs(30)).await;
    assert_eq!(asked(), 0);
    let_in(Some(false));
    world.rest().await;
    sleep(Duration::from_secs(30)).await;
    assert_eq!(asked(), 3);
    // Not behind another window or made small, and not in the tray.
    world.work.fronted(false);
    sleep(Duration::from_secs(30)).await;
    assert_eq!(asked(), 0);
    world.work.fronted(true);
    assert_eq!(asked(), 1);
    world.work.leave(true);
    sleep(Duration::from_secs(30)).await;
    assert_eq!(asked(), 0);
    // Let in, the friend can play, and nothing begins before they press.
    world.work.look(&id("lab"));
    let_in(Some(true));
    world.rest().await;
    assert_eq!(world.line("lab").big, Big::Play);
    assert_eq!(world.now().doing, None);
    asked();
    sleep(Duration::from_secs(30)).await;
    assert_eq!(asked(), 0);
    assert_eq!(world.now().doing, None);
    assert_eq!(count(&world, "fit lab"), 0);
    assert_eq!(count(&world, "go oli_friend"), 0);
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

/// The browser is opened anew just as the sign-in before it comes to its end.
#[tokio::test(start_paused = true)]
async fn the_end_of_an_older_sign_in_does_not_hide_a_newer_one() {
    let world = world_with(two(), |told| told.player = None).await;
    world.fake.hold("sign_in");
    world.press("lab");
    world.called("sign_in").await;
    let (work, fake) = (world.work.clone(), world.fake.clone());
    let once = std::sync::atomic::AtomicBool::new(false);
    let again = move || {
        if !once.swap(true, std::sync::atomic::Ordering::SeqCst) {
            fake.hold("sign_in");
            work.act(&id("lab"), &Act::OpenBrowser);
        }
    };
    *world.managers.on_me.lock().unwrap() = Some(Box::new(again));
    world.fake.let_on();
    world.rest().await;
    // The newer one still asks, with its buttons.
    assert_eq!(world.now().login, Login::Asking);
    assert_eq!(world.line("lab").acts, [Act::OpenBrowser, Act::StopSignIn]);
    world.fake.let_on();
    world.until(|shown| shown.login == Login::In).await;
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

/// Each page is that of what the line asks for.
#[tokio::test(start_paused = true)]
async fn each_reason_of_xbox_opens_its_own_page() {
    for (out, act, page) in [
        (Out::NoXbox, Act::OpenXbox, "https://www.xbox.com/"),
        (Out::Age, Act::OpenXbox, "https://www.xbox.com/"),
        (
            Out::Child,
            Act::OpenFamily,
            "https://account.microsoft.com/family/",
        ),
    ] {
        let world = world_with(two(), |told| {
            told.player = None;
            told.signs = [Err(out)].into();
        })
        .await;
        world.press("lab");
        world
            .until(|shown| shown.login == Login::Out(Some(out)))
            .await;
        world.fake.took();
        assert_eq!(world.line("lab").acts, std::slice::from_ref(&act));
        world.work.act(&id("lab"), &act);
        assert_eq!(world.fake.took(), [format!("browse {page}")]);
        // Signing in anew comes next.
        assert_eq!(world.line("lab").big, Big::SignIn);
    }
}

#[tokio::test(start_paused = true)]
async fn who_has_the_game_by_game_pass_is_told_what_to_do_first() {
    let world = world_with(two(), |told| {
        told.player = None;
        told.signs = [Err(Out::NotOwned)].into();
    })
    .await;
    world.press("lab");
    world
        .until(|shown| shown.login == Login::Out(Some(Out::NotOwned)))
        .await;
    world.fake.took();
    world.work.act(&id("lab"), &Act::GamePass);
    assert_eq!(world.fake.took(), [""; 0], "no page is opened");
    let text = "마인크래프트 앱을 한 번 켠 뒤 다시 로그인하세요";
    assert_eq!(world.text("lab"), text);
    assert_eq!(world.line("lab").big, Big::SignIn);
}

/// The browser is in front then, and the launcher has something to say.
#[tokio::test(start_paused = true)]
async fn the_window_comes_to_the_front_also_where_nobody_was_signed_in() {
    let world = world_with(two(), |told| {
        told.player = None;
        told.signs = [Err(Out::NotSignedIn), Err(Out::NotOwned)].into();
    })
    .await;
    for out in [Out::NotSignedIn, Out::NotOwned] {
        let before = world.now().notices.len();
        world.work.sign_in();
        world
            .until(|shown| shown.login == Login::Out(Some(out)))
            .await;
        let notices = world.now().notices;
        assert_eq!(notices.len(), before + 1);
        let last = notices.last().unwrap();
        // The line says why.
        assert!(last.front && last.text.is_empty());
    }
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
    let text = "게임이 오류로 끝났습니다. 서버 주인에게 기록을 보내 주세요";
    assert_eq!(world.text("lab"), text);
    assert_eq!(world.text("oak"), "3 / 20");
    let log = world.work.log(&id("lab")).await;
    let ran = r#"lab Some("crash.txt") true Some("oli_friend") ["127.0.0.1"]"#;
    assert_eq!(log, ran);
    assert_eq!(world.work.log(&id("oak")).await, "");
    // Only a part of it is passed on.
    let sent = world.work.log_to_send(&id("lab")).await;
    assert_eq!(sent, format!("to send: {ran}"));
    assert_eq!(world.work.log_to_send(&id("oak")).await, "");
    // It is that of the run, wherever the next one is.
    world.work.set_folder(&id("lab"), "X:/new".into()).await;
    assert_eq!(world.work.log(&id("lab")).await, ran);
    // The next one that ends well leaves nothing.
    world.fake.took();
    world.plays("lab").await;
    world.ends(Ended::Fine).await;
    assert_eq!(world.text("lab"), "3 / 20");
}

/// It says itself what stands in its way, and that is not the owner's to see to.
#[tokio::test(start_paused = true)]
async fn why_a_game_failed_is_told_where_it_says_so() {
    for (why, failed) in [
        (Reason::Graphics, Failed::Graphics),
        (Reason::Memory, Failed::Memory),
    ] {
        let world = world().await;
        world.fake.told(|told| told.why = Some(why));
        world.plays("lab").await;
        world.ends(Ended::Failed { report: None }).await;
        assert_eq!(world.now().of[&id("lab")].failed, Some(failed.clone()));
        // Also of a server that was not listed for a moment.
        let list = world.managers.list.borrow().clone();
        unlist(&world, "lab");
        world.rest().await;
        assert!(!is_kept(&world, "lab"));
        world.managers.list.send_replace(list);
        world.rest().await;
        assert_eq!(world.now().of[&id("lab")].failed, Some(failed));
        world.fake.took();
        world.work.act(&id("lab"), &Act::UpdateWindows);
        assert_eq!(world.fake.took(), ["windows Updates"]);
        // One that ends well was not asked.
        world.plays("lab").await;
        world.ends(Ended::Fine).await;
        assert_eq!(world.now().of[&id("lab")].failed, None);
    }
}

/// The first start of a loader takes minutes, in which nothing is seen.
#[tokio::test(start_paused = true)]
async fn a_game_that_is_long_in_coming_is_told_to_take_its_time() {
    let world = world().await;
    world.press("lab");
    world.called("go oli_friend").await;
    sleep(Duration::from_secs(25)).await;
    assert_eq!(world.text("lab"), "게임 켜는 중");
    sleep(Duration::from_secs(6)).await;
    let text = "게임 켜는 중. 처음에는 몇 분 걸립니다";
    assert_eq!(world.text("lab"), text);
    world.game(|look| look.window = true);
    world.until(|shown| shown.plays(&id("lab"))).await;
}

/// A virus scanner holds a new file for a moment, and some for good.
#[tokio::test(start_paused = true)]
async fn a_file_that_another_program_holds_is_tried_again_by_itself() {
    fn held(times: usize) -> impl Fn() -> Error + Send {
        let left = std::sync::atomic::AtomicUsize::new(times);
        move || {
            let at = left.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
            // Denied, in use, and taken by the scanner.
            let source = std::io::Error::from_raw_os_error([5, 32, 225][at % 3]);
            let path = "X:/java.exe".into();
            mcsm_core::Error::Io { path, source }.into()
        }
    }
    let text = "다른 프로그램이 파일을 막았습니다. 백신을 확인하세요";
    for point in ["plan", "fit", "loader", "ready", "go"] {
        let world = world().await;
        world.fake.told(|told| {
            told.refusals.insert(point, Box::new(held(900)));
        });
        world.press("lab");
        world
            .called(&match point {
                "go" => "go oli_friend".to_string(),
                _ => format!("{point} lab"),
            })
            .await;
        sleep(Duration::from_secs(1)).await;
        assert!(world.now().doing.is_some(), "{point}: it is not given up");
        world.fake.told(|told| told.refusals.clear());
        world.game(|look| look.window = true);
        world.until(|shown| shown.plays(&id("lab"))).await;

        // One that stays is told, and can be tried again.
        let world = world_with(two(), |told| {
            told.fitted = vec!["lab".into(), "oak".into()];
            told.refusals.insert(point, Box::new(held(900)));
        })
        .await;
        world.press("lab");
        world.until(|shown| shown.doing.is_none()).await;
        world.rest().await;
        assert_eq!(world.text("lab"), text, "{point}");
        world.fake.told(|told| told.refusals.clear());
        world.work.look(&id("lab"));
        world.work.act(&id("lab"), &Act::Again);
        world.rest().await;
        assert_eq!(world.line("lab").big, Big::Play, "{point}");
    }
    // What was only looked at says so too.
    let world = world_with(two(), |told| {
        told.refusals.insert("plan", Box::new(held(900)));
    })
    .await;
    world.work.look(&id("lab"));
    sleep(Duration::from_secs(20)).await;
    assert_eq!(world.text("lab"), text);
    world.fake.told(|told| told.refusals.clear());
    world.work.act(&id("lab"), &Act::Again);
    sleep(Duration::from_secs(20)).await;
    assert_eq!(world.line("lab").mark, Mark::Players);
}

/// All that comes is held against what there is, and not one file after another.
#[tokio::test(start_paused = true)]
async fn a_full_disk_is_told_before_anything_comes_and_by_what_lacks() {
    let world = world_with(two(), |told| {
        told.plans
            .insert("lab".into(), plan(Ask::First, MB, vec![]));
        told.free = Some(29 * MB);
    })
    .await;
    world.work.look(&id("lab"));
    world.rest().await;
    world.fake.took();
    world.press("lab");
    world.until(|shown| shown.doing.is_none()).await;
    world.rest().await;
    // 429 MB come.
    let failed = |world: &World| world.now().of[&id("lab")].failed.clone();
    assert_eq!(failed(&world), Some(Failed::Disk(Some(400 * MB))));
    assert!(!world.fake.calls().contains(&"fit lab".to_string()));
    world.fake.took();
    world.work.act(&id("lab"), &Act::FreeSpace);
    assert_eq!(world.fake.took(), ["windows Storage"]);
    // It got full meanwhile: that names the size of one file, and not what lacks.
    world.fake.told(|told| {
        told.free = None;
        let full = || mcsm_core::Error::DiskFull { need: Some(5) }.into();
        told.refusals.insert("ready", Box::new(full));
    });
    world.press("lab");
    world.until(|shown| shown.doing.is_none()).await;
    world.rest().await;
    assert_eq!(failed(&world), Some(Failed::Disk(None)));
}

/// Another version of the game, or the same one after the manager was away, is one
/// that may be tried.
#[tokio::test(start_paused = true)]
async fn a_loader_that_is_too_old_is_told_until_the_server_has_another_game() {
    let world = world().await;
    world.fake.told(|told| {
        told.refusals
            .insert("loader", Box::new(|| Error::LoaderTooOld));
    });
    world.press("lab");
    world.until(|shown| shown.doing.is_none()).await;
    world.rest().await;
    assert_eq!(world.line("lab").big, Big::Dead);
    world.fake.told(|told| told.refusals.clear());
    world
        .managers
        .change("lab", |server| has_game_of(server, "26.4.2"));
    world.rest().await;
    assert_eq!(world.line("lab").big, Big::Play);
}

#[tokio::test(start_paused = true)]
async fn a_game_that_did_not_get_in_is_tried_again() {
    let world = world().await;
    world.plays("lab").await;
    world.game(|look| look.shut_out = Some(true));
    world.rest().await;
    assert_eq!(world.text("lab"), "서버에 들어가지 못했습니다");
    assert!(world.line("lab").acts.is_empty());
    // One game at a time.
    world.fake.took();
    world.work.act(&id("lab"), &Act::Again);
    world.rest().await;
    assert_eq!(count(&world, "go oli_friend"), 0);
    world.game(|look| look.shut_out = None);
    world.ends(Ended::Fine).await;
    assert!(world.line("lab").acts.is_empty());
    world.fake.took();
    world.press("lab");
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
    let text = "Discord.exe 때문에 음성 채팅이 안 될 수 있습니다. 끄고 다시 플레이하세요";
    assert_eq!(line.text, text);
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
    world.called("ready lab").await;
    world.rest().await;
    assert_eq!(world.now().doing, None);
    assert!(!world.fake.calls().iter().any(|it| it.starts_with("go ")));
    assert_eq!(world.text("lab"), "서버 주인이 켜면 들어갈 수 있습니다");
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
    assert_eq!(world.text("lab"), "서버 주인이 켜면 들어갈 수 있습니다");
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
    assert_eq!(world.text("lab"), "'참나무 마을'에서 게임 중");
}

/// The size that was shown and agreed to was that of the server's files alone.
#[tokio::test(start_paused = true)]
async fn what_was_agreed_to_under_a_game_does_not_grow_when_that_game_ends() {
    let world = world_with(two(), |told| {
        told.fitted = vec!["oak".into()];
        told.plans
            .insert("lab".into(), plan(Ask::First, MB, vec![]));
    })
    .await;
    world.plays("oak").await;
    world.work.look(&id("lab"));
    world.rest().await;
    assert_eq!(world.line("lab").big, EARLY);
    assert_eq!(world.line("lab").aside, "모두 1 MB");
    world.fake.took();
    world.fake.hold("plan");
    world.press("lab");
    world.called("plan lab").await;
    world.ends(Ended::Fine).await;
    world.fake.let_on();
    world.until(|shown| shown.doing.is_none()).await;
    world.rest().await;
    let calls = world.fake.took();
    assert!(calls.contains(&"fit lab".into()), "{calls:?}");
    let of_game = |call: &String| call.starts_with("loader") || call.starts_with("ready");
    assert!(!calls.iter().any(of_game), "{calls:?}");
}

/// The game ended between what was seen and the press: more would come than was shown.
#[tokio::test(start_paused = true)]
async fn a_press_that_saw_a_size_without_the_game_agrees_to_none_with_it() {
    let world = world_with(two(), |told| {
        told.fitted = vec!["oak".into()];
        told.plans
            .insert("lab".into(), plan(Ask::First, MB, vec![]));
    })
    .await;
    let off = |server: &mut Server| server.card.as_mut().unwrap().state = State::Off;
    world.managers.change("lab", off);
    world.plays("oak").await;
    world.work.look(&id("lab"));
    world.rest().await;
    let seen = world.now();
    world.ends(Ended::Fine).await;
    assert_eq!(world.line("lab").big, EARLY);
    world.press_as("lab", &seen);
    world.rest().await;
    assert_eq!(world.now().doing, None);
    assert_eq!(count(&world, "fit lab"), 0);
    // What is shown now is agreed to as ever.
    world.press("lab");
    world.called("ready lab").await;
}

#[tokio::test(start_paused = true)]
async fn what_goes_wrong_is_told_by_its_kind() {
    use mcsm_core::Error as Core;
    type Case = (&'static str, fn() -> Error, fn(&Failed) -> bool);
    let cases: [Case; 13] = [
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
            || Error::NoRoom(5),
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
        ("ready", || Error::BadHome, |it| *it == Failed::UserName),
        ("go", || Error::TooLong, |it| *it == Failed::TooLong),
        ("go", || Error::GameOpen, |it| *it == Failed::GameOpen),
        // A game that could not be noted was not started, see `start`.
        (
            "go",
            || Core::DiskFull { need: None }.into(),
            |it| *it == Failed::Disk(None),
        ),
        ("way", || Error::Closed, |it| *it == Failed::Way),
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
        if failed == Failed::LoaderTooOld {
            // It ends the same way each time.
            assert_eq!(world.line("lab").big, Big::Dead);
            continue;
        }
        // Pressed again it is tried again, and the room is looked at again.
        world.fake.told(|told| told.refusals.clear());
        if world.line("lab").acts == [Act::ChangeFolder] {
            // The same one would fail the same way.
            assert_eq!(world.line("lab").big, Big::Dead);
            let other = PathBuf::from("X:/empty");
            let moved = world.work.set_folder(&id("lab"), other).await;
            assert_ne!(moved, Moved::No);
            world.rest().await;
        }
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
    let right = world.fake.downloads.join("right.jar");
    world.fake.told(|told| told.right.push(right));
    world.work.look(&id("lab"));
    world.rest().await;
    world
}

fn stage(world: &World) -> Option<Stage> {
    let hand = world.now().of[&id("lab")].hand.clone();
    hand.map(|hand| hand.stage)
}

/// Puts a file into the folder of downloads, and tells where it is.
fn came(world: &World, name: &str) -> PathBuf {
    let file = world.fake.downloads.join(name);
    std::fs::write(&file, [0; 30]).unwrap();
    file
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
    // Its page is in front again, and another file of the same size comes.
    world.work.look(&id("lab"));
    came(&world, "other.jar");
    sleep(Duration::from_secs(3)).await;
    assert_eq!(stage(&world), Some(Stage::Missing));
    // It is looked for still, and goes in by itself.
    world.fake.hold("take");
    let right = came(&world, "right.jar");
    sleep(Duration::from_secs(3)).await;
    assert_eq!(stage(&world), Some(Stage::Came(right)));
    assert!(world.now().of[&id("oak")].hand.is_none());
    world.fake.let_on();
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
    assert_eq!(stage(&world), Some(Stage::Wrong));
    world.work.put_in(&id("lab"), Some("X:/right.jar".into()));
    world.rest().await;
    assert_eq!(world.line("lab").big, Big::Play);
}

/// The friend may have it in another folder already, or pick another by mistake.
#[tokio::test(start_paused = true)]
async fn a_file_can_be_picked_while_it_is_waited_for_and_the_waiting_goes_on() {
    let world = by_hand().await;
    world.work.act(&id("lab"), &Act::OpenPage);
    sleep(Duration::from_secs(5)).await;
    world.work.put_in(&id("lab"), Some("X:/wrong.jar".into()));
    world.rest().await;
    assert_eq!(stage(&world), Some(Stage::Wrong));
    // That says more than that nothing came.
    sleep(Duration::from_secs(70)).await;
    assert_eq!(stage(&world), Some(Stage::Wrong));
    came(&world, "right.jar");
    sleep(Duration::from_secs(3)).await;
    assert_eq!(stage(&world), None);
    assert_eq!(world.line("lab").big, Big::Play);

    let world = by_hand().await;
    world.work.act(&id("lab"), &Act::OpenPage);
    sleep(Duration::from_secs(5)).await;
    world.work.put_in(&id("lab"), Some("X:/right.jar".into()));
    sleep(Duration::from_secs(70)).await;
    assert_eq!(stage(&world), None);
    assert_eq!(world.line("lab").big, Big::Play);
}

/// The picker may be open still, or what it gave be looked at.
#[tokio::test(start_paused = true)]
async fn a_file_that_came_is_not_lost_by_what_is_picked() {
    let refuse: fn() -> Error = || mcsm_core::Error::BadPack.into();
    for fails in [false, true] {
        let world = by_hand().await;
        world.work.act(&id("lab"), &Act::OpenPage);
        sleep(Duration::from_secs(5)).await;
        world.fake.hold("take");
        world.work.put_in(&id("lab"), Some("X:/wrong.jar".into()));
        let right = came(&world, "right.jar");
        world.fake.told(|told| {
            if fails {
                told.refusals.insert("take", Box::new(refuse));
            }
        });
        sleep(Duration::from_secs(3)).await;
        assert_eq!(stage(&world), Some(Stage::Came(right.clone())));
        world.fake.let_on();
        world.rest().await;
        if fails {
            // It could not be put in, and stays the one to be.
            let there = Some(Stage::NotStored(right));
            assert_eq!(stage(&world), there);
            world.fake.told(|told| told.refusals.clear());
            // Nor is it lost by another that is picked after it.
            world.work.put_in(&id("lab"), Some("X:/wrong.jar".into()));
            world.rest().await;
            assert_eq!(stage(&world), there);
            world.work.act(&id("lab"), &Act::PutIn);
            world.rest().await;
        }
        assert_eq!(world.line("lab").big, Big::Play);
    }
}

/// What comes of it is of the wait that was there then.
#[tokio::test(start_paused = true)]
async fn what_was_picked_before_the_page_was_opened_anew_takes_nothing_away() {
    let world = by_hand().await;
    let path = PathBuf::from("X:/right.jar");
    let picked = path.clone();
    let gone = move || {
        let source = std::io::ErrorKind::NotFound.into();
        let path = path.clone();
        mcsm_core::Error::Io { path, source }.into()
    };
    world.work.act(&id("lab"), &Act::OpenPage);
    sleep(Duration::from_secs(5)).await;
    world.fake.hold("take");
    world.work.put_in(&id("lab"), Some(picked));
    sleep(Duration::from_secs(1)).await;
    world.work.act(&id("lab"), &Act::OpenPage);
    sleep(Duration::from_secs(5)).await;
    world.fake.told(|told| {
        told.refusals.insert("take", Box::new(gone));
    });
    world.fake.let_on();
    world.rest().await;
    assert_eq!(stage(&world), Some(Stage::Waiting));
}

#[tokio::test(start_paused = true)]
async fn a_right_file_that_cannot_be_stored_is_not_said_to_be_missing() {
    let world = by_hand().await;
    let full: fn() -> Error = || mcsm_core::Error::DiskFull { need: None }.into();
    world.fake.told(|told| {
        told.refusals.insert("take", Box::new(full));
    });
    world.work.act(&id("lab"), &Act::OpenPage);
    sleep(Duration::from_secs(5)).await;
    world.work.put_in(&id("lab"), Some("X:/right.jar".into()));
    world.rest().await;
    let text = "저장하지 못했습니다. 디스크의 남은 공간을 확인해 주세요.";
    assert_eq!(world.text("lab"), text);
    // Neither time nor another download takes that away.
    came(&world, "other.jar");
    sleep(Duration::from_secs(70)).await;
    assert_eq!(world.text("lab"), text);
    // Once there is room the same one is put in.
    world.fake.told(|told| told.refusals.clear());
    world.work.act(&id("lab"), &Act::PutIn);
    world.rest().await;
    assert_eq!(world.line("lab").big, Big::Play);
}

/// The files of a loader are not in the folder of the server.
#[tokio::test(start_paused = true)]
async fn the_folder_that_is_opened_is_that_of_the_file_that_is_named() {
    let world = world().await;
    let differs: fn() -> Error = || Error::LoaderDiffers("X:/minecraft/versions/a.jar".into());
    world.fake.told(|told| {
        told.refusals.insert("loader", Box::new(differs));
    });
    world.press("lab");
    world.until(|shown| shown.doing.is_none()).await;
    assert_eq!(world.text("lab"), "a.jar을 지우고 다시 플레이하세요");
    world.work.act(&id("lab"), &Act::OpenFolder);
    let took = world.fake.took();
    assert_eq!(took.last().unwrap(), "open versions");
}

#[tokio::test(start_paused = true)]
async fn an_account_is_signed_in_only_once_it_was_checked() {
    let world = world().await;
    world.fake.told(|told| told.sessions.push_back(Out::NoNet));
    world.press("lab");
    world.until(|shown| shown.doing.is_none()).await;
    world.fake.hold("session");
    world.work.act_on_account(&Act::Again);
    world.rest().await;
    assert_ne!(world.now().login, Login::In);
    world.fake.let_on();
    world.until(|shown| shown.login == Login::In).await;

    // What is answered after the friend has signed out is of no account any more.
    world.fake.told(|told| told.sessions.push_back(Out::NoNet));
    world.press("lab");
    world.until(|shown| shown.doing.is_none()).await;
    for answer in [None, Some(Out::NoNet)] {
        world.fake.hold("session");
        world.work.act_on_account(&Act::Again);
        world.rest().await;
        world.fake.told(|told| told.sessions.extend(answer));
        world.work.sign_out();
        world.rest().await;
        assert_eq!(world.now().login, Login::Out(None));
        world.fake.let_on();
        world.rest().await;
        assert_eq!(world.now().login, Login::Out(None), "{answer:?}");
        world.fake.told(|told| told.sessions.clear());
    }
}

#[tokio::test(start_paused = true)]
async fn the_account_is_seen_to_without_a_server_and_starts_nothing() {
    let world = world().await;
    world
        .fake
        .told(|told| told.sessions.extend([Out::NoNet, Out::XboxRefused]));
    world.press("lab");
    world.until(|shown| shown.doing.is_none()).await;
    assert_eq!(world.now().login, Login::Out(Some(Out::NoNet)));
    world.fake.took();
    world.work.act_on_account(&Act::Again);
    world.rest().await;
    assert_eq!(world.now().login, Login::Out(Some(Out::XboxRefused)));
    world.work.act_on_account(&Act::OpenXbox);
    world.rest().await;
    assert!(world.now().helped);
    world.work.act_on_account(&Act::OtherAccount);
    world.until(|shown| shown.login == Login::In).await;
    world.rest().await;
    let took = world.fake.took();
    assert!(took.contains(&"browse https://www.xbox.com/".to_string()));
    assert!(!took.iter().any(|call| call.starts_with("go ")), "{took:?}");
}

/// There is no server yet by which it could be asked.
#[tokio::test(start_paused = true)]
async fn a_manager_of_which_nothing_is_known_is_looked_for_again() {
    for reach in [Reach::Away, Reach::Outdated(mcsm_link::Who::Manager)] {
        let mut list = vec![manager(1, Vec::new()), manager(2, Vec::new())];
        // The other is not asked for.
        (list[0].reach, list[1].reach) = (reach, reach);
        let world = world_with(list, |_| {}).await;
        world.managers.took();
        world.work.reach_again([1; 32]);
        world.rest().await;
        assert_eq!(world.managers.took(), ["again 1"]);
    }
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
    // The game itself can be of another version now, and is told with it.
    assert_eq!(world.line("lab").aside, "서버 주인이 보냄, 모두 428 MB");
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
    assert_eq!(set("X:/closed").await, Moved::Closed);
    assert_eq!(world.now().of[&id("lab")].own.folder, None);
    assert_eq!(set("X:/new").await, Moved::LeftSome);
    assert_eq!(world.now().of[&id("lab")].folder, PathBuf::from("X:/new"));
    assert_eq!(set("X:/newer").await, Moved::Done);
    world.plays("lab").await;
    assert_eq!(set("X:/newest").await, Moved::No, "a game runs from it");
}

#[tokio::test(start_paused = true)]
async fn asking_for_the_account_can_be_stopped() {
    let world = world().await;
    world.fake.told(|told| told.sessions.push_back(Out::NoNet));
    world.press("lab");
    world.until(|shown| shown.login != Login::In).await;
    world.fake.hold("session");
    world.work.act(&id("lab"), &Act::Again);
    world.rest().await;
    assert_eq!(world.now().login, Login::Checking);
    world.work.act(&id("lab"), &Act::StopSignIn);
    // Nobody was signed out by that, and it can be asked again.
    assert_eq!(world.now().login, Login::Out(Some(Out::NotNow)));
    assert!(world.now().player.is_some());
    world.fake.let_on();
    world.rest().await;
    assert_eq!(world.now().login, Login::Out(Some(Out::NotNow)));
    world.work.act(&id("lab"), &Act::Again);
    world.until(|shown| shown.login == Login::In).await;
}

/// Each that was given up would have the next one wait for its answer.
#[tokio::test(start_paused = true)]
async fn asking_for_the_account_that_was_stopped_is_not_in_the_way_of_the_next() {
    let world = world().await;
    world.fake.told(|told| told.sessions.push_back(Out::NoNet));
    world.press("lab");
    world.until(|shown| shown.login != Login::In).await;
    world.rest().await;
    world.fake.hold("session");
    let before = count(&world, "session");
    for _ in 0..5 {
        world.work.act(&id("lab"), &Act::Again);
        world.rest().await;
        world.work.act(&id("lab"), &Act::StopSignIn);
        world.rest().await;
    }
    world.work.act(&id("lab"), &Act::Again);
    world.rest().await;
    // The first goes to its end: what it brings of the account is kept.
    assert_eq!(count(&world, "session") - before, 1);
    world.fake.let_on();
    world.until(|shown| shown.login == Login::In).await;
    world.rest().await;
    assert_eq!(count(&world, "session") - before, 2);
}

#[tokio::test(start_paused = true)]
async fn a_server_that_is_played_on_is_not_taken_out_and_that_is_told() {
    let world = world().await;
    world.plays("lab").await;
    assert!(!world.work.take_out(&id("lab"), None));
    assert!(!world.work.take_out(&id("lab"), world.folder("lab").await));
    assert!(world.now().find(&id("lab")).is_some());
    assert!(world.work.take_out(&id("oak"), None));
}

#[tokio::test(start_paused = true)]
async fn a_server_that_is_taken_out_can_be_put_back() {
    let world = world().await;
    world.work.take_out(&id("lab"), None);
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
    world.rest().await;
    assert!(world.now().find(&id("lab")).is_some());
    let order: Vec<_> = world.now().servers().map(|(id, ..)| id).collect();
    assert_eq!(order, [id("lab"), id("oak")]);
}

// The order of the servers.

fn key(server: &str) -> String {
    id(server).key()
}

fn before(server: &str, other: &str) -> LayoutChange {
    LayoutChange::Move {
        id: key(server),
        to: Spot::Before(key(other)),
    }
}

/// The order as it is shown: a folder is its name with what is in it.
fn order(world: &World) -> String {
    shape(&world.now().layout())
}

fn shape(layout: &Layout) -> String {
    let name = |key: &String| Id::from_key(key).map_or("?".into(), |id| id.server);
    let items = layout.items.iter().map(|item| match item {
        Item::Server(id) => name(id),
        Item::Group(group) => {
            let servers: Vec<_> = group.servers.iter().map(name).collect();
            format!("{}[{}]", group.name, servers.join(" "))
        }
    });
    items.collect::<Vec<_>>().join(" ")
}

/// As the next start reads it.
fn written(world: &World) -> String {
    shape(&LayoutStore::open(&world.paths.core()).all())
}

/// Waits for what is written on a thread of its own.
async fn once_written(world: &World, order: &str) {
    for _ in 0..500 {
        if written(world) == order {
            return;
        }
        tokio::task::spawn_blocking(|| std::thread::sleep(Duration::from_millis(5)))
            .await
            .unwrap();
    }
    panic!("{} is written, not {order}", written(world));
}

fn three() -> Vec<Manager> {
    let mut list = two();
    list[0].servers.push(server("elm", "느릅나무", State::On));
    list
}

#[tokio::test(start_paused = true)]
async fn the_order_shows_at_once_and_is_there_the_next_time() {
    let world = world_with(three(), |_| {}).await;
    assert_eq!(order(&world), "lab oak elm");
    let list = std::fs::read(world.paths.state.join("servers.json")).ok();
    world.work.change_order(before("elm", "lab"));
    assert_eq!(order(&world), "elm lab oak");
    world.work.change_order(LayoutChange::new_group(key("oak")));
    let folder = match &world.now().layout().items[2] {
        Item::Group(group) => group.id.clone(),
        other => panic!("{other:?}"),
    };
    world.work.change_order(LayoutChange::Rename {
        group: folder.clone(),
        name: "겨울".into(),
    });
    world
        .work
        .change_order(LayoutChange::move_into(key("elm"), folder));
    assert_eq!(order(&world), "lab 겨울[oak elm]");
    once_written(&world, "lab 겨울[oak elm]").await;
    // The list of 1.0 is as it was, so that one can go back to it.
    let after = std::fs::read(world.paths.state.join("servers.json")).ok();
    assert_eq!(after, list);
}

/// The end of the launcher does not wait for a second look.
#[tokio::test(start_paused = true)]
async fn an_order_that_was_just_changed_is_written_at_the_end() {
    let world = world_with(three(), |_| {}).await;
    for _ in 0..20 {
        world.work.change_order(before("elm", "lab"));
        world.work.change_order(before("lab", "elm"));
    }
    world.work.change_order(before("oak", "lab"));
    world.work.close().await;
    assert_eq!(written(&world), "oak lab elm");
}

#[tokio::test(start_paused = true)]
async fn an_order_that_cannot_be_written_goes_back_and_is_told() {
    let world = world_with(three(), |_| {}).await;
    world.work.change_order(before("oak", "lab"));
    once_written(&world, "oak lab elm").await;
    // A folder in the place of the file.
    let file = world.paths.core().state.join("layout.json");
    std::fs::remove_file(&file).unwrap();
    std::fs::create_dir_all(file.join("in the way")).unwrap();
    world.work.change_order(before("elm", "oak"));
    let told = "순서를 저장하지 못했습니다";
    world
        .until(|shown| shown.notices.iter().any(|one| one.text == told))
        .await;
    world.rest().await;
    assert_eq!(order(&world), "oak lab elm");
    std::fs::remove_dir_all(&file).unwrap();
    world.work.change_order(before("elm", "lab"));
    once_written(&world, "oak elm lab").await;
}

#[tokio::test(start_paused = true)]
async fn a_server_hidden_by_its_owner_has_its_place_again() {
    let world = world_with(three(), |_| {}).await;
    world.work.change_order(LayoutChange::new_group(key("lab")));
    assert_eq!(order(&world), "새 폴더[lab] oak elm");
    let list = world.managers.list.borrow().clone();
    unlist(&world, "lab");
    world.rest().await;
    assert_eq!(order(&world), "oak elm");
    // Also over what is changed meanwhile, and over a start.
    world.work.change_order(before("elm", "oak"));
    assert_eq!(order(&world), "elm oak");
    once_written(&world, "새 폴더[lab] elm oak").await;
    sleep(Duration::from_secs(60)).await;
    world.managers.list.send_replace(list);
    world.rest().await;
    assert_eq!(order(&world), "새 폴더[lab] elm oak");
}

#[tokio::test(start_paused = true)]
async fn the_order_stays_while_a_manager_is_away_and_a_new_server_comes_last() {
    let world = world_with(three(), |_| {}).await;
    world.work.change_order(before("elm", "lab"));
    world
        .managers
        .list
        .send_modify(|list| list[0].reach = Reach::Away);
    world.rest().await;
    assert_eq!(order(&world), "elm lab oak");
    let there = Reach::There { relayed: false };
    world.managers.list.send_modify(|list| {
        list[0].reach = there;
        list[0].servers.insert(0, server("new", "새것", State::On));
    });
    world.rest().await;
    assert_eq!(order(&world), "elm lab oak new");
}

#[tokio::test(start_paused = true)]
async fn a_deleted_server_loses_its_place_once_it_cannot_be_taken_back() {
    let world = world_with(three(), |_| {}).await;
    world.work.change_order(before("elm", "lab"));
    once_written(&world, "elm lab oak").await;
    world.work.take_out(&id("elm"), None);
    assert_eq!(order(&world), "lab oak");
    // Something else is moved, and it is taken back after all.
    world.work.change_order(before("oak", "lab"));
    world.work.put_back(&id("elm"));
    world.rest().await;
    assert_eq!(order(&world), "elm oak lab");
    world.work.take_out(&id("elm"), None);
    sleep(Duration::from_secs(60)).await;
    once_written(&world, "oak lab").await;
    // Its link brings it back as a new one.
    world.work.put_back(&id("elm"));
    world.rest().await;
    assert_eq!(order(&world), "oak lab elm");
}

/// Two managers: `lab oak elm`, and `ash fir`.
fn of_two_managers() -> Vec<Manager> {
    let mut list = three();
    let more = [("ash", "물푸레"), ("fir", "전나무")];
    let more = more.map(|(id, name)| server(id, name, State::On));
    list.push(manager(2, more.to_vec()));
    list
}

fn of_second(server: &str) -> Id {
    Id {
        host: [2; 32],
        server: server.into(),
    }
}

/// The end of one deletion is none of another, of the same manager or not.
#[tokio::test(start_paused = true)]
async fn each_deleted_server_has_its_place_for_as_long_as_it_can_be_put_back() {
    let world = world_with(of_two_managers(), |_| {}).await;
    let ash = of_second("ash");
    let into = LayoutChange::new_group(ash.key());
    world.work.change_order(into);
    once_written(&world, "lab oak elm 새 폴더[ash] fir").await;
    // Those of the other manager, one after the other.
    world.work.take_out(&id("lab"), None);
    sleep(Duration::from_secs(5)).await;
    world.work.take_out(&id("oak"), None);
    sleep(Duration::from_secs(4)).await;
    world.work.take_out(&ash, None);
    // Of the first alone the time is over.
    sleep(Duration::from_secs(3)).await;
    once_written(&world, "oak elm 새 폴더[ash] fir").await;
    world.work.put_back(&id("oak"));
    world.rest().await;
    assert_eq!(order(&world), "oak elm fir");
    world.work.put_back(&ash);
    world.rest().await;
    assert_eq!(order(&world), "oak elm 새 폴더[ash] fir");
    sleep(Duration::from_secs(60)).await;
    assert_eq!(written(&world), "oak elm 새 폴더[ash] fir");
}

/// What is put back takes nothing from the time of another.
#[tokio::test(start_paused = true)]
async fn a_server_that_is_put_back_leaves_the_end_of_the_others_as_it_was() {
    let world = world_with(three(), |_| {}).await;
    world.work.take_out(&id("lab"), None);
    sleep(Duration::from_secs(2)).await;
    world.work.take_out(&id("oak"), None);
    sleep(Duration::from_secs(2)).await;
    world.work.put_back(&id("oak"));
    sleep(Duration::from_secs(5)).await;
    assert_eq!(written(&world), "lab oak elm");
    sleep(Duration::from_secs(2)).await;
    once_written(&world, "oak elm").await;
    assert_eq!(order(&world), "oak elm");
}

/// All of a manager are out, but one of them can be put back still.
#[tokio::test(start_paused = true)]
async fn a_manager_is_not_forgotten_before_the_last_of_its_servers() {
    let world = world().await;
    world.managers.took();
    world.work.take_out(&id("lab"), None);
    sleep(Duration::from_secs(8)).await;
    world.work.take_out(&id("oak"), None);
    sleep(Duration::from_secs(8)).await;
    assert!(world.managers.took().is_empty());
    world.work.put_back(&id("oak"));
    sleep(Duration::from_secs(20)).await;
    assert!(world.managers.took().is_empty());
    assert_eq!(order(&world), "oak");
}

/// The owner hides the one that can be put back, so of those that are listed all are out.
#[tokio::test(start_paused = true)]
async fn a_manager_stays_while_one_that_it_does_not_list_can_be_put_back() {
    let world = world_with(two(), |_| {}).await;
    let into = LayoutChange::new_group(key("oak"));
    world.work.change_order(into);
    once_written(&world, "lab 새 폴더[oak]").await;
    world.managers.took();
    let list = world.managers.list.borrow().clone();
    world.work.take_out(&id("lab"), None);
    sleep(Duration::from_secs(5)).await;
    world.work.take_out(&id("oak"), None);
    unlist(&world, "oak");
    sleep(Duration::from_secs(7)).await;
    assert!(world.managers.took().is_empty(), "oak can be put back");
    once_written(&world, "새 폴더[oak]").await;
    world.work.put_back(&id("oak"));
    sleep(Duration::from_secs(20)).await;
    world.managers.list.send_replace(list);
    world.rest().await;
    assert_eq!(order(&world), "새 폴더[oak]");
}

/// The launcher as it starts anew over what is kept.
fn again(world: &World) -> Work {
    Work::open(
        world.managers.clone(),
        world.fake.clone(),
        None,
        Choices::open(&world.paths).unwrap(),
        LayoutStore::open(&world.paths.core()),
        16 * 1024,
    )
}

/// Its owner hides the last server that the friend has of a manager.
#[tokio::test(start_paused = true)]
async fn a_server_that_was_not_deleted_is_never_lost() {
    for was_put_back in [true, false] {
        let world = world_with(two(), |_| {}).await;
        let into = LayoutChange::new_group(key("oak"));
        world.work.change_order(into);
        once_written(&world, "lab 새 폴더[oak]").await;
        world.managers.took();
        let list = world.managers.list.borrow().clone();
        if was_put_back {
            world.work.take_out(&id("oak"), None);
            unlist(&world, "oak");
            world.work.put_back(&id("oak"));
        } else {
            unlist(&world, "oak");
        }
        world.work.take_out(&id("lab"), None);
        // All that it lists is out for good, in this run and at the next start.
        sleep(Duration::from_secs(60)).await;
        once_written(&world, "새 폴더[oak]").await;
        world.work.close().await;
        let work = again(&world);
        sleep(Duration::from_secs(60)).await;
        assert!(!world.managers.took().contains(&"remove 1".to_string()));
        world.managers.list.send_replace(list);
        world.rest().await;
        let now = || shape(&work.shown().borrow().layout());
        assert_eq!(now(), "새 폴더[oak]", "{was_put_back}");
        // Once that is deleted as well the manager goes.
        work.take_out(&id("oak"), None);
        sleep(Duration::from_secs(60)).await;
        assert!(world.managers.took().contains(&"remove 1".to_string()));
    }
}

/// What it has kept of the servers that are not listed cannot be read.
#[tokio::test(start_paused = true)]
async fn no_manager_goes_while_it_is_not_known_what_the_friend_has_of_it() {
    let world = world_with(two(), |_| {}).await;
    let file = world.paths.core().state.join("layout.json");
    once_written(&world, "lab oak").await;
    unlist(&world, "oak");
    world.work.take_out(&id("lab"), None);
    world.work.close().await;
    std::fs::write(&file, "{").unwrap();
    world.managers.took();
    let _work = again(&world);
    sleep(Duration::from_secs(60)).await;
    assert!(!world.managers.took().contains(&"remove 1".to_string()));
}

fn removed(world: &World) -> bool {
    world.managers.took().contains(&"remove 1".to_string())
}

/// Ten thousand of the same manager were deleted in their time. No place goes for being one of
/// many.
#[tokio::test(start_paused = true)]
async fn a_hidden_server_is_not_lost_however_many_places_there_are() {
    let world = world_with(two(), |_| {}).await;
    world.work.close().await;
    let list = world.managers.list.borrow().clone();
    let many: Vec<Id> = (0..10_000)
        .map(|number| id(&format!("gone{number}")))
        .collect();
    let mut choices = Choices::open(&world.paths).unwrap();
    for one in &many {
        let mut own = choices.of(one);
        own.hidden = true;
        choices.set(one, own);
    }
    choices.save().unwrap();
    let mut kept = Layout::default();
    kept.add(&[key("lab")]);
    kept.add(&many.iter().map(Id::key).collect::<Vec<_>>());
    kept.add(&[key("oak")]);
    assert!(kept.apply(&LayoutChange::new_group(key("oak"))));
    let file = world.paths.core().state.join("layout.json");
    std::fs::write(&file, serde_json::to_vec(&kept).unwrap()).unwrap();
    unlist(&world, "oak");
    world.managers.took();
    let work = again(&world);
    work.take_out(&id("lab"), None);
    sleep(Duration::from_secs(60)).await;
    assert!(!removed(&world));
    world.managers.list.send_replace(list);
    world.rest().await;
    assert_eq!(shape(&work.shown().borrow().layout()), "새 폴더[oak]");
    work.close().await;
}

/// The order is changed at another manager, which begins the file anew, and the launcher
/// starts again and again.
#[tokio::test(start_paused = true)]
async fn no_manager_goes_after_a_layout_that_was_begun_anew() {
    let world = world_with(of_two_managers(), |_| {}).await;
    let file = world.paths.core().state.join("layout.json");
    once_written(&world, "lab oak elm ash fir").await;
    world.work.close().await;
    std::fs::write(&file, "{").unwrap();
    unlist(&world, "oak");
    unlist(&world, "elm");
    world.managers.took();
    let work = again(&world);
    work.change_order(LayoutChange::new_group(of_second("fir").key()));
    work.close().await;
    assert!(file.with_extension("unread").exists());
    assert_eq!(written(&world), "lab ash 새 폴더[fir]");
    let work = again(&world);
    work.take_out(&id("lab"), None);
    sleep(Duration::from_secs(60)).await;
    work.close().await;
    let work = again(&world);
    sleep(Duration::from_secs(60)).await;
    assert!(!removed(&world));
    let oak = server("oak", "참나무 마을", State::On);
    let add = |list: &mut Vec<Manager>| list[0].servers.push(oak);
    world.managers.list.send_modify(add);
    world.rest().await;
    let now = shape(&work.shown().borrow().layout());
    assert_eq!(now, "ash 새 폴더[fir] oak");
}

/// All that the friend has of two managers is out. While the first is being removed, which
/// takes its time, the second lists one more, which its owner hides again.
#[tokio::test(start_paused = true)]
async fn a_server_that_comes_and_is_hidden_while_the_removal_waits_is_not_lost() {
    let mut list = two();
    list.push(manager(2, vec![server("ash", "물푸레", State::On)]));
    let world = world_with(list, |_| {}).await;
    world.managers.took();
    *world.managers.slow.lock().unwrap() = Duration::from_secs(4);
    for one in [id("lab"), id("oak"), of_second("ash")] {
        world.work.take_out(&one, None);
    }
    sleep(Duration::from_secs(12)).await;
    assert_eq!(world.managers.took(), ["remove 1"], "it is at it still");
    let of_two = |change: &dyn Fn(&mut Manager)| {
        world.managers.list.send_modify(|list| {
            change(list.iter_mut().find(|one| one.host == [2; 32]).unwrap());
        });
    };
    of_two(&|two| two.servers.push(server("new", "새것", State::On)));
    world.rest().await;
    assert_eq!(order(&world), "new");
    of_two(&|two| two.servers.retain(|one| one.id != "new"));
    sleep(Duration::from_secs(60)).await;
    assert!(world.managers.took().is_empty(), "the second stays");
    of_two(&|two| two.servers.push(server("new", "새것", State::On)));
    world.rest().await;
    assert_eq!(order(&world), "new");
}

/// It was in the list that was kept, as with a launcher that knew of no places, and its owner
/// hid it since: the first list of the manager came before anything was shown.
#[tokio::test(start_paused = true)]
async fn a_server_that_the_first_list_leaves_out_is_not_lost() {
    let world = world_with(two(), |_| {}).await;
    world.work.close().await;
    std::fs::remove_file(world.paths.core().state.join("layout.json")).unwrap();
    *world.managers.kept.lock().unwrap() = two();
    unlist(&world, "oak");
    world.managers.took();
    let work = again(&world);
    work.take_out(&id("lab"), None);
    sleep(Duration::from_secs(60)).await;
    assert!(!removed(&world));
    // One that is out already is no reason to stay.
    work.close().await;
    world.managers.list.send_replace(two());
    let work = again(&world);
    work.take_out(&id("oak"), None);
    work.close().await;
    unlist(&world, "oak");
    let _work = again(&world);
    sleep(Duration::from_secs(60)).await;
    assert!(removed(&world));
}

/// The link is put in again, which takes back what was deleted, while the owner hides one of
/// that.
#[tokio::test(start_paused = true)]
async fn a_hidden_server_that_the_link_brings_back_has_a_place_again() {
    for added in [Added::Same, Added::Changed, Added::Later] {
        let world = world_with(three(), |_| {}).await;
        let list = world.managers.list.borrow().clone();
        world.managers.took();
        for one in ["lab", "oak"] {
            world.work.take_out(&id(one), None);
        }
        sleep(Duration::from_secs(12)).await;
        once_written(&world, "elm").await;
        unlist(&world, "oak");
        *world.managers.added.lock().unwrap() = added;
        world.work.add(invite(1, 2)).await.unwrap();
        assert_eq!(order(&world), "elm lab", "{added:?}");
        once_written(&world, "elm lab oak").await;
        for one in ["lab", "elm"] {
            world.work.take_out(&id(one), None);
        }
        sleep(Duration::from_secs(60)).await;
        assert!(!removed(&world), "{added:?}");
        world.managers.list.send_replace(list);
        world.rest().await;
        assert_eq!(order(&world), "oak", "{added:?}");
    }
}

/// The press comes as the time is over and its place goes, while its owner hides it.
#[tokio::test(start_paused = true)]
async fn a_server_that_is_put_back_late_has_a_place_again() {
    let world = world_with(three(), |_| {}).await;
    world.managers.took();
    world.work.take_out(&id("oak"), None);
    unlist(&world, "oak");
    sleep(Duration::from_secs(12)).await;
    once_written(&world, "lab elm").await;
    world.work.put_back(&id("oak"));
    once_written(&world, "lab elm oak").await;
    world.work.take_out(&id("lab"), None);
    world.work.take_out(&id("elm"), None);
    sleep(Duration::from_secs(60)).await;
    assert!(!removed(&world));
}

/// It is pressed while another manager is being removed, which takes its time, and then the
/// launcher ends.
#[tokio::test(start_paused = true)]
async fn what_was_put_back_stays_so_however_soon_the_launcher_ends() {
    let world = world_with(of_two_managers(), |_| {}).await;
    let into = LayoutChange::new_group(key("lab"));
    world.work.change_order(into);
    once_written(&world, "새 폴더[lab] oak elm ash fir").await;
    world.managers.took();
    *world.managers.slow.lock().unwrap() = Duration::from_secs(3600);
    world.work.take_out(&of_second("ash"), None);
    world.work.take_out(&of_second("fir"), None);
    sleep(Duration::from_secs(5)).await;
    world.work.take_out(&id("lab"), None);
    sleep(Duration::from_secs(6)).await;
    assert_eq!(world.managers.took(), ["remove 2"]);
    world.work.put_back(&id("lab"));
    assert!(world.now().find(&id("lab")).is_some(), "at once");
    world.work.close().await;
    let choices = Choices::open(&world.paths).unwrap();
    assert!(!choices.of(&id("lab")).hidden);
    // As the next start has it, which forgets what is out.
    let work = Work::open(
        world.managers.clone(),
        world.fake.clone(),
        None,
        choices,
        LayoutStore::open(&world.paths.core()),
        16 * 1024,
    );
    world.rest().await;
    assert_eq!(
        shape(&work.shown().borrow().layout()),
        "새 폴더[lab] oak elm"
    );
}

/// Between the step that shows a server and the one after it another list comes.
#[tokio::test(start_paused = true)]
async fn a_server_has_its_place_in_the_step_that_shows_it() {
    let world = world_with(of_two_managers(), |_| {}).await;
    let managers = world.managers.clone();
    let next = move || {
        let second = server("second", "나중", State::On);
        let add = |list: &mut Vec<Manager>| list[0].servers.push(second);
        managers.list.send_modify(add);
    };
    world
        .fake
        .told(|told| told.meanwhile = Some(Box::new(next)));
    let first = server("first", "먼저", State::On);
    let add = |list: &mut Vec<Manager>| list[1].servers.push(first);
    world.managers.list.send_modify(add);
    // All that is ever shown has its place, and can be moved right then.
    let mut shown = world.work.shown();
    let seen = shown.wait_for(|shown| shown.servers().any(|(id, ..)| id.server == "first"));
    let seen = seen.await.unwrap().clone();
    let placed = seen.order.servers();
    for (id, ..) in seen.servers() {
        assert!(placed.contains(&&*id.key()), "{} has no place", id.server);
    }
    world.rest().await;
    assert_eq!(order(&world), "lab oak elm ash fir first second");
    once_written(&world, "lab oak elm ash fir first second").await;
}

#[tokio::test(start_paused = true)]
async fn servers_have_their_places_in_the_order_they_came() {
    let world = world_with(of_two_managers(), |_| {}).await;
    once_written(&world, "lab oak elm ash fir").await;
    let list = |at: usize, name: &str| {
        let new = server(name, name, State::On);
        world
            .managers
            .list
            .send_modify(|list| list[at].servers.insert(0, new));
    };
    list(1, "first");
    world.rest().await;
    // It is hidden by its owner before the next one comes, and shown again after.
    world
        .managers
        .list
        .send_modify(|list| list[1].servers.retain(|one| one.id != "first"));
    world.rest().await;
    list(0, "second");
    world.rest().await;
    list(1, "first");
    world.rest().await;
    assert_eq!(order(&world), "lab oak elm ash fir first second");
    once_written(&world, "lab oak elm ash fir first second").await;
    // With nothing new nothing is written, whatever else is told of them.
    let file = world.paths.core().state.join("layout.json");
    std::fs::remove_file(&file).unwrap();
    world
        .managers
        .list
        .send_modify(|list| list[0].reach = Reach::Away);
    world.rest().await;
    assert!(!file.exists());
}

#[tokio::test(start_paused = true)]
async fn an_order_that_cannot_be_read_shows_all_servers_as_they_are_listed() {
    let world = world_with(three(), |_| {}).await;
    let file = world.paths.core().state.join("layout.json");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, "{").unwrap();
    let store = LayoutStore::open(&world.paths.core());
    let choices = Choices::open(&world.paths).unwrap();
    let work = Work::open(
        world.managers.clone(),
        world.fake.clone(),
        None,
        choices,
        store,
        16 * 1024,
    );
    assert_eq!(shape(&work.shown().borrow().layout()), "lab oak elm");
    world.rest().await;
    assert_eq!(std::fs::read(&file).unwrap(), b"{");
    work.change_order(before("oak", "lab"));
    work.close().await;
    assert_eq!(written(&world), "oak lab elm");
    let beside = std::fs::read(file.with_extension("unread"));
    assert_eq!(beside.unwrap(), b"{");
}

/// Two managers can use the same id.
#[tokio::test(start_paused = true)]
async fn servers_are_told_apart_by_their_manager_as_well() {
    let mut list = two();
    list.push(manager(2, vec![server("lab", "다른 실험실", State::On)]));
    let world = world_with(list, |_| {}).await;
    let other = Id {
        host: [2; 32],
        server: "lab".into(),
    };
    world.work.change_order(LayoutChange::Move {
        id: other.key(),
        to: Spot::Before(key("lab")),
    });
    let now = world.now().layout();
    assert_eq!(now.servers(), [other.key(), key("lab"), key("oak")]);
}

#[tokio::test(start_paused = true)]
async fn the_last_server_that_is_taken_out_takes_its_manager_along() {
    let world = world().await;
    world.managers.took();
    world.work.take_out(&id("lab"), None);
    world.work.take_out(&id("oak"), None);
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
    world.work.take_out(&id("lab"), world.folder("lab").await);
    world.rest().await;
    assert!(world.now().find(&id("lab")).is_some(), "it is there still");
    assert_eq!(
        world.notices(),
        ["게임 폴더를 휴지통으로 보내지 못했습니다"]
    );
    world.fake.told(|told| told.refusals.clear());
    world.work.take_out(&id("lab"), world.folder("lab").await);
    world.rest().await;
    assert!(world.now().find(&id("lab")).is_none());
    assert_eq!(world.notices()[1], "게임 폴더를 휴지통으로 보냈습니다");
}

#[tokio::test(start_paused = true)]
async fn a_server_that_is_played_on_stays() {
    let world = world().await;
    world.plays("lab").await;
    for bin in [false, true] {
        world
            .work
            .take_out(&id("lab"), world.folder("lab").await.filter(|_| bin));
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
    answers(Added::Later);
    world.work.add(invite(1, 2)).await.unwrap();
    assert_eq!(last().text, "서버에 연결되면 초대 링크를 바꿉니다");
    let links = world.now().links;
    answers(Added::Refused);
    world.work.add(invite(1, 2)).await.unwrap();
    assert_eq!(
        last().text,
        "이 링크는 더 쓸 수 없습니다. 서버 주인에게 새 링크를 받으세요"
    );
    assert_eq!(world.now().links, links);
    answers(Added::Same);
    world.work.add(invite(1, 2)).await.unwrap();
    assert_eq!((&*last().text, last().open), ("이미 있는 서버입니다", None));
    // The very link brings back what was taken out.
    world.work.take_out(&id("lab"), None);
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

/// Its servers are told of, and the friend is not taken from where the newer link led.
#[tokio::test(start_paused = true)]
async fn the_servers_of_an_older_link_do_not_open_over_a_newer_one() {
    let world = world().await;
    world.work.add(invite(2, 2)).await.unwrap();
    world.work.add(invite(3, 3)).await.unwrap();
    let comes = |host: u8, name: &str| {
        let one = manager(host, vec![server(name, name, State::On)]);
        world.managers.list.send_modify(|list| list.push(one));
    };
    let last = || world.now().notices.last().cloned().unwrap();
    comes(3, "sea");
    world.rest().await;
    let sea = Id {
        host: [3; 32],
        server: "sea".into(),
    };
    assert_eq!(last().open, Some(Goto::Server(sea)));
    let count = world.now().notices.len();
    comes(2, "sky");
    world.rest().await;
    assert_eq!(world.now().notices.len(), count + 1);
    assert_eq!(
        (&*last().text, last().open),
        ("서버 1개를 추가했습니다", None)
    );
}

/// Any web page can send one while the friend waits for theirs.
#[tokio::test(start_paused = true)]
async fn a_link_that_is_only_looked_up_does_not_hold_back_the_servers_of_another() {
    let world = world().await;
    world.work.add(invite(2, 2)).await.unwrap();
    *world.managers.slow.lock().unwrap() = Duration::from_secs(5);
    let comes = async {
        sleep(Duration::from_secs(1)).await;
        let one = manager(2, vec![server("sky", "sky", State::On)]);
        world.managers.list.send_modify(|list| list.push(one));
    };
    let (known, ()) = tokio::join!(world.work.add_known(invite(3, 3)), comes);
    assert!(!known.unwrap());
    world.rest().await;
    let sky = Id {
        host: [2; 32],
        server: "sky".into(),
    };
    let last = world.now().notices.last().cloned().unwrap();
    assert_eq!(last.open, Some(Goto::Server(sky)));
}

/// By hand, and then from outside where it waited.
#[tokio::test(start_paused = true)]
async fn the_same_link_again_still_leads_to_the_servers_that_are_to_come() {
    let world = world().await;
    world.work.add(invite(2, 2)).await.unwrap();
    let mut one = manager(2, Vec::new());
    one.reach = Reach::Connecting;
    world.managers.list.send_modify(|list| list.push(one));
    world.rest().await;
    *world.managers.added.lock().unwrap() = Added::Same;
    assert!(world.work.add_known(invite(2, 2)).await.unwrap());
    world.managers.list.send_modify(|list| {
        list[1] = manager(2, vec![server("sky", "sky", State::On)]);
    });
    world.rest().await;
    let sky = Id {
        host: [2; 32],
        server: "sky".into(),
    };
    let last = world.now().notices.last().cloned().unwrap();
    assert_eq!(last.open, Some(Goto::Server(sky)));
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
async fn a_manager_is_looked_for_at_once_where_the_friend_wants_there_or_the_net_is_another() {
    let world = world().await;
    assert!(world.managers.took_hurried().is_empty());
    // The window is brought up.
    world.work.window_shown();
    assert_eq!(world.managers.took_hurried(), [None]);
    // The net is another: what the page says of it is said at once, too.
    world.managers.list.send_modify(|list| {
        list[0].reach = Reach::Away;
        for server in &mut list[0].servers {
            server.card = None;
        }
    });
    world.rest().await;
    assert_eq!(world.text("lab"), "서버 주인의 PC에 연결할 수 없습니다");
    world.fake.told(|told| {
        told.offline = true;
        told.net.send_modify(|times| *times += 1);
    });
    sleep(Duration::from_millis(100)).await;
    assert_eq!(world.text("lab"), "인터넷에 연결되어 있지 않습니다");
    assert_eq!(world.managers.took_hurried(), [None]);
    // A press on the big button, whatever it says.
    world.press("lab");
    assert_eq!(world.managers.took_hurried(), [Some(1)]);
}

/// Nothing tells of either: it is seen at the look that is taken every five seconds.
#[tokio::test(start_paused = true)]
async fn a_manager_is_looked_for_at_once_when_the_net_is_back_or_the_pc_has_slept() {
    let world = world().await;
    world.fake.told(|told| told.offline = true);
    world.managers.list.send_modify(|list| {
        list[0].reach = Reach::Away;
        for server in &mut list[0].servers {
            server.card = None;
        }
    });
    world.rest().await;
    assert_eq!(world.text("lab"), "인터넷에 연결되어 있지 않습니다");
    world.managers.took_hurried();
    sleep(Duration::from_secs(6)).await;
    assert!(world.managers.took_hurried().is_empty());
    world.fake.told(|told| told.offline = false);
    sleep(Duration::from_secs(6)).await;
    assert_eq!(world.text("lab"), "서버 주인의 PC에 연결할 수 없습니다");
    assert_eq!(world.managers.took_hurried(), [None]);

    // The clock went on for a minute, of which the PC was awake for five seconds.
    let second = Duration::from_secs(1);
    world
        .fake
        .told(|told| told.clocks = (60 * second, 5 * second));
    sleep(6 * second).await;
    assert_eq!(world.managers.took_hurried(), [None]);
    // And then as long as the PC was awake.
    world
        .fake
        .told(|told| told.clocks = (65 * second, 10 * second));
    sleep(6 * second).await;
    assert!(world.managers.took_hurried().is_empty());
}

const ALL_TOLD: Tells = Tells {
    level: true,
    addresses: true,
    wakes: true,
};

/// Where Windows tells of all, nothing looks for it while nothing happens.
#[tokio::test(start_paused = true)]
async fn where_it_is_told_of_the_net_and_of_sleep_nobody_looks_for_them() {
    let world = world_with(two(), |told| told.tells = ALL_TOLD).await;
    world.rest().await;
    let asked = world.fake.told(|told| told.clocks_asked);
    world.managers.took_hurried();
    sleep(Duration::from_secs(3600)).await;
    assert_eq!(world.fake.told(|told| told.clocks_asked), asked);
    assert!(world.managers.took_hurried().is_empty());
    let tell = |told: &mut Told| told.net.send_modify(|times| *times += 1);
    world.fake.told(tell);
    sleep(Duration::from_secs(1)).await;
    assert_eq!(world.managers.took_hurried(), [None]);
}

/// A manager can let in another account by then, which a link that has held does not
/// tell.
#[tokio::test(start_paused = true)]
async fn the_end_of_each_sleep_looks_for_the_managers_and_asks_who_is_let_in_once() {
    let world = world_with(two(), |told| told.tells = ALL_TOLD).await;
    world.rest().await;
    for _ in 0..2 {
        world.managers.took();
        world.managers.took_hurried();
        let tell = |told: &mut Told| told.wakes.send_modify(|times| *times += 1);
        world.fake.told(tell);
        sleep(Duration::from_secs(60)).await;
        assert_eq!(world.managers.took_hurried(), [None]);
        assert_eq!(world.managers.took(), ["me oli_friend"]);
    }
}

/// The net, its addresses and the end of a sleep are told of one by one.
#[tokio::test(start_paused = true)]
async fn what_comes_with_one_change_of_the_net_has_the_managers_looked_for_once() {
    let world = world_with(two(), |told| {
        told.tells = ALL_TOLD;
        told.offline = true;
    })
    .await;
    world
        .managers
        .list
        .send_modify(|list| list[0].reach = Reach::Away);
    let net = |told: &mut Told| told.net.send_modify(|times| *times += 1);
    world.fake.told(net);
    sleep(Duration::from_secs(1)).await;
    assert_eq!(world.text("lab"), "인터넷에 연결되어 있지 않습니다");
    world.managers.took_hurried();
    world
        .fake
        .told(|told| told.wakes.send_modify(|times| *times += 1));
    sleep(Duration::from_millis(20)).await;
    world.fake.told(|told| told.offline = false);
    world.fake.told(net);
    sleep(Duration::from_millis(20)).await;
    world.fake.told(net);
    sleep(Duration::from_secs(1)).await;
    assert_eq!(world.text("lab"), "서버 주인의 PC에 연결할 수 없습니다");
    assert_eq!(world.managers.took_hurried(), [None]);
}

/// Windows can fail to tell of one of them while it tells of the others.
#[tokio::test(start_paused = true)]
async fn what_windows_does_not_tell_of_is_looked_for() {
    type Change = fn(&mut Told);
    let second = Duration::from_secs(1);
    let missing: [(Tells, Change); 3] = [
        (
            Tells {
                level: false,
                ..ALL_TOLD
            },
            |told| told.offline = false,
        ),
        (
            Tells {
                addresses: false,
                ..ALL_TOLD
            },
            |told| told.addresses = 7,
        ),
        (
            Tells {
                wakes: false,
                ..ALL_TOLD
            },
            |told| told.clocks = (Duration::from_secs(60), Duration::from_secs(5)),
        ),
    ];
    for (tells, happens) in missing {
        let world = world_with(two(), |told| {
            told.tells = tells;
            told.offline = !tells.level;
        })
        .await;
        world
            .managers
            .list
            .send_modify(|list| list[0].reach = Reach::Away);
        sleep(12 * second).await;
        world.managers.took();
        world.managers.took_hurried();
        sleep(12 * second).await;
        assert!(world.managers.took_hurried().is_empty(), "{tells:?}");
        world.fake.told(happens);
        sleep(6 * second).await;
        assert_eq!(world.managers.took_hurried(), [None], "{tells:?}");
        let asked = world.managers.took() == ["me oli_friend"];
        assert_eq!(asked, !tells.wakes, "{tells:?}");
    }
}

/// Looking for it anew would shut the door of the game.
#[tokio::test(start_paused = true)]
async fn a_manager_that_carries_a_game_is_looked_for_without_ending_what_goes_through() {
    let world = world().await;
    world.press("lab");
    world.called("go oli_friend").await;
    world.rest().await;
    assert_eq!(world.now().carried(), Some(&id("lab")));
    world
        .managers
        .list
        .send_modify(|list| list[0].reach = Reach::Away);
    world.rest().await;
    world.managers.took();
    world.managers.took_hurried();
    world.work.act(&id("oak"), &Act::Again);
    world.rest().await;
    assert!(world.managers.took().is_empty());
    assert_eq!(world.managers.took_hurried(), [Some(1)]);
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
    world.called("ready lab").await;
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

fn count(world: &World, call: &str) -> usize {
    let calls = world.fake.calls();
    calls.iter().filter(|one| *one == call).count()
}

#[tokio::test(start_paused = true)]
async fn a_server_that_changes_while_it_is_made_ready_is_made_ready_anew() {
    use mcsm_link::{Loader, LoaderKind, Port, Proto, ServerCard};
    let changes: [fn(&mut ServerCard); 4] = [
        |card| card.game = "26.4.2".into(),
        |card| {
            card.loader = Some(Loader {
                kind: LoaderKind::Fabric,
                version: None,
            });
        },
        |card| card.list = 2,
        |card| {
            card.ports = vec![Port {
                number: 24454,
                proto: Proto::Udp,
            }];
        },
    ];
    for point in ["fit", "loader", "ready"] {
        for (at, change) in changes.into_iter().enumerate() {
            let world = world().await;
            world.fake.hold(point);
            world.press("lab");
            world.called("fit lab").await;
            world.rest().await;
            if at == 2 {
                world.fake.told(|told| told.list = Some(2));
            }
            let card = |server: &mut mcsm_launcher::backend::Server| {
                change(server.card.as_mut().unwrap());
            };
            world.managers.change("lab", card);
            world.rest().await;
            world.fake.let_on();
            world.called("go oli_friend").await;
            assert_eq!(count(&world, "fit lab"), 2, "{point} {at}");
            assert_eq!(count(&world, "go oli_friend"), 1);
        }
    }
}

#[tokio::test(start_paused = true)]
async fn a_list_that_changes_under_the_work_is_asked_about_if_it_brings_something() {
    let world = world().await;
    world.fake.hold("loader");
    world.press("lab");
    world.called("loader lab").await;
    world.fake.told(|told| {
        let new = Ask::NewFromHost(vec!["눈싸움.jar".into()]);
        told.list = Some(2);
        told.plans.insert("lab".into(), plan(new, 0, vec![[9; 64]]));
    });
    let two = |server: &mut mcsm_launcher::backend::Server| {
        server.card.as_mut().unwrap().list = 2;
    };
    world.managers.change("lab", two);
    world.rest().await;
    world.fake.let_on();
    world.until(|shown| shown.doing.is_none()).await;
    world.rest().await;
    assert_eq!(world.text("lab"), "새 모드 1개");
    assert_eq!(count(&world, "go oli_friend"), 0);
}

#[tokio::test(start_paused = true)]
async fn a_server_that_is_off_or_gone_at_the_end_is_not_started() {
    for gone in [false, true] {
        for point in ["loader", "ready", "session"] {
            let world = world().await;
            let turn = match point {
                // The last look at the account comes in the turn of the folder.
                "session" => Some(fit::turn(&world.paths.games.join("lab")).await),
                _ => {
                    world.fake.hold(point);
                    None
                }
            };
            world.press("lab");
            world.called("loader lab").await;
            world.rest().await;
            world.managers.list.send_modify(|list| match gone {
                true => drop(list[0].servers.remove(0)),
                false => list[0].servers[0].card.as_mut().unwrap().state = State::Off,
            });
            world.rest().await;
            world.fake.let_on();
            drop(turn);
            world.until(|shown| shown.doing.is_none()).await;
            world.rest().await;
            assert_eq!(count(&world, "go oli_friend"), 0, "{point} {gone}");
            assert_eq!(world.now().playing, None);
        }
    }
}

/// Waits until the settings of the game are being set, which is the last wait before it.
async fn until_before_start(world: &World) {
    while !world
        .fake
        .told(|told| told.around.iter().any(|it| it.starts_with("before")))
    {
        sleep(Duration::from_millis(10)).await;
    }
    world.rest().await;
}

#[tokio::test(start_paused = true)]
async fn what_the_owner_changes_in_the_last_wait_before_the_game_is_not_started_over() {
    type Change = fn(&World);
    let stops: [(Change, &str); 3] = [
        (
            |world| {
                let off = |server: &mut Server| server.card.as_mut().unwrap().state = State::Off;
                world.managers.change("lab", off);
            },
            "서버 주인이 켜면 들어갈 수 있습니다",
        ),
        (
            |world| {
                let out = |server: &mut Server| server.card.as_mut().unwrap().let_in = Some(false);
                world.managers.change("lab", out);
            },
            "서버 주인이 아직 들여보내지 않았습니다. 닉네임을 알려 주세요",
        ),
        (|world| unlist(world, "lab"), ""),
    ];
    for (at, (change, text)) in stops.into_iter().enumerate() {
        let world = world().await;
        world.fake.hold("before");
        world.press("lab");
        until_before_start(&world).await;
        change(&world);
        world.rest().await;
        world.fake.let_on();
        world.until(|shown| shown.doing.is_none()).await;
        world.rest().await;
        assert_eq!(count(&world, "go oli_friend"), 0, "{at}");
        assert_eq!(world.now().playing, None, "{at}");
        assert_eq!(world.text("lab"), text, "{at}");
    }
    // Where it is another by then, it is made ready for that: once.
    let anew: [Change; 4] = [
        // Found by the manager alone: the address is as it was.
        |world| {
            let moved = |server: &mut Server| {
                server.card.as_mut().unwrap().forward = Some("198.51.100.7".into());
            };
            world.managers.change("lab", moved);
        },
        |world| {
            let moved = |server: &mut Server| {
                server.card.as_mut().unwrap().address = Some("other.example:25565".into());
            };
            world.managers.change("lab", moved);
        },
        |world| {
            world.fake.told(|told| told.list = Some(2));
            world
                .managers
                .change("lab", |server| server.card.as_mut().unwrap().list = 2);
        },
        |world| {
            world
                .managers
                .change("lab", |server| has_game_of(server, "26.5"))
        },
    ];
    for (at, change) in anew.into_iter().enumerate() {
        let world = world().await;
        world.fake.hold("before");
        world.press("lab");
        until_before_start(&world).await;
        assert_eq!(count(&world, "go oli_friend"), 0, "{at}");
        change(&world);
        world.rest().await;
        world.fake.let_on();
        world.called("go oli_friend").await;
        world.rest().await;
        assert_eq!(count(&world, "go oli_friend"), 1, "{at}");
        assert_eq!(count(&world, "way lab"), 2, "{at}");
    }
}

/// A manager that tells of another way each time does not keep the game from starting.
#[tokio::test(start_paused = true)]
async fn where_the_offer_never_stays_the_game_goes_over_the_link() {
    let world = world().await;
    let (list, times) = (world.managers.list.clone(), AtomicU64::new(0));
    let on_way = move || {
        let last = times.fetch_add(1, Ordering::SeqCst);
        list.send_modify(|list| {
            let card = list[0].servers.iter_mut().find(|one| one.id == "lab");
            let card = card.unwrap().card.as_mut().unwrap();
            card.forward = Some(format!("198.51.100.{last}"));
        });
    };
    world.fake.told(|told| told.on_way = Some(Box::new(on_way)));
    world.press("lab");
    world.until(|shown| shown.playing.is_some()).await;
    world
        .fake
        .told(|told| assert_eq!(told.by_link, [false, false, true]));
    assert_eq!(count(&world, "go oli_friend"), 1);
}

/// The manager says that it tells of another way, before the card of that is here.
#[tokio::test(start_paused = true)]
async fn what_the_manager_says_of_another_way_counts_before_its_card_comes() {
    // Its card comes after this long, if at all.
    for (after, by_link) in [
        (Some(300), vec![false, false]),
        (None, vec![false, false, true]),
    ] {
        let world = world().await;
        world.fake.told(|told| told.another = true);
        let began = tokio::time::Instant::now();
        world.press("lab");
        world.called("way lab").await;
        if let Some(after) = after {
            tokio::time::sleep(Duration::from_millis(after)).await;
            world.fake.told(|told| told.another = false);
            let moved = |server: &mut Server| {
                server.card.as_mut().unwrap().forward = Some("198.51.100.7".into());
            };
            world.managers.change("lab", moved);
        }
        world.called("go oli_friend").await;
        let took = began.elapsed();
        assert!(took < Duration::from_secs(5), "{took:?}");
        world.fake.told(|told| assert_eq!(told.by_link, by_link));
        assert_eq!(count(&world, "go oli_friend"), 1);
    }
}

/// The same while the start is written down: the game is held back until then.
#[tokio::test(start_paused = true)]
async fn what_the_owner_changes_while_the_game_is_held_back_is_seen_before_it_runs() {
    type Change = fn(&World);
    let stops: [(Change, &str); 3] = [
        (
            |world| {
                let off = |server: &mut Server| server.card.as_mut().unwrap().state = State::Off;
                world.managers.change("lab", off);
            },
            "서버 주인이 켜면 들어갈 수 있습니다",
        ),
        (
            |world| {
                let out = |server: &mut Server| server.card.as_mut().unwrap().let_in = Some(false);
                world.managers.change("lab", out);
            },
            "서버 주인이 아직 들여보내지 않았습니다. 닉네임을 알려 주세요",
        ),
        (|world| unlist(world, "lab"), ""),
    ];
    for (at, (change, text)) in stops.into_iter().enumerate() {
        let world = world().await;
        world.fake.hold("go");
        world.press("lab");
        world.called("go oli_friend").await;
        change(&world);
        world.rest().await;
        world.fake.let_on();
        world.until(|shown| shown.doing.is_none()).await;
        world.rest().await;
        assert_eq!(world.now().playing, None, "{at}");
        assert_eq!(world.text("lab"), text, "{at}");
        let door = Arc::strong_count(&world.fake.door);
        assert_eq!(door, 1, "{at}: the door is shut");
    }
    // Where it is another by then, it is made ready for that, and started once.
    let world = world().await;
    world.fake.hold("go");
    world.press("lab");
    world.called("go oli_friend").await;
    world.managers.change("lab", |server| {
        server.card.as_mut().unwrap().address = Some("other.example:25565".into());
    });
    world.rest().await;
    world.fake.let_on();
    world.until(|shown| shown.playing.is_some()).await;
    assert_eq!(count(&world, "go oli_friend"), 2);
    assert_eq!(count(&world, "way lab"), 2);
}

#[tokio::test(start_paused = true)]
async fn a_start_that_is_refused_leaves_the_log_of_the_game_before() {
    let world = world().await;
    world.plays("lab").await;
    world.ends(Ended::Failed { report: None }).await;
    let before = world.work.log(&id("lab")).await;
    assert!(!before.is_empty());
    world.fake.took();
    world.fake.hold("go");
    world.press("lab");
    world.called("go oli_friend").await;
    world.managers.change("lab", |server| {
        server.card.as_mut().unwrap().state = State::Off;
    });
    world.rest().await;
    world.fake.let_on();
    world.until(|shown| shown.doing.is_none()).await;
    assert_eq!(world.now().playing, None);
    assert_eq!(world.work.log(&id("lab")).await, before);
    // One that runs writes over what it printed.
    world.managers.change("lab", |server| {
        server.card.as_mut().unwrap().state = State::On;
    });
    world.rest().await;
    world.fake.took();
    world.plays("lab").await;
    assert_eq!(world.work.log(&id("lab")).await, "");
}

/// Else the friend who ends the launcher then is asked about a game that never was.
#[tokio::test(start_paused = true)]
async fn a_start_that_is_tried_again_goes_through_no_door_meanwhile() {
    let world = world().await;
    world.fake.told(|told| {
        let held = || {
            let source = std::io::Error::from_raw_os_error(32);
            let path = "X:/java.exe".into();
            mcsm_core::Error::Io { path, source }.into()
        };
        told.refusals.insert("go", Box::new(held));
    });
    world.press("lab");
    world.called("go oli_friend").await;
    world.rest().await;

    let doing = world.now().doing.unwrap();

    assert_eq!((doing.step, doing.by_door), (Step::Checking, false));
}

fn has_game_of(server: &mut Server, game: &str) {
    server.game = game.into();
    server.card.as_mut().unwrap().game = game.into();
}

#[tokio::test(start_paused = true)]
async fn a_size_that_cannot_be_had_is_a_fault_that_can_be_tried_again() {
    let world = world_with(two(), |told| {
        told.plans.insert("lab".into(), plan(Ask::First, 0, vec![]));
        let refuse = || mcsm_core::Error::Offline.into();
        told.refusals.insert("sizes", Box::new(refuse));
    })
    .await;
    world.work.look(&id("lab"));
    world.rest().await;
    let line = world.line("lab");
    assert_eq!(line.text, "파일을 확인하지 못했습니다");
    assert_eq!((line.big, line.acts), (Big::Dead, vec![Act::Again]));
    world.fake.told(|told| told.refusals.clear());
    world.work.act(&id("lab"), &Act::Again);
    world.rest().await;
    assert_eq!(world.line("lab").aside, "모두 428 MB");
}

#[tokio::test(start_paused = true)]
async fn a_size_is_that_of_the_version_it_was_asked_for() {
    let world = world_with(two(), |told| {
        told.plans.insert("lab".into(), plan(Ask::First, 0, vec![]));
    })
    .await;
    world.work.look(&id("lab"));
    world.rest().await;
    assert_eq!(count(&world, "sizes lab"), 1);
    world.fake.hold("sizes");
    world.managers.change("lab", |server| {
        server.card.as_mut().unwrap().game = "26.4.2".into();
    });
    world.rest().await;
    assert_eq!(count(&world, "sizes lab"), 2);
    assert_eq!(world.line("lab").aside, "파일 크기 확인 중");
    assert_eq!(world.line("lab").big, Big::Sizing { early: false });
}

#[tokio::test(start_paused = true)]
async fn what_was_stopped_is_looked_at_once_it_has_ended() {
    let world = world_with(two(), |told| {
        told.plans
            .insert("lab".into(), plan(Ask::First, MB, vec![]));
        told.deaf = true;
    })
    .await;
    world.work.look(&id("lab"));
    world.rest().await;
    world.fake.hold("fit");
    world.press("lab");
    world.called("fit lab").await;
    world.work.cancel();
    let plans = count(&world, "plan lab");
    world.rest().await;
    assert_eq!(count(&world, "plan lab"), plans, "it still works there");
    // It comes to its end all the same.
    world.fake.let_on();
    world.rest().await;
    assert_eq!(count(&world, "plan lab"), plans + 1);
    let shown = world.now();
    assert!(shown.fetched.is_empty() && shown.doing.is_none());
    assert_eq!(world.line("lab").big, Big::Play);
}

#[tokio::test(start_paused = true)]
async fn a_list_that_does_not_come_is_given_up_and_can_be_tried_again() {
    let world = world_with(two(), |told| {
        told.plans.insert("lab".into(), plan(Ask::First, 0, vec![]));
    })
    .await;
    world.fake.hold("pack");
    world.work.look(&id("lab"));
    sleep(Duration::from_secs(29)).await;
    assert_eq!(world.text("lab"), "파일 크기 확인 중");
    sleep(Duration::from_secs(2)).await;
    assert_eq!(world.text("lab"), "파일을 확인하지 못했습니다");
    world.fake.let_on();
    world.work.act(&id("lab"), &Act::Again);
    world.rest().await;
    assert_eq!(world.text("lab"), "처음 받는 서버입니다");
    // The same for one that is asked for by [플레이].
    world.fake.hold("pack");
    world.press("lab");
    sleep(Duration::from_secs(31)).await;
    let shown = world.now();
    assert_eq!(shown.doing, None);
    assert_eq!(shown.of[&id("lab")].failed, Some(Failed::Files));
}

#[tokio::test(start_paused = true)]
async fn a_new_look_ends_the_old_one() {
    let world = world().await;
    world.fake.hold("pack");
    for _ in 0..3 {
        world.work.look(&id("lab"));
        world.rest().await;
    }
    assert_eq!(Arc::strong_count(&world.fake.asking), 2);
}

#[tokio::test(start_paused = true)]
async fn the_folder_of_another_server_cannot_be_chosen() {
    let world = world().await;
    let of_oak = world.paths.games.join("OAK");
    for folder in [of_oak.clone(), of_oak.join("mods")] {
        let moved = world.work.set_folder(&id("lab"), folder).await;
        assert_eq!(moved, Moved::No);
    }
    // Nor one that is out of the list for now.
    world.work.set_folder(&id("oak"), "X:/oak".into()).await;
    world.work.take_out(&id("oak"), None);
    let moved = world.work.set_folder(&id("lab"), "x:/oak".into()).await;
    assert_eq!(moved, Moved::No);
}

#[tokio::test(start_paused = true)]
async fn the_time_to_take_it_back_counts_from_the_last_that_was_taken_out() {
    let world = world().await;
    world.managers.took();
    world.work.take_out(&id("lab"), None);
    sleep(Duration::from_secs(8)).await;
    world.work.take_out(&id("oak"), None);
    sleep(Duration::from_secs(5)).await;
    assert!(world.managers.took().is_empty());
    sleep(Duration::from_secs(6)).await;
    assert_eq!(world.managers.took(), ["remove 1"]);
}

#[tokio::test(start_paused = true)]
async fn a_link_that_is_put_in_anew_keeps_its_manager() {
    let world = world().await;
    world.managers.took();
    *world.managers.added.lock().unwrap() = Added::Same;
    *world.managers.slow.lock().unwrap() = Duration::from_secs(4);
    world.work.take_out(&id("lab"), None);
    world.work.take_out(&id("oak"), None);
    sleep(Duration::from_secs(8)).await;
    // The manager would go while the link is being taken in.
    world.work.add(invite(1, 2)).await.unwrap();
    sleep(Duration::from_secs(60)).await;
    assert!(world.managers.took().is_empty());
    assert!(world.now().find(&id("lab")).is_some());
}

#[tokio::test(start_paused = true)]
async fn what_goes_on_after_signing_in_belongs_to_one_server_and_one_press() {
    let ends: [fn(&World); 5] = [
        |world| world.work.act(&id("oak"), &Act::Again),
        |world| world.work.sign_out(),
        |world| world.work.cancel(),
        |world| _ = world.work.take_out(&id("lab"), None),
        |world| world.work.sign_in(),
    ];
    for (at, end) in ends.into_iter().enumerate() {
        let world = world().await;
        world.fake.told(|told| told.sessions.push_back(Out::NoNet));
        world.press("lab");
        world.until(|shown| shown.doing.is_none()).await;
        end(&world);
        world.rest().await;
        world.work.put_back(&id("lab"));
        world.work.act(&id("lab"), &Act::OpenBrowser);
        world.rest().await;
        assert_eq!(world.now().login, Login::In, "{at}");
        assert_eq!(world.now().doing, None, "{at}");
        assert_eq!(count(&world, "go oli_friend"), 0, "{at}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_way_that_fails_while_the_manager_is_there_is_told() {
    let world = world().await;
    world.fake.told(|told| {
        told.refusals.insert("way", Box::new(|| Error::Closed));
    });
    world.press("lab");
    world.until(|shown| shown.doing.is_none()).await;
    world.rest().await;
    let line = world.line("lab");
    let told = "서버에 연결하지 못했습니다";
    assert_eq!((line.big, &*line.text), (Big::Play, told));
    assert!(line.acts.is_empty());
    world.fake.told(|told| told.refusals.clear());
    world.press("lab");
    world.called("go oli_friend").await;

    // The same for the list, before anything was fetched.
    let world = world_with(two(), |told| {
        told.plans.insert("lab".into(), first(vec![]));
    })
    .await;
    world.work.look(&id("lab"));
    world.rest().await;
    world
        .fake
        .told(|told| told.packs = vec![NetError::Away].into());
    world.press("lab");
    world.until(|shown| shown.doing.is_none()).await;
    world.rest().await;
    let line = world.line("lab");
    assert_eq!((line.big, &*line.text), (GET, told));
}

/// A first plan with these files of the owner's.
fn first(from_host: Vec<[u8; 64]>) -> fit::Plan {
    plan(Ask::First, 0, from_host)
}

#[tokio::test(start_paused = true)]
async fn a_press_agrees_only_to_what_was_shown() {
    let changes: [fn(&World); 3] = [
        // Another file of the owner's.
        |world| {
            let other = first(vec![[2; 64]]);
            world
                .fake
                .told(|told| told.plans.insert("lab".into(), other));
        },
        // Another list, with the same of theirs.
        |world| world.fake.told(|told| told.list = Some(2)),
        // Something else is off.
        |world| world.work.turn(&id("lab"), Place::Mod, "a.jar", false),
    ];
    for (at, change) in changes.into_iter().enumerate() {
        let world = world_with(two(), |told| {
            told.plans.insert("lab".into(), first(vec![[1; 64]]));
        })
        .await;
        world.work.look(&id("lab"));
        world.rest().await;
        let seen = world.now();
        change(&world);
        world.managers.change("lab", |server| {
            server.card.as_mut().unwrap().list = 2;
        });
        world.rest().await;
        let line = world.line("lab");
        assert_eq!(line.big, GET, "{at}: the words are the same");
        world.press_as("lab", &seen);
        assert_eq!(world.now().doing, None, "{at}");
        // What is shown now can be agreed to.
        world.fake.told(|told| told.list = Some(2));
        world.work.look(&id("lab"));
        world.rest().await;
        world.press("lab");
        world.called("go oli_friend").await;
    }
}

#[tokio::test(start_paused = true)]
async fn what_was_agreed_to_holds_for_that_list_and_that_link() {
    // The list changes after the press, and the launcher sees it first in its work.
    for is_first in [true, false] {
        let world = world_with(two(), |told| {
            let ask = match is_first {
                true => Ask::First,
                false => Ask::NewFromHost(vec!["a.jar".into()]),
            };
            told.plans.insert("lab".into(), plan(ask, 0, vec![[1; 64]]));
        })
        .await;
        world.work.look(&id("lab"));
        world.rest().await;
        world.fake.hold("pack");
        world.press("lab");
        world.fake.told(|told| told.list = Some(2));
        world.managers.change("lab", |server| {
            server.card.as_mut().unwrap().list = 2;
        });
        world.fake.let_on();
        sleep(Duration::from_secs(10)).await;
        // Of files that were agreed to already nothing is asked again.
        assert_eq!(count(&world, "go oli_friend"), usize::from(!is_first));
    }

    let world = world_with(two(), |told| {
        told.plans.insert("lab".into(), first(vec![]));
    })
    .await;
    world.work.look(&id("lab"));
    world.rest().await;
    let seen = world.now();
    *world.managers.added.lock().unwrap() = Added::Changed;
    world.work.add(invite(1, 9)).await.unwrap();
    assert_eq!(world.line("lab").big, GET);
    world.press_as("lab", &seen);
    assert_eq!(world.now().doing, None);
}

#[tokio::test(start_paused = true)]
async fn only_a_list_that_was_taken_is_kept() {
    let world = world().await;
    let kept = || world.fake.told(|told| std::mem::take(&mut told.keeps));
    world.work.look(&id("lab"));
    world.rest().await;
    assert_eq!(kept(), [("lab".to_string(), 1)]);
    // One that came, and whose work or look ends before it is taken.
    world.fake.told(|told| told.list = Some(2));
    world.managers.change("lab", |server| {
        server.card.as_mut().unwrap().list = 2;
    });
    world.rest().await;
    assert_eq!(kept(), [("lab".to_string(), 2)]);
    world.fake.hold("plan");
    world.press("lab");
    world.rest().await;
    assert!(kept().is_empty());
    world.work.cancel();
    world.fake.let_on();
    world.rest().await;
    assert!(kept().is_empty());
}

#[tokio::test(start_paused = true)]
async fn the_game_goes_to_the_address_that_was_found_last() {
    let world = world().await;
    world.plays("lab").await;
    let went = world.fake.told(|told| told.went.clone());
    assert_eq!(went, ["127.0.0.1:5123".parse().unwrap()]);
}

#[tokio::test(start_paused = true)]
async fn a_modpack_that_is_not_read_stops_the_game_and_a_mod_that_is_lacking_does_not() {
    let world = world_with(two(), |told| {
        let mut lacking = plan(Ask::Nothing, 0, vec![]);
        lacking.lacking = Lacks::Owner(Some(1));
        told.plans.insert("lab".into(), lacking);
        told.fitted = vec!["lab".into()];
        told.unread = true;
    })
    .await;
    world.press("lab");
    world.until(|shown| shown.doing.is_none()).await;
    world.rest().await;
    assert_eq!(count(&world, "fit lab"), 1);
    assert_eq!(count(&world, "loader lab"), 0);
    let line = world.line("lab");
    assert_eq!(
        line.text,
        "서버 파일에 문제가 있습니다. 서버 주인에게 알려 주세요"
    );
    assert_eq!(line.acts, [Act::Again]);
    world.fake.told(|told| told.unread = false);
    world.work.act(&id("lab"), &Act::Again);
    world.rest().await;
    world.press("lab");
    world.called("go oli_friend").await;
}

#[tokio::test(start_paused = true)]
async fn a_game_that_was_started_is_known_before_its_window_is_there() {
    let world = world().await;
    assert_eq!(world.now().carried(), None);
    world.press("lab");
    world.called("go oli_friend").await;
    world.rest().await;
    let shown = world.now();
    assert_eq!(shown.carried(), Some(&id("lab")));
    assert_eq!(world.line("lab").big, Big::Busy("켜는 중"));
    // Its door is not shut by looking for the manager anew.
    world.managers.took();
    world
        .managers
        .list
        .send_modify(|list| list[0].reach = Reach::Away);
    world.rest().await;
    world.work.act(&id("oak"), &Act::Again);
    world.rest().await;
    assert!(world.managers.took().is_empty());
    world.game(|look| look.window = true);
    world.until(|shown| shown.plays(&id("lab"))).await;
    assert_eq!(world.now().carried(), Some(&id("lab")));
    world.ends(Ended::Fine).await;
    assert_eq!(world.now().carried(), None);
}

#[tokio::test(start_paused = true)]
async fn nothing_is_begun_in_a_folder_on_its_way_to_the_bin() {
    let world = world().await;
    world.fake.hold("to_bin");
    world.work.take_out(&id("lab"), world.folder("lab").await);
    world.called("to_bin lab").await;
    world.press("lab");
    assert_eq!(world.now().doing, None);
    world.fake.let_on();
    world.rest().await;
    assert!(world.now().find(&id("lab")).is_none());
}

/// Over a connection within this PC to a manager that knows who may join.
#[tokio::test(flavor = "multi_thread")]
async fn the_line_follows_the_whitelist_of_a_manager_that_is_told_who_plays() {
    let (door, host, key) =
        common::manager(vec![common::card("lab", "모드 실험실", State::On)]).await;
    *door.white.lock().unwrap() = Some(Vec::new());
    let temp = tempfile::tempdir().unwrap();
    let paths = Paths::under(temp.path());
    paths.make().unwrap();
    let net = Net::Here { host: host.port() };
    let real = Arc::new(Real::open(&paths, net).await.unwrap());
    let hands = hands(
        &paths,
        Told {
            player: Some(player("oli_friend")),
            fitted: vec!["lab".into()],
            ..Told::default()
        },
    );
    let choices = Choices::open(&paths).unwrap();
    let order = LayoutStore::open(&paths.core());
    let work = Work::open(real.clone(), hands, None, choices, order, 16 * 1024);
    let lab = Id {
        host: key.id(),
        server: "lab".into(),
    };
    let until = async |asked: &dyn Fn(&Line) -> bool| {
        let mut shown = work.shown();
        let found = shown.wait_for(|shown| shown.find(&lab).is_some() && asked(&line(shown, &lab)));
        let found = tokio::time::timeout(common::LONG, found).await;
        line(&found.expect("it does not come").unwrap(), &lab)
    };
    let me = mcsm_link::Player {
        name: "oli_friend".into(),
        id: player("oli_friend").id.into_bytes(),
    };
    let said = || door.said.lock().unwrap().last().cloned().unwrap();

    let secret = *door.secret.lock().unwrap();
    let link = Invite {
        host: key.id(),
        secret,
    };
    real.add(link).await.unwrap();
    let stranger = until(&|line| line.text.contains("들여보내지 않았습니다")).await;
    assert_eq!(stranger.big, Big::Dead);
    let (connection, first, who) = said();
    assert_eq!(who.as_ref(), Some(&me));

    // The owner puts them on the list, and nothing is pressed here.
    door.white.lock().unwrap().as_mut().unwrap().push(me);
    door.tell();
    let ready = until(&|line| line.big == Big::Play).await;
    assert_eq!(ready.text, "3 / 20");
    assert_eq!(said().1, first, "it was said again");

    work.sign_out();
    let mut told = door.told.subscribe();
    let nobody = told.wait_for(|told| told.servers[0].let_in.is_none());
    let nobody = tokio::time::timeout(common::LONG, nobody).await;
    drop(nobody.expect("it was not told").unwrap());
    let (same, last, who) = said();
    assert_eq!((same, who), (connection, None));
    assert!(last > first);
    until(&|line| line.big == Big::SignIn).await;
    real.close().await;
    host.close().await;
}

#[tokio::test(start_paused = true)]
async fn an_agreement_is_of_one_server() {
    let world = world_with(two(), |told| {
        for server in ["lab", "oak"] {
            told.plans.insert(server.into(), first(vec![[1; 64]]));
        }
    })
    .await;
    for server in ["lab", "oak"] {
        world.work.look(&id(server));
        world.rest().await;
    }
    let of_lab = world.now().consent(&id("lab"));
    world.work.press(&id("oak"), GET, of_lab.as_ref());
    assert_eq!(world.now().doing, None);
    world.press("oak");
    assert!(world.now().does(&id("oak")));
}

#[tokio::test(start_paused = true)]
async fn a_new_link_under_the_work_begins_it_anew() {
    let world = world().await;
    world.fake.hold("ready");
    world.press("lab");
    world.called("ready lab").await;
    *world.managers.added.lock().unwrap() = Added::Changed;
    world.work.add(invite(1, 9)).await.unwrap();
    world.fake.let_on();
    world.called("go oli_friend").await;
    assert_eq!(count(&world, "fit lab"), 2);
}

/// The game of a server is this one now.
fn has_game(managers: &Managers, game: &str) {
    managers.change("lab", |server| {
        server.card.as_mut().unwrap().game = game.into();
    });
}

#[tokio::test(start_paused = true)]
async fn what_goes_wrong_with_a_game_the_server_has_no_more_is_no_fault() {
    for point in ["sizes", "loader", "ready"] {
        let world = world().await;
        world.fake.hold(point);
        world.press("lab");
        world.called(&format!("{point} lab")).await;
        world.fake.told(|told| {
            let refuse = || mcsm_core::Error::Offline.into();
            told.refusals.insert(point, Box::new(refuse));
        });
        has_game(&world.managers, "26.4.2");
        world.rest().await;
        // The second time it is there.
        world.fake.let_on();
        world.fake.hold("plan");
        world.rest().await;
        assert!(world.now().does(&id("lab")), "{point}");
        world.fake.told(|told| told.refusals.clear());
        world.fake.let_on();
        world.called("go oli_friend").await;
    }
}

#[tokio::test(start_paused = true)]
async fn a_server_that_is_another_each_time_is_given_up() {
    let world = world().await;
    world.fake.told(|told| {
        let refuse = || mcsm_core::Error::Offline.into();
        told.refusals.insert("loader", Box::new(refuse));
    });
    world.fake.hold("loader");
    world.press("lab");
    // More often than it is begun.
    for time in 1..10 {
        world.rest().await;
        has_game(&world.managers, &format!("26.5.{time}"));
        world.rest().await;
        // It goes on to the loader once more, and no further.
        world.fake.let_on();
        world.fake.hold("plan");
        world.rest().await;
        world.fake.let_on();
        world.fake.hold("loader");
    }
    world.until(|shown| shown.doing.is_none()).await;
    world.rest().await;
    // Once, and five times anew.
    assert_eq!(count(&world, "loader lab"), 6);
    let line = world.line("lab");
    assert_eq!(
        line.text,
        "서버 파일에 문제가 있습니다. 서버 주인에게 알려 주세요"
    );
    assert_eq!(line.acts, [Act::Again]);
}

#[tokio::test(start_paused = true)]
async fn the_size_of_a_game_is_gone_with_it_also_where_nobody_looks() {
    let world = world_with(two(), |told| {
        for server in ["lab", "oak"] {
            told.plans.insert(server.into(), first(vec![]));
        }
    })
    .await;
    for server in ["lab", "oak"] {
        world.work.look(&id(server));
        world.rest().await;
    }
    assert_eq!(world.line("lab").big, GET);
    has_game(&world.managers, "26.4.2");
    world.rest().await;
    assert_eq!(world.line("lab").big, Big::Sizing { early: false });
    assert_eq!(world.line("lab").aside, "파일 크기 확인 중");
    assert_eq!(world.line("oak").big, GET);
    world.work.look(&id("lab"));
    world.rest().await;
    assert_eq!(world.line("lab").big, GET);
}

/// Whatever way it is another: by its path, or one that came to the same path.
#[tokio::test(start_paused = true)]
async fn only_the_folder_that_was_shown_goes_to_the_bin() {
    let world = world().await;
    let lab = id("lab");
    let mut asked = 0;
    for another in [
        "by its path",
        "at its path",
        "gone",
        "gone before",
        "unread",
    ] {
        let seen = world.work.see_folder(&lab).await;
        match another {
            "by its path" => {
                let moved = world.work.set_folder(&lab, "X:/new".into()).await;
                assert_eq!(moved, Moved::LeftSome);
            }
            "at its path" => world.fake.told(|told| {
                told.others.insert(seen.folder.clone(), 1);
            }),
            "gone" => world
                .fake
                .told(|told| _ = told.gone.insert(seen.folder.clone())),
            // Unknown is never the same as unknown.
            "gone before" => assert_eq!(seen.there, OnDisk::Nothing),
            _ => world.fake.told(|told| {
                told.gone.clear();
                told.unseen = true;
            }),
        }
        let seen = match another {
            "unread" => world.work.see_folder(&lab).await,
            _ => seen,
        };
        assert!(world.work.take_out(&lab, Some(seen)));
        world.rest().await;
        assert_eq!(count(&world, "to_bin lab"), 0, "{another}");
        assert!(world.now().find(&lab).is_some(), "{another}");
        // They are asked anew, and nothing says that it failed.
        let (number, of) = world.now().asks_anew.pop().expect(another);
        assert!(number > asked && of == lab, "{another}");
        asked = number;
        assert!(world.notices().is_empty(), "{another}");
    }
    // What is there now does.
    world.fake.told(|told| told.unseen = false);
    let seen = world.work.see_folder(&lab).await;
    world.work.take_out(&lab, Some(seen));
    world.rest().await;
    assert_eq!(count(&world, "to_bin lab"), 1);
    assert_eq!(world.now().asks_anew, [(asked, lab)]);
}

/// Its owner hides it while the friend is asked, or after they said yes.
#[tokio::test(start_paused = true)]
async fn a_server_that_left_the_list_is_not_deleted_and_not_asked_about() {
    let world = world().await;
    let lab = id("lab");
    let seen = world.folder("lab").await;
    // It waits for the folder of another server, and is gone by then.
    world.fake.hold("can_hold");
    let oak = id("oak");
    let moves = world.work.set_folder(&oak, "X:/oak".into());
    let meanwhile = async {
        world.rest().await;
        assert!(world.work.take_out(&lab, seen.clone()));
        world.rest().await;
        unlist(&world, "lab");
        world.rest().await;
        world.fake.let_on();
    };
    let _ = tokio::join!(moves, meanwhile);
    world.rest().await;
    assert_eq!(count(&world, "to_bin lab"), 0);
    assert!(world.now().asks_anew.is_empty());
    // Nor is one that was gone before.
    assert!(!world.work.take_out(&lab, seen));
    assert!(!world.work.take_out(&lab, None));
}

/// Its owner hides it at the last: the folder stays, and all that was chosen.
#[tokio::test(start_paused = true)]
async fn a_server_that_is_hidden_on_the_way_to_the_bin_keeps_all() {
    let lab = id("lab");
    for point in ["whose", "turn", "before the bin", "to_bin"] {
        let world = world().await;
        world.work.set_memory(&lab, Some(3072));
        let seen = world.folder("lab").await;
        world.fake.hold(point);
        assert!(world.work.take_out(&lab, seen));
        world.rest().await;
        unlist(&world, "lab");
        world.rest().await;
        world.fake.let_on();
        world.rest().await;
        // Windows had it already when the last of them began.
        let went = point == "to_bin";
        assert_eq!(count(&world, "to_bin lab"), usize::from(went), "{point}");
        let said = match went {
            true => "게임 폴더를 휴지통으로 보냈습니다",
            false => "게임 폴더를 휴지통으로 보내지 못했습니다",
        };
        assert_eq!(world.notices(), [said], "{point}");
        assert!(world.now().asks_anew.is_empty(), "{point}");
        relist(&world.managers, "lab");
        world.rest().await;
        assert!(world.now().find(&lab).is_some(), "{point}");
        assert_eq!(world.now().of[&lab].own.memory_mb, Some(3072), "{point}");
    }
}

/// The list is another already and nobody was told yet: the list itself is asked before
/// what was chosen is forgotten.
#[tokio::test(start_paused = true)]
async fn a_server_that_is_hidden_while_its_folder_goes_keeps_what_was_chosen() {
    let world = world().await;
    let lab = id("lab");
    world.work.set_memory(&lab, Some(3072));
    let seen = world.folder("lab").await;
    let (managers, shown) = (world.managers.clone(), world.work.shown());
    let hides = move || {
        managers
            .list
            .send_modify(|list| list[0].servers.retain(|one| one.id != "lab"));
        assert!(shown.borrow().find(&id("lab")).is_some(), "still shown");
    };
    world
        .fake
        .told(|told| told.after_bin = Some(Box::new(hides)));
    assert!(world.work.take_out(&lab, seen));
    world.rest().await;
    assert_eq!(count(&world, "to_bin lab"), 1);
    assert!(world.now().find(&lab).is_none());
    relist(&world.managers, "lab");
    world.rest().await;
    assert!(world.now().find(&lab).is_some());
    assert_eq!(world.now().of[&lab].own.memory_mb, Some(3072));
}

/// The list comes on one thread while a server is put back on another. Which ones are
/// hidden is read as the list is shown, and not before.
#[tokio::test(flavor = "multi_thread")]
async fn a_list_that_comes_as_a_server_is_put_back_does_not_hide_it_again() {
    use std::sync::mpsc::channel;
    let world = world().await;
    let lab = id("lab");
    let long = Duration::from_secs(10);
    assert!(world.work.take_out(&lab, None));
    assert!(world.now().find(&lab).is_none());
    // Putting it back stops once it is noted, before anything is shown of it.
    let (tell, noted) = channel();
    let (go_on, goes_on) = channel::<()>();
    let stops = move || {
        tell.send(()).unwrap();
        let _ = goes_on.recv_timeout(long);
    };
    world
        .fake
        .told(|told| told.meanwhile = Some(Box::new(stops)));
    let mut shown = world.work.shown();
    {
        // Nothing can be shown while this is held: the list has come that far and waits.
        let _held = shown.borrow();
        world.managers.change("oak", |one| one.name = "new".into());
        std::thread::sleep(Duration::from_millis(200));
        let (work, lab) = (world.work.clone(), lab.clone());
        std::thread::spawn(move || work.put_back(&lab));
        noted.recv_timeout(long).unwrap();
    }
    let oak = id("oak");
    let came = shown.wait_for(|shown| shown.find(&oak).is_some_and(|(_, one)| one.name == "new"));
    assert!(tokio::time::timeout(long, came).await.is_ok());
    assert!(world.now().find(&lab).is_some());
    go_on.send(()).unwrap();
}

/// A drive that wakes up answers the first question after the second.
#[tokio::test(start_paused = true)]
async fn of_several_looks_for_a_folder_the_last_one_counts() {
    let world = world().await;
    let lab = id("lab");
    let folder = world.now().of[&lab].folder.clone();
    world.fake.told(|told| _ = told.gone.insert(folder));
    world.fake.hold("not there");
    world.work.look_for_folder(&lab);
    world.rest().await;
    world.fake.told(|told| told.gone.clear());
    world.work.look_for_folder(&lab);
    world.rest().await;
    assert_eq!(world.now().of[&lab].there, Some(true));
    world.fake.let_on();
    world.rest().await;
    assert_eq!(world.now().of[&lab].there, Some(true));
}

#[tokio::test(start_paused = true)]
async fn whether_the_folder_is_there_is_looked_for_on_the_disk() {
    let world = world().await;
    let lab = id("lab");
    let there = |world: &World| world.now().of[&lab].there;
    world.work.look_for_folder(&lab);
    world.rest().await;
    assert_eq!(there(&world), Some(true));
    // It was fitted once, and somebody took it away.
    let folder = world.now().of[&lab].folder.clone();
    world.fake.told(|told| _ = told.gone.insert(folder));
    world.rest().await;
    assert_eq!(there(&world), Some(true), "nothing looks by itself");
    world.work.look_for_folder(&lab);
    world.rest().await;
    assert_eq!(there(&world), Some(false));
}

#[tokio::test(start_paused = true)]
async fn a_server_does_not_go_while_its_folder_is_being_changed() {
    let world = world().await;
    let lab = id("lab");
    world.fake.hold("can_hold");
    let moves = world.work.set_folder(&lab, "X:/new".into());
    let meanwhile = async {
        world.rest().await;
        assert_eq!(world.now().of[&lab].moves, 1);
        assert!(!world.work.take_out(&lab, None));
        assert!(!world.work.take_out(&lab, world.folder("lab").await));
        // Another one is not concerned.
        assert!(world.work.take_out(&id("oak"), None));
        world.fake.let_on();
    };
    let (moved, ()) = tokio::join!(moves, meanwhile);
    assert_eq!(moved, Moved::LeftSome);
    assert_eq!(world.now().of[&lab].moves, 0);
    assert!(world.now().find(&lab).is_some());
    assert!(world.work.take_out(&lab, None));
    // One that was taken out before gets no other folder.
    assert_eq!(
        world.work.set_folder(&lab, "X:/newer".into()).await,
        Moved::No
    );
    assert_eq!(world.now().of[&lab].moves, 0);
}

#[tokio::test(start_paused = true)]
async fn only_the_folder_that_was_offered_is_opened() {
    let world = world().await;
    let lab = id("lab");
    let seen = world.folder("lab").await.unwrap().folder;
    world.fake.took();
    world.work.open_folder(&lab, &seen);
    world.rest().await;
    assert_eq!(world.fake.took(), ["open lab"]);
    assert!(world.notices().is_empty());
    world
        .work
        .open_folder(&lab, std::path::Path::new("X:/before"));
    world.rest().await;
    assert!(world.fake.took().is_empty());
    assert_eq!(world.notices(), ["게임 폴더가 바뀌었습니다"]);
    world.fake.told(|told| _ = told.gone.insert(seen.clone()));
    world.work.open_folder(&lab, &seen);
    world.rest().await;
    assert_eq!(world.notices()[1], "게임 폴더가 없습니다");
}

#[tokio::test(start_paused = true)]
async fn a_server_is_not_put_back_while_its_manager_is_being_forgotten() {
    let world = world().await;
    world.managers.took();
    *world.managers.slow.lock().unwrap() = Duration::from_secs(4);
    world.work.take_out(&id("lab"), None);
    world.work.take_out(&id("oak"), None);
    sleep(Duration::from_secs(12)).await;
    assert_eq!(world.managers.took(), ["remove 1"]);
    world.work.put_back(&id("lab"));
    world.rest().await;
    assert!(
        world.now().find(&id("lab")).is_none(),
        "it is on its way out"
    );
    // Before that it can be.
    let world = self::world().await;
    world.work.take_out(&id("lab"), None);
    world.work.put_back(&id("lab"));
    world.rest().await;
    assert!(world.now().find(&id("lab")).is_some());
}

#[tokio::test(start_paused = true)]
async fn looking_for_another_manager_gives_up_what_waits_for_the_sign_in() {
    let world = world_with(
        vec![
            manager(1, vec![server("lab", "모드 실험실", State::On)]),
            manager(2, vec![server("oak", "참나무 마을", State::On)]),
        ],
        |told| {
            told.fitted = vec!["lab".into()];
            told.sessions.push_back(Out::NoNet);
        },
    )
    .await;
    world
        .managers
        .list
        .send_modify(|list| list[1].reach = Reach::Away);
    world.press("lab");
    world.until(|shown| shown.login != Login::In).await;
    let oak = Id {
        host: [2; 32],
        server: "oak".into(),
    };
    world.work.act(&oak, &Act::Again);
    world.work.act(&id("lab"), &Act::OpenBrowser);
    world.until(|shown| shown.login == Login::In).await;
    world.rest().await;
    assert_eq!(world.now().doing, None);
}

/// The sign-in is over, and what waited for it has not begun yet.
#[tokio::test(start_paused = true)]
async fn what_waits_can_be_given_up_until_it_begins() {
    let ends: [fn(&World); 3] = [
        |world| world.work.cancel(),
        |world| world.work.stop_sign_in(),
        |world| world.work.act(&id("oak"), &Act::Again),
    ];
    for (at, end) in ends.into_iter().enumerate() {
        let world = Arc::new(world().await);
        let expired = |told: &mut Told| told.sessions.push_back(Out::Expired);
        world.fake.told(expired);
        world.press("lab");
        world.until(|shown| shown.login != Login::In).await;
        let same = Arc::downgrade(&world);
        let on_me = move || end(&same.upgrade().unwrap());
        *world.managers.on_me.lock().unwrap() = Some(Box::new(on_me));
        world.press("lab");
        world.until(|shown| shown.login == Login::In).await;
        world.rest().await;
        assert_eq!(world.now().doing, None, "{at}");
        assert_eq!(count(&world, "go oli_friend"), 0, "{at}");
    }
}

#[tokio::test(start_paused = true)]
async fn the_record_of_a_game_stays_when_another_is_started() {
    let world = world().await;
    world.plays("lab").await;
    world.ends(Ended::Failed { report: None }).await;
    let before = world.work.log(&id("lab")).await;
    assert!(!before.is_empty());
    world.fake.took();
    world.plays("oak").await;
    assert_eq!(world.work.log(&id("lab")).await, before);
}

#[tokio::test(start_paused = true)]
async fn a_fault_while_the_server_has_no_card_begins_anew() {
    for has_new_link in [true, false] {
        let world = world().await;
        world.fake.hold("loader");
        world.press("lab");
        world.called("loader lab").await;
        world.fake.told(|told| {
            let refuse = || mcsm_core::Error::Offline.into();
            told.refusals.insert("loader", Box::new(refuse));
        });
        if has_new_link {
            *world.managers.added.lock().unwrap() = Added::Changed;
            world.work.add(invite(1, 9)).await.unwrap();
        }
        let before = world.managers.list.borrow().clone();
        world.managers.list.send_modify(|list| {
            list[0].reach = Reach::Connecting;
            list[0].servers[0].card = None;
        });
        world.rest().await;
        world.fake.let_on();
        world.rest().await;
        assert!(world.now().does(&id("lab")), "{has_new_link}");
        world.fake.told(|told| told.refusals.clear());
        world.managers.list.send_replace(before);
        world.called("go oli_friend").await;
    }
}

#[tokio::test(start_paused = true)]
async fn a_download_of_a_game_that_broke_is_sized_for_the_game_there_is_now() {
    let broken = || mcsm_core::Error::Offline.into();
    let full = || mcsm_core::Error::DiskFull { need: Some(5) }.into();
    let refusals: [fn() -> Error; 2] = [broken, full];
    for (at, refuse) in refusals.into_iter().enumerate() {
        let world = world_with(two(), |told| {
            told.plans.insert("lab".into(), first(vec![]));
        })
        .await;
        world.work.look(&id("lab"));
        world.rest().await;
        world
            .fake
            .told(|told| told.refusals.insert("ready", Box::new(refuse)));
        world.press("lab");
        world.until(|shown| shown.doing.is_none()).await;
        world.rest().await;
        assert!(world.now().of[&id("lab")].fitted);
        assert_eq!(world.line("lab").big, GET, "{at}");
        world.fake.hold("sizes");
        has_game(&world.managers, "26.4.2");
        world.rest().await;
        let line = world.line("lab");
        let sizing = Big::Sizing { early: false };
        assert_eq!(
            (line.big, &*line.aside),
            (sizing, "파일 크기 확인 중"),
            "{at}"
        );
        assert!(!line.text.contains("5 B"), "{}", line.text);
        world.fake.let_on();
        world.rest().await;
        let line = world.line("lab");
        assert_eq!((line.big, &*line.aside), (GET, "모두 428 MB"), "{at}");
        // It cannot be told.
        world.fake.told(|told| {
            let refuse = || mcsm_core::Error::Offline.into();
            told.refusals.insert("sizes", Box::new(refuse));
        });
        has_game(&world.managers, "26.4.3");
        world.rest().await;
        let line = world.line("lab");
        assert_eq!(line.big, Big::Dead, "{at}");
        assert_eq!(line.acts.last(), Some(&Act::Again), "{at}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_press_on_an_old_button_elsewhere_gives_up_what_waits_for_the_sign_in() {
    let world = world().await;
    world.fake.told(|told| told.sessions.push_back(Out::NoNet));
    world.press("lab");
    world.until(|shown| shown.login != Login::In).await;
    // It is another by now.
    world.work.press(&id("oak"), Big::Play, None);
    world.work.act(&id("lab"), &Act::OpenBrowser);
    world.until(|shown| shown.login == Login::In).await;
    world.rest().await;
    assert_eq!(world.now().doing, None);
}

// The friend's own.

fn found(project: &str) -> mcsm_core::content::modrinth::Found {
    mcsm_core::content::modrinth::Found {
        project: project.into(),
        slug: project.into(),
        title: project.into(),
        author: String::new(),
        description: String::new(),
        categories: Vec::new(),
        loaders: Vec::new(),
        games: Vec::new(),
        downloads: 0,
        modified: SystemTime::UNIX_EPOCH,
        icon: None,
    }
}

#[tokio::test(start_paused = true)]
async fn a_mod_of_ones_own_is_told_and_taken_back_once() {
    let world = world().await;
    let files = vec![PathBuf::from("X:/from/map.jar")];
    let (put, number) = world
        .work
        .put_mine(&id("lab"), Place::Mod, files.clone())
        .await;
    assert_eq!(put, files);
    let last = world.now().notices.last().cloned().unwrap();
    assert_eq!((&*last.text, last.back), ("map.jar을 넣었습니다", number));
    assert!(world.now().of[&id("lab")].mine.has_mods_on());
    world.fake.took();
    assert!(!world.work.take_back(number.unwrap() + 1).await);
    assert!(world.work.take_back(number.unwrap()).await);
    assert!(!world.work.take_back(number.unwrap()).await);
    world.rest().await;
    let backs = world.fake.took();
    assert_eq!(backs.iter().filter(|call| *call == "mine back").count(), 1);
}

#[tokio::test(start_paused = true)]
async fn only_the_last_change_is_taken_back() {
    let world = world().await;
    let files = |name: &str| vec![PathBuf::from(name)];
    let lab = id("lab");
    let first = world.work.put_mine(&lab, Place::Mod, files("a.jar"));
    let first = first.await.1.unwrap();
    let a = At::new(Place::Mod, "a.jar");
    world.work.take_out_mine(&id("lab"), &a);
    world.rest().await;
    let last = world.now().notices.last().cloned().unwrap();
    assert_eq!(last.text, "a.jar을 뺐습니다");
    assert_ne!(last.back, Some(first));
    world.fake.took();
    world.work.take_back(first).await;
    world.rest().await;
    assert!(!world.fake.took().contains(&"mine back".to_string()));
    world.work.take_back(last.back.unwrap()).await;
    world.called("mine back").await;
}

#[tokio::test(start_paused = true)]
async fn what_is_changed_under_a_game_is_said_to_count_from_the_next() {
    let world = world_with(two(), |told| {
        told.fitted = vec!["lab".into()];
        told.mine.files = vec![my_mod("a.jar")];
    })
    .await;
    world.plays("lab").await;
    world.fake.told(|told| told.waits = true);
    let a = At::new(Place::Mod, "a.jar");
    world.work.turn_mine(&id("lab"), &a, false);
    world.rest().await;
    assert_eq!(world.notices(), ["다음 플레이부터 적용됩니다"]);
    assert!(!world.now().of[&id("lab")].mine.files[0].on, "as asked");
}

#[tokio::test(start_paused = true)]
async fn a_server_without_a_loader_gets_fabric_for_a_mod_of_ones_own() {
    let world = world_with(two(), |told| {
        told.fitted = vec!["lab".into(), "oak".into()];
        told.mine.files = vec![my_mod("a.jar")];
    })
    .await;
    world.plays("lab").await;
    world.ends(Ended::Fine).await;
    world.work.turn_all(&id("lab"), Place::Mod, false);
    world.rest().await;
    world.plays("lab").await;
    let loaders = world.fake.told(|told| told.loaders.clone());
    assert_eq!(loaders, [Some(mcsm_link::LoaderKind::Fabric), None]);
}

#[tokio::test(start_paused = true)]
async fn a_mod_that_is_turned_while_the_game_is_made_ready_makes_it_ready_anew() {
    let world = world_with(two(), |told| {
        told.fitted = vec!["lab".into()];
        told.mine.files = vec![my_mod("a.jar")];
        told.mine.all_off = vec![Place::Mod];
    })
    .await;
    world.fake.hold("ready");
    world.press("lab");
    world.called("ready lab").await;
    world.work.turn_all(&id("lab"), Place::Mod, true);
    world.rest().await;
    world.fake.let_on();
    world.called("go oli_friend").await;
    let loaders = world.fake.told(|told| told.loaders.clone());
    assert_eq!(loaders, [None, Some(mcsm_link::LoaderKind::Fabric)]);
}

#[tokio::test(start_paused = true)]
async fn after_an_error_it_is_played_without_ones_own_mods_which_all_stay() {
    let world = world_with(two(), |told| {
        told.fitted = vec!["lab".into()];
        told.mine.files = vec![my_mod("a.jar")];
    })
    .await;
    world.plays("lab").await;
    world.ends(Ended::Failed { report: None }).await;
    assert_eq!(world.line("lab").acts.first(), Some(&Act::PlayWithout));
    world.fake.took();
    world.work.act(&id("lab"), &Act::PlayWithout);
    world.called("go oli_friend").await;
    let calls = world.fake.took();
    assert_eq!(calls[0], "mine all false");
    let mine = &world.now().of[&id("lab")].mine;
    assert!(mine.is_all_off(Place::Mod) && mine.files[0].on);
    // Without one that is on there is nothing to be left out.
    world.game(|look| look.window = true);
    world.until(|shown| shown.plays(&id("lab"))).await;
    world.ends(Ended::Failed { report: None }).await;
    assert!(!world.line("lab").acts.contains(&Act::PlayWithout));
}

#[tokio::test(start_paused = true)]
async fn what_was_found_is_put_in_and_what_stands_in_its_way_is_told() {
    let world = world_with(two(), |told| {
        told.fitted = vec!["lab".into()];
    })
    .await;
    let put = |project: &str| {
        let work = &world.work;
        work.put_found(&id("lab"), Place::Mod, &found(project));
    };
    world.fake.hold("fetch");
    put("map");
    world.called("fetch map").await;
    let adding = world.now().of[&id("lab")].adding.clone();
    assert_eq!(adding.as_deref(), Some("map"));
    put("other");
    world.fake.let_on();
    world.called("mine put map.jar").await;
    world.rest().await;
    assert!(!world.fake.calls().contains(&"fetch other".to_string()));
    assert_eq!(world.now().of[&id("lab")].adding, None);
    assert_eq!(world.notices(), ["map.jar을 넣었습니다"]);

    put("nothing");
    world.rest().await;
    let last = world.notices().pop().unwrap();
    assert_eq!(last, "nothing: 이 서버에 맞는 것이 없습니다");
    world.fake.told(|told| {
        let refuse = || mcsm_core::Error::Offline.into();
        told.refusals.insert("fetch", Box::new(refuse));
    });
    put("map");
    world.rest().await;
    let last = world.notices().pop().unwrap();
    assert_eq!(last, "Modrinth에 연결할 수 없습니다");
    assert_eq!(world.now().of[&id("lab")].adding, None);
}

#[tokio::test(start_paused = true)]
async fn it_is_not_played_without_ones_own_mods_while_one_is_on_still() {
    let world = world_with(two(), |told| {
        told.fitted = vec!["lab".into()];
        told.mine.files = vec![my_mod("a.jar")];
    })
    .await;
    world.plays("lab").await;
    world.ends(Ended::Failed { report: None }).await;
    world.fake.told(|told| told.held = Some("a.jar".into()));
    world.fake.took();
    world.work.act(&id("lab"), &Act::PlayWithout);
    world.rest().await;
    assert!(!world.fake.took().contains(&"go oli_friend".to_string()));
    let said = world.notices().pop().unwrap();
    assert_eq!(said, "a.jar: 끄지 못했습니다");
    assert_eq!(world.line("lab").acts.first(), Some(&Act::PlayWithout));
    // Once nothing holds it, it is played.
    world.fake.told(|told| told.held = None);
    world.work.act(&id("lab"), &Act::PlayWithout);
    world.called("go oli_friend").await;
}

#[tokio::test(start_paused = true)]
async fn a_change_that_fails_leaves_the_last_one_to_be_taken_back() {
    let world = world().await;
    let put = |name: &str| {
        let files = vec![PathBuf::from(name)];
        let (work, id) = (&world.work, id("lab"));
        async move { work.put_mine(&id, Place::Mod, files).await.1 }
    };
    let first = put("a.jar").await.unwrap();
    world.fake.told(|told| {
        let refuse = || mcsm_core::Error::Offline.into();
        told.refusals.insert("mine", Box::new(refuse));
    });
    assert_eq!(put("b.jar").await, None);
    assert!(!world.work.take_back(first).await, "it fails, too");
    world.fake.told(|told| {
        told.refusals.clear();
        told.unback = Some(Why::Other);
    });
    assert!(!world.work.take_back(first).await, "it is refused");
    assert!(world.work.take_back(first).await);
}

#[tokio::test(start_paused = true)]
async fn a_folder_that_is_anothers_is_told_by_the_line() {
    let world = world_with(two(), |told| {
        told.fitted = vec!["lab".into()];
        let taken: fn() -> Error = || Error::FolderTaken;
        told.refusals.insert("plan", Box::new(taken));
    })
    .await;
    world.work.look(&id("lab"));
    world.rest().await;
    let words = "이 폴더는 쓸 수 없습니다. 다른 폴더를 고르세요";
    assert_eq!(world.text("lab"), words);
    world.fake.told(|told| told.refusals.clear());
    world.work.look(&id("lab"));
    world.rest().await;
    assert_eq!(world.text("lab"), "3 / 20");
}

#[tokio::test(start_paused = true)]
async fn what_is_off_or_cannot_be_used_does_for_nothing_that_needs_it() {
    use mcsm_launcher::own::{Bad, Doubt, Project};
    let of = |name: &str, on, bad| {
        let project = Project {
            id: name.into(),
            slug: name.into(),
            version: Some("1".into()),
        };
        let mut one = my_mod(name);
        (one.on, one.bad, one.project) = (on, bad, Some(project));
        one
    };
    let world = world_with(two(), |told| {
        told.mine.files = vec![
            of("on", true, None),
            of("off", false, None),
            of("bad", true, Some(Bad::ServerOnly)),
            {
                let mut warned = of("warned", true, None);
                warned.doubt = Some(Doubt::Game("1.20".into()));
                warned
            },
        ];
    })
    .await;
    let used = world.now().of[&id("lab")].used(Place::Mod);
    assert_eq!(used.keys().collect::<Vec<_>>(), ["on"]);
    assert_eq!(used["on"].version.as_deref(), Some("1"));
    world.work.turn_all(&id("lab"), Place::Mod, false);
    world.rest().await;
    let used = world.now().of[&id("lab")].used(Place::Mod);
    assert!(used.is_empty(), "all of it is off");
}

#[tokio::test(start_paused = true)]
async fn a_mod_that_is_on_again_before_the_start_stops_it() {
    let world = world_with(two(), |told| {
        told.fitted = vec!["lab".into()];
        told.mine.files = vec![my_mod("a.jar")];
    })
    .await;
    world.plays("lab").await;
    world.ends(Ended::Failed { report: None }).await;
    // The last thing before the start.
    world.fake.hold("way");
    world.fake.took();
    world.work.act(&id("lab"), &Act::PlayWithout);
    world.called("way lab").await;
    world.fake.told(|told| told.held = Some("a.jar".into()));
    world.fake.let_on();
    world.rest().await;
    assert!(!world.fake.took().contains(&"go oli_friend".to_string()));
    assert_eq!(world.notices().pop().unwrap(), "a.jar: 끄지 못했습니다");
    let shown = world.now();
    assert!(shown.of[&id("lab")].mine.all_off.is_empty(), "as it was");
    assert_eq!(shown.doing, None);
    assert_eq!(world.line("lab").acts.first(), Some(&Act::PlayWithout));
}

// What is written at the end.

/// Whether the end of the launcher waits for what is held, and comes once it is let on.
async fn ends_only_after_what_is_written(world: &World, of: &str) {
    let closing = world.work.close();
    tokio::pin!(closing);
    let early = tokio::time::timeout(Duration::from_secs(10), &mut closing).await;
    assert!(early.is_err(), "it ends under {of}");
    world.fake.let_on();
    closing.await;
}

#[tokio::test(start_paused = true)]
async fn the_launcher_does_not_end_under_a_file_that_is_taken_in() {
    let world = by_hand().await;
    world.fake.hold("take");
    world.work.put_in(&id("lab"), Some("X:/right.jar".into()));
    world.called("take lab").await;
    assert_eq!(world.now().writes, 1);
    ends_only_after_what_is_written(&world, "the file").await;
    assert_eq!(world.now().writes, 0);
    let left = world.fake.told(|told| told.plans["lab"].by_hand.len());
    assert_eq!(left, 0, "it is taken in to its end");
}

#[tokio::test(start_paused = true)]
async fn the_launcher_does_not_end_under_a_cancelled_job_that_still_writes() {
    // The look for what to fetch goes to its end by itself, and so may the fetching.
    for point in ["plan", "fit"] {
        let world = world().await;
        world.fake.told(|told| told.deaf = true);
        world.fake.hold(point);
        world.press("lab");
        world.called(&format!("{point} lab")).await;
        world.rest().await;
        world.work.act(&id("lab"), &Act::Cancel);
        world.rest().await;
        assert_eq!(world.now().doing, None, "{point}");
        assert!(world.now().writes > 0, "{point}");
        ends_only_after_what_is_written(&world, point).await;
        assert_eq!(world.now().writes, 0, "{point}");
    }
}

/// It would set records right and move files, long after the friend said no.
#[tokio::test(start_paused = true)]
async fn a_job_that_is_cancelled_before_its_turn_does_not_begin() {
    let world = world().await;
    world.fake.hold("plan");
    world.press("lab");
    world.called("plan lab").await;
    world.work.act(&id("lab"), &Act::Cancel);
    world.rest().await;
    assert_eq!(world.now().writes, 0, "nothing waits for the turn any more");
}

/// Nothing is left as written once work is over.
#[tokio::test(start_paused = true)]
async fn what_was_written_is_over_with_the_work() {
    let world = world().await;
    world.plays("lab").await;
    world.rest().await;
    assert_eq!(world.now().writes, 0);
}

#[tokio::test(start_paused = true)]
async fn the_launcher_does_not_end_under_a_folder_that_goes_to_the_bin() {
    let world = world().await;
    world.fake.hold("to_bin");
    world.work.take_out(&id("lab"), world.folder("lab").await);
    world.called("to_bin lab").await;
    assert!(world.now().writes > 0);
    let closing = world.work.close();
    tokio::pin!(closing);
    let early = tokio::time::timeout(Duration::from_secs(10), &mut closing).await;
    assert!(early.is_err(), "it ends under it");
    world.fake.let_on();
    closing.await;
    assert_eq!(world.now().writes, 0);
}

#[tokio::test(start_paused = true)]
async fn the_launcher_does_not_end_under_a_change_of_ones_own_files() {
    for change in ["put", "found", "out", "turn", "back"] {
        let world = world_with(two(), |told| told.mine.files = vec![my_mod("a.jar")]).await;
        let (lab, a) = (id("lab"), At::new(Place::Mod, "a.jar"));
        world
            .work
            .take_out_mine(&lab, &At::new(Place::Mod, "a.jar"));
        world.rest().await;
        let back = world.now().notices.last().unwrap().back.unwrap();
        world
            .fake
            .told(|told| told.mine.files = vec![my_mod("a.jar")]);
        world.fake.took();
        world.fake.hold("mine");
        let work = &world.work;
        let while_held = Duration::from_secs(1);
        let files = vec![PathBuf::from("X:/from/map.jar")];
        match change {
            "put" => {
                let put = work.put_mine(&lab, Place::Mod, files);
                assert!(tokio::time::timeout(while_held, put).await.is_err());
            }
            "found" => work.put_found(&lab, Place::Mod, &found("map")),
            "out" => work.take_out_mine(&lab, &a),
            "turn" => work.turn_mine(&lab, &a, false),
            _ => {
                let back = work.take_back(back);
                assert!(tokio::time::timeout(while_held, back).await.is_err());
            }
        }
        world.rest().await;
        assert!(world.now().writes > 0, "{change}");
        let closing = world.work.close();
        tokio::pin!(closing);
        let early = tokio::time::timeout(Duration::from_secs(10), &mut closing).await;
        assert!(early.is_err(), "it ends under {change}");
        // What was fetched is there until it is put in.
        let is_there = world.fake.told(|told| told.folder.strong_count() == 1);
        assert_eq!(is_there, change == "found");
        world.fake.let_on();
        closing.await;
        assert_eq!(world.now().writes, 0, "{change}");
    }
}

/// Looks at games since the start: all of them, and those for a window.
fn looks(world: &World) -> (u32, u32) {
    world.fake.told(|told| told.looks)
}

#[tokio::test(start_paused = true)]
async fn beside_a_running_game_it_is_looked_at_only_when_it_has_something_to_say() {
    let world = world().await;
    world.plays("lab").await;
    world.rest().await;
    let before = looks(&world);
    sleep(Duration::from_secs(3600)).await;
    assert_eq!(looks(&world), before);
    // What it says is heard as quickly as ever.
    let said = Instant::now();
    world.game(|look| look.shut_out = Some(true));
    world
        .until(|shown| shown.playing.as_ref().is_some_and(|it| it.shut_out))
        .await;
    assert!(said.elapsed() <= Duration::from_millis(500));
    // However much it says, it is looked at twice a second at the most.
    let before = looks(&world);
    for _ in 0..500 {
        world.game(|look| look.shut_out = None);
        sleep(Duration::from_millis(10)).await;
    }
    assert!(looks(&world).0 - before.0 <= 11);
    // Its end is heard at once, and none of this looked for a window.
    sleep(Duration::from_secs(1)).await;
    let ended = Instant::now();
    world.game(|look| look.ended = Some(Ended::Fine));
    world.until(|shown| shown.playing.is_none()).await;
    assert!(ended.elapsed() <= Duration::from_millis(500));
    assert_eq!(looks(&world).1, before.1);
}

#[tokio::test(start_paused = true)]
async fn a_window_that_does_not_come_is_given_up_and_looked_for_no_more() {
    let world = world().await;
    world.press("lab");
    world.called("go oli_friend").await;
    world.until(|shown| shown.plays(&id("lab"))).await;
    world.rest().await;
    let before = looks(&world);
    // Ten minutes of looking, twice a second: a large pack on a slow PC takes long.
    assert!((1100..=1202).contains(&before.1), "{before:?}");
    sleep(Duration::from_secs(3600)).await;
    assert_eq!(looks(&world), before);
}

#[tokio::test(start_paused = true)]
async fn of_a_game_of_before_no_window_is_looked_for() {
    let world = world_with(two(), |told| {
        told.earlier = Some("oak".into());
    })
    .await;
    sleep(Duration::from_secs(3600)).await;
    let (all, windows) = looks(&world);
    assert_eq!(windows, 0);
    assert!(all <= 2, "{all}");
    world.ends(Ended::Fine).await;
}

/// What was asked of a manager or looked through, for the files of a server.
fn asked_for_files(world: &World) -> Vec<String> {
    let mut asked = world.fake.took();
    asked.retain(|call| call.starts_with("pack ") || call.starts_with("plan "));
    asked
}

#[tokio::test(start_paused = true)]
async fn a_page_that_was_left_asks_and_looks_at_nothing() {
    for closed in [false, true] {
        let world = world().await;
        world.work.look(&id("lab"));
        world.rest().await;
        world.work.leave(closed);
        asked_for_files(&world);
        world
            .managers
            .change("lab", |server| server.card.as_mut().unwrap().list = 2);
        world.rest().await;
        world
            .managers
            .list
            .send_modify(|list| list[0].reach = Reach::Away);
        world.rest().await;
        world
            .managers
            .list
            .send_modify(|list| list[0].reach = Reach::There { relayed: false });
        world.rest().await;
        assert_eq!(asked_for_files(&world), Vec::<String>::new(), "{closed}");
        // Seen again, it is looked at as it is now.
        world.fake.told(|told| told.list = Some(2));
        world.work.look(&id("lab"));
        world.rest().await;
        assert_eq!(asked_for_files(&world), ["pack lab", "plan lab"]);
    }
}

#[tokio::test(start_paused = true)]
async fn leaving_a_page_ends_the_look_at_it() {
    let world = world().await;
    world.fake.hold("pack");
    world.work.look(&id("lab"));
    world.rest().await;
    assert_eq!(Arc::strong_count(&world.fake.asking), 2);
    world.work.leave(false);
    world.rest().await;
    assert_eq!(Arc::strong_count(&world.fake.asking), 1);
}

#[tokio::test(start_paused = true)]
async fn going_to_another_page_ends_what_the_one_before_asked_for() {
    let world = world().await;
    world.fake.hold("pack");
    // Those of the start are of no page.
    world.fake.told(|told| told.looked.clear());
    world.work.look(&id("lab"));
    world.rest().await;
    assert_eq!(Arc::strong_count(&world.fake.asking), 2);
    world.work.look(&id("oak"));
    world.rest().await;
    assert_eq!(Arc::strong_count(&world.fake.asking), 2, "of one page");
    // Also where it waits for the folder of its game.
    let looked = world.fake.told(|told| told.looked.clone());
    let given_up: Vec<bool> = looked.iter().map(|one| one.is_cancelled()).collect();
    assert_eq!(given_up, [true, false]);
}

#[tokio::test(start_paused = true)]
async fn what_ends_behind_a_page_that_is_not_seen_is_not_looked_through() {
    let world = world().await;
    world.work.look(&id("lab"));
    world.plays("lab").await;
    world.work.leave(true);
    world.rest().await;
    asked_for_files(&world);
    world.ends(Ended::Fine).await;
    assert_eq!(asked_for_files(&world), Vec::<String>::new());
}

/// Where the lists of a server lie, which a copy would have elsewhere.
fn lists(shown: &Shown) -> (usize, usize) {
    let of = &shown.of[&id("lab")];
    let Files::Known(known) = &of.files else {
        panic!("{:?}", of.files);
    };
    let mine = of.mine.files.as_ptr() as usize;
    (mine, known.plan.from_host.as_ptr() as usize)
}

#[tokio::test(start_paused = true)]
async fn a_word_of_progress_copies_no_list() {
    let world = world_with(two(), |told| {
        told.fitted = vec!["lab".into(), "oak".into()];
        told.mine.files = vec![my_mod("a.jar")];
        let ask = Ask::NewFromHost(vec!["눈싸움.jar".into()]);
        told.plans
            .insert("lab".into(), plan(ask, 100 * MB, vec![[1; 64]]));
    })
    .await;
    world.work.look(&id("lab"));
    world.rest().await;
    world.fake.hold("fit");
    world.press("lab");
    world.called("fit lab").await;
    let before = world.now();
    sleep(Duration::from_millis(250)).await;
    let after = world.now();
    assert_ne!(step(&before), step(&after), "something was told");
    assert_eq!(lists(&after), lists(&before));
}

fn walks(world: &World) -> u32 {
    world.fake.told(|told| told.walks)
}

#[tokio::test(start_paused = true)]
async fn the_folder_of_downloads_is_walked_once_in_a_step_for_all_who_wait() {
    let world = by_hand().await;
    world.work.act(&id("lab"), &Act::OpenPage);
    sleep(Duration::from_millis(300)).await;
    let one = world.work.watch();
    sleep(Duration::from_millis(400)).await;
    let two = world.work.watch();
    sleep(Duration::from_secs(3)).await;
    let before = walks(&world);
    sleep(Duration::from_secs(10)).await;
    let walked = walks(&world) - before;
    assert!((9..=11).contains(&walked), "{walked}");
    // And each of them hears of a file.
    came(&world, "other.jar");
    sleep(Duration::from_secs(4)).await;
    assert_eq!((one.borrow().len(), two.borrow().len()), (1, 1));
    assert_eq!(stage(&world), Some(Stage::Missing));
}

#[tokio::test(start_paused = true)]
async fn a_wait_rests_while_its_page_is_not_seen() {
    let world = by_hand().await;
    world.fake.hold("take");
    world.work.act(&id("lab"), &Act::OpenPage);
    sleep(Duration::from_secs(3)).await;
    world.work.look(&id("oak"));
    sleep(Duration::from_secs(2)).await;
    let before = walks(&world);
    sleep(Duration::from_secs(600)).await;
    assert_eq!(walks(&world), before);
    // What came meanwhile is found once the page is in front again.
    let right = came(&world, "right.jar");
    world.work.look(&id("lab"));
    sleep(Duration::from_secs(4)).await;
    assert_eq!(stage(&world), Some(Stage::Came(right)));
}

#[tokio::test(start_paused = true)]
async fn a_wait_has_no_time_while_its_page_is_not_seen() {
    let world = by_hand().await;
    world.fake.hold("take");
    world.work.act(&id("lab"), &Act::OpenPage);
    sleep(Duration::from_secs(3)).await;
    world.work.look(&id("oak"));
    sleep(Duration::from_secs(60 * 60)).await;
    let right = came(&world, "right.jar");
    world.work.look(&id("lab"));
    sleep(Duration::from_secs(4)).await;
    assert_eq!(stage(&world), Some(Stage::Came(right)));
}

/// One that comes at the very end has been seen once by then, which tells nothing.
#[tokio::test(start_paused = true)]
async fn what_is_found_at_the_end_of_a_wait_is_looked_at_once_more() {
    let world = by_hand().await;
    world.work.act(&id("lab"), &Act::OpenPage);
    sleep(Duration::from_millis(30 * 60 * 1000 - 500)).await;
    world.fake.hold("take");
    let right = came(&world, "right.jar");
    sleep(Duration::from_secs(5)).await;
    assert_eq!(stage(&world), Some(Stage::Came(right)));
    // And there it ends.
    let before = walks(&world);
    sleep(Duration::from_secs(60)).await;
    assert_eq!(walks(&world), before);
}

#[tokio::test(start_paused = true)]
async fn a_file_that_takes_the_place_of_a_wrong_one_is_looked_at_again() {
    // One that was there when the wait began, and one that came and did not fit.
    for there in [true, false] {
        let world = by_hand().await;
        let put = |minutes: u64| {
            let file = came(&world, "boss.jar");
            let written = SystemTime::now() + Duration::from_secs(60 * minutes);
            let open = std::fs::OpenOptions::new().write(true).open(&file);
            open.unwrap().set_modified(written).unwrap();
            file
        };
        if there {
            put(1);
        }
        world.fake.hold("take");
        world.work.act(&id("lab"), &Act::OpenPage);
        sleep(Duration::from_secs(1)).await;
        if !there {
            put(1);
            sleep(Duration::from_secs(3)).await;
            assert_eq!(stage(&world), Some(Stage::Missing));
        }
        // Another of the same size takes its place, and is the right one.
        let file = world.fake.downloads.join("boss.jar");
        world.fake.told(|told| told.right.push(file));
        let right = put(2);
        sleep(Duration::from_secs(4)).await;
        assert_eq!(stage(&world), Some(Stage::Came(right)), "{there}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_wait_ends_with_the_window() {
    let world = by_hand().await;
    world.work.act(&id("lab"), &Act::OpenPage);
    sleep(Duration::from_secs(3)).await;
    world.work.leave(true);
    sleep(Duration::from_secs(2)).await;
    let before = walks(&world);
    assert_eq!(stage(&world), None, "nothing is waited for");
    came(&world, "right.jar");
    world.work.look(&id("lab"));
    sleep(Duration::from_secs(60)).await;
    assert_eq!(walks(&world), before);
    assert_eq!(world.line("lab").acts, [Act::OpenPage]);
}

/// What a wait was doing when the window was closed comes to nothing.
#[tokio::test(start_paused = true)]
async fn a_wait_that_was_closed_says_nothing_any_more() {
    // Before the page of the file was opened.
    let world = by_hand().await;
    world.work.act(&id("lab"), &Act::OpenPage);
    world.work.leave(true);
    sleep(Duration::from_secs(3)).await;
    let calls = world.fake.calls();
    assert!(!calls.iter().any(|call| call.starts_with("browse ")));

    // While a file that had come was looked at.
    let world = by_hand().await;
    world.fake.hold("is_it");
    world.work.act(&id("lab"), &Act::OpenPage);
    sleep(Duration::from_secs(1)).await;
    came(&world, "right.jar");
    world.called("is_it").await;
    world.work.leave(true);
    world.fake.let_on();
    sleep(Duration::from_secs(3)).await;
    assert_eq!(stage(&world), None);
}

/// It goes in though the window is closed, and what came of it is told once it is open.
#[tokio::test(start_paused = true)]
async fn a_file_that_fails_to_go_in_behind_a_closed_window_can_be_put_in_again() {
    let world = by_hand().await;
    world.work.act(&id("lab"), &Act::OpenPage);
    sleep(Duration::from_secs(3)).await;
    world.fake.hold("take");
    let right = came(&world, "right.jar");
    world.called("take lab").await;
    assert_eq!(stage(&world), Some(Stage::Came(right.clone())));
    world.work.leave(true);
    world.fake.told(|told| {
        let refuse = || mcsm_core::Error::DiskFull { need: None }.into();
        told.refusals.insert("take", Box::new(refuse));
    });
    world.fake.let_on();
    world.rest().await;
    world.work.look(&id("lab"));
    world.rest().await;
    assert_eq!(stage(&world), Some(Stage::NotStored(right)));
    assert_eq!(world.line("lab").acts, [Act::PutIn, Act::PickFile]);
    world.fake.told(|told| told.refusals.clear());
    world.work.act(&id("lab"), &Act::PutIn);
    world.rest().await;
    assert_eq!(world.line("lab").big, Big::Play);
}

/// The manager lists the server no more.
fn unlist(world: &World, server: &str) {
    world
        .managers
        .list
        .send_modify(|list| list[0].servers.retain(|one| one.id != server));
}

fn relist(managers: &Managers, one: &str) {
    managers
        .list
        .send_modify(|list| list[0].servers.push(server(one, one, State::On)));
}

fn is_kept(world: &World, server: &str) -> bool {
    world.now().of.contains_key(&id(server))
}

#[tokio::test(start_paused = true)]
async fn what_is_kept_of_a_server_that_is_gone_goes() {
    let world = world().await;
    // A manager that is away can tell less than it has.
    world
        .managers
        .list
        .send_modify(|list| list[0].reach = Reach::Away);
    unlist(&world, "oak");
    world.rest().await;
    assert!(is_kept(&world, "oak"));
    world
        .managers
        .list
        .send_modify(|list| list[0].reach = Reach::There { relayed: false });
    world.rest().await;
    assert!(!is_kept(&world, "oak") && is_kept(&world, "lab"));
    // One that comes back is looked through as at the start.
    world.managers.list.send_modify(|list| {
        list[0]
            .servers
            .push(server("oak", "참나무 마을", State::On))
    });
    world.rest().await;
    assert!(world.now().of[&id("oak")].fitted);
}

#[tokio::test(start_paused = true)]
async fn of_a_gone_server_what_is_played_or_worked_for_stays_until_it_is_over() {
    let world = world().await;
    world.plays("lab").await;
    unlist(&world, "lab");
    world.rest().await;
    assert!(is_kept(&world, "lab"));
    world.ends(Ended::Failed { report: None }).await;
    assert!(!is_kept(&world, "lab"));
    // Its last words stay, and are there again once it is listed again.
    relist(&world.managers, "lab");
    world.work.look(&id("lab"));
    world.rest().await;
    assert_eq!(
        world.text("lab"),
        "게임이 오류로 끝났습니다. 서버 주인에게 기록을 보내 주세요"
    );
    assert!(!world.work.log(&id("lab")).await.is_empty());
    // Until it is started anew.
    world.plays("lab").await;
    world.ends(Ended::Fine).await;
    assert_eq!(world.work.log(&id("lab")).await, "");

    // Of one that was let run and has no window yet, too: nothing stops that any more.
    world.press("oak");
    world.called("go oli_friend").await;
    world.rest().await;
    assert_eq!(step(&world.now()), Some(Step::Starting));
    unlist(&world, "oak");
    world.rest().await;
    assert!(is_kept(&world, "oak") && world.now().does(&id("oak")));
    world.game(|look| look.window = true);
    world.until(|shown| shown.plays(&id("oak"))).await;
    world.ends(Ended::Fine).await;
    assert!(!is_kept(&world, "oak"));
}

/// Its page is gone with it, and the work would keep every other server waiting.
#[tokio::test(start_paused = true)]
async fn work_for_a_server_that_its_manager_lists_no_more_is_given_up() {
    let cancelled = "게임 켜기를 취소했습니다".to_string();
    // While it is checked, while its files come, and while its game is made ready.
    for (point, told) in [("plan", true), ("fit", false), ("ready", false)] {
        let world = world().await;
        world.fake.hold(point);
        world.press("lab");
        world.called(&format!("{point} lab")).await;
        world.rest().await;
        // A manager that is away can tell less than it has.
        let reach = |reach| {
            let list = &world.managers.list;
            list.send_modify(|list| list[0].reach = reach);
        };
        reach(Reach::Away);
        unlist(&world, "lab");
        world.rest().await;
        assert!(world.now().does(&id("lab")), "{point}");
        reach(Reach::There { relayed: false });
        world.rest().await;
        assert_eq!(world.now().doing, None, "{point}");
        assert_eq!(world.notices().contains(&cancelled), told, "{point}");
        // Another server is played on at once.
        world.fake.let_on();
        world.plays("oak").await;
        assert_eq!(count(&world, "go oli_friend"), 1, "{point}");
    }
}

/// A server that is not listed for a while, or whose servers the friend takes out, is
/// kept while something of theirs is on its way into it.
#[tokio::test(start_paused = true)]
async fn what_is_kept_stays_while_something_of_the_friends_is_put_in() {
    for put in ["found", "files", "by hand", "taken out"] {
        let world = by_hand().await;
        world.fake.hold(match put {
            "files" => "mine",
            "by hand" => "take",
            _ => "fetch",
        });
        let lab = id("lab");
        match put {
            "files" => {
                let files = vec![PathBuf::from("X:/from/map.jar")];
                let put = world.work.put_mine(&lab, Place::Mod, files);
                let while_held = Duration::from_secs(1);
                assert!(tokio::time::timeout(while_held, put).await.is_err());
            }
            "by hand" => world.work.put_in(&lab, Some("X:/right.jar".into())),
            _ => world.work.put_found(&lab, Place::Mod, &found("map")),
        }
        world.rest().await;
        if put == "taken out" {
            world.work.take_out(&lab, None);
            world.work.take_out(&id("oak"), None);
            sleep(Duration::from_secs(20)).await;
        } else {
            unlist(&world, "lab");
        }
        world.rest().await;
        assert!(is_kept(&world, "lab"), "{put}");
        if put == "found" {
            // Listed again, it shows that very work still, and takes no second.
            relist(&world.managers, "lab");
            world.rest().await;
            world.work.put_found(&lab, Place::Mod, &found("other"));
            world.rest().await;
            let adding = world.now().of[&lab].adding.clone();
            assert_eq!(adding.as_deref(), Some("map"));
            unlist(&world, "lab");
        }
        world.fake.let_on();
        world.rest().await;
        assert!(!is_kept(&world, "lab"), "{put}");
    }
}

/// Who lets go of what is kept goes by the list as it is then, not as it was when the
/// work for that began.
#[tokio::test(start_paused = true)]
async fn what_is_listed_again_before_it_is_let_go_keeps_what_it_has() {
    let world = world().await;
    world.work.look(&id("lab"));
    world.rest().await;
    world.work.leave(false);
    let managers = world.managers.clone();
    // Lab is listed again while a list without it is taken in, which a new server has
    // the launcher stop at.
    world.fake.told(|told| {
        told.meanwhile = Some(Box::new(move || relist(&managers, "lab")));
    });
    world.managers.list.send_modify(|list| {
        list[0].servers.retain(|one| one.id != "lab");
        list[0].servers.push(server("new", "new", State::On));
    });
    world.rest().await;
    assert!(world.now().of[&id("lab")].pack.is_some());
}

#[tokio::test(start_paused = true)]
async fn the_folder_of_a_gone_server_is_still_not_that_of_another() {
    let world = world().await;
    let folder = world.paths.root.join("picked");
    let moved = world.work.set_folder(&id("oak"), folder.clone()).await;
    assert_ne!(moved, Moved::No);
    unlist(&world, "oak");
    world.rest().await;
    let moved = world.work.set_folder(&id("lab"), folder).await;
    assert_eq!(moved, Moved::No);
}

#[tokio::test(start_paused = true)]
async fn a_file_that_is_gone_is_asked_for_again_by_a_press_or_another_list() {
    let world = world_with(two(), |told| {
        let refuse = || Error::Gone("sodium.jar".into());
        told.refusals.insert("fit", Box::new(refuse));
    })
    .await;
    world.work.look(&id("lab"));
    world.rest().await;
    let text = "sodium을 더 이상 받을 수 없습니다";
    let press = async |many: usize| {
        world.press("lab");
        world.until(|shown| shown.doing.is_none()).await;
        // Nothing tries it by itself.
        tokio::time::sleep(Duration::from_secs(600)).await;
        world.rest().await;
        assert_eq!(world.line("lab").text, text);
        assert_eq!(count(&world, "fit lab"), many);
    };
    press(1).await;
    press(2).await;

    world.fake.told(|told| told.list = Some(2));
    world
        .managers
        .change("lab", |server| server.card.as_mut().unwrap().list = 2);
    world.rest().await;
    assert_ne!(world.line("lab").text, text);
    assert_eq!(count(&world, "fit lab"), 2);
}

#[tokio::test(start_paused = true)]
async fn what_the_game_goes_without_holds_nothing_up_and_is_told_once() {
    let lost = fit::Lost {
        name: "map.jar".into(),
        sha512: [7; 64],
        // All there is to come, with the 428 MB of the game.
        size: 429 * MB,
    };
    let world = world_with(two(), |told| {
        told.plans
            .insert("lab".into(), plan(Ask::Nothing, MB, vec![]));
        told.fitted = vec!["lab".into()];
        told.lost = vec![lost];
    })
    .await;
    world.work.look(&id("lab"));
    world.rest().await;
    let left_out = || world.now().of[&id("lab")].left_out.clone().unwrap();
    world.plays("lab").await;
    assert_eq!(left_out().files, ["map.jar"]);
    assert!(!left_out().told);
    // Nothing of it came.
    assert!(world.now().fetched.is_empty());
    world.ends(Ended::Fine).await;
    assert_eq!(world.text("lab"), "map를 더 이상 받을 수 없습니다");

    world.plays("lab").await;
    world.ends(Ended::Fine).await;
    assert!(left_out().told);
    assert_eq!(world.text("lab"), "3 / 20");
}

/// Pressed twice, or asked once more while the folder is on its way.
#[tokio::test(start_paused = true)]
async fn a_server_goes_once_however_often_it_is_said() {
    let world = world().await;
    let lab = id("lab");
    let seen = world.folder("lab").await;
    world.fake.hold("to_bin");
    assert!(world.work.take_out(&lab, seen.clone()));
    assert!(!world.work.take_out(&lab, seen.clone()));
    world.called("to_bin lab").await;
    assert!(!world.work.take_out(&lab, seen));
    assert!(!world.work.take_out(&lab, None));
    world.fake.let_on();
    world.rest().await;
    assert_eq!(count(&world, "to_bin lab"), 1);
    assert_eq!(world.notices(), ["게임 폴더를 휴지통으로 보냈습니다"]);
    assert!(world.now().find(&lab).is_none());
}

fn without(file: &str) -> impl FnOnce(&mut Told) {
    let lost = fit::Lost {
        name: file.into(),
        sha512: [7; 64],
        size: MB,
    };
    move |told| {
        told.fitted = vec!["lab".into()];
        told.lost = vec![lost];
    }
}

/// What the game went without was of the folder that is gone: of the next it is told anew.
#[tokio::test(start_paused = true)]
async fn what_a_game_went_without_goes_with_its_folder() {
    let world = world_with(two(), without("map.jar")).await;
    let lab = id("lab");
    world.work.look(&lab);
    world.rest().await;
    let text = "map를 더 이상 받을 수 없습니다";
    for _ in 0..2 {
        world.plays("lab").await;
        world.ends(Ended::Fine).await;
        assert_eq!(world.text("lab"), text);
        assert!(world.work.take_out(&lab, world.folder("lab").await));
        world.rest().await;
        assert!(world.now().find(&lab).is_none());
        world.work.put_back(&lab);
        world.rest().await;
        assert_eq!(world.now().of[&lab].left_out, None);
        assert_ne!(world.text("lab"), text);
    }
}

/// Only taken out of the list, it keeps its folder and what is said of that. A failure
/// that was of another list is over when it is back.
#[tokio::test(start_paused = true)]
async fn what_is_said_of_a_list_stays_with_a_server_that_is_only_taken_out() {
    let world = world_with(two(), without("map.jar")).await;
    let lab = id("lab");
    world.work.look(&lab);
    world.rest().await;
    world.plays("lab").await;
    world.ends(Ended::Fine).await;
    let text = "map를 더 이상 받을 수 없습니다";
    let away_and_back = async |list: u64| {
        assert!(world.work.take_out(&lab, None));
        world.rest().await;
        world.fake.told(|told| told.list = Some(list));
        world
            .managers
            .change("lab", |server| server.card.as_mut().unwrap().list = list);
        world.rest().await;
        world.work.put_back(&lab);
        world.rest().await;
    };
    let list = world
        .now()
        .find(&lab)
        .unwrap()
        .1
        .card
        .as_ref()
        .unwrap()
        .list;
    away_and_back(list).await;
    assert_eq!(world.text("lab"), text);

    let refuse = || Error::Gone("sodium.jar".into());
    world
        .fake
        .told(|told| told.refusals.insert("fit", Box::new(refuse)));
    world.press("lab");
    world.until(|shown| shown.doing.is_none()).await;
    let needed = "sodium을 더 이상 받을 수 없습니다";
    assert_eq!(world.text("lab"), needed);
    away_and_back(list).await;
    assert_eq!(world.text("lab"), needed);
    away_and_back(list + 1).await;
    assert_eq!(world.now().of[&lab].failed, None);
    assert_ne!(world.text("lab"), needed);
}

/// The page still looks at what is to do when the folder goes.
#[tokio::test(start_paused = true)]
async fn a_look_from_before_says_nothing_of_a_folder_that_is_gone() {
    let world = world_with(two(), |told| {
        told.plans
            .insert("lab".into(), plan(Ask::First, MB, vec![]));
    })
    .await;
    let lab = id("lab");
    world.fake.hold("plan");
    world.work.look(&lab);
    world.called("plan lab").await;
    assert!(world.work.take_out(&lab, world.folder("lab").await));
    world.rest().await;
    assert!(world.now().find(&lab).is_none());
    world.fake.let_on();
    world.rest().await;
    assert!(matches!(world.now().of[&lab].files, Files::Unknown));
}
