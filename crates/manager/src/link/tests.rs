//! Friends on this PC, over `127.0.0.1` alone, and a manager on folders of the
//! tests. No server is started: what stands for its states does so by hand.

use std::{
    io::{Read, Write},
    net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc,
    },
    time::{Duration, Instant, SystemTime},
};

use mcsm_core::{
    Error,
    backup::{
        Tab, What,
        service::{Options, Step},
    },
    friends::{Defaults, Friends},
    model::ServerConfig,
    paths::Paths,
    people::Account,
    ping::Players,
    run::{RunSnapshot, RunState},
};
use mcsm_link::{
    Door, Friend, Invite, Key, Kind, Linked, Net, NetError, Place, Player, Port, Proto, ServerCard,
    State, Told,
};
use tokio::{
    runtime::{Handle, Runtime},
    sync::watch,
    time::timeout,
};
use uuid::Uuid;

use super::Link;

/// The launcher, with hands that only remember what was asked of them.
#[allow(dead_code)]
#[path = "../../../launcher/tests/work/fake.rs"]
mod launcher;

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

    /// The app as it is built, started on what `temp` holds.
    fn in_folder(temp: tempfile::TempDir) -> World {
        World::started(temp, CoreBackend::open)
    }

    /// The app as it was before the launcher was released.
    fn unreleased(temp: tempfile::TempDir) -> World {
        World::started(temp, CoreBackend::open_unreleased)
    }

    fn started(
        temp: tempfile::TempDir,
        open: impl FnOnce(&Paths, Handle) -> mcsm_core::Result<CoreBackend>,
    ) -> World {
        let paths = Paths::with_roots(&temp.path().join("home"), &temp.path().join("local"));
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let backend = open(&paths, runtime.handle().clone()).unwrap();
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

    /// Whom the end of the app cuts off.
    fn cut_off(&self) -> usize {
        self.backend.cut_off_by_end().len()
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

fn player(name: &str, number: Uuid) -> Option<Player> {
    Some(Player {
        name: name.to_string(),
        id: number.into_bytes(),
    })
}

/// A server of the test on this PC, which sends back what it is sent, and tells
/// of each connection.
fn echo() -> (u16, mpsc::Receiver<()>) {
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = server.local_addr().unwrap().port();
    let (came, comes) = mpsc::channel();
    std::thread::spawn(move || {
        for stream in server.incoming().flatten() {
            came.send(()).ok();
            std::thread::spawn(move || {
                let mut back = stream.try_clone().unwrap();
                let mut from = stream;
                std::io::copy(&mut from, &mut back).ok();
            });
        }
    });
    (port, comes)
}

/// Sends through the port that is carried here and takes what comes back.
fn ask(stream: &mut TcpStream) -> std::io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    stream.write_all(b"hello")?;
    stream.read_exact(&mut [0; 5])
}

/// Whether a stream that is open ends now, without anything more.
fn ends(stream: &mut TcpStream) -> bool {
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    match stream.read(&mut [0; 1]) {
        Ok(read) => read == 0,
        Err(error) => !matches!(
            error.kind(),
            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
        ),
    }
}

/// The server `id` as one that runs, as the process of this test.
fn runs_here(world: &World, id: &str) {
    let states = watch::Sender::new(running());
    world.backend.stand_in(id, states.subscribe());
    world.backend.stand_in_process(id, std::process::id());
}

/// A connection within this process, as an opening makes one to a server: the
/// two ends of it, and their addresses, ours first.
fn connected() -> ([TcpStream; 2], SocketAddr, SocketAddr) {
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let ours = TcpStream::connect(server.local_addr().unwrap()).unwrap();
    let (theirs, _) = server.accept().unwrap();
    let (from, to) = (ours.local_addr().unwrap(), ours.peer_addr().unwrap());
    ([ours, theirs], from, to)
}

/// Writes nothing can be written to the record of friends until this is called.
fn hold_record(world: &World) -> impl FnOnce() + use<> {
    // A folder in the record's place.
    let (record, aside) = (world.record(), world.record().with_extension("aside"));
    std::fs::rename(&record, &aside).unwrap();
    std::fs::create_dir(&record).unwrap();
    move || {
        std::fs::remove_dir(&record).unwrap();
        std::fs::rename(&aside, &record).unwrap();
    }
}

/// A note that `name` came to `server`, as a look makes it, which could not be
/// written and waits.
fn left_waiting(link: &Link, server: &str, name: &str) {
    let writes = link.writes();
    link.note_later(|noted| {
        let who = Account {
            name: name.to_string(),
            uuid: ALEX,
        };
        noted.came(server, [1; 32], &who, SystemTime::now());
    });
    until("it was tried", || link.writes() > writes);
    std::thread::sleep(Duration::from_millis(500));
}

/// Removes the folder of a server. A look for friends that began while it was listed holds
/// the folder where it is for a moment, and lets go of it by itself.
fn remove_let_go(dir: &Path) {
    const IN_USE: i32 = 32;
    until("the folder is let go", || {
        match std::fs::remove_dir_all(dir) {
            Err(error) if error.raw_os_error() == Some(IN_USE) => false,
            removed => {
                removed.unwrap();
                true
            }
        }
    });
}

fn running() -> RunSnapshot {
    RunSnapshot {
        state: RunState::Running {
            since: std::time::SystemTime::now(),
        },
        run: Some(1),
        last_run: Some(1),
        killed: false,
        asked: false,
    }
}

/// A friend who has the game port of the server `a` of the test, which runs
/// as the process `pid`.
struct Playing {
    world: World,
    states: watch::Sender<RunSnapshot>,
    friend: Friend,
    carried: mcsm_link::Carried,
    came: mpsc::Receiver<()>,
}

impl Playing {
    fn new(pid: u32) -> Playing {
        let (port, came) = echo();
        let world = World::new();
        world.add("a", "vanilla", &format!("server-port={port}\n"));
        let states = watch::Sender::new(running());
        world.backend.stand_in("a", states.subscribe());
        world.backend.stand_in_process("a", pid);
        let invite = world.invite();
        let friend = world.join(2, &invite);
        world.told(&friend, |told| {
            card(told, "a").is_some_and(|a| a.state == State::On)
        });
        let carried = world.block(friend.carry("a")).unwrap();
        Playing {
            world,
            states,
            friend,
            carried,
            came,
        }
    }

    /// A new connection of the game, if it gets through.
    fn connect(&self) -> std::io::Result<TcpStream> {
        let mut stream = TcpStream::connect(("127.0.0.1", self.carried.port()))?;
        ask(&mut stream)?;
        Ok(stream)
    }

    fn close(self) {
        drop(self.carried);
        self.world.block(self.friend.close());
    }
}

fn on(names: &[&str], online: u32) -> Option<Players> {
    Some(Players {
        online,
        max: 20,
        names: names.iter().map(|name| name.to_string()).collect(),
    })
}

fn left() -> RunSnapshot {
    RunSnapshot {
        state: RunState::Left {
            since: SystemTime::now(),
        },
        run: None,
        ..running()
    }
}

/// Of a server that nobody tells of, as one that an earlier run left: who has the game
/// open through the app, each once however many connections they have, and at once.
#[test]
fn who_plays_on_a_server_that_tells_nothing_is_told_by_the_connections() {
    let world = World::new();
    world.add("a", "vanilla", "");
    let invite = world.invite();
    let open = world.join(2, &invite);
    until("the launcher is counted", || world.friends() == 1);
    assert_eq!(world.cut_off(), 0, "no server is on");
    world.block(open.close());

    let playing = Playing::new(std::process::id());
    playing.states.send_replace(left());
    let world = &playing.world;
    until("the launcher is counted", || world.friends() == 1);
    assert_eq!(world.cut_off(), 0, "nobody is in");

    let (mut first, mut second) = (None, None);
    until("the way is open", || {
        first = playing.connect().ok();
        first.is_some()
    });
    // No copy of the number is waited for.
    assert_eq!(world.cut_off(), 1);
    until("and once more", || {
        second = playing.connect().ok();
        second.is_some()
    });
    assert_eq!(world.cut_off(), 1, "it is the same friend");
    drop(first);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(world.cut_off(), 1, "they are in by the other one");
    drop(second);
    until("nobody plays", || world.cut_off() == 0);
    assert_eq!(world.friends(), 1);

    let _third = playing.connect().unwrap();
    playing.states.send_replace(RunSnapshot::STOPPED);
    assert_eq!(world.cut_off(), 0, "it is off");
    playing.close();
}

/// All on a server that the end stops are cut off, however they came. A connection of
/// one who only asks how the server is, or is gone, is no player.
#[test]
fn who_plays_on_a_server_of_this_run_is_told_by_the_server() {
    let playing = Playing::new(std::process::id());
    let world = &playing.world;
    let says = |id: &str, players| world.backend.stand_in_players(id, players);
    says("a", on(&[], 0));
    let _asks = playing.connect().unwrap();
    let by_new_link = || world.backend.cut_off_by_new_link().len();
    // Whether it plays or only asks: the connection is cut by a new link.
    assert_eq!((world.cut_off(), by_new_link()), (0, 1), "it only asks");
    says("a", on(&["Steve"], 1));
    assert_eq!(world.cut_off(), 1, "one who came through the app");
    says("a", on(&["Steve", "Alex"], 2));
    assert_eq!(world.cut_off(), 2, "and one by the address");
    assert_eq!(by_new_link(), 1, "who came by the address stays");
    says("a", on(&["Steve"], 4));
    assert_eq!(world.cut_off(), 4, "it names not all");

    // Each once, also where another server is as slow to notice.
    world.add("b", "vanilla", "");
    let states = watch::Sender::new(running());
    world.backend.stand_in("b", states.subscribe());
    says("a", on(&["Steve", "Alex"], 2));
    says("b", on(&["steve", "Eve"], 2));
    assert_eq!(world.cut_off(), 3);
    states.send_replace(RunSnapshot::STOPPED);
    assert_eq!(world.cut_off(), 2);
    playing.close();
}

/// Who has told who plays there is held against the names, so that nobody is two.
#[test]
fn a_friend_who_has_said_their_name_is_one_with_the_player_of_that_name() {
    let playing = Playing::new(std::process::id());
    let world = &playing.world;
    // Nobody tells who is on that server.
    let _game = playing.connect().unwrap();
    world.add("b", "vanilla", "");
    let states = watch::Sender::new(running());
    world.backend.stand_in("b", states.subscribe());
    world.backend.stand_in_players("b", on(&["steve"], 1));
    assert_eq!(world.cut_off(), 2, "it is not known who that is");

    playing.friend.tell_me(player("Steve", STEVE));
    until("they are one", || world.cut_off() == 1);
    playing.friend.tell_me(player("Alex", ALEX));
    until("they are another", || world.cut_off() == 2);
    playing.close();
}

/// From the first word of Windows on, and until it says that it goes on.
#[test]
fn no_game_begins_while_windows_ends() {
    let playing = Playing::new(std::process::id());
    let world = &playing.world;
    let backend = &world.backend;

    drop(backend.stop_all(Duration::from_secs(1)));
    assert!(playing.connect().is_err());
    // A question that is answered meanwhile does not open it.
    backend.let_games_in(true);
    assert!(playing.connect().is_err());
    backend.session_goes_on();
    assert!(playing.connect().is_ok());

    // An end of the app that stands goes on.
    drop(backend.stop_all(Duration::from_secs(1)));
    backend.take_starts(false);
    backend.session_goes_on();
    assert!(playing.connect().is_err());
    playing.close();
}

/// From the moment the end is decided nobody gets into a game, and who is in stays.
#[test]
fn no_game_begins_once_the_end_is_decided_until_it_is_called_off() {
    let playing = Playing::new(std::process::id());
    let world = &playing.world;
    let mut before = playing.connect().unwrap();

    world.backend.take_starts(false);
    assert!(playing.connect().is_err());
    ask(&mut before).unwrap();
    assert_eq!(world.cut_off(), 1);

    world.backend.take_starts(true);
    assert!(playing.connect().is_ok());
    // The same while it is only looked whom it cuts off.
    world.backend.let_games_in(false);
    assert!(playing.connect().is_err());
    playing.close();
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

fn as_state(state: RunState) -> RunSnapshot {
    RunSnapshot {
        state,
        ..RunSnapshot::STOPPED
    }
}

/// At the start it is not known at once whether a server was left on.
#[test]
fn a_friend_is_not_told_that_a_server_is_off_before_that_is_known() {
    let world = World::new();
    world.add("a", "vanilla", "");
    let states = watch::Sender::new(as_state(RunState::Unknown));
    world.backend.stand_in("a", states.subscribe());
    let is_known = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(500));
        states.send_replace(left());
        states
    });
    let friend = world.join(2, &world.invite());
    let seen = Mutex::new(Vec::new());
    world.told(&friend, |told| {
        let state = card(told, "a").map(|a| a.state);
        seen.lock().unwrap().extend(state);
        state == Some(State::On)
    });
    assert!(!seen.lock().unwrap().contains(&State::Off));
    is_known.join().unwrap();
    world.block(friend.close());
}

/// The link does not wait for it without end.
#[test]
fn the_link_opens_soon_also_where_it_is_not_known_what_runs() {
    let world = World::new();
    world.add("a", "vanilla", "");
    let states = watch::Sender::new(as_state(RunState::Unknown));
    world.backend.stand_in("a", states.subscribe());
    let friend = world.join(2, &world.invite());
    world.told(&friend, |told| card(told, "a").is_some());
    states.send_replace(left());
    world.told(&friend, |told| {
        card(told, "a").is_some_and(|a| a.state == State::On)
    });
    world.block(friend.close());
}

/// How long the link takes to open, and who is let in then.
fn opened(world: &World) -> (Duration, Friend) {
    let began = Instant::now();
    let invite = world.invite();
    let took = began.elapsed();
    let _within = world.runtime.enter();
    (took, world.dial(2, &invite))
}

/// Nor does it where it cannot be read which servers friends see.
#[test]
fn the_link_opens_without_what_hangs() {
    let world = World::new();
    world.add("a", "vanilla", "");
    let slow = Arc::new(Mutex::new(()));
    world.backend.link().slow_scan(slow.clone());
    let held = slow.lock().unwrap();
    let (took, friend) = opened(&world);
    assert!(took < Duration::from_millis(3500), "{took:?}");
    world.told(&friend, |told| card(told, "a").is_some());
    drop(held);
    world.block(friend.close());
}

/// Nor for the first look at the servers. Until that is through a friend is told nothing at
/// all, and never that there are none.
#[test]
fn a_friend_is_told_no_list_before_the_first_look_is_through() {
    let world = World::new();
    world.add("a", "vanilla", "");
    world.add("b", "vanilla", "");
    let link = world.backend.link();
    let slow = Arc::new(Mutex::new(()));
    link.slow_look(slow.clone());
    let held = slow.lock().unwrap();
    let (took, friend) = opened(&world);
    assert!(took < Duration::from_millis(3500), "{took:?}");
    std::thread::sleep(Duration::from_millis(1500));
    assert!(friend.servers().borrow().is_none());
    assert_eq!(*friend.state().borrow(), Linked::Away, "it is connecting");
    drop(held);
    assert_eq!(first_list(&world, &friend), ["a", "b"]);
    world.state(&friend, Linked::Direct);
    world.block(friend.close());
}

/// A list that hangs is not begun a second time, whoever asks for it, and the other servers
/// have theirs.
#[test]
fn a_list_that_hangs_is_begun_once_and_holds_up_no_other() {
    let world = World::new();
    world.add("a", "vanilla", "");
    world.add("b", "vanilla", "");
    let link = world.backend.link();
    world.backend.hold_lists(Duration::from_millis(1500));
    let slow = Arc::new(Mutex::new(()));
    link.slow_list("a", slow.clone());
    let held = slow.lock().unwrap();
    let (_, friend) = opened(&world);
    world.told(&friend, |told| card(told, "a").is_some());
    for _ in 0..3 {
        let hangs = world.block(friend.pack("a"));
        assert!(matches!(hangs, Err(NetError::NotThere)), "{hangs:?}");
        until("the other has one", || {
            world.block(friend.pack("b")).is_ok()
        });
    }
    assert_eq!(link.slow_lists(), 1);
    drop(held);
    until("its list comes", || world.block(friend.pack("a")).is_ok());
    world.block(friend.close());
}

/// What was learned of the net before the link was there may be of another.
#[test]
fn a_link_that_is_opened_counts_as_another_net() {
    let world = World::new();
    world.add("a", "vanilla", "");
    let link = world.backend.link();
    let mut before = link.moves();
    for _ in 0..2 {
        world.invite();
        assert!(link.moves() > before);
        before = link.moves();
        world.block(world.backend.close_link());
        assert_eq!(link.moves(), before);
    }
}

/// Another program had the port of the link when that was opened: a router that lets it
/// through brings nobody here.
#[test]
fn a_port_that_friends_do_not_come_to_is_not_shown() {
    let world = World::new();
    world.add("a", "vanilla", "");
    let shown = || {
        let connection = world.block(world.backend.connection("a"));
        connection.unwrap().friends
    };
    assert_eq!(shown(), None, "there is no link");
    let (_, friend) = opened(&world);
    let kept = Friends::open(&world.paths);
    let kept = kept.port(false).unwrap().unwrap();
    // The link of a test is at any port that is free.
    assert_ne!(world.backend.link_port(), kept);
    assert_eq!(shown(), None);
    world.block(friend.close());
    world.block(world.backend.close_link());
    assert_eq!(shown(), Some(kept), "the number stays");
}

/// Nobody else can read the file until this is dropped.
fn hold_file(path: &Path) -> std::fs::File {
    use std::os::windows::fs::OpenOptionsExt as _;
    let mut open = std::fs::OpenOptions::new();
    open.read(true).share_mode(0).open(path).unwrap()
}

/// The first list that the friend is told at all.
fn first_list(world: &World, friend: &Friend) -> Vec<String> {
    let mut servers = friend.servers();
    let told = world.block(async {
        let told = servers.wait_for(|told| told.is_some()).await.unwrap();
        told.clone().unwrap()
    });
    told.servers.into_iter().map(|card| card.id).collect()
}

/// Its settings, or whether friends see it.
#[test]
fn a_friend_is_told_no_list_while_a_server_cannot_be_read() {
    for of_settings in [true, false] {
        let world = World::new();
        world.add("a", "vanilla", "");
        let dir = world.add("b", "vanilla", "");
        Friends::open(&world.paths).show("b", true).unwrap();
        // It is about what cannot be read, not about the end of the wait for it.
        world.backend.link().unread_for(Duration::from_secs(120));
        let held = hold_file(&match of_settings {
            true => dir.join("server.json"),
            false => world.paths.state.join("friends").join("b.json"),
        });
        let (took, friend) = opened(&world);
        assert!(took < Duration::from_millis(3500), "{took:?}");
        std::thread::sleep(Duration::from_secs(3));
        assert!(friend.servers().borrow().is_none(), "{of_settings}");
        drop(held);
        assert_eq!(first_list(&world, &friend), ["a", "b"], "{of_settings}");
        world.block(friend.close());
    }
}

/// Its drive is out, say. It comes as soon as it can be read.
#[test]
fn a_server_that_cannot_be_read_does_not_keep_the_others_from_a_friend_for_ever() {
    let world = World::new();
    world.add("a", "vanilla", "");
    let dir = world.add("b", "vanilla", "");
    let held = hold_file(&dir.join("server.json"));
    let began = Instant::now();
    let (_, friend) = opened(&world);
    assert_eq!(first_list(&world, &friend), ["a"]);
    let took = began.elapsed();
    let range = Duration::from_secs(10)..Duration::from_secs(20);
    assert!(range.contains(&took), "{took:?}");
    drop(held);
    world.told(&friend, |told| card(told, "b").is_some());
    world.block(friend.close());
}

/// Its drive does not even say that it cannot be read.
#[test]
fn a_server_that_hangs_does_not_keep_the_others_from_a_friend() {
    let world = World::new();
    world.add("a", "vanilla", "");
    world.add("b", "vanilla", "");
    world.add("c", "vanilla", "");
    let link = world.backend.link();
    let slow = Arc::new(Mutex::new(()));
    link.slow_server("b", slow.clone());
    let held = slow.lock().unwrap();
    let began = Instant::now();
    let (_, friend) = opened(&world);
    assert_eq!(first_list(&world, &friend), ["a", "c"]);
    let took = began.elapsed();
    let range = Duration::from_secs(10)..Duration::from_secs(20);
    assert!(range.contains(&took), "{took:?}");
    // And what changes of them is told meanwhile.
    Friends::open(&world.paths).show("c", false).unwrap();
    link.shows_others();
    world.told(&friend, |told| card(told, "c").is_none());
    drop(held);
    world.told(&friend, |told| card(told, "b").is_some());

    // One that hangs later is told as it was last, until it is hidden.
    let held = slow.lock().unwrap();
    Friends::open(&world.paths).show("c", true).unwrap();
    world.told(&friend, |told| {
        card(told, "b").is_some() && card(told, "c").is_some()
    });
    Friends::open(&world.paths).show("b", false).unwrap();
    world.told(&friend, |told| card(told, "b").is_none());
    drop(held);
    world.block(friend.close());
}

/// What is known of a server need not be good: nothing is waited for then.
#[test]
fn a_server_that_is_broken_gone_or_hidden_does_not_hold_up_the_list() {
    let world = World::new();
    world.add("a", "vanilla", "");
    let broken = world.add("b", "vanilla", "");
    std::fs::write(broken.join("server.json"), "{").unwrap();
    std::fs::remove_dir_all(world.add("c", "vanilla", "")).unwrap();
    let hidden = world.add("d", "vanilla", "");
    Friends::open(&world.paths).show("d", false).unwrap();
    let _held = hold_file(&hidden.join("server.json"));
    let began = Instant::now();
    let (_, friend) = opened(&world);
    assert_eq!(first_list(&world, &friend), ["a"]);
    let took = began.elapsed();
    assert!(took < Duration::from_secs(8), "{took:?}");
    world.block(friend.close());
}

/// It is two seconds for all of it: here the reading alone takes most of them.
#[test]
fn what_the_link_waits_for_has_one_end() {
    let world = World::new();
    world.add("a", "vanilla", "");
    let states = watch::Sender::new(as_state(RunState::Unknown));
    world.backend.stand_in("a", states.subscribe());
    let link = world.backend.link();
    let slow = Arc::new(Mutex::new(()));
    link.slow_scan(slow.clone());
    let held = slow.lock().unwrap();
    let began = Instant::now();
    std::thread::scope(|scope| {
        scope.spawn(|| world.block(link.until_known()));
        std::thread::sleep(Duration::from_millis(1900));
        drop(held);
    });
    let took = began.elapsed();
    let range = Duration::from_millis(1950)..Duration::from_millis(3500);
    assert!(range.contains(&took), "{took:?}");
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

    friend.tell_me(player("Steve", STEVE));

    world.told(&friend, |told| {
        let_in(told, "a") == Some(false) && let_in(told, "b") == Some(true)
    });
    until("who cannot join is noted", || world.asked("a") == ["Steve"]);
    assert!(world.asked("b").is_empty());

    // Another login on the same launcher: only the last one waits.
    friend.tell_me(player("Alex", ALEX));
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
    friend.tell_me(player("Steve", STEVE));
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
    let playing = Playing::new(std::process::id());
    let mut game = playing.connect().unwrap();

    playing.states.send_replace(RunSnapshot::STOPPED);

    assert!(ends(&mut game), "the open one goes on");
    assert!(playing.connect().is_err(), "it does not run");
    playing.close();
}

#[test]
fn a_port_that_another_program_has_carries_nothing() {
    // What runs the server is not what listens at its port: the test does.
    let mut other = Command::new("cmd")
        .args(["/c", "pause"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let playing = Playing::new(other.id());

    let carried = playing.connect();

    other.kill().unwrap();
    other.wait().unwrap();
    assert!(carried.is_err(), "another program was reached");
    assert!(playing.came.try_recv().is_err(), "it was even connected to");
    playing.close();
}

#[test]
fn a_server_that_is_hidden_takes_no_new_game_and_loses_the_open_one() {
    let playing = Playing::new(std::process::id());
    let mut game = playing.connect().unwrap();

    Friends::open(&playing.world.paths)
        .show("a", false)
        .unwrap();

    // At once: not only when the servers are looked at again.
    assert!(playing.connect().is_err(), "a new game was carried");
    assert!(ends(&mut game), "the open one goes on");
    playing.close();
}

#[test]
fn a_list_that_was_begun_before_the_server_was_hidden_is_not_sent() {
    let world = World::new();
    world.add("a", "fabric", "");
    let invite = world.invite();
    let friend = world.join(2, &invite);
    world.told(&friend, |told| card(told, "a").is_some());
    let friends = Friends::open(&world.paths);
    world
        .backend
        .link()
        .after_next_list(move || friends.show("a", false).unwrap());

    let pack = world.block(friend.pack("a"));

    assert!(matches!(pack, Err(NetError::NotThere)), "{pack:?}");
    world.block(friend.close());
}

/// The ways a whitelist changes all end in the files of the server, which are read at
/// each look: the button of the manager, a command in the console or of a player, an
/// edit by hand, the whitelist switched off, with the server on or off.
#[test]
fn however_the_whitelist_changes_a_friend_who_is_on_is_told_within_two_seconds() {
    let world = World::new();
    let dir = world.add("a", "vanilla", "white-list=true\n");
    let invite = world.invite();
    let friend = world.join(2, &invite);
    friend.tell_me(player("Steve", STEVE));
    world.told(&friend, |told| let_in(told, "a") == Some(false));
    let list = format!(r#"[{{"uuid":"{STEVE}","name":"Steve"}}]"#);
    let ways: [(&str, &str, Option<bool>); 4] = [
        ("whitelist.json", &list, Some(true)),
        ("whitelist.json", "[]", Some(false)),
        ("server.properties", "white-list=false\n", Some(true)),
        ("server.properties", "white-list=true\n", Some(false)),
    ];
    // A busy PC can hold one of them up. Each begins right after it was looked, so what
    // is looked at too seldom is late every time.
    let mut took = [Duration::MAX; 4];
    for _ in 0..4 {
        for ((file, content, so), took) in ways.iter().zip(&mut took) {
            let began = Instant::now();
            std::fs::write(dir.join(file), content).unwrap();
            world.told(&friend, |told| let_in(told, "a") == *so);
            *took = began.elapsed().min(*took);
        }
        if took.iter().all(|took| *took < Duration::from_secs(2)) {
            break;
        }
    }
    for ((file, _, so), took) in ways.iter().zip(took) {
        assert!(took < Duration::from_secs(2), "{file} {so:?}: {took:?}");
    }
    world.block(friend.close());
}

/// What was told can be missed: who says the same again is told how it stands.
#[test]
fn a_friend_who_says_the_same_name_again_is_told_anew() {
    let world = World::new();
    world.add("a", "vanilla", "white-list=true\n");
    world.invite();
    let door = world.block(world.backend.link().door());
    let mut told = door.servers([9; 32], 1);
    let steve = player("Steve", STEVE);
    door.me([9; 32], 1, 1, steve.as_ref());
    let not_in = |told: &watch::Receiver<Told>| let_in(&told.borrow(), "a") == Some(false);
    until("the name is heard", || not_in(&told));
    std::thread::sleep(Duration::from_millis(1500));
    told.mark_unchanged();
    door.me([9; 32], 1, 2, steve.as_ref());
    until("it is told again", || told.has_changed().unwrap());
    assert!(not_in(&told));
    // Asked ever so often, it is no more than a look at a time.
    told.mark_unchanged();
    for number in 3..200 {
        door.me([9; 32], 1, number, steve.as_ref());
    }
    until("it is told again", || told.has_changed().unwrap());
}

#[test]
fn a_new_connection_begins_without_a_name() {
    let world = World::new();
    world.add("a", "vanilla", "white-list=false\n");
    let invite = world.invite();
    let friend = world.join(2, &invite);
    friend.tell_me(player("Steve", STEVE));
    world.told(&friend, |told| let_in(told, "a") == Some(true));
    // Nobody is signed in there any more.
    friend.tell_me(None);
    world.told(&friend, |told| {
        card(told, "a").is_some() && let_in(told, "a").is_none()
    });
    friend.tell_me(player("Steve", STEVE));
    world.told(&friend, |told| let_in(told, "a") == Some(true));
    world.block(friend.close());

    // The same launcher again, which says nothing of who plays.
    let again = world.join(2, &invite);

    let told = world.told(&again, |told| card(told, "a").is_some());
    assert_eq!(let_in(&told, "a"), None);
    world.block(again.close());
}

#[test]
fn what_is_noted_goes_to_the_record_through_one_writer() {
    let world = World::new();
    world.invite();
    let link = world.backend.link();
    let door = world.block(link.door());

    for n in 0..200u8 {
        door.keep_address([n; 32], Ipv4Addr::new(127, 9, 0, n + 1));
    }

    let friends = Friends::open(&world.paths);
    until("all addresses are kept", || {
        friends.addresses().unwrap().len() == 200
    });
    let writes = link.writes();
    assert!((1..=5).contains(&writes), "written {writes} times");
}

#[test]
fn what_is_too_old_is_gone_from_the_record_once_the_app_starts() {
    let world = World::new();
    world.invite();
    world.block(world.backend.close_link());
    let World {
        temp,
        paths,
        runtime,
        backend,
    } = world;
    drop(backend);
    drop(runtime);
    let long_ago = SystemTime::now() - Duration::from_secs(31 * 24 * 60 * 60);
    let who = Account {
        name: "Longago".to_string(),
        uuid: STEVE,
    };
    let friends = Friends::open(&paths);
    friends.came("a", [1; 32], &who, long_ago).unwrap();
    let written = || std::fs::read_to_string(paths.state.join("friends.json")).unwrap();
    assert!(written().contains("Longago"));

    let world = World::in_folder(temp);

    assert!(world.block(world.backend.link_trouble()).is_none());
    assert!(!written().contains("Longago"));
}

#[test]
fn what_waits_is_written_before_the_host_is_closed() {
    let world = World::new();
    world.invite();
    let link = world.backend.link();
    let door = world.block(link.door());
    let (saw, sees) = mpsc::channel();
    let friends = Friends::open(&world.paths);
    link.before_the_host_closes(move || {
        saw.send(friends.addresses().unwrap().len()).unwrap();
    });
    door.keep_address([1; 32], Ipv4Addr::new(127, 9, 0, 1));

    world.block(world.backend.close_link());

    assert_eq!(sees.recv_timeout(Duration::from_secs(5)), Ok(1));
}

#[test]
fn what_could_not_be_written_goes_with_what_comes_next() {
    let world = World::new();
    world.invite();
    let link = world.backend.link();
    let door = world.block(link.door());
    // A folder in the record's place, so that nothing can be written to it.
    let (record, aside) = (world.record(), world.record().with_extension("aside"));
    std::fs::rename(&record, &aside).unwrap();
    std::fs::create_dir(&record).unwrap();

    door.keep_address([1; 32], Ipv4Addr::new(127, 9, 0, 1));
    until("it was tried", || link.writes() >= 1);
    std::thread::sleep(Duration::from_secs(1));
    std::fs::remove_dir(&record).unwrap();
    std::fs::rename(&aside, &record).unwrap();
    door.keep_address([2; 32], Ipv4Addr::new(127, 9, 0, 2));

    let friends = Friends::open(&world.paths);
    until("the later one is kept", || {
        friends.addresses().unwrap().contains_key(&[2; 32])
    });
    assert_eq!(friends.addresses().unwrap().len(), 2);
}

#[test]
fn notes_of_a_server_that_is_removed_meanwhile_are_not_written_back() {
    let world = World::new();
    world.add("a", "vanilla", "white-list=true\n");
    world.add("b", "vanilla", "white-list=true\n");
    world.invite();
    let link = world.backend.link();
    world.backend.store().forget("a").unwrap();

    // As a look had found it just before.
    link.note_later(|noted| {
        for (id, who) in [("a", STEVE), ("b", ALEX)] {
            let who = Account {
                name: id.to_string(),
                uuid: who,
            };
            noted.came(id, [1; 32], &who, SystemTime::now());
        }
    });

    assert_eq!(world.asked("b"), ["b"]);
    let friends = Friends::open(&world.paths);
    assert!(friends.asked("a", SystemTime::now()).unwrap().is_empty());
}

#[test]
fn a_login_that_comes_late_does_not_undo_what_was_said_after_it() {
    let world = World::new();
    world.add("a", "vanilla", "white-list=false\n");
    world.invite();
    let door = world.block(world.backend.link().door());
    let told = door.servers([9; 32], 1);
    let let_in = || told.borrow().servers.first().and_then(|card| card.let_in);
    let steve = player("Steve", STEVE);

    door.me([9; 32], 1, 2, steve.as_ref());
    until("the name is heard", || let_in() == Some(true));
    door.me([9; 32], 1, 3, None);
    until("that nobody is there is heard", || let_in().is_none());
    // Said before that, and come after it.
    door.me([9; 32], 1, 2, steve.as_ref());

    std::thread::sleep(Duration::from_millis(2500));
    assert_eq!(let_in(), None);
}

#[test]
fn a_file_goes_on_only_while_its_server_is_shown_and_there() {
    let world = World::new();
    world.add("a", "vanilla", "");
    world.add("b", "vanilla", "");
    world.invite();
    let door = world.block(world.backend.link().door());
    let shows = |id: &str| world.block(door.shows(id));
    assert!(shows("a") && shows("b"));

    Friends::open(&world.paths).show("a", false).unwrap();
    world.backend.store().forget("b").unwrap();

    assert!(!shows("a"), "it is hidden");
    assert!(!shows("b"), "it is gone");
}

/// Hidden or gone it is offered no more. Where that cannot be read, nobody can say.
#[test]
fn what_cannot_be_read_just_now_is_not_hidden() {
    let world = World::new();
    world.add("a", "vanilla", "");
    world.add("b", "vanilla", "");
    let friends = Friends::open(&world.paths);
    friends.show("a", true).unwrap();
    world.invite();
    let door = world.block(world.backend.link().door());
    world.block(door.looked());
    let offer = |id: &str| world.block(door.offer(id));
    assert!(offer("a").unwrap().is_some() && offer("b").unwrap().is_some());

    let held = hold_file(&world.paths.state.join("friends").join("a.json"));
    assert!(matches!(offer("a"), Err(NetError::NotThere)));
    drop(held);
    assert!(offer("a").unwrap().is_some());

    friends.show("a", false).unwrap();
    world.backend.store().forget("b").unwrap();
    assert!(offer("a").unwrap().is_none(), "it is hidden");
    assert!(offer("b").unwrap().is_none(), "it is gone");
}

/// A server with a mod of its own, a whole backup of it and the door for
/// friends, with the hash of the mod.
fn with_a_backup(world: &World) -> (Arc<dyn Door>, String, [u8; 64]) {
    let dir = world.add("a", "fabric", "");
    std::fs::create_dir(dir.join("mods")).unwrap();
    // Without it the backup would be of no server that starts.
    jar_of(&dir, "s.jar");
    jar_of(&dir.join("mods"), "own.jar");
    world.invite();
    let door = world.block(world.backend.link().door());
    let sent = world.block(world.backend.sent_to_friends("a")).unwrap();
    let made = world.block(world.backend.back_up("a", String::new()));
    (door, made.unwrap().info.id, sent.pack.files[0].sha512)
}

#[test]
fn a_file_on_its_way_to_a_friend_does_not_keep_a_backup_from_being_put_back() {
    let world = World::new();
    let (door, backup, mod_file) = with_a_backup(&world);
    let (begun, has_begun) = mpsc::channel();
    let over = Arc::new(AtomicBool::new(false));
    // A friend who takes the file, and asks for it again when it breaks off. The
    // host asks each second whether it may still go.
    let (at, ended) = (world.runtime.handle().clone(), over.clone());
    let friend = std::thread::spawn(move || {
        while !ended.load(Ordering::SeqCst) {
            if let Some((_file, server)) = door.bytes(mod_file) {
                begun.send(()).ok();
                loop {
                    std::thread::sleep(Duration::from_secs(1));
                    if ended.load(Ordering::SeqCst) || !at.block_on(door.shows(&server)) {
                        break;
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        door
    });
    has_begun.recv_timeout(LONG).unwrap();

    let back = world.backend.restore_backup(
        "a",
        Tab::Manual,
        (&backup).into(),
        What::Whole,
        false.into(),
    );
    let done = world.block(back);

    over.store(true, Ordering::SeqCst);
    let door = friend.join().unwrap();
    done.unwrap();
    assert!(world.block(door.shows("a")));
    world.block(world.backend.sent_to_friends("a")).unwrap();
    assert!(door.bytes(mod_file).is_some(), "it goes on");
}

#[test]
fn a_file_comes_from_another_server_that_has_it_while_one_is_put_back() {
    let (reached, is_reached) = mpsc::channel();
    let (go_on, may_go_on) = mpsc::channel::<()>();
    let held = Arc::new(AtomicBool::new(false));
    let (holds, both) = (held.clone(), Mutex::new((reached, may_go_on)));
    let options = Options {
        on_step: Arc::new(move |step| {
            if step == Step::Swapping && holds.swap(false, Ordering::SeqCst) {
                let both = both.lock().unwrap();
                both.0.send(()).unwrap();
                both.1.recv().unwrap();
            }
        }),
        ..Options::default()
    };
    let temp = tempfile::tempdir().unwrap();
    let world = World::started(temp, |paths, at| CoreBackend::open_with(paths, at, options));
    let (door, _, mod_file) = with_a_backup(&world);
    let dir = world.add("b", "fabric", "");
    std::fs::create_dir(dir.join("mods")).unwrap();
    jar_of(&dir, "s.jar");
    jar_of(&dir.join("mods"), "own.jar");
    let sent = world.block(world.backend.sent_to_friends("b")).unwrap();
    assert_eq!(sent.pack.files[0].sha512, mod_file);
    // The one that is asked first is the one that is put back.
    let (_, first) = door.bytes(mod_file).unwrap();
    let made = world.block(world.backend.back_up(&first, String::new()));
    let backup = made.unwrap().info.id;
    held.store(true, Ordering::SeqCst);

    let back = world.backend.restore_backup(
        &first,
        Tab::Manual,
        (&backup).into(),
        What::Whole,
        false.into(),
    );
    let back = world.runtime.spawn(back);
    is_reached.recv_timeout(LONG).unwrap();
    let given = door.bytes(mod_file).map(|(_, id)| id);
    go_on.send(()).unwrap();

    let other = if first == "a" { "b" } else { "a" };
    assert_eq!(given.as_deref(), Some(other));
    world.block(back).unwrap().unwrap();
}

#[test]
fn a_file_goes_to_friends_while_the_server_is_only_backed_up() {
    let (reached, is_reached) = mpsc::channel();
    let (go_on, may_go_on) = mpsc::channel::<()>();
    let held = Arc::new(AtomicBool::new(false));
    let (holds, both) = (held.clone(), Mutex::new((reached, may_go_on)));
    let options = Options {
        on_step: Arc::new(move |step| {
            if step == Step::Copying && holds.load(Ordering::SeqCst) {
                let both = both.lock().unwrap();
                both.0.send(()).unwrap();
                both.1.recv().unwrap();
            }
        }),
        ..Options::default()
    };
    let temp = tempfile::tempdir().unwrap();
    let world = World::started(temp, |paths, at| CoreBackend::open_with(paths, at, options));
    let (door, _, mod_file) = with_a_backup(&world);
    held.store(true, Ordering::SeqCst);

    let made = world
        .runtime
        .spawn(world.backend.back_up("a", String::new()));
    is_reached.recv_timeout(LONG).unwrap();
    let goes = world.block(door.shows("a")) && door.bytes(mod_file).is_some();
    go_on.send(()).unwrap();

    assert!(goes);
    world.block(made).unwrap().unwrap();
}

#[test]
fn many_openings_at_once_share_one_question_to_windows() {
    let world = World::new();
    world.add("a", "vanilla", "");
    runs_here(&world, "a");
    world.invite();
    let link = world.backend.link();
    let door = world.block(link.door());
    let before = link.questions();

    world.block(async {
        let mut all = tokio::task::JoinSet::new();
        for _ in 0..50 {
            let door = door.clone();
            let at = SocketAddr::from(([127, 0, 0, 1], 1));
            all.spawn(async move { door.reaches("a", 1, at, at, Proto::Tcp).await });
        }
        while all.join_next().await.is_some() {}
    });

    let asked = link.questions() - before;
    // On a busy PC they do not all come at the same moment.
    assert!((1..=10).contains(&asked), "asked {asked} times");
}

#[test]
fn a_server_that_is_slow_to_be_read_holds_up_no_other_opening() {
    let world = World::new();
    for id in ["a", "b"] {
        world.add(id, "vanilla", "");
        runs_here(&world, id);
    }
    world.invite();
    let door = world.block(world.backend.link().door());
    let (_ends, from, to) = connected();
    let slow = Arc::new(Mutex::new(()));
    world.backend.slow_to_be_read("b", slow.clone());
    let held = slow.lock().unwrap();
    let of_b = door.clone();
    world
        .runtime
        .spawn(async move { of_b.reaches("b", 1, from, to, Proto::Tcp).await });
    std::thread::sleep(Duration::from_millis(300));

    let of_a = world.runtime.block_on(async {
        let asked = door.reaches("a", 1, from, to, Proto::Tcp);
        timeout(Duration::from_secs(3), asked).await
    });

    drop(held);
    assert_eq!(of_a.ok(), Some(true), "its own folder is not slow");
}

#[test]
fn an_opening_does_not_wait_for_windows_without_end() {
    let world = World::new();
    world.add("a", "vanilla", "");
    runs_here(&world, "a");
    world.invite();
    let link = world.backend.link();
    let door = world.block(link.door());
    let (_ends, from, to) = connected();
    let slow = Arc::new(Mutex::new(()));
    link.slow_windows(slow.clone());
    let held = slow.lock().unwrap();

    let reached = world.runtime.block_on(async {
        let asked = door.reaches("a", 1, from, to, Proto::Tcp);
        timeout(Duration::from_secs(9), asked).await
    });

    drop(held);
    assert_eq!(reached.ok(), Some(false), "it is refused");
    // What held it up is over: the next one is answered.
    assert!(world.block(door.reaches("a", 1, from, to, Proto::Tcp)));
}

#[test]
fn a_request_that_is_deleted_is_not_brought_back_by_what_waited() {
    let world = World::new();
    world.add("a", "vanilla", "white-list=true\n");
    world.invite();
    let link = world.backend.link();
    let free = hold_record(&world);
    left_waiting(&link, "a", "Alex");

    // Not even where the record cannot be written now.
    let _ = world.block(world.backend.forget_asked("a", "Alex"));
    free();

    assert!(world.asked("a").is_empty());
}

#[test]
fn what_waited_of_a_removed_server_is_not_of_one_that_is_added_again() {
    let world = World::new();
    world.add("a", "vanilla", "white-list=true\n");
    world.invite();
    let link = world.backend.link();
    let free = hold_record(&world);
    left_waiting(&link, "a", "Alex");

    world.block(world.backend.forget("a")).unwrap();
    // Another one by the same id, in a folder that is empty again.
    remove_let_go(&world.temp.path().join("a"));
    world.add("a", "vanilla", "white-list=true\n");
    free();

    assert!(world.asked("a").is_empty());
}

#[test]
fn leaving_is_given_two_seconds_for_all_of_it() {
    let world = World::new();
    world.invite();
    let link = world.backend.link();
    // As while the link is being opened or made anew.
    let _held = world.runtime.block_on(link.hold());
    let began = Instant::now();

    world.block(world.backend.close_link());

    let waited = began.elapsed();
    assert!(waited < Duration::from_secs(10), "{waited:?}");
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

fn jar_of(temp: &Path, name: &str) -> PathBuf {
    // A zip with nothing in it, which a jar is.
    let empty = [
        0x50, 0x4b, 0x05, 0x06, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    ];
    let file = temp.join(name);
    std::fs::write(&file, empty).unwrap();
    file
}

#[test]
fn before_the_release_a_link_that_was_left_opens_nothing_and_says_nothing() {
    // A link of a build that had the launcher.
    let World {
        temp,
        paths,
        runtime,
        backend,
    } = World::new();
    Friends::open(&paths).invite().unwrap();
    drop(backend);
    drop(runtime);

    let world = World::unreleased(temp);
    assert!(world.block(world.backend.link_trouble()).is_none());
    assert_eq!(world.backend.link_port(), 0, "nobody can come");

    // Nor is anything told of a record that cannot be read.
    std::fs::write(world.paths.state.join("friends.json"), "{").unwrap();
    let World {
        temp,
        runtime,
        backend,
        ..
    } = world;
    drop(backend);
    drop(runtime);
    let world = World::unreleased(temp);
    assert!(world.block(world.backend.link_trouble()).is_none());
}

#[test]
fn the_app_shows_the_launcher_now_that_it_is_released() {
    assert!(World::new().backend.launcher_shown());
}

#[test]
fn what_the_host_chooses_for_friends_is_read_again_and_sent() {
    let world = World::new();
    world.add("a", "fabric", "white-list=false\n");
    world.add("b", "vanilla", "");
    let file = jar_of(world.temp.path(), "extra.jar");

    let before = world.block(world.backend.choices("a")).unwrap();
    assert!(before.shown && before.own.is_empty() && before.way.open_to_all);
    let put = world
        .block(world.backend.put_for_friends("a", Place::Mod, file))
        .unwrap();
    assert!(put.replaced.is_empty() && put.added.must);
    world
        .block(
            world
                .backend
                .friends_must("a", Place::Mod, "extra.jar".into(), false),
        )
        .unwrap();
    let defaults = Defaults {
        memory_mb: Some(3072),
        jvm: "-XX:+UseZGC".into(),
        ..Defaults::default()
    };
    world
        .block(world.backend.set_friends_defaults("a", defaults.clone()))
        .unwrap();

    let chosen = world.block(world.backend.choices("a")).unwrap();
    assert_eq!(chosen.defaults, defaults);
    assert!(!chosen.own[0].must);
    let sent = world.block(world.backend.sent_to_friends("a")).unwrap();
    assert_eq!(sent.pack.files.len(), 1);
    assert_eq!(sent.pack.memory_mb, 3072);

    assert_eq!(world.block(world.backend.shown_to_friends()), 2);
    world
        .block(world.backend.show_to_friends("b", false))
        .unwrap();
    assert_eq!(world.block(world.backend.shown_to_friends()), 1);

    let gone = world
        .block(
            world
                .backend
                .take_from_friends("a", Place::Mod, "extra.jar".into()),
        )
        .unwrap();
    assert!(
        world
            .block(world.backend.choices("a"))
            .unwrap()
            .own
            .is_empty()
    );
    world
        .block(world.backend.give_back_to_friends("a", gone))
        .unwrap();
    assert_eq!(
        world.block(world.backend.choices("a")).unwrap().own.len(),
        1
    );
    world
        .block(world.backend.unput_for_friends("a", vec![put]))
        .unwrap();
    assert!(
        world
            .block(world.backend.choices("a"))
            .unwrap()
            .own
            .is_empty()
    );
}

#[test]
fn a_server_that_sends_proxies_away_is_told_to_let_them_in() {
    let world = World::new();
    let dir = world.add("a", "paper", "motd=hi\nprevent-proxy-connections=true\n");
    let choices = world.block(world.backend.choices("a")).unwrap();
    assert!(choices.way.refuses_proxies);

    world.block(world.backend.allow_proxies("a")).unwrap();

    let now = std::fs::read_to_string(dir.join("server.properties")).unwrap();
    assert!(now.contains("prevent-proxy-connections=false"), "{now}");
    assert!(now.contains("motd=hi"), "{now}");
    let choices = world.block(world.backend.choices("a")).unwrap();
    assert!(!choices.way.refuses_proxies);
}

#[test]
fn one_who_was_taken_off_those_who_came_is_put_back_as_the_way_back_says() {
    let world = World::new();
    world.add("a", "vanilla", "white-list=true\n");
    world.invite();
    let steve = Account {
        name: "Steve".to_string(),
        uuid: STEVE,
    };
    Friends::open(&world.paths)
        .came("a", [2; 32], &steve, SystemTime::now())
        .unwrap();

    let back = world.block(world.backend.forget_asked("a", "Steve"));
    assert!(world.asked("a").is_empty());
    let back = back.unwrap().expect("there was one to take off");
    world.block(world.backend.undo_people("a", back)).unwrap();
    assert_eq!(world.asked("a"), ["Steve"]);
}

/// A manager with the server `lab`, which was made of a pack by an earlier version
/// of the app, and what stands for Modrinth. The version of the pack names two games,
/// so only its file says which it is for, and that comes so.
fn with_an_old_pack(
    file: impl FnOnce(wiremock::ResponseTemplate) -> wiremock::ResponseTemplate,
) -> (World, wiremock::MockServer) {
    use sha2::Digest as _;
    use wiremock::{
        Mock, MockServer, ResponseTemplate,
        matchers::{method, path},
    };
    let index = serde_json::json!({
        "formatVersion": 1, "game": "minecraft", "versionId": "1.2", "name": "Cobble",
        "files": [],
        "dependencies": { "minecraft": "26.4.1", "fabric-loader": "0.17.2" },
    });
    let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let plain = zip::write::SimpleFileOptions::default();
    zip.start_file("modrinth.index.json", plain).unwrap();
    zip.write_all(index.to_string().as_bytes()).unwrap();
    let bytes = zip.finish().unwrap().into_inner();
    let digest = sha2::Sha512::digest(&bytes);
    let digest: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();

    let runtime = Runtime::new().unwrap();
    let modrinth = runtime.block_on(async {
        let modrinth = MockServer::start().await;
        let version = serde_json::json!({
            "id": "VERSION", "project_id": "PROJECT", "version_number": "1.2",
            "version_type": "release", "date_published": "2026-12-01T12:00:00Z",
            "game_versions": ["1.21.11", "26.4.1"], "loaders": ["fabric"],
            "dependencies": [],
            "files": [{
                "filename": "Cobble.mrpack", "primary": true,
                "url": format!("{}{OLD_PACK}", modrinth.uri()),
                "hashes": { "sha512": digest }, "size": bytes.len(),
            }],
        });
        Mock::given(method("GET"))
            .and(path("/v2/versions"))
            .respond_with(ResponseTemplate::new(200).set_body_json([version]))
            .mount(&modrinth)
            .await;
        Mock::given(method("GET"))
            .and(path(OLD_PACK))
            .respond_with(file(ResponseTemplate::new(200).set_body_bytes(bytes)))
            .mount(&modrinth)
            .await;
        modrinth
    });
    let at = format!("{}/v2", modrinth.uri());
    let world = World::started(tempfile::tempdir().unwrap(), |paths, runtime| {
        CoreBackend::open_beside(paths, runtime, at)
    });
    let records = world.paths.state.join("content");
    std::fs::create_dir_all(&records).unwrap();
    let record = serde_json::json!({ "schema": 1, "files": {}, "pack": {
        "project": "PROJECT", "slug": null, "name": "Cobble", "version": "VERSION",
        "number": "1.2", "files": {},
    } });
    std::fs::write(records.join("lab.json"), record.to_string()).unwrap();
    world.add("lab", "fabric", "");
    (world, modrinth)
}

const OLD_PACK: &str = "/data/Cobble.mrpack";

fn is_settled(world: &World) -> bool {
    let record = world.paths.state.join("content").join("lab.json");
    let record: serde_json::Value =
        serde_json::from_slice(&std::fs::read(record).unwrap()).unwrap();
    !record["pack"]["players"].is_null()
}

/// How often the file of the pack was asked for.
fn fetched(world: &World, modrinth: &wiremock::MockServer) -> usize {
    let requests = world.block(modrinth.received_requests()).unwrap();
    let of_file = requests.iter().filter(|one| one.url.path() == OLD_PACK);
    of_file.count()
}

/// A launcher that has the lists of this friend's manager, and the numbers of them.
async fn launcher_of(friend: &Arc<Friend>) -> launcher::World {
    let world = launcher::world().await;
    world.fake.told(|told| told.manager = Some(friend.clone()));
    let (managers, mut servers) = (world.managers.clone(), friend.servers());
    tokio::spawn(async move {
        loop {
            let list = {
                let told = servers.borrow_and_update();
                let of_it = told.as_ref().and_then(|told| card(told, "lab"));
                of_it.map(|card| card.list)
            };
            if let Some(list) = list {
                managers.change("lab", |server| server.card.as_mut().unwrap().list = list);
            }
            if servers.changed().await.is_err() {
                return;
            }
        }
    });
    world
}

#[test]
fn play_waits_for_the_file_of_an_old_pack_and_goes_on_by_itself() {
    let (world, _modrinth) = with_an_old_pack(|file| file.set_delay(Duration::from_secs(6)));
    let invite = world.invite();
    let friend = Arc::new(world.join(2, &invite));
    world.told(&friend, |told| {
        card(told, "lab").is_some_and(|it| it.list > 0)
    });

    world.block(async {
        let launcher = launcher_of(&friend).await;
        launcher.rest().await;
        launcher.press("lab");
        tokio::time::sleep(Duration::from_millis(1500)).await;

        assert!(!is_settled(&world), "the test is too slow for this");
        let started = || launcher.fake.calls().iter().any(|it| it.starts_with("go "));
        assert!(!started(), "it starts without the pack");
        assert_eq!(launcher.text("lab"), "바뀐 파일이 있는지 확인하는 중");

        launcher.called("go oli_friend").await;
        assert!(is_settled(&world));
        // The list is kept beside the start, which does not wait for it.
        let kept = || {
            launcher
                .fake
                .told(|told| told.keeps.last().map(|kept| kept.1))
        };
        let taken = async {
            loop {
                match kept() {
                    Some(list) => return list,
                    None => tokio::time::sleep(Duration::from_millis(10)).await,
                }
            }
        };
        let taken = timeout(LONG, taken).await.expect("no list is kept");
        let told = friend.servers();
        let now = card(told.borrow().as_ref().unwrap(), "lab").unwrap().list;
        assert_eq!(taken, now, "it is the list with the pack");
    });
}

/// Nobody waits for what does not come: the pack is left out then, as ever.
#[test]
fn play_goes_on_where_the_file_of_an_old_pack_cannot_be_had() {
    let (world, _modrinth) = with_an_old_pack(|_| wiremock::ResponseTemplate::new(404));
    let invite = world.invite();
    let friend = Arc::new(world.join(2, &invite));
    world.told(&friend, |told| {
        card(told, "lab").is_some_and(|it| it.list > 0)
    });

    world.block(async {
        let launcher = launcher_of(&friend).await;
        launcher.rest().await;
        launcher.press("lab");
        launcher.called("go oli_friend").await;
    });
    let pack = world.block(friend.pack("lab")).unwrap();
    assert_eq!((pack.left_out, pack.left_out_needed), (1, false));
}

/// Before a friend asks, but not while a server starts.
#[test]
fn the_file_of_an_old_pack_is_had_before_a_friend_asks() {
    let (world, modrinth) = with_an_old_pack(|file| file);
    let since = SystemTime::now();
    let is = |state| RunSnapshot {
        state,
        ..RunSnapshot::STOPPED
    };
    let states = watch::Sender::new(is(RunState::Starting { since }));
    world.backend.stand_in("lab", states.subscribe());
    std::thread::sleep(Duration::from_secs(1));
    assert_eq!(fetched(&world, &modrinth), 0, "no friend can come yet");

    let invite = world.invite();
    let friend = world.join(2, &invite);
    world.told(&friend, |told| {
        card(told, "lab").is_some_and(|it| it.list > 0)
    });
    std::thread::sleep(Duration::from_secs(3));
    assert_eq!(fetched(&world, &modrinth), 0, "a server starts");

    states.send_replace(is(RunState::Stopped));
    until("the file is had", || is_settled(&world));
    assert_eq!(fetched(&world, &modrinth), 1);
}

/// From the press on, while the server only waits for its turn or its Java is got.
#[test]
fn no_file_of_an_old_pack_is_had_ahead_while_a_start_is_prepared() {
    let (world, modrinth) = with_an_old_pack(|file| file);
    world.add("b", "vanilla", "");
    let turn = world.block(world.backend.turn_of("b").lock_owned());
    let start = world.backend.start("b", false);
    let invite = world.invite();
    let friend = world.join(2, &invite);
    world.told(&friend, |told| {
        card(told, "lab").is_some_and(|it| it.list > 0)
    });
    std::thread::sleep(Duration::from_secs(3));
    assert_eq!(fetched(&world, &modrinth), 0, "a server is being started");

    // It is given up before anything is got for it.
    world.backend.take_starts(false);
    drop(turn);
    assert!(world.block(start).is_err());
    until("the file is had", || is_settled(&world));
}

/// Nor while it is looked who has its ports, which comes before the start.
#[test]
fn no_file_of_an_old_pack_is_had_ahead_while_the_ports_are_looked_at() {
    let (world, modrinth) = with_an_old_pack(|file| file);
    world.add("b", "vanilla", "");
    let look = world.backend.ports_held("b");
    assert!(world.backend.starting().contains("b"));
    let invite = world.invite();
    let friend = world.join(2, &invite);
    world.told(&friend, |told| {
        card(told, "lab").is_some_and(|it| it.list > 0)
    });
    std::thread::sleep(Duration::from_secs(3));
    assert_eq!(fetched(&world, &modrinth), 0, "a server is about to start");
    world.block(look);
    until("the file is had", || is_settled(&world));
}

/// The launcher that is out, 1.0.0, asks so often and rests so long in between.
const ASKINGS: u32 = 10;
const RESTS: Duration = Duration::from_secs(2);

/// It is settled whether the file comes while that launcher still asks, with one whole
/// request left for the list.
#[test]
fn the_released_launcher_still_asks_when_the_file_is_settled() {
    let within = mcsm_link::ListWithin::default();
    let last = within.made * ASKINGS + RESTS * (ASKINGS - 1);
    assert!(super::PACK_SETTLED + RESTS + within.made < last, "{last:?}");
    // It gives up on one request after half a minute.
    assert!(within.sent < Duration::from_secs(30));
}

/// How long a launcher waits for an answer: half a minute, where one request is held for
/// 25 seconds.
fn launcher_waits() -> Duration {
    super::HOLD * 30 / 25
}

/// Two friends ask in turn for the list of a server whose old pack has a file that never
/// comes, and a third after them. Says what came later than it has to, if anything.
fn asks_until_the_file_is_given_up() -> Vec<String> {
    let (world, modrinth) = with_an_old_pack(|file| file.set_delay(100 * LONG));
    // Then nobody asks for the file ahead: it is asked for with the first friend.
    let since = SystemTime::now();
    let starts = watch::Sender::new(RunSnapshot {
        state: RunState::Starting { since },
        ..RunSnapshot::STOPPED
    });
    world.backend.stand_in("lab", starts.subscribe());
    let invite = world.invite();
    let friends = [world.join(2, &invite), world.join(3, &invite)];
    let contents = world.backend.contents_here();
    let is_awaited = || {
        let archive = world.block(contents.archive_of("lab")).unwrap();
        archive.is_some_and(|archive| archive.awaited)
    };
    let ask = |friend: &Friend| {
        let asked = Instant::now();
        let answer = world.block(async { timeout(LONG, friend.pack("lab")).await });
        let answer = answer.expect("it is neither given nor refused");
        (answer, asked.elapsed())
    };

    let mut late = Vec::new();
    let began = Instant::now();
    // Of each friend by itself.
    let mut refused = [Vec::new(), Vec::new()];
    let (mut asked, mut within) = (0, 0);
    let pack = loop {
        let was_asked_for = fetched(&world, &modrinth) == 1;
        let one = asked % 2;
        asked += 1;
        match ask(&friends[one]) {
            (Err(NetError::NotThere), took) => refused[one].push(took),
            (pack, _) => break pack.unwrap(),
        }
        // All of that request lies in the wait for the file, and it was held for its
        // whole time: on a slow PC there are fewer of them, never more.
        if was_asked_for && is_awaited() {
            within += 1;
            assert!(within * super::HOLD <= super::PACK_COMES, "{within}");
        }
        assert!(began.elapsed() < 3 * LONG, "it does not come");
    };
    let waited = began.elapsed();

    assert!(waited >= super::PACK_COMES, "it is waited for");
    assert_eq!((pack.left_out, is_settled(&world)), (1, false));
    // Of any three that one friend gets, the best.
    for refused in &refused {
        let slow = |three: &[Duration]| three.iter().all(|took| *took >= launcher_waits());
        if refused.len() < 3 || refused.windows(3).any(slow) {
            late.push(format!("a launcher gave up: {refused:?}"));
        }
    }
    if waited >= super::PACK_COMES + Duration::from_secs(4) {
        late.push(format!("the list came after {waited:?}"));
    }

    // And whoever comes after that does not wait at all, also a while after it: it would
    // be asked for again.
    world.backend.hold_lists(LONG);
    let later = world.join(4, &invite);
    let given = Instant::now();
    let mut slowest = Duration::ZERO;
    while given.elapsed() < super::HOLD {
        let (pack, took) = ask(&later);
        assert!(pack.is_ok());
        assert_eq!(fetched(&world, &modrinth), 1);
        slowest = slowest.max(took);
        std::thread::sleep(Duration::from_millis(50));
    }
    if slowest >= super::HOLD {
        late.push(format!("the friend after them waited {slowest:?}"));
    }
    late
}

/// They wait from when the file was first asked for, whoever asks since then, and each
/// is refused meanwhile before a launcher gives up.
#[test]
fn a_friend_does_not_wait_longer_than_that_for_the_file_of_an_old_pack() {
    // The best of three: a busy PC may be late in one.
    let mut all = Vec::new();
    for _ in 0..3 {
        let late = asks_until_the_file_is_given_up();
        if late.is_empty() {
            return;
        }
        all.push(late);
    }
    panic!("{all:#?}");
}

/// Also where the list itself takes long, and another is made at the same time: they are
/// refused while it is still being made. How long that may take in earnest is what
/// `the_released_launcher_still_asks_when_the_file_is_settled` is about.
#[test]
fn a_list_that_takes_long_to_make_is_refused_in_time() {
    use wiremock::{Mock, Request, ResponseTemplate, matchers::path};
    let (world, modrinth) = with_an_old_pack(|file| file);
    let invite = world.invite();
    // From then on they are refused for nothing but the time.
    until("the pack is settled", || is_settled(&world));
    // What the list needs comes when the test lets it, also if it fails.
    let (let_it, may) = mpsc::channel::<()>();
    let may = Mutex::new(may);
    let asked = Arc::new(AtomicUsize::new(0));
    let asks = asked.clone();
    let slow = Mock::given(path("/v2/version_files"))
        .respond_with(move |_: &Request| {
            asks.fetch_add(1, Ordering::SeqCst);
            let _ = may.lock().unwrap().recv();
            ResponseTemplate::new(200).set_body_json(serde_json::json!({}))
        })
        .mount(&modrinth);
    world.block(slow);
    let mods = world.temp.path().join("lab").join("mods");
    std::fs::create_dir_all(&mods).unwrap();
    std::fs::copy(jar_of(world.temp.path(), "one.jar"), mods.join("one.jar")).unwrap();
    let friends = [world.join(2, &invite), world.join(3, &invite)];
    let both = || {
        world.block(async {
            tokio::join!(
                timeout(LONG, friends[0].pack("lab")),
                timeout(LONG, friends[1].pack("lab")),
            )
        })
    };

    let began = Instant::now();
    loop {
        let is_made = asked.load(Ordering::SeqCst) > 0;
        let since = Instant::now();
        let (one, other) = both();
        for refused in [one, other] {
            let refused = refused.expect("they wait for the list");
            assert!(matches!(refused, Err(NetError::NotThere)), "{refused:?}");
        }
        assert!(since.elapsed() >= super::HOLD, "{:?}", since.elapsed());
        // A round in which it was being made from the first.
        if is_made {
            break;
        }
        assert!(began.elapsed() < LONG, "it is never made");
    }

    drop(let_it);
    let began = Instant::now();
    while !matches!(both(), (Ok(Ok(_)), Ok(Ok(_)))) {
        assert!(began.elapsed() < LONG, "it does not come");
    }
}

/// Who waits for a server that is hidden or removed is refused at once.
#[test]
fn who_waits_for_a_list_is_refused_once_the_server_is_not_shown() {
    for removed in [false, true] {
        let (world, modrinth) = with_an_old_pack(|file| file.set_delay(LONG));
        // So that it is not refused by its time.
        world.backend.hold_lists(LONG);
        let invite = world.invite();
        let friend = world.join(2, &invite);
        until("the file is asked for", || fetched(&world, &modrinth) == 1);
        world.block(async {
            let asked = async {
                let refused = friend.pack("lab").await;
                assert!(matches!(refused, Err(NetError::NotThere)), "{refused:?}");
                Instant::now()
            };
            let hides = async {
                tokio::time::sleep(Duration::from_millis(500)).await;
                let done = match removed {
                    true => world.backend.forget("lab"),
                    false => world.backend.show_to_friends("lab", false),
                };
                done.await.unwrap();
                Instant::now()
            };
            let (refused, hidden) = tokio::join!(asked, hides);
            let after = refused.saturating_duration_since(hidden);
            assert!(after < Duration::from_secs(4), "{removed} {after:?}");
        });
    }
}

/// The same where the list itself takes long.
#[test]
fn who_waits_for_a_list_that_takes_long_is_refused_once_the_server_is_not_shown() {
    use wiremock::{Mock, ResponseTemplate, matchers::path};
    let (world, modrinth) = with_an_old_pack(|file| file);
    let invite = world.invite();
    until("the pack is settled", || is_settled(&world));
    let slow = ResponseTemplate::new(200).set_body_json(serde_json::json!({}));
    let slow = Mock::given(path("/v2/version_files"))
        .respond_with(slow.set_delay(LONG))
        .mount(&modrinth);
    world.block(slow);
    let mods = world.temp.path().join("lab").join("mods");
    std::fs::create_dir_all(&mods).unwrap();
    std::fs::copy(jar_of(world.temp.path(), "one.jar"), mods.join("one.jar")).unwrap();
    // So that it is not refused by its time.
    world.backend.hold_lists(LONG);
    let friend = world.join(2, &invite);
    world.block(async {
        let asked = async {
            let refused = friend.pack("lab").await;
            assert!(matches!(refused, Err(NetError::NotThere)), "{refused:?}");
            Instant::now()
        };
        let hides = async {
            tokio::time::sleep(Duration::from_millis(500)).await;
            let hidden = world.backend.show_to_friends("lab", false);
            hidden.await.unwrap();
            Instant::now()
        };
        let (refused, hidden) = tokio::join!(asked, hides);
        let after = refused.saturating_duration_since(hidden);
        assert!(after < Duration::from_secs(4), "{after:?}");
    });
}

/// A manager with these servers, each of a pack of its own of an earlier version of the
/// app, whose files come so late.
fn with_old_packs(ids: &[&str], late: Duration) -> (World, wiremock::MockServer) {
    use sha2::Digest as _;
    use wiremock::{Mock, ResponseTemplate, matchers::path};
    let (world, modrinth) = with_an_old_pack(|file| file);
    world.block(modrinth.reset());
    let hex = |of: &str| -> String {
        let digest = sha2::Sha512::digest(of);
        digest.iter().map(|byte| format!("{byte:02x}")).collect()
    };
    let version = |id: &&str| {
        serde_json::json!({
            "id": id, "project_id": "PROJECT", "version_number": "1.2",
            "version_type": "release", "date_published": "2026-12-01T12:00:00Z",
            "game_versions": [], "loaders": [], "dependencies": [],
            "files": [{
                "filename": "Cobble.mrpack", "primary": true,
                "url": format!("{}/data/{id}.mrpack", modrinth.uri()),
                "hashes": { "sha512": hex(id) }, "size": id.len(),
            }],
        })
    };
    let versions: Vec<_> = ids.iter().map(version).collect();
    let versions = ResponseTemplate::new(200).set_body_json(versions);
    world.block(async {
        let of_versions = Mock::given(path("/v2/versions")).respond_with(versions);
        of_versions.mount(&modrinth).await;
        for id in ids {
            let file = ResponseTemplate::new(200).set_body_bytes(id.as_bytes());
            let of_file = Mock::given(path(format!("/data/{id}.mrpack")));
            let of_file = of_file.respond_with(file.set_delay(late));
            of_file.mount(&modrinth).await;
        }
    });
    Friends::open(&world.paths).show("lab", false).unwrap();
    for id in ids {
        let record = serde_json::json!({ "schema": 1, "files": {}, "pack": {
            "project": "PROJECT", "slug": null, "name": "Cobble", "version": id,
            "number": "1.2", "files": {},
        } });
        let records = world.paths.state.join("content");
        std::fs::write(records.join(format!("{id}.json")), record.to_string()).unwrap();
        world.add(id, "fabric", "");
    }
    (world, modrinth)
}

/// The servers whose files were asked for, in that order.
fn files_asked(world: &World, modrinth: &wiremock::MockServer) -> Vec<String> {
    let requests = world.block(modrinth.received_requests()).unwrap();
    let names = requests.iter().filter_map(|one| {
        let name = one.url.path().strip_prefix("/data/")?;
        Some(name.strip_suffix(".mrpack")?.to_string())
    });
    names.collect()
}

#[test]
fn files_are_had_ahead_one_at_a_time_and_what_a_friend_waits_for_goes_first() {
    let (world, modrinth) = with_old_packs(&["one", "three", "two"], Duration::from_secs(4));
    let invite = world.invite();
    until("the first is asked for", || {
        !files_asked(&world, &modrinth).is_empty()
    });
    std::thread::sleep(Duration::from_secs(1));
    let ahead = files_asked(&world, &modrinth);
    assert_eq!(ahead.len(), 1, "one at a time: {ahead:?}");

    let wanted = ["one", "three", "two"]
        .into_iter()
        .find(|id| ahead[0] != *id);
    let wanted = wanted.unwrap();
    let friend = world.join(2, &invite);
    world.block(friend.pack(wanted)).unwrap_err();
    until("the one that is waited for is asked for", || {
        files_asked(&world, &modrinth).len() > 1
    });
    assert_eq!(files_asked(&world, &modrinth), [&ahead[0], wanted]);
    // It is had though no request waits for it all of that time, and only then is the
    // one that was given up for it begun anew.
    std::thread::sleep(Duration::from_secs(1));
    assert_eq!(files_asked(&world, &modrinth).len(), 2);
    until("the friend has the list", || {
        world.block(friend.pack(wanted)).is_ok()
    });
    until("the other two come too", || {
        files_asked(&world, &modrinth).len() == 4
    });
}

/// A file that a friend has asked for is given up once no server that is shown wants
/// it, and makes room for the next.
#[test]
fn a_file_that_no_server_wants_any_more_is_given_up() {
    for removed in [false, true] {
        let (world, modrinth) = with_old_packs(&["one", "two"], LONG);
        // However long the friend takes to come, nothing is had by then, and the other
        // is wanted only once the friend waits for the first.
        let show = |id: &str, shown| {
            let shown = world.backend.show_to_friends(id, shown);
            world.block(shown).unwrap();
        };
        for id in ["one", "two"] {
            show(id, false);
        }
        let invite = world.invite();
        let friend = world.join(2, &invite);
        let since = Instant::now();
        show("one", true);
        world.block(friend.pack("one")).unwrap_err();
        // On a busy PC the request can end before the file is asked for.
        until("the file is asked for", || {
            !files_asked(&world, &modrinth).is_empty()
        });
        show("two", true);
        world.block(friend.pack("one")).unwrap_err();
        assert_eq!(
            files_asked(&world, &modrinth),
            ["one"],
            "one task for it, also between the requests"
        );

        match removed {
            true => world.block(world.backend.forget("one")).unwrap(),
            false => show("one", false),
        }
        until("the other is had ahead", || {
            files_asked(&world, &modrinth).len() > 1
        });
        // Its time was not over by itself.
        assert!(since.elapsed() < super::PACK_COMES, "{removed}");
        assert_eq!(files_asked(&world, &modrinth), ["one", "two"]);
    }
}

/// Also while nothing can be told of another server.
#[test]
fn a_file_is_given_up_though_another_server_does_not_answer() {
    use wiremock::{Mock, ResponseTemplate, matchers::path};
    let (world, modrinth) = with_old_packs(&["one"], LONG);
    let slow = ResponseTemplate::new(200).set_body_json(serde_json::json!({}));
    let slow = Mock::given(path("/v2/version_files")).respond_with(slow.set_delay(LONG));
    world.block(slow.mount(&modrinth));
    let mods = world.add("other", "fabric", "").join("mods");
    std::fs::create_dir_all(&mods).unwrap();
    std::fs::copy(jar_of(world.temp.path(), "one.jar"), mods.join("one.jar")).unwrap();
    let friend = world.join(2, &world.invite());
    world.block(friend.pack("one")).unwrap_err();
    until("the other one waits for its answer", || {
        let requests = world.block(modrinth.received_requests()).unwrap();
        let mut paths = requests.iter().map(|one| one.url.path());
        paths.any(|path| path == "/v2/version_files")
    });
    until("the file is asked for", || {
        files_asked(&world, &modrinth).len() == 1
    });

    world
        .block(world.backend.show_to_friends("one", false))
        .unwrap();
    std::thread::sleep(Duration::from_secs(1));
    world
        .block(world.backend.show_to_friends("one", true))
        .unwrap();
    world.block(friend.pack("one")).unwrap_err();
    until("it is asked for anew, and did not go on", || {
        files_asked(&world, &modrinth).len() == 2
    });
}

#[test]
fn a_file_that_is_had_ahead_ends_with_the_link() {
    let (world, modrinth) = with_old_packs(&["one", "two"], Duration::from_secs(2));
    world.invite();
    until("the first is asked for", || {
        files_asked(&world, &modrinth).len() == 1
    });
    world.block(world.backend.close_link());
    std::thread::sleep(Duration::from_secs(4));
    assert_eq!(files_asked(&world, &modrinth).len(), 1, "no other is begun");
    let contents = world.backend.contents_here();
    let first = files_asked(&world, &modrinth).remove(0);
    let archive = world.block(contents.archive_of(&first)).unwrap();
    assert!(archive.unwrap().awaited, "it was not had to its end");
}
