//! The real backend against a manager of the test's own, within this PC: without
//! relay, without looking anybody up, and in a temporary folder.

mod common;

use std::{fs, sync::Arc, time::Duration};

use common::*;
use mcsm_launcher::{
    account::Player,
    backend::{Added, Backend, Manager, Reach, Real},
    paths::Paths,
};
use mcsm_link::{Host, Invite, Key, Kind, Net, Secret, State};
use tokio::time::timeout;

struct World {
    door: Arc<Manage>,
    host: Host,
    key: Key,
    temp: tempfile::TempDir,
}

async fn world() -> World {
    let servers = vec![
        card("lab", "모드 실험실", State::On),
        card("oak", "참나무 마을", State::Off),
    ];
    let (door, host, key) = manager(servers).await;
    World {
        door,
        host,
        key,
        temp: tempfile::tempdir().unwrap(),
    }
}

impl World {
    fn paths(&self) -> Paths {
        let paths = Paths::under(self.temp.path());
        paths.make().unwrap();
        paths
    }

    fn net(&self) -> Net {
        Net::Here {
            host: self.host.port(),
        }
    }

    fn invite(&self) -> Invite {
        Invite {
            host: self.key.id(),
            secret: *self.door.secret.lock().unwrap(),
        }
    }

    async fn launcher(&self) -> Real {
        Real::open(&self.paths(), self.net()).await.unwrap()
    }
}

/// Waits until the list is as asked.
async fn until(real: &Real, mut asked: impl FnMut(&[Manager]) -> bool) -> Vec<Manager> {
    let mut list = real.managers();
    let found = timeout(LONG, list.wait_for(|list| asked(list))).await;
    found.expect("it does not come").unwrap().clone()
}

fn there(list: &[Manager]) -> bool {
    list.first()
        .is_some_and(|one| matches!(one.reach, Reach::There { .. }))
}

fn names(list: &[Manager]) -> Vec<String> {
    let all = list.iter().flat_map(|one| &one.servers);
    all.map(|server| server.name.clone()).collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_link_that_is_added_shows_the_servers_of_its_manager() {
    let world = world().await;
    let real = world.launcher().await;
    assert!(real.managers().borrow().is_empty() && !real.list_set_aside());
    real.add(world.invite()).await.unwrap();
    let shown = until(&real, there).await;
    assert_eq!(shown[0].host, world.key.id());
    assert_eq!(shown[0].reach, Reach::There { relayed: false });
    assert_eq!(names(&shown), ["모드 실험실", "참나무 마을"]);
    let card = shown[0].servers[0].card.as_ref().unwrap();
    assert_eq!((card.state, card.online), (State::On, 3));
    real.close().await;
}

/// A manager that tells the next player the same tells it only when it is asked again.
#[tokio::test(flavor = "multi_thread")]
async fn what_a_manager_tells_says_for_whom_it_is() {
    let player = |name: &str, id: u128| Player {
        name: name.into(),
        id: uuid::Uuid::from_u128(id),
    };
    let (one, other) = (player("oli_friend", 1), player("oli_other", 2));
    let world = world().await;
    *world.door.white.lock().unwrap() = Some(Vec::new());
    let real = world.launcher().await;
    real.tell_me(Some(one.clone()));
    real.add(world.invite()).await.unwrap();
    let is_out = |list: &[Manager], of: &Player| {
        let card = list[0].servers.first().and_then(|one| one.card.as_ref());
        there(list)
            && list[0].told_for.as_ref() == Some(of)
            && card.is_some_and(|card| card.let_in == Some(false))
    };
    until(&real, |list| is_out(list, &one)).await;
    let said = world.door.said.lock().unwrap().len();
    // It hears of the other and says nothing.
    *world.door.white.lock().unwrap() = None;
    real.tell_me(Some(other.clone()));
    timeout(LONG, async {
        while world.door.said.lock().unwrap().len() == said {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(real.managers().borrow()[0].told_for, Some(one));
    *world.door.white.lock().unwrap() = Some(Vec::new());
    until(&real, |list| is_out(list, &other)).await;
    real.close().await;
}

/// A list that was on its way as another signed in is still that of the one before.
#[tokio::test(flavor = "multi_thread")]
async fn a_list_that_comes_late_is_put_right_by_asking_again() {
    let player = |name: &str, id: u128| Player {
        name: name.into(),
        id: uuid::Uuid::from_u128(id),
    };
    let (one, other) = (player("oli_friend", 1), player("oli_other", 2));
    let as_said = |of: &Player| mcsm_link::Player {
        name: of.name.clone(),
        id: of.id.into_bytes(),
    };
    let let_in = |list: &[Manager]| {
        let card = list[0].servers.first().and_then(|one| one.card.as_ref());
        card.and_then(|card| card.let_in)
    };
    let world = world().await;
    *world.door.white.lock().unwrap() = Some(vec![as_said(&other)]);
    let real = world.launcher().await;
    real.tell_me(Some(one));
    real.add(world.invite()).await.unwrap();
    until(&real, |list| there(list) && let_in(list) == Some(false)).await;
    let said = world.door.said.lock().unwrap().len();
    // The answer does not come, but what was told before does once more.
    let white = world.door.white.lock().unwrap().take();
    real.tell_me(Some(other.clone()));
    timeout(LONG, async {
        while world.door.said.lock().unwrap().len() == said {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    world.door.told.send_modify(|_| ());
    until(&real, |list| list[0].told_for.as_ref() == Some(&other)).await;
    *world.door.white.lock().unwrap() = white;
    until(&real, |list| let_in(list) == Some(true)).await;
    real.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn what_was_told_is_there_before_the_connection_is() {
    let world = world().await;
    let real = world.launcher().await;
    real.add(world.invite()).await.unwrap();
    until(&real, there).await;
    real.close().await;
    // Nobody is there any more.
    let World { host, temp, .. } = world;
    host.close().await;
    let paths = Paths::under(temp.path());
    let again = Real::open(&paths, Net::Here { host: 1 }).await.unwrap();
    let shown = again.managers().borrow().clone();
    assert_eq!(shown[0].reach, Reach::Connecting);
    assert_eq!(names(&shown), ["모드 실험실", "참나무 마을"]);
    let first = &shown[0].servers[0];
    assert_eq!((first.kind, first.game.as_str()), (Kind::Fabric, "26.4.1"));
    assert!(shown[0].servers.iter().all(|server| server.card.is_none()));
    again.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn what_the_manager_tells_anew_is_shown_and_kept() {
    let world = world().await;
    let real = world.launcher().await;
    real.add(world.invite()).await.unwrap();
    until(&real, there).await;
    let new = told(vec![card("oak", "새 마을", State::Starting)]);
    world.door.told.send_replace(new);
    let shown = until(&real, |list| names(list) == ["새 마을"]).await;
    assert_eq!(
        shown[0].servers[0].card.as_ref().unwrap().state,
        State::Starting
    );
    real.close().await;
    let again = world.launcher().await;
    assert_eq!(names(&again.managers().borrow()), ["새 마을"]);
    again.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_wrong_secret_is_told_as_a_link_that_is_no_longer_good() {
    let world = world().await;
    let real = world.launcher().await;
    let wrong = Invite {
        secret: Secret::new([8; 32]),
        ..world.invite()
    };
    real.add(wrong).await.unwrap();
    let shown = until(&real, |list| list[0].reach == Reach::Refused).await;
    assert!(shown[0].servers.is_empty());
    // A new link of the same manager takes its place.
    real.add(world.invite()).await.unwrap();
    let shown = until(&real, there).await;
    assert_eq!(shown.len(), 1);
    assert_eq!(names(&shown), ["모드 실험실", "참나무 마을"]);
    real.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_same_link_again_leaves_the_connection_as_it_is() {
    let world = world().await;
    let real = world.launcher().await;
    real.add(world.invite()).await.unwrap();
    until(&real, there).await;
    let friends = in_house(&world.host, 1).await;
    let mut list = real.managers();
    list.mark_unchanged();
    real.add(world.invite()).await.unwrap();
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(!friends.has_changed().unwrap());
    assert!(!list.has_changed().unwrap());
    real.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_manager_that_is_removed_is_left_at_once() {
    let world = world().await;
    let real = world.launcher().await;
    real.add(world.invite()).await.unwrap();
    until(&real, there).await;
    in_house(&world.host, 1).await;
    real.remove(world.key.id()).await.unwrap();
    assert!(real.managers().borrow().is_empty());
    in_house(&world.host, 0).await;
    real.close().await;
    assert!(world.launcher().await.managers().borrow().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn the_manager_knows_this_friend_again_the_next_time() {
    let world = world().await;
    for _ in 0..2 {
        let real = world.launcher().await;
        real.add(world.invite()).await.unwrap();
        until(&real, there).await;
        real.close().await;
        // Its seat is free before the next comes.
        in_house(&world.host, 0).await;
    }
    assert_eq!(world.door.friends.lock().unwrap().len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_key_that_cannot_be_read_is_put_aside() {
    let world = world().await;
    let key = world.paths().state.join("key");
    fs::write(&key, "short").unwrap();
    world.launcher().await.close().await;
    assert_eq!(fs::read(&key).unwrap().len(), 32);
    let aside = world.paths().state.join("key.broken-1");
    assert_eq!(fs::read_to_string(aside).unwrap(), "short");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_list_that_was_put_aside_is_told() {
    let world = world().await;
    fs::write(world.paths().state.join("servers.json"), "{").unwrap();
    let real = world.launcher().await;
    assert!(real.list_set_aside());
    assert!(real.managers().borrow().is_empty());
    real.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn one_of_two_managers_is_taken_out_while_the_other_goes_on() {
    let (one, two) = (world().await, world().await);
    let new = told(vec![card("two", "둘째 마을", State::On)]);
    two.door.told.send_replace(new);
    let ports = [
        (one.key.id(), one.host.port()),
        (two.key.id(), two.host.port()),
    ];
    let net = Net::Among(ports.into());
    let real = Real::open(&one.paths(), net).await.unwrap();
    real.add(one.invite()).await.unwrap();
    real.add(two.invite()).await.unwrap();
    let both = |list: &[Manager]| {
        let mut all = list.iter();
        list.len() == 2 && all.all(|one| matches!(one.reach, Reach::There { .. }))
    };
    until(&real, both).await;
    real.remove(one.key.id()).await.unwrap();
    in_house(&one.host, 0).await;
    let newer = told(vec![card("two", "새 마을", State::Off)]);
    two.door.told.send_replace(newer);
    let shown = until(&real, |list| names(list) == ["새 마을"]).await;
    assert!(there(&shown), "{shown:?}");
    assert_eq!(*two.host.friends().borrow(), 1);
    real.close().await;
    in_house(&two.host, 0).await;
}

/// The list is read only, as is any file of a folder its owner may only read.
#[tokio::test(flavor = "multi_thread")]
async fn what_a_manager_tells_and_cannot_be_saved_is_said_of_it() {
    let world = world().await;
    let real = world.launcher().await;
    real.add(world.invite()).await.unwrap();
    let shown = until(&real, there).await;
    assert!(!shown[0].unsaved);
    let file = world.paths().state.join("servers.json");
    let before = fs::metadata(&file).unwrap().permissions();
    let mut locked = before.clone();
    locked.set_readonly(true);
    fs::set_permissions(&file, locked).unwrap();
    let new = told(vec![card("oak", "새 마을", State::On)]);
    world.door.told.send_replace(new);
    let unsaved = |list: &[Manager]| list[0].unsaved && names(list) == ["새 마을"];
    let shown = until(&real, unsaved).await;
    assert!(there(&shown), "{shown:?}");
    fs::set_permissions(&file, before).unwrap();
    let newer = told(vec![card("oak", "또 마을", State::On)]);
    world.door.told.send_replace(newer);
    let saved = |list: &[Manager]| !list[0].unsaved && names(list) == ["또 마을"];
    until(&real, saved).await;
    real.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_link_says_whether_its_manager_was_there() {
    let world = world().await;
    let real = world.launcher().await;
    assert_eq!(real.add(world.invite()).await.unwrap(), Added::New);
    assert_eq!(real.add(world.invite()).await.unwrap(), Added::Same);
    real.close().await;
}

/// The link of a manager that is there is replaced by whoever sends another one: one that
/// does not hold must not take the way that does.
#[tokio::test(flavor = "multi_thread")]
async fn a_link_that_does_not_hold_leaves_the_one_that_does() {
    let world = world().await;
    let real = world.launcher().await;
    real.add(world.invite()).await.unwrap();
    until(&real, there).await;
    let friends = in_house(&world.host, 1).await;
    let mut list = real.managers();
    list.mark_unchanged();
    let wrong = Invite {
        secret: Secret::new([8; 32]),
        ..world.invite()
    };
    assert_eq!(real.add(wrong).await.unwrap(), Added::Refused);
    assert!(!friends.has_changed().unwrap());
    assert!(!list.has_changed().unwrap());
    real.close().await;
    // Nor is it kept.
    let again = world.launcher().await;
    until(&again, there).await;
    again.close().await;
}

/// A manager turns a link away while its house is full, too: such a link holds again
/// later, and is not given up for one that nobody has tried.
#[tokio::test(flavor = "multi_thread")]
async fn a_link_that_was_turned_away_stays_until_another_holds() {
    let world = world().await;
    let real = world.launcher().await;
    let of = |secret: u8| Invite {
        secret: Secret::new([secret; 32]),
        ..world.invite()
    };
    real.add(of(8)).await.unwrap();
    until(&real, |list| list[0].reach == Reach::Refused).await;
    assert_eq!(real.add(of(9)).await.unwrap(), Added::Refused);
    real.close().await;
    // The one that was kept is let in again.
    *world.door.secret.lock().unwrap() = Secret::new([8; 32]);
    let again = world.launcher().await;
    until(&again, there).await;
    // One that holds takes its place, as of any other.
    *world.door.secret.lock().unwrap() = Secret::new([7; 32]);
    assert_eq!(again.add(of(7)).await.unwrap(), Added::Changed);
    again.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_link_that_holds_takes_the_place_of_the_old_one() {
    let world = world().await;
    let real = world.launcher().await;
    real.add(world.invite()).await.unwrap();
    until(&real, there).await;
    // The manager has a new one, and those who came by the old one stay for now.
    *world.door.secret.lock().unwrap() = Secret::new([5; 32]);
    assert_eq!(real.add(world.invite()).await.unwrap(), Added::Changed);
    let shown = until(&real, there).await;
    assert_eq!((shown.len(), names(&shown).len()), (1, 2));
    in_house(&world.host, 1).await;
    assert_eq!(real.add(world.invite()).await.unwrap(), Added::Same);
    real.close().await;
    let again = world.launcher().await;
    until(&again, there).await;
    again.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_link_waits_for_its_manager_and_the_old_one_stays_until_then() {
    let world = world().await;
    let real = world.launcher().await;
    real.add(world.invite()).await.unwrap();
    until(&real, there).await;
    let (old, manager) = (world.invite(), world.key.id());
    world.host.close().await;
    until(&real, |list| list[0].reach == Reach::Away).await;
    let new = Invite {
        secret: Secret::new([5; 32]),
        host: manager,
    };
    assert_eq!(real.add(new.clone()).await.unwrap(), Added::Later);
    assert_eq!(real.add(new).await.unwrap(), Added::Later);
    // The old one is what is there.
    assert_eq!(real.add(old).await.unwrap(), Added::Same);
    // What waits ends with its manager and with the launcher.
    real.remove(manager).await.unwrap();
    assert!(real.managers().borrow().is_empty());
    timeout(LONG, real.close()).await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_manager_is_looked_for_anew_when_asked_to() {
    let world = world().await;
    let real = world.launcher().await;
    real.add(world.invite()).await.unwrap();
    until(&real, there).await;
    let host = world.key.id();
    let friends = real.friends();
    let before = Arc::downgrade(&friends.of(&host).unwrap());
    real.again(host).await;
    until(&real, there).await;
    assert!(before.upgrade().is_none(), "the old connection is left");
    // What is shown can still be that of the old one.
    let anew = async {
        while friends.of(&host).is_none() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    timeout(LONG, anew).await.expect("it is not looked for");
    in_house(&world.host, 1).await;
    // One that is not kept is nobody's.
    real.again([9; 32]).await;
    real.remove(host).await.unwrap();
    assert!(friends.of(&host).is_none());
    in_house(&world.host, 0).await;
    real.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn leave_is_taken_though_someone_still_asks_through_the_connection() {
    let world = world().await;
    let real = world.launcher().await;
    real.add(world.invite()).await.unwrap();
    until(&real, there).await;
    let held = real.friends().of(&world.key.id()).unwrap();
    let closed = timeout(LONG, real.close()).await;
    closed.expect("it waits for who asks");
    drop(held);
    in_house(&world.host, 0).await;
}
