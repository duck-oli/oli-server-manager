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
    _carried: Carried,
    game: TcpStream,
    _server: JoinSet<()>,
}

impl Play {
    async fn begin() -> Play {
        let (port, server) = common::echo().await;
        let door = TestDoor::with(vec![tcp(port)]);
        let relay = Relay::open().await;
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
            _carried: carried,
            game,
            _server: server,
        }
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
        _carried: carried,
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
