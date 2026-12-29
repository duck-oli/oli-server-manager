//! Friends on this PC, over `127.0.0.1` alone, and a manager on folders of the
//! tests. No server is started: what stands for its states does so by hand.

use std::{
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use mcsm_core::{
    Error,
    friends::Friends,
    model::ServerConfig,
    paths::Paths,
    run::{RunSnapshot, RunState},
};
use mcsm_link::{
    Friend, Invite, Key, Kind, Linked, Net, NetError, Port, Proto, ServerCard, State, Told,
};
use tokio::{runtime::Runtime, sync::watch, time::timeout};
use uuid::Uuid;

use crate::backend::{Backend as _, CoreBackend};

/// Longer than anything here takes on a busy PC.
const LONG: Duration = Duration::from_secs(40);
const STEVE: Uuid = Uuid::from_u128(0x1111_1111_1111_4111_8111_1111_1111_1111);
const ALEX: Uuid = Uuid::from_u128(0x2222_2222_2222_4222_8222_2222_2222_2222);

struct World {
    temp: tempfile::TempDir,
    paths: Paths,
    runtime: Runtime,
    backend: CoreBackend,
}

impl World {
    fn new() -> World {
        World::in_folder(tempfile::tempdir().unwrap())
    }

    /// The app as it is started on what `temp` holds.
    fn in_folder(temp: tempfile::TempDir) -> World {
        let paths = Paths::with_roots(&temp.path().join("home"), &temp.path().join("local"));
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let backend = CoreBackend::open(&paths, runtime.handle().clone()).unwrap();
        World {
            temp,
            paths,
            runtime,
            backend,
        }
    }

    /// Lists a server with a folder of its own that has these settings.
    fn add(&self, id: &str, kind: &str, properties: &str) -> PathBuf {
        let dir = self.temp.path().join(id);
        let config: ServerConfig = serde_json::from_value(serde_json::json!({
            "schema": 1, "id": id, "name": id, "kind": kind, "loader": null,
            "game": "26.4.1", "build": "1", "java": "auto", "java_major": 25,
            "memory_mb": 1024, "jvm_args": "", "launch": { "jar": { "file": "s.jar" } },
            "color": 0
        }))
        .unwrap();
        self.backend.store().add(&dir, &config).unwrap();
        std::fs::write(dir.join("server.properties"), properties).unwrap();
        dir
    }

    fn block<T>(&self, work: impl Future<Output = T>) -> T {
        let done = self.runtime.block_on(async { timeout(LONG, work).await });
        done.expect("it never ended")
    }

    fn invite(&self) -> Invite {
        let link = self.block(self.backend.invite_link()).unwrap();
        Invite::read(&link).unwrap()
    }

    fn dial(&self, seed: u8, invite: &Invite) -> Friend {
        let net = Net::Here {
            host: self.backend.link_port(),
        };
        let _within = self.runtime.enter();
        Friend::dial(Key::new([seed; 32]), invite.clone(), net)
    }

    /// A friend who is in.
    fn join(&self, seed: u8, invite: &Invite) -> Friend {
        let friend = self.dial(seed, invite);
        self.state(&friend, Linked::Direct);
        friend
    }

    fn state(&self, friend: &Friend, wanted: Linked) {
        let mut state = friend.state();
        self.block(async {
            state.wait_for(|state| *state == wanted).await.unwrap();
        });
    }

    /// The first list that is as `wanted`.
    fn told(&self, friend: &Friend, wanted: impl Fn(&Told) -> bool) -> Told {
        let mut servers = friend.servers();
        let found = self.runtime.block_on(async {
            let as_wanted = servers.wait_for(|told| told.as_ref().is_some_and(&wanted));
            timeout(LONG, as_wanted)
                .await
                .map(|told| told.unwrap().clone().unwrap())
        });
        let last = friend.servers().borrow().clone();
        found.unwrap_or_else(|_| panic!("never told so: {last:?}"))
    }

    fn asked(&self, id: &str) -> Vec<String> {
        let asked = self.block(self.backend.asked(id));
        asked.into_iter().map(|one| one.name).collect()
    }

    fn friends(&self) -> usize {
        *self.backend.friends().borrow()
    }

    fn record(&self) -> PathBuf {
        self.paths.state.join("friends.json")
    }
}

fn until(what: &str, mut so: impl FnMut() -> bool) {
    let end = Instant::now() + LONG;
    while !so() {
        assert!(Instant::now() < end, "never: {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn card<'a>(told: &'a Told, id: &str) -> Option<&'a ServerCard> {
    told.servers.iter().find(|card| card.id == id)
}

fn let_in(told: &Told, id: &str) -> Option<bool> {
    card(told, id).and_then(|card| card.let_in)
}

#[test]
fn without_a_link_nothing_is_opened() {
    let world = World::new();
    world.add("a", "vanilla", "");

    assert!(world.block(world.backend.link_trouble()).is_none());

    assert_eq!(world.backend.link_port(), 0, "no socket");
    assert_eq!(world.friends(), 0);
    assert!(!world.record().exists(), "no key and no secret");
}

#[test]
fn a_friend_with_the_link_is_told_of_the_servers_but_not_of_hidden_ones() {
    let world = World::new();
    world.add("a", "vanilla", "server-port=25601\nmax-players=8\n");
    world.add("b", "fabric", "");
    Friends::open(&world.paths).show("b", false).unwrap();
    let invite = world.invite();
    let friend = world.join(2, &invite);

    let told = world.told(&friend, |told| card(told, "a").is_some_and(|a| a.list > 0));

    assert_eq!(told.servers.len(), 1, "{told:?}");
    let a = &told.servers[0];
    assert_eq!((a.name.as_str(), a.kind), ("a", Kind::Vanilla));
    assert_eq!((a.game.as_str(), &a.loader), ("26.4.1", &None));
    assert_eq!((a.state, a.online, a.max), (State::Off, 0, 8));
    let game = Port {
        number: 25601,
        proto: Proto::Tcp,
    };
    assert_eq!(a.ports, [game]);
    assert_eq!((a.let_in, &a.address), (None, &None));
    let pack = world.block(friend.pack("a")).unwrap();
    assert_eq!(pack.list, a.list);
    let hidden = world.block(friend.pack("b"));
    assert!(matches!(hidden, Err(NetError::NotThere)), "{hidden:?}");

    let friends = Friends::open(&world.paths);
    friends.show("b", true).unwrap();
    world.told(&friend, |told| card(told, "b").is_some());
    friends.show("a", false).unwrap();
    world.told(&friend, |told| card(told, "a").is_none());
    world.block(friend.close());
}

#[test]
fn a_new_link_puts_out_who_came_by_the_old_one() {
    let world = World::new();
    world.add("a", "vanilla", "");
    let invite = world.invite();
    let friend = world.join(2, &invite);
    until("the friend is counted", || world.friends() == 1);
    assert_eq!(world.invite(), invite, "the same until a new one is made");

    let link = world.block(world.backend.renew_link()).unwrap();
    let new = Invite::read(&link).unwrap();

    assert_eq!(new.host, invite.host);
    assert!(new.secret != invite.secret);
    let kept = Friends::open(&world.paths).keys().unwrap().unwrap();
    assert!(kept.secret == new.secret, "it was saved");
    world.state(&friend, Linked::Refused);
    let again = world.dial(3, &invite);
    world.state(&again, Linked::Refused);
    until("nobody is in", || world.friends() == 0);
    let with_new = world.join(4, &new);
    until("the new one is counted", || world.friends() == 1);
    for friend in [friend, again, with_new] {
        world.block(friend.close());
    }
}

#[test]
fn each_friend_is_told_whether_they_can_join_and_who_cannot_is_noted() {
    let world = World::new();
    let dir = world.add("a", "vanilla", "white-list=true\n");
    world.add("b", "vanilla", "white-list=false\n");
    let invite = world.invite();
    let friend = world.join(2, &invite);
    world.told(&friend, |told| {
        told.servers.len() == 2 && told.servers.iter().all(|card| card.let_in.is_none())
    });

    friend.tell_me("Steve", STEVE.into_bytes());

    world.told(&friend, |told| {
        let_in(told, "a") == Some(false) && let_in(told, "b") == Some(true)
    });
    until("who cannot join is noted", || world.asked("a") == ["Steve"]);
    assert!(world.asked("b").is_empty());

    // Another login on the same launcher: only the last one waits.
    friend.tell_me("Alex", ALEX.into_bytes());
    until("the last name only", || world.asked("a") == ["Alex"]);

    // Put on the list: they are told anew, and wait no longer.
    let list = format!(r#"[{{"uuid":"{ALEX}","name":"Alex"}}]"#);
    std::fs::write(dir.join("whitelist.json"), list).unwrap();
    world.told(&friend, |told| let_in(told, "a") == Some(true));
    until("they wait no longer", || world.asked("a").is_empty());
    let kept = Friends::open(&world.paths);
    until("nor in the record", || {
        kept.asked("a", std::time::SystemTime::now())
            .unwrap()
            .is_empty()
    });

    // [지우기]: not noted again until they come again.
    friend.tell_me("Steve", STEVE.into_bytes());
    until("they are noted", || world.asked("a") == ["Steve"]);
    world
        .block(world.backend.forget_asked("a", "Steve"))
        .unwrap();
    std::thread::sleep(Duration::from_millis(2500));
    assert!(world.asked("a").is_empty());
    world.block(friend.close());
}

#[test]
fn a_game_is_carried_only_to_a_server_that_runs() {
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = server.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for stream in server.incoming().flatten() {
            std::thread::spawn(move || {
                let mut back = stream.try_clone().unwrap();
                let mut from = stream;
                std::io::copy(&mut from, &mut back).ok();
            });
        }
    });
    let world = World::new();
    world.add("a", "vanilla", &format!("server-port={port}\n"));
    let states = watch::Sender::new(RunSnapshot::STOPPED);
    world.backend.stand_in("a", states.subscribe());
    let invite = world.invite();
    let friend = world.join(2, &invite);
    world.told(&friend, |told| {
        card(told, "a").is_some_and(|a| !a.ports.is_empty())
    });
    let carried = world.block(friend.carry("a")).unwrap();
    let ask = |stream: &mut TcpStream| -> std::io::Result<()> {
        stream.set_read_timeout(Some(Duration::from_secs(5)))?;
        stream.write_all(b"hello")?;
        stream.read_exact(&mut [0; 5])
    };
    let connect = || TcpStream::connect(("127.0.0.1", carried.port())).unwrap();
    assert!(ask(&mut connect()).is_err(), "it does not run");

    states.send_replace(RunSnapshot {
        state: RunState::Running {
            since: std::time::SystemTime::now(),
        },
        run: Some(1),
        last_run: Some(1),
        killed: false,
        asked: false,
    });
    world.told(&friend, |told| {
        card(told, "a").is_some_and(|a| a.state == State::On)
    });
    let mut game = connect();
    ask(&mut game).unwrap();

    states.send_replace(RunSnapshot::STOPPED);
    game.set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    let ended = game.read(&mut [0; 1]);
    let waited = matches!(&ended, Err(error) if matches!(
        error.kind(),
        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
    ));
    assert!(!waited && !matches!(ended, Ok(1..)), "{ended:?}");
    drop(carried);
    world.block(friend.close());
}

#[test]
fn a_list_that_cannot_be_made_now_is_given_later() {
    let world = World::new();
    world.add("a", "fabric", "");
    let record = world.paths.state.join("content").join("a.json");
    // A folder in its place: the record is there and cannot be read.
    std::fs::create_dir_all(&record).unwrap();
    let invite = world.invite();
    let friend = world.join(2, &invite);
    world.told(&friend, |told| card(told, "a").is_some());

    let now = world.block(friend.pack("a"));
    assert!(matches!(now, Err(NetError::NotThere)), "{now:?}");

    std::fs::remove_dir(&record).unwrap();
    world.told(&friend, |told| card(told, "a").is_some_and(|a| a.list > 0));
    assert!(world.block(friend.pack("a")).is_ok());
    world.block(friend.close());
}

#[test]
fn the_link_is_open_again_after_the_app_is_started_anew() {
    let world = World::new();
    world.add("a", "vanilla", "");
    let invite = world.invite();
    let friend = world.join(2, &invite);
    let friends = Friends::open(&world.paths);
    until("their address is kept", || {
        friends.addresses().unwrap().len() == 1
    });
    let kept = friends.addresses().unwrap();
    world.block(friend.close());
    world.block(world.backend.close_link());
    let World {
        temp,
        runtime,
        backend,
        ..
    } = world;
    drop(backend);
    drop(runtime);

    let world = World::in_folder(temp);

    assert!(world.block(world.backend.link_trouble()).is_none());
    assert_ne!(world.backend.link_port(), 0, "friends can come");
    let friend = world.join(2, &invite);
    world.told(&friend, |told| card(told, "a").is_some());
    assert_eq!(Friends::open(&world.paths).addresses().unwrap(), kept);
    world.block(friend.close());
}

#[test]
fn a_record_that_cannot_be_read_is_told_and_nothing_opens() {
    let temp = tempfile::tempdir().unwrap();
    let record = Path::new("local")
        .join("mc-server-manager")
        .join("state")
        .join("friends.json");
    let paths = Paths::with_roots(&temp.path().join("home"), &temp.path().join("local"));
    assert_eq!(paths.state.join("friends.json"), temp.path().join(record));
    std::fs::create_dir_all(&paths.state).unwrap();
    std::fs::write(paths.state.join("friends.json"), "{").unwrap();

    let world = World::in_folder(temp);

    let trouble = world.block(world.backend.link_trouble());
    assert!(matches!(trouble, Some(Error::Json { .. })), "{trouble:?}");
    assert_eq!(world.backend.link_port(), 0);
    for link in [
        world.block(world.backend.invite_link()),
        world.block(world.backend.renew_link()),
    ] {
        assert!(matches!(link, Err(Error::Json { .. })), "{link:?}");
    }
    assert_eq!(std::fs::read_to_string(world.record()).unwrap(), "{");
}
