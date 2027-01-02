//! A friend's way to the manager that changes, is slow or falls silent, with a relay
//! on this PC.

use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
};

use super::*;
use crate::{
    Carried, Friend, Linked,
    common::{self, Direct, LONG, Relay, TestDoor, tcp, until},
};

/// A server that sends back what it hears, a friend behind the relay and their game.
struct Play {
    relay: Relay,
    door: Arc<TestDoor>,
    host: Host,
    friend: Friend,
    carried: Carried,
    game: TcpStream,
    _server: JoinSet<()>,
}

impl Play {
    async fn begin() -> Play {
        Play::begin_at(0, 0).await
    }

    /// The manager's wire carries so many bytes in a second, and takes so many ms.
    async fn begin_at(rate: u64, late: u64) -> Play {
        let (port, server) = common::echo().await;
        let door = TestDoor::with(vec![tcp(port)]);
        let relay = Relay::open().await;
        relay.hosts_wire.late.store(late, Ordering::SeqCst);
        relay.hosts_wire.rate.store(rate, Ordering::SeqCst);
        let host = relay.host(&door).await;
        let friend = relay.join(2, &door).await;
        let carried = friend.carry("one").await.unwrap();
        let game = TcpStream::connect(("127.0.0.1", carried.port()));
        let game = game.await.unwrap();
        game.set_nodelay(true).unwrap();
        Play {
            relay,
            door,
            host,
            friend,
            carried,
            game,
            _server: server,
        }
    }

    /// A large one, that the friends may take.
    fn has_a_file(&self) -> tempfile::TempDir {
        let folder = tempfile::tempdir().unwrap();
        std::fs::write(folder.path().join("mod"), vec![1; 50 << 20]).unwrap();
        self.door.list([5; 64], folder.path().join("mod"));
        folder
    }

    /// Says something that is another each time, and waits for it to come back.
    async fn says(&mut self, number: u32) -> Duration {
        let began = Instant::now();
        let heard = timeout(LONG, async {
            self.game.write_all(&number.to_be_bytes()).await.unwrap();
            self.game.read_u32().await.unwrap()
        });
        assert_eq!(heard.await.expect("nothing comes back"), number);
        began.elapsed()
    }

    /// Lays the direct way, and plays until it is the one.
    async fn goes_direct(&mut self) -> Direct {
        let direct = Direct::lay(self.host.port()).await;
        self.host.endpoint.add_external_addr(direct.at).await;
        self.plays_until(&mut 0, Linked::Direct).await;
        direct
    }

    /// What the game says while the net is gone goes to the relay's way, as iroh has given
    /// the direct one up. Then that alone is there again, and the relay stays gone.
    async fn speaks_to_a_way_that_is_gone(&mut self, direct: &Direct) {
        direct.wire.still.send_replace(true);
        self.relay.wire.still.send_replace(true);
        until(&self.friend, Linked::Away).await;
        let connection = self.friend.lines().borrow().clone().unwrap().connection;
        let relayed = || {
            let paths = connection.paths();
            paths
                .iter()
                .any(|path| path.is_selected() && path.is_relay())
        };
        common::wait("the direct way is kept", relayed).await;
        self.game.write_all(&[0, 0, 0, 1]).await.unwrap();
        sleep(Duration::from_secs(1)).await;
        direct.wire.still.send_replace(false);
        let other = "[::1]:9".parse().unwrap();
        self.friend.looks_for_a_direct_way(other).await;
        until(&self.friend, Linked::Direct).await;
    }

    /// The game goes on until the friend is reached this way.
    async fn plays_until(&mut self, number: &mut u32, wanted: Linked) {
        let end = Instant::now() + 2 * LONG;
        while *self.friend.state().borrow() != wanted {
            assert!(Instant::now() < end, "{wanted:?} did not come");
            *number += 1;
            self.says(*number).await;
            sleep(Duration::from_millis(20)).await;
        }
    }
}

/// The end of the app does not wait for a manager that is not there.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn who_was_never_reached_is_not_taken_leave_of() {
    let relay = Relay::open().await;
    let door = TestDoor::with(Vec::new());
    let mut took = Duration::MAX;
    // The best of a few: a full PC holds up one now and then.
    for seed in 1..=3 {
        let friend = relay.dial(seed, &door);
        sleep(Duration::from_secs(1)).await;
        let began = Instant::now();
        friend.close().await;
        took = took.min(began.elapsed());
    }
    assert!(took < Duration::from_millis(500), "{took:?}");
}

/// Also where it has only just begun to look for its relay.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_manager_that_has_closed_has_let_go_of_its_port() {
    for at_once in [false, true] {
        let relay = Relay::open().await;
        relay.hosts_wire.still.send_replace(at_once);
        let host = relay.host(&TestDoor::with(Vec::new())).await;
        if !at_once {
            sleep(Duration::from_secs(1)).await;
        }
        let port = host.port();
        assert_ne!(port, 0);
        assert_eq!(host.close().await, Released::Free, "{at_once}");
        let again = std::net::UdpSocket::bind(("0.0.0.0", port));
        assert!(again.is_ok(), "{at_once}: {again:?}");
    }
}

/// The way was fast until now, and what is said last takes long: the one who closes is
/// there until it is heard.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_leave_is_waited_for_though_the_way_became_slow_just_then() {
    const LATE: u64 = 500;
    let mut play = Play::begin().await;
    for number in 0..20 {
        play.says(number).await;
    }
    play.relay.hosts_wire.late.store(LATE, Ordering::SeqCst);
    let began = Instant::now();
    play.host.close().await;
    let took = began.elapsed();
    assert!(took >= Duration::from_millis(LATE), "{took:?}");
    until(&play.friend, Linked::Away).await;
    let heard = began.elapsed();
    assert!(heard < Duration::from_secs(5), "{took:?}, {heard:?}");

    let mut play = Play::begin().await;
    for number in 0..20 {
        play.says(number).await;
    }
    play.relay.wire.late.store(LATE, Ordering::SeqCst);
    let began = Instant::now();
    play.friend.close().await;
    let took = began.elapsed();
    assert!(took >= Duration::from_millis(LATE), "{took:?}");
    let mut friends = play.host.friends();
    let gone = timeout(LONG, friends.wait_for(|friends| *friends == 0)).await;
    gone.unwrap().unwrap();
    let heard = began.elapsed();
    assert!(heard < Duration::from_secs(5), "{took:?}, {heard:?}");
}

/// Where all answer nobody waits a time out, and one who never does is given up.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_leave_ends_as_it_is_answered_and_else_within_two_seconds() {
    let (mut host, mut friend) = (Duration::MAX, Duration::MAX);
    // The best of a few: a full PC holds up one now and then.
    for _ in 0..3 {
        let play = Play::begin().await;
        let began = Instant::now();
        play.host.close().await;
        host = host.min(began.elapsed());
        let play = Play::begin().await;
        let began = Instant::now();
        play.friend.close().await;
        friend = friend.min(began.elapsed());
    }
    let soon = Duration::from_millis(1000);
    assert!(host < soon && friend < soon, "{host:?}, {friend:?}");

    let play = Play::begin().await;
    play.relay.wire.still.send_replace(true);
    let began = Instant::now();
    play.friend.close().await;
    let took = began.elapsed();
    assert!(took >= Duration::from_millis(1500), "{took:?}");
    assert!(took < Duration::from_secs(5), "{took:?}");
}

/// One who is in hears of it, also over a way that takes long, and nobody waits longer
/// for the answer than it can take.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn who_is_in_hears_over_a_slow_relay_that_the_other_left() {
    let mut play = Play::begin().await;
    play.relay.wire.rate.store(20_000, Ordering::SeqCst);
    for number in 0..5 {
        play.says(number).await;
    }
    let began = Instant::now();
    play.host.close().await;
    let took = began.elapsed();
    until(&play.friend, Linked::Away).await;
    // Silence would be noticed after 10 seconds only.
    let heard = began.elapsed();
    assert!(heard < Duration::from_secs(5), "{took:?}, {heard:?}");

    let play = Play::begin().await;
    play.relay.wire.rate.store(20_000, Ordering::SeqCst);
    let began = Instant::now();
    play.friend.close().await;
    let took = began.elapsed();
    let mut friends = play.host.friends();
    let gone = timeout(LONG, friends.wait_for(|friends| *friends == 0)).await;
    gone.unwrap().unwrap();
    let heard = began.elapsed();
    assert!(heard < Duration::from_secs(5), "{took:?}, {heard:?}");
}

/// One connection of the game, which no change of the way breaks or mixes up.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_game_goes_on_from_the_relay_to_the_direct_way_and_back() {
    let mut play = Play::begin().await;
    let mut number = 0;
    for _ in 0..50 {
        number += 1;
        play.says(number).await;
    }
    assert_eq!(*play.friend.state().borrow(), Linked::Relayed);

    let direct = Direct::lay(play.host.port()).await;
    play.host.endpoint.add_external_addr(direct.at).await;
    play.plays_until(&mut number, Linked::Direct).await;
    // The game itself goes there, and not only what iroh looks with.
    let before = direct.went.load(Ordering::SeqCst);
    for _ in 0..200 {
        number += 1;
        play.says(number).await;
    }
    let went = direct.went.load(Ordering::SeqCst) - before;
    assert!(went >= 400, "{went}");

    direct.wire.still.send_replace(true);
    play.plays_until(&mut number, Linked::Relayed).await;
    for _ in 0..50 {
        number += 1;
        play.says(number).await;
    }
    // And it is found again once it is there again.
    assert_eq!(play.door.connections(), 1);
}

/// The relay carries less than a file is sent with while somebody plays.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_file_does_not_fill_a_slow_relay_while_somebody_plays() {
    let mut play = Play::begin().await;
    let folder = tempfile::tempdir().unwrap();
    std::fs::write(folder.path().join("mod"), vec![1; 8 << 20]).unwrap();
    play.door.list([5; 64], folder.path().join("mod"));
    play.says(0).await;
    play.relay.wire.rate.store(200_000, Ordering::SeqCst);
    let mut file = play.friend.bytes([5; 64], 0).await.unwrap();
    let read = Arc::new(AtomicUsize::new(0));
    let count = read.clone();
    let mut tasks = JoinSet::new();
    tasks.spawn(async move {
        let mut piece = vec![0; 64 << 10];
        while let Ok(read @ 1..) = file.read(&mut piece).await {
            count.fetch_add(read, Ordering::SeqCst);
        }
    });
    // It takes a moment until it is known what the way carries.
    sleep(Duration::from_secs(5)).await;
    let (before, began) = (read.load(Ordering::SeqCst), Instant::now());
    let mut took = Vec::new();
    while began.elapsed() < Duration::from_secs(10) {
        took.push(play.says(took.len() as u32).await.as_millis());
        sleep(Duration::from_millis(50)).await;
    }
    let came = read.load(Ordering::SeqCst) - before;
    let rate = came as f64 / began.elapsed().as_secs_f64();
    took.sort_unstable();
    let most = took[took.len() * 9 / 10];
    println!("nine of ten within {most} ms, the file {rate:.0} bytes in a second");
    assert!(most < 400, "{most} ms");
    assert!(rate > 40_000.0, "{rate}");
}

/// Longer than iroh takes for a sign of life, and shorter than the relay may be gone.
const SILENCE: Duration = Duration::from_secs(14);

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_game_outlives_a_silence() {
    let mut play = Play::begin().await;
    play.says(1).await;
    let began = Instant::now();
    play.relay.wire.still.send_replace(true);
    until(&play.friend, Linked::Away).await;
    // It is told as soon as before.
    let told = began.elapsed().as_secs();
    assert!((8..13).contains(&told), "{told}");
    sleep((began + SILENCE).saturating_duration_since(Instant::now())).await;
    play.relay.wire.still.send_replace(false);
    play.says(2).await;
    until(&play.friend, Linked::Relayed).await;
    // It is the same connection.
    assert_eq!(play.door.connections(), 1);
}

/// Nothing is lost with a connection that no game goes over: it is made anew at once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_silence_without_a_game_ends_the_connection() {
    let Play {
        relay,
        door,
        host,
        friend,
        game,
        carried,
        ..
    } = Play::begin().await;
    drop((game, carried));
    let friends = host.friends();
    common::wait("nobody is in", || *friends.borrow() == 1).await;
    sleep(Duration::from_secs(1)).await;
    let began = Instant::now();
    relay.wire.still.send_replace(true);
    until(&friend, Linked::Away).await;
    common::wait("the friend stays", || *friends.borrow() == 0).await;
    let gone = began.elapsed().as_secs();
    assert!((8..14).contains(&gone), "{gone}");
    relay.wire.still.send_replace(false);
    until(&friend, Linked::Relayed).await;
    assert_eq!(door.connections(), 2);
}

/// What the friend sends over the same connection does not go before the game.
#[tokio::test]
async fn the_game_goes_first_from_the_friend_too() {
    let (port, _server) = common::echo().await;
    let door = TestDoor::with(vec![tcp(port)]);
    let host = common::open(&door).await;
    let friend = common::join(2, &door, &host).await;
    assert_eq!(friend.priority_of_a_game("one").await, GAME_FIRST);
}

/// However a test goes, it comes to an end.
async fn whole(test: impl Future<Output = ()>) {
    let ended = timeout(Duration::from_secs(150), test).await;
    ended.expect("the test does not come to its end");
}

/// What a game said while the net was gone can hang on a way that iroh has left: it stands
/// still, and gives up by itself. Then a new one goes over the same connection.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_new_join_works_where_a_game_has_stood_still() {
    whole(async {
        let mut play = Play::begin().await;
        let direct = play.goes_direct().await;
        play.speaks_to_a_way_that_is_gone(&direct).await;
        let quiet = timeout(Duration::from_secs(3), play.game.read_u32()).await;
        assert!(quiet.is_err(), "it does not stand still: {quiet:?}");
        let game = TcpStream::connect(("127.0.0.1", play.carried.port()));
        play.game = game.await.unwrap();
        let took = play.says(2).await;
        assert!(took < Duration::from_secs(2), "{took:?}");
        assert!(*play.relay.wire.still.borrow());
        assert_eq!(play.door.connections(), 1);
    })
    .await;
}

/// What a game feels beside files over a relay.
struct Beside {
    /// Half of the answers in this time came within that, in ms.
    median: u128,
    /// How much of the files came in a second.
    rate: f64,
    /// How long after the files the answers took as long as before.
    back: Duration,
}

/// Four at a time, as a launcher does, and how much has come of them.
async fn takes_files(friend: &Friend) -> (Arc<AtomicUsize>, JoinSet<()>) {
    let read = Arc::new(AtomicUsize::new(0));
    let mut files = JoinSet::new();
    for _ in 0..4 {
        let mut file = friend.bytes([5; 64], 0).await.unwrap();
        let count = read.clone();
        files.spawn(async move {
            let mut piece = vec![0; 64 << 10];
            while let Ok(read @ 1..) = file.read(&mut piece).await {
                count.fetch_add(read, Ordering::SeqCst);
            }
        });
    }
    (read, files)
}

/// How many bytes come in a second.
async fn rate_of(read: &AtomicUsize, lasts: Duration) -> f64 {
    let (before, began) = (read.load(Ordering::SeqCst), Instant::now());
    sleep(lasts).await;
    (read.load(Ordering::SeqCst) - before) as f64 / began.elapsed().as_secs_f64()
}

/// The friend who plays and one with files, all over the one wire of the
/// manager.
async fn files_beside_a_game(rate: u64, late: u64, another: bool, lasts: Duration) -> Beside {
    let mut play = Play::begin_at(rate, late).await;
    let _folder = play.has_a_file();
    let other = match another {
        true => Some(play.relay.join(3, &play.door).await),
        false => None,
    };
    play.says(0).await;
    sleep(Duration::from_secs(1)).await;
    let alone = play.says(1).await;

    let (read, mut files) = takes_files(other.as_ref().unwrap_or(&play.friend)).await;
    sleep(Duration::from_secs(3)).await;
    let (before, began) = (read.load(Ordering::SeqCst), Instant::now());
    let (mut took, mut number) = (Vec::new(), 2);
    while began.elapsed() < lasts {
        took.push(play.says(number).await.as_millis());
        number += 1;
        sleep(Duration::from_millis(50)).await;
    }
    let came = read.load(Ordering::SeqCst) - before;
    let rate = came as f64 / began.elapsed().as_secs_f64();
    files.shutdown().await;
    let ended = Instant::now();
    while play.says(number).await > alone + Duration::from_millis(100) {
        number += 1;
        assert!(ended.elapsed() < LONG, "the game does not get well");
    }
    let back = ended.elapsed();
    took.sort_unstable();
    let median = took[took.len() / 2];
    let most = took[took.len() * 95 / 100];
    println!("{alone:?} alone, beside files {median} and {most} ms, {rate:.0} a second, {back:?}");
    Beside { median, rate, back }
}

/// As narrow as the public relay was, and it loses nothing of what waits.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn files_give_way_to_a_game_over_a_narrow_relay() {
    whole(async {
        let lasts = Duration::from_secs(25);
        let own = files_beside_a_game(40_000, 100, false, lasts);
        // And those of a friend who does not play.
        let others = files_beside_a_game(40_000, 100, true, lasts);
        let (own, others) = tokio::join!(own, others);
        for beside in [own, others] {
            assert!(beside.median < 1000, "{} ms", beside.median);
            assert!(beside.rate > 15_000.0, "{}", beside.rate);
            assert!(beside.back < Duration::from_secs(5), "{:?}", beside.back);
        }
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn files_beside_a_game_use_a_wide_relay() {
    whole(async {
        let beside = files_beside_a_game(5_000_000, 20, false, Duration::from_secs(10)).await;
        assert!(beside.rate >= 4_000_000.0, "{}", beside.rate);
        assert!(beside.median < 250, "{} ms", beside.median);
    })
    .await;
}

/// One who plays and takes files goes on beside another who does not read what they asked
/// for, or whose PC is gone without a word.
async fn files_go_on_beside_one_who(goes: bool) {
    let mut play = Play::begin_at(400_000, 50).await;
    let _folder = play.has_a_file();
    play.says(0).await;
    let (other, wire, _tasks) = play.relay.join_alone(3, &play.door).await;
    let (read, _files) = takes_files(&play.friend).await;
    sleep(Duration::from_secs(5)).await;
    let lasts = Duration::from_secs(8);
    let alone = rate_of(&read, lasts).await;
    let mut kept = Vec::new();
    let mut others = None;
    if goes {
        others = Some(takes_files(&other).await);
        sleep(Duration::from_secs(1)).await;
        wire.still.send_replace(true);
    } else {
        for _ in 0..4 {
            kept.push(other.bytes([5; 64], 0).await.unwrap());
        }
    }
    sleep(Duration::from_secs(4)).await;
    let beside = rate_of(&read, lasts).await;
    println!("goes {goes}: {alone:.0} alone, {beside:.0} beside");
    assert!(alone > 100_000.0, "{alone}");
    assert!(beside * 2.0 >= alone, "{beside} of {alone}");
    drop((kept, others));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn files_go_on_beside_one_who_does_not_read() {
    whole(async {
        files_go_on_beside_one_who(false).await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn files_go_on_beside_one_who_leaves_without_a_word() {
    whole(async {
        files_go_on_beside_one_who(true).await;
    })
    .await;
}

/// The way from the relay on is each friend's own. One who plays over a narrow one does not
/// wait for their own files, though those of another come without any wait.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn files_give_way_on_a_friends_own_narrow_way() {
    whole(async {
        let mut play = Play::begin_at(2_000_000, 20).await;
        let _folder = play.has_a_file();
        let (other, _wire, _tasks) = play.relay.join_alone(3, &play.door).await;
        play.relay.wire.rate.store(40_000, Ordering::SeqCst);
        play.says(0).await;
        let (own, _files) = takes_files(&play.friend).await;
        let (read, _others) = takes_files(&other).await;
        sleep(Duration::from_secs(4)).await;
        let (before, others, began) = (
            own.load(Ordering::SeqCst),
            read.load(Ordering::SeqCst),
            Instant::now(),
        );
        let mut took = Vec::new();
        while began.elapsed() < Duration::from_secs(12) {
            took.push(play.says(took.len() as u32).await.as_millis());
            sleep(Duration::from_millis(50)).await;
        }
        let rate = |now: &AtomicUsize, before| {
            (now.load(Ordering::SeqCst) - before) as f64 / began.elapsed().as_secs_f64()
        };
        let (own, others) = (rate(&own, before), rate(&read, others));
        took.sort_unstable();
        let median = took[took.len() / 2];
        println!("own way: {median} ms, {own:.0} and {others:.0} a second");
        assert!(median < 1000, "{median} ms");
        assert!(own > 5_000.0, "{own}");
        assert!(others > 500_000.0, "{others}");
    })
    .await;
}

/// A page in a browser, as a map of the world is, leaves the files as they were.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn only_a_game_on_the_servers_own_port_makes_room() {
    whole(async {
        let (game, _game) = common::echo().await;
        let (map, _map) = common::echo().await;
        let door = TestDoor::with(vec![tcp(game), tcp(map)]);
        let relay = Relay::open().await;
        let host = relay.host(&door).await;
        let friend = relay.join(2, &door).await;
        let line = friend.lines().borrow().clone().unwrap();
        for (port, plays) in [(map, 0), (game, 1)] {
            let ask = Ask::Game {
                id: "one".into(),
                port,
            };
            let mut stream = line.ask(&ask).await.unwrap();
            stream.send.write_all(&[5]).await.unwrap();
            stream.recv.read_exact(&mut [0; 1]).await.unwrap();
            assert_eq!(host.house.relayed.plays(), plays);
            let (told, _) = watch::channel(door.told.borrow().clone());
            // The map keeps the line free for itself, as ever.
            assert!(host.house.plays_elsewhere(&told.subscribe()) == (port == map));
        }
    })
    .await;
}

/// Files that wait for room and are not wanted any more end at once, and make place for
/// others.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn files_that_are_stopped_while_they_wait_for_room_end_at_once() {
    whole(async {
        let mut play = Play::begin().await;
        let _folder = play.has_a_file();
        play.says(0).await;
        let house = play.host.house.clone();
        let mut tasks = JoinSet::new();
        tasks.spawn(async move { house.relayed.is_filled().await });
        sleep(Duration::from_millis(200)).await;
        let (_, mut files) = takes_files(&play.friend).await;
        sleep(Duration::from_millis(500)).await;
        files.shutdown().await;
        let began = Instant::now();
        // As many as come at a time: each begins once one of the others has ended.
        takes_files(&play.friend).await;
        assert!(
            began.elapsed() < Duration::from_millis(900),
            "{:?}",
            began.elapsed()
        );
    })
    .await;
}
