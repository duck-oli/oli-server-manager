//! The real backend against a manager of the test's own, within this PC: without
//! relay, without looking anybody up, and in a temporary folder.

use std::{
    collections::HashMap,
    fs,
    net::Ipv4Addr,
    sync::{Arc, Mutex},
    time::Duration,
};

use async_trait::async_trait;
use mcsm_launcher::{
    backend::{Backend, Manager, Reach, Real},
    paths::Paths,
};
use mcsm_link::{
    Door, Host, Invite, Key, Kind, Net, Pack, Reachable, Secret, ServerCard, State, Told, VERSION,
};
use tokio::{sync::watch, time::timeout};

const LONG: Duration = Duration::from_secs(20);

struct Manage {
    secret: Mutex<Secret>,
    told: watch::Sender<Told>,
    /// The friends that came, by their number.
    friends: Mutex<Vec<[u8; 32]>>,
}

#[async_trait]
impl Door for Manage {
    fn secret(&self) -> Secret {
        *self.secret.lock().unwrap()
    }

    fn servers(&self) -> watch::Receiver<Told> {
        self.told.subscribe()
    }

    async fn pack(&self, _: &str) -> Option<Pack> {
        None
    }

    fn bytes(&self, _: [u8; 64]) -> Option<fs::File> {
        None
    }

    fn ports(&self, _: &str) -> Option<Reachable> {
        None
    }

    fn addresses(&self) -> HashMap<[u8; 32], Ipv4Addr> {
        HashMap::new()
    }

    fn keep_address(&self, friend: [u8; 32], _: Ipv4Addr) {
        self.friends.lock().unwrap().push(friend);
    }
}

fn card(id: &str, name: &str, state: State) -> ServerCard {
    ServerCard {
        id: id.into(),
        name: name.into(),
        kind: Kind::Fabric,
        game: "26.4.1".into(),
        loader: None,
        state,
        online: 3,
        address: None,
        ports: Vec::new(),
        list: 1,
    }
}

fn told(servers: Vec<ServerCard>) -> Told {
    Told {
        version: VERSION,
        servers,
        left_out: 0,
    }
}

struct World {
    door: Arc<Manage>,
    host: Host,
    key: Key,
    temp: tempfile::TempDir,
}

async fn world() -> World {
    let door = Arc::new(Manage {
        secret: Mutex::new(Secret::new([7; 32])),
        told: watch::Sender::new(told(vec![
            card("lab", "모드 실험실", State::On),
            card("oak", "참나무 마을", State::Off),
        ])),
        friends: Mutex::default(),
    });
    let key = Key::generate();
    let host = Host::open(key.clone(), door.clone(), Net::Here { host: 0 });
    World {
        host: host.await.unwrap(),
        door,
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
    let mut friends = world.host.friends();
    friends.wait_for(|in_house| *in_house == 1).await.unwrap();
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
    let mut friends = world.host.friends();
    friends.wait_for(|in_house| *in_house == 1).await.unwrap();
    real.remove(world.key.id()).await.unwrap();
    assert!(real.managers().borrow().is_empty());
    let left = timeout(LONG, friends.wait_for(|in_house| *in_house == 0)).await;
    left.expect("still connected").unwrap();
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
        let mut friends = world.host.friends();
        friends.wait_for(|in_house| *in_house == 0).await.unwrap();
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
