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
