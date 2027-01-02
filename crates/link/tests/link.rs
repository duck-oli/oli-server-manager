//! From one PC to the other, both of which are this one.

mod common;

use std::{
    collections::HashSet,
    io::ErrorKind,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    sync::{Arc, atomic::Ordering},
    time::{Duration, Instant},
};

use common::{wrong as wrong_secret, *};
use mcsm_link::{
    Ask, Comers, Coming, Door, File, Friend, Host, Invite, Key, Linked, ListWithin, NetError, Pack,
    Place, Player, Proto, Reachable, Secret, Source, Told, body_length,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream, UdpSocket},
    sync::{mpsc, watch},
    time::{sleep, timeout},
};

/// A server that answers every connection with what it is sent.
async fn echo() -> (u16, mpsc::UnboundedReceiver<IpAddr>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let (came, comes) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        while let Ok((mut stream, from)) = listener.accept().await {
            came.send(from.ip()).ok();
            tokio::spawn(async move {
                let (mut read, mut write) = stream.split();
                tokio::io::copy(&mut read, &mut write).await.ok();
            });
        }
    });
    (port, comes)
}

async fn echo_udp() -> (u16, mpsc::UnboundedReceiver<IpAddr>) {
    let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let port = socket.local_addr().unwrap().port();
    let (came, comes) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        let mut buffer = vec![0; 65536];
        loop {
            if let Ok((length, from)) = socket.recv_from(&mut buffer).await {
                came.send(from.ip()).ok();
                socket.send_to(&buffer[..length], from).await.ok();
            }
        }
    });
    (port, comes)
}

async fn ask(stream: &mut TcpStream, text: &[u8]) -> std::io::Result<Vec<u8>> {
    stream.write_all(text).await?;
    let mut answer = vec![0; text.len()];
    timeout(LONG, stream.read_exact(&mut answer))
        .await
        .unwrap()?;
    Ok(answer)
}

async fn local(port: u16) -> TcpStream {
    TcpStream::connect(("127.0.0.1", port)).await.unwrap()
}

/// What a connection that nobody serves comes to.
async fn end_of(stream: &mut TcpStream) -> ErrorKind {
    let read = timeout(LONG, stream.read(&mut [0; 1])).await.unwrap();
    read.expect_err("it goes on").kind()
}

/// Bytes that are not alike from one place to the next.
fn noise(length: usize) -> Vec<u8> {
    (0..length).map(|at| (at * 7 + at / 251) as u8).collect()
}

#[tokio::test]
async fn a_wrong_secret_hears_nothing() {
    let door = TestDoor::with(vec![]);
    let host = open(&door).await;
    let wrong = Invite {
        secret: Secret::new([8; 32]),
        ..invite(&door)
    };
    let friend = dial(2, wrong, &host);
    until(&friend, Linked::Refused).await;
    assert!(friend.servers().borrow().is_none());
    assert_eq!(*host.friends().borrow(), 0);

    // From outside a wrong secret and what is no secret at all look alike.
    let stranger = Stranger::connect(&host).await;
    let (_send, mut recv) = stranger.say(&wrong_secret(&door)).await;
    let wrong = stranger.thrown_out().await;
    assert!(recv.read(&mut [0; 1]).await.is_err());

    let stranger = Stranger::connect(&host).await;
    let (mut send, mut recv) = stranger.say(b"GET / HTTP/1.1\r\n").await;
    send.finish().unwrap();
    assert_eq!(stranger.thrown_out().await, wrong);
    assert!(recv.read(&mut [0; 1]).await.is_err());
}

#[tokio::test]
async fn one_who_says_nothing_is_put_out_after_five_seconds() {
    let door = TestDoor::new();
    let host = open(&door).await;
    let wrong = Stranger::connect(&host).await;
    let _wrong = wrong.say(&wrong_secret(&door)).await;
    let silent = Stranger::connect(&host).await;
    let began = Instant::now();
    // Not even all of the secret, and no second stream to say more on.
    let _open = silent.say(&first(&door)[..31]).await;
    let second = timeout(Duration::from_secs(1), silent.connection.open_bi());
    assert!(second.await.is_err());
    // The secret alone is not enough either.
    let half = Stranger::connect(&host).await;
    let _half = half.say(&first(&door)[..32]).await;
    let out = silent.thrown_out().await;
    assert_eq!(out, half.thrown_out().await);
    assert!(began.elapsed() > Duration::from_secs(4), "{began:?}");
    assert!(began.elapsed() < Duration::from_secs(8), "{began:?}");
    assert_eq!(out, wrong.thrown_out().await);
}

#[tokio::test]
async fn those_who_show_no_secret_take_no_place_from_one_who_does() {
    // On a PC that is busy, bringing them all in can take as long as one that says
    // nothing is let stay, which is five seconds: then the first is out for that,
    // and nothing is shown. So it is done again until the first had time left, and
    // what follows is held against that time, not against a time of its own.
    let mut tries = 0;
    let (door, host, silent, first) = loop {
        let door = TestDoor::new();
        let host = open(&door).await;
        let began = Instant::now();
        let mut silent = vec![];
        for one in 0..32 {
            silent.push(Stranger::from(2 + one / 4, &host).await);
        }
        sleep(Duration::from_millis(100)).await;
        if began.elapsed() < Duration::from_secs(3) {
            break (door, host, silent, began);
        }
        tries += 1;
        assert!(tries < 30, "the PC is too busy to tell");
    };
    assert!(silent[0].connection.close_reason().is_none());
    // One more puts the oldest out, before its time.
    Stranger::inside(&host, &door).await;
    silent[0].thrown_out().await;
    assert!(first.elapsed() < Duration::from_secs(5), "{first:?}");
    assert!(silent[31].connection.close_reason().is_none());
}

#[tokio::test]
async fn one_who_knocks_without_end_puts_out_only_their_own() {
    // The friend may say nothing for five seconds, which pass on a busy PC while the others
    // knock: it is done again until there was time left, as above.
    let mut tries = 0;
    let (door, host, friend, knocks) = loop {
        let door = TestDoor::new();
        let host = open(&door).await;
        let began = Instant::now();
        // A friend whose line is slow: they have not shown the secret yet.
        let friend = Stranger::connect(&host).await;
        let mut knocks = vec![];
        for _ in 0..40 {
            knocks.push(Stranger::from(2, &host).await);
        }
        // All but the last few of that one are out.
        knocks[35].thrown_out().await;
        if began.elapsed() < Duration::from_secs(3) {
            break (door, host, friend, knocks);
        }
        tries += 1;
        assert!(tries < 30, "the PC is too busy to tell");
    };
    assert!(knocks[36].connection.close_reason().is_none());
    assert!(friend.connection.close_reason().is_none());
    let (_, mut recv) = friend.say(&first(&door)).await;
    assert!(!recv.read_to_end(1 << 20).await.unwrap().is_empty());
    assert_eq!(*host.friends().borrow(), 1);
}

#[tokio::test]
async fn the_house_holds_sixty_four() {
    let door = TestDoor::new();
    let host = open(&door).await;
    let wrong = Stranger::connect(&host).await;
    let _wrong = wrong.say(&wrong_secret(&door)).await;
    let wrong = wrong.thrown_out().await;

    let mut inside = vec![];
    for _ in 0..64 {
        inside.push(Stranger::inside(&host, &door).await);
    }
    assert_eq!(*host.friends().borrow(), 64);
    // Full looks as a wrong secret does.
    let more = Stranger::connect(&host).await;
    let _more = more.say(&first(&door)).await;
    assert_eq!(more.thrown_out().await, wrong);

    // One who comes a second time takes their own place, not another.
    let again = inside[0].endpoint.clone();
    let at = std::net::SocketAddr::from((Ipv4Addr::LOCALHOST, host.port()));
    let id = iroh::EndpointId::from_bytes(&host_key().id()).unwrap();
    let address = iroh::EndpointAddr::new(id).with_ip_addr(at);
    let connection = again.connect(address, b"oli/1").await.unwrap();
    let (mut send, mut recv) = connection.open_bi().await.unwrap();
    send.write_all(&first(&door)).await.unwrap();
    assert!(!recv.read_to_end(1 << 20).await.unwrap().is_empty());
    inside[0].thrown_out().await;
    assert_eq!(*host.friends().borrow(), 64);

    inside[1].connection.close(0u32.into(), b"");
    let mut friends = host.friends();
    timeout(LONG, friends.wait_for(|&count| count == 63))
        .await
        .unwrap()
        .unwrap();
    Stranger::inside(&host, &door).await;
}

#[tokio::test]
async fn every_friend_comes_from_an_address_of_their_own_that_stays() {
    let (port, mut comes) = echo().await;
    let door = TestDoor::with(vec![tcp(port)]);
    let mut seen = vec![];
    for _ in 0..2 {
        // The second time around the manager has been started anew.
        let host = open(&door).await;
        for seed in [2, 3] {
            let friend = join(seed, &door, &host).await;
            let carried = friend.carry("one").await.unwrap();
            let mut game = local(carried.port()).await;
            assert_eq!(ask(&mut game, b"hello").await.unwrap(), b"hello");
            seen.push(comes.recv().await.unwrap());
        }
        host.close().await;
    }
    assert_ne!(seen[0], seen[1]);
    assert_eq!(seen[..2], seen[2..]);
    let kept: HashSet<IpAddr> = door.addresses().into_values().map(IpAddr::from).collect();
    assert_eq!(kept, HashSet::from([seen[0], seen[1]]));
}

#[tokio::test]
async fn an_address_that_was_kept_is_given_again() {
    let (port, mut comes) = echo().await;
    let door = TestDoor::with(vec![tcp(port)]);
    let kept = Ipv4Addr::new(127, 9, 8, 7);
    door.keep_address(mcsm_link::Key::new([2; 32]).id(), kept);
    let host = open(&door).await;
    let friend = join(2, &door, &host).await;
    let carried = friend.carry("one").await.unwrap();
    ask(&mut local(carried.port()).await, b"x").await.unwrap();
    assert_eq!(comes.recv().await.unwrap(), IpAddr::from(kept));
}

#[tokio::test]
async fn only_the_ports_of_the_server_can_be_reached() {
    let (port, _comes) = echo().await;
    let (other, mut others) = echo().await;
    let (voice, _voices) = echo_udp().await;
    let (hidden, mut hiddens) = echo_udp().await;
    let door = TestDoor::with(vec![tcp(port), udp(voice)]);
    let host = open(&door).await;
    let stranger = Stranger::inside(&host, &door).await;
    let game = |id: &str, port| {
        let id = id.to_string();
        Ask::Game { id, port }.frame().unwrap()
    };
    let datagrams = |port| {
        let mut bytes = Ask::Udp {
            id: "one".into(),
            port,
        }
        .frame()
        .unwrap();
        bytes.extend(port.to_be_bytes());
        bytes
    };

    let (mut send, mut recv) = stranger.say(&game("one", port)).await;
    send.write_all(b"in").await.unwrap();
    let mut answer = [0; 2];
    recv.read_exact(&mut answer).await.unwrap();
    assert_eq!(&answer, b"in");

    // Another port, one that is there for the other kind only, another server.
    for bytes in [
        game("one", other),
        game("one", voice),
        game("two", port),
        datagrams(hidden),
        datagrams(port),
    ] {
        let (_send, mut recv) = stranger.say(&bytes).await;
        let read = timeout(LONG, recv.read(&mut [0; 1])).await.unwrap();
        assert!(read.is_err(), "{read:?}");
    }

    // Asked again each time: a server that has stopped gets nothing.
    let (_flow, mut flow) = stranger.say(&datagrams(voice)).await;
    flow.read_exact(&mut [0; 1]).await.unwrap();
    door.reach.lock().unwrap().clear();
    let (_send, mut recv) = stranger.say(&game("one", port)).await;
    assert!(
        timeout(LONG, recv.read(&mut [0; 1]))
            .await
            .unwrap()
            .is_err()
    );
    // And the datagrams that went there end.
    assert!(
        timeout(LONG, flow.read(&mut [0; 1]))
            .await
            .unwrap()
            .is_err()
    );

    assert!(others.try_recv().is_err() && hiddens.try_recv().is_err());
    // The connection itself outlives all of this.
    assert!(stranger.connection.close_reason().is_none());
}

#[tokio::test]
async fn what_is_not_an_ask_ends_only_its_stream() {
    let door = TestDoor::new();
    let host = open(&door).await;
    let stranger = Stranger::inside(&host, &door).await;
    let long = [&(5000u32).to_be_bytes()[..], &[b' '; 5000]].concat();
    let unknown = [&(15u32).to_be_bytes()[..], br#"{"ask":"dance"}"#].concat();
    for bytes in [&long[..], &unknown, b"\xff\xff\xff\xff", b"\0\0"] {
        let (mut send, mut recv) = stranger.say(bytes).await;
        send.finish().ok();
        let read = timeout(LONG, recv.read(&mut [0; 1])).await.unwrap();
        assert!(read.is_err(), "{read:?}");
    }
    let (_, mut recv) = stranger.say(&Ask::Servers.frame().unwrap()).await;
    let answer = recv.read_to_end(1 << 20).await.unwrap();
    assert!(Told::read(&answer[4..]).is_ok());
}

#[tokio::test]
async fn a_server_at_another_address_is_reached_only_if_it_is_this_pc() {
    let door = TestDoor::with(vec![]);
    let host = open(&door).await;
    let stranger = Stranger::inside(&host, &door).await;
    // Kept for examples, and nobody's.
    let far = Reachable::new(
        1,
        Some("192.0.2.1".parse().unwrap()),
        vec![tcp(80), udp(80)],
    );
    assert!(!far.bans_by_address());
    door.reach.lock().unwrap().insert("one".into(), far);
    let ask = Ask::Game {
        id: "one".into(),
        port: 80,
    };
    let began = Instant::now();
    let (_send, mut recv) = stranger.say(&ask.frame().unwrap()).await;
    assert!(
        timeout(LONG, recv.read(&mut [0; 1]))
            .await
            .unwrap()
            .is_err()
    );
    // Windows refuses the address before anything is sent.
    assert!(began.elapsed() < Duration::from_secs(1));

    // The new family has one address here only, for all friends.
    let listener = TcpListener::bind("[::1]:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let new = Reachable::new(1, Some("::1".parse().unwrap()), vec![tcp(port)]);
    assert!(!new.bans_by_address());
    door.reach.lock().unwrap().insert("one".into(), new);
    let ask = Ask::Game {
        id: "one".into(),
        port,
    };
    let _open = stranger.say(&ask.frame().unwrap()).await;
    let (_, from) = timeout(LONG, listener.accept()).await.unwrap().unwrap();
    assert_eq!(from.ip(), "::1".parse::<IpAddr>().unwrap());
}

#[tokio::test]
async fn a_half_close_and_a_reset_arrive_as_such() {
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let door = TestDoor::with(vec![tcp(server.local_addr().unwrap().port())]);
    let host = open(&door).await;
    let friend = join(2, &door, &host).await;
    let carried = friend.carry("one").await.unwrap();

    // The one half is closed, and the answer comes on the other.
    let mut game = local(carried.port()).await;
    game.write_all(b"question").await.unwrap();
    game.shutdown().await.unwrap();
    let (mut served, _) = server.accept().await.unwrap();
    let mut text = String::new();
    served.read_to_string(&mut text).await.unwrap();
    assert_eq!(text, "question");
    let answer = noise(3 << 20);
    served.write_all(&answer).await.unwrap();
    drop(served);
    let mut read = vec![];
    game.read_to_end(&mut read).await.unwrap();
    assert!(read == answer);

    // A reset by the game arrives at the server as one, and the other way around.
    for by_game in [true, false] {
        let mut game = local(carried.port()).await;
        game.write_all(b"x").await.unwrap();
        let (mut served, _) = server.accept().await.unwrap();
        served.read_exact(&mut [0; 1]).await.unwrap();
        let (gone, mut left) = if by_game {
            (game, served)
        } else {
            (served, game)
        };
        gone.set_zero_linger().unwrap();
        drop(gone);
        assert_eq!(end_of(&mut left).await, ErrorKind::ConnectionReset);
    }

    // So does a server that does not take the connection.
    drop(server);
    let mut game = local(carried.port()).await;
    assert_eq!(end_of(&mut game).await, ErrorKind::ConnectionReset);
}

#[tokio::test]
async fn a_datagram_larger_than_the_path_arrives_whole() {
    let (port, _) = echo().await;
    let (voice, mut comes) = echo_udp().await;
    // At the friend the same number: here the server has it already, as when both are
    // one PC.
    let door = TestDoor::with(vec![tcp(port), udp(voice)]);
    let host = open(&door).await;
    let friend = join(2, &door, &host).await;
    let carried = friend.carry("one").await.unwrap();
    assert_eq!(carried.taken().len(), 1);
    assert_eq!(carried.taken()[0].port, udp(voice));
    let this = std::env::current_exe().unwrap();
    let this = this.file_name().unwrap().to_str().unwrap();
    assert_eq!(carried.taken()[0].by.as_deref(), Some(this));
    drop(carried);

    // So the friend is given another number, which the manager's PC has a way for.
    let free = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let number = free.local_addr().unwrap().port();
    drop(free);
    let stranger = Stranger::inside(&host, &door).await;
    let ask = Ask::Udp {
        id: "one".into(),
        port: voice,
    };
    let mut bytes = ask.frame().unwrap();
    bytes.extend(number.to_be_bytes());
    let (_open, mut recv) = stranger.say(&bytes).await;
    recv.read_exact(&mut [0; 1]).await.unwrap();
    for length in [0, 1, 1275, 20_000, 65_507] {
        let sent = noise(length);
        let whole = async {
            // Datagrams may be lost, also here.
            for try_ in 0..20u16 {
                send_parts(&stranger, number, try_, &sent);
                let read = read_parts(&stranger, number, sent.len());
                if let Ok(read) = timeout(Duration::from_secs(1), read).await {
                    return read;
                }
            }
            panic!("{length} did not come back");
        };
        assert!(whole.await == sent, "{length}");
    }
    assert!(matches!(comes.recv().await.unwrap(), IpAddr::V4(from)
        if from.is_loopback() && from.octets()[1..3] != [0, 0]));
}

/// The head of a part: whose, which datagram, which part and of how many.
fn send_parts(stranger: &Stranger, flow: u16, number: u16, whole: &[u8]) {
    let room = stranger.connection.max_datagram_size().unwrap() - 6;
    let parts: Vec<&[u8]> = match whole {
        [] => vec![whole],
        _ => whole.chunks(room).collect(),
    };
    for (at, part) in parts.iter().enumerate() {
        let mut bytes = flow.to_be_bytes().to_vec();
        bytes.extend(number.to_be_bytes());
        bytes.extend([at as u8, parts.len() as u8]);
        bytes.extend(*part);
        stranger.connection.send_datagram(bytes.into()).unwrap();
    }
}

async fn read_parts(stranger: &Stranger, flow: u16, length: usize) -> Vec<u8> {
    let mut parts = std::collections::BTreeMap::new();
    loop {
        let part = stranger.connection.read_datagram().await.unwrap();
        assert_eq!(part[..2], flow.to_be_bytes());
        parts.insert((part[2], part[3], part[4]), part.slice(6..));
        let whole: Vec<u8> = parts.values().flatten().copied().collect();
        if whole.len() == length {
            return whole;
        }
    }
}

#[tokio::test]
async fn the_voice_of_two_programs_goes_through_and_comes_back_to_each() {
    // The manager's PC and the friend's are one here, so the voice server listens at
    // an address that is not the friend's.
    let server = UdpSocket::bind("127.0.0.2:0").await.unwrap();
    let voice = server.local_addr().unwrap().port();
    let ports = vec![tcp(1), udp(voice)];
    let door = TestDoor::with(ports.clone());
    let at = Reachable::new(1, Some("127.0.0.2".parse().unwrap()), ports);
    assert!(at.bans_by_address());
    door.reach.lock().unwrap().insert("one".into(), at);
    let host = open(&door).await;
    let friend = join(2, &door, &host).await;
    let carried = friend.carry("one").await.unwrap();
    assert!(carried.taken().is_empty(), "{:?}", carried.taken());

    let answers = tokio::spawn(async move {
        let mut froms = HashSet::new();
        let mut buffer = vec![0; 65536];
        while froms.len() < 2 {
            let (length, from) = server.recv_from(&mut buffer).await.unwrap();
            froms.insert(from);
            server.send_to(&buffer[..length], from).await.unwrap();
        }
        froms
    });
    let mut programs = vec![];
    for text in ["one", "two"] {
        let program = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        program.connect(("127.0.0.1", voice)).await.unwrap();
        program.send(text.as_bytes()).await.unwrap();
        programs.push((program, text));
    }
    for (program, text) in programs {
        let mut buffer = [0; 100];
        let read = timeout(LONG, program.recv(&mut buffer)).await.unwrap();
        assert_eq!(&buffer[..read.unwrap()], text.as_bytes());
    }
    let froms = answers.await.unwrap();
    let ips: HashSet<IpAddr> = froms.iter().map(|from| from.ip()).collect();
    assert_eq!((froms.len(), ips.len()), (2, 1));
}

#[tokio::test]
async fn a_file_does_not_hold_up_the_game_while_somebody_plays() {
    let (port, _comes) = echo().await;
    let door = TestDoor::with(vec![tcp(port)]);
    let folder = tempfile::tempdir().unwrap();
    let bytes = noise(1_500_000);
    std::fs::write(folder.path().join("mod"), &bytes).unwrap();
    door.list([5; 64], folder.path().join("mod"));
    let host = open(&door).await;
    let friend = join(2, &door, &host).await;
    let other = join(3, &door, &host).await;

    let take = async |from: u64| {
        let mut read = vec![];
        let mut coming = other.bytes([5; 64], from).await.unwrap();
        coming.read_to_end(&mut read).await.unwrap();
        read
    };
    // Nobody plays: as fast as it goes.
    let began = Instant::now();
    assert!(take(0).await == bytes);
    let free = began.elapsed();
    // The rest of a file that came in part.
    assert!(take(1_499_000).await == bytes[1_499_000..]);

    let carried = friend.carry("one").await.unwrap();
    let mut game = local(carried.port()).await;
    ask(&mut game, b"in").await.unwrap();
    let began = Instant::now();
    let (read, slowest) = tokio::join!(take(0), async {
        let mut slowest = Duration::ZERO;
        for _ in 0..50 {
            let asked = Instant::now();
            ask(&mut game, &[1; 100]).await.unwrap();
            slowest = slowest.max(asked.elapsed());
            sleep(Duration::from_millis(10)).await;
        }
        slowest
    });
    let held = began.elapsed();
    assert!(read == bytes);
    // 1.5 MB at 1 MB/s. The figures of many files together have a clock of their
    // own, in `pace.rs`.
    assert!(held > Duration::from_millis(1400), "{held:?}, {free:?}");
    assert!(slowest < Duration::from_millis(500), "{slowest:?}");
}

#[tokio::test]
async fn only_what_is_listed_is_sent() {
    let door = TestDoor::new();
    let folder = tempfile::tempdir().unwrap();
    std::fs::write(folder.path().join("mod"), b"12345").unwrap();
    door.list([5; 64], folder.path().join("mod"));
    let pack = Pack {
        list: 3,
        memory_mb: 4096,
        jvm: vec![],
        modpack: None,
        files: vec![],
        left_out: 0,
        left_out_needed: false,
        needed_out: 0,
        unread_out: 0,
    };
    door.packs.lock().unwrap().insert("one".into(), pack);
    let host = open(&door).await;
    let friend = join(2, &door, &host).await;
    assert_eq!(friend.pack("one").await.unwrap().list, 3);
    assert!(matches!(friend.pack("two").await, Err(NetError::NotThere)));
    let unlisted = friend.bytes([6; 64], 0).await;
    assert!(matches!(unlisted.map(|_| ()), Err(NetError::NotThere)));
    let past = friend.bytes([5; 64], 6).await;
    assert!(matches!(past.map(|_| ()), Err(NetError::NotThere)));
    let mut read = vec![];
    let mut end = friend.bytes([5; 64], 5).await.unwrap();
    end.read_to_end(&mut read).await.unwrap();
    assert!(read.is_empty());
}

#[tokio::test]
async fn who_waits_for_a_list_still_hears_of_the_servers() {
    let door = TestDoor::with(vec![]);
    let pack = Pack {
        list: 3,
        memory_mb: 4096,
        jvm: vec![],
        modpack: None,
        files: vec![],
        left_out: 0,
        left_out_needed: false,
        needed_out: 0,
        unread_out: 0,
    };
    door.packs.lock().unwrap().insert("one".into(), pack);
    door.not_yet.send_replace(true);
    let host = open(&door).await;
    let friend = join(2, &door, &host).await;
    let mut servers = friend.servers();

    let asked = friend.pack("one");
    tokio::pin!(asked);
    let early = timeout(Duration::from_millis(300), &mut asked).await;
    assert!(early.is_err(), "the list is not to be had yet");
    door.told
        .send_replace(told(vec![card("one", vec![]), card("two", vec![])]));
    let two = servers.wait_for(|told| told.as_ref().is_some_and(|told| told.servers.len() == 2));
    let two = tokio::select! {
        two = timeout(Duration::from_secs(5), two) => two.map(|_| ()),
        _ = &mut asked => panic!("the list came"),
    };
    assert!(two.is_ok(), "what is told waits for the list");

    door.not_yet.send_replace(false);
    let list = timeout(LONG, asked).await.unwrap();
    assert_eq!(list.unwrap().list, 3);
}

/// A list of more than is on its way at once.
fn long_list() -> Pack {
    let file = |number: u16| {
        let mut sha512 = [0; 64];
        // Nothing that could be made smaller on the way.
        let mut state = u32::from(number) + 1;
        for byte in &mut sha512 {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            *byte = (state >> 24) as u8;
        }
        File {
            place: Place::Mod,
            name: format!("a-mod-with-a-long-name-{number}.jar"),
            title: "모드".repeat(50),
            number: None,
            size: 1,
            sha512,
            must: true,
            from: Source::Host,
        }
    };
    Pack {
        list: 3,
        memory_mb: 4096,
        jvm: vec![],
        modpack: None,
        files: (0..4000).map(file).collect(),
        left_out: 0,
        left_out_needed: false,
        needed_out: 0,
        unread_out: 0,
    }
}

/// What a launcher waits for ends in time also where the list is made at once and is
/// slow to arrive: it breaks off in the middle, which a launcher takes for "not now".
#[tokio::test(flavor = "multi_thread")]
async fn a_list_that_does_not_get_through_in_time_is_broken_off() {
    let door = TestDoor::with(vec![]);
    let list = long_list();
    let whole = list.frame().unwrap().len();
    door.packs.lock().unwrap().insert("one".into(), list);
    let host = open(&door).await;
    let friend = Stranger::inside(&host, &door).await;
    *door.within.lock().unwrap() = Some(ListWithin {
        made: Duration::from_secs(1),
        sent: Duration::from_secs(2),
    });

    let began = Instant::now();
    let slow = timeout(Duration::from_secs(5), friend.reads_list("one", 100 << 10)).await;
    let (read, ended) = slow.expect("it goes on and on");
    assert!(!ended && read > 0 && read < whole, "{read} of {whole}");
    assert!(began.elapsed() >= Duration::from_secs(2));

    // On the same connection, as soon as it can be had.
    let again = timeout(LONG, friend.reads_list("one", usize::MAX)).await;
    assert_eq!(again.unwrap(), (whole, true));
}

/// Wherever it waits: for the list, or for what is sent of it to arrive.
#[tokio::test(flavor = "multi_thread")]
async fn who_waits_for_a_list_is_refused_once_the_server_is_withdrawn() {
    for made in [false, true] {
        let door = TestDoor::with(vec![]);
        door.packs.lock().unwrap().insert("one".into(), long_list());
        door.not_yet.send_replace(!made);
        let host = open(&door).await;
        let friend = Stranger::inside(&host, &door).await;

        let asked = async {
            let asked = friend.reads_list("one", 100 << 10);
            let asked = timeout(Duration::from_secs(4), asked).await;
            let (read, ended) = asked.expect("it goes on and on");
            assert!(!ended && (read > 0) == made, "{read}");
            Instant::now()
        };
        let withdraws = async {
            sleep(Duration::from_secs(1)).await;
            door.withdrawn.send_replace(true);
            Instant::now()
        };
        let (refused, withdrawn) = tokio::join!(asked, withdraws);
        assert!(refused >= withdrawn, "it did not wait");
    }
}

#[tokio::test]
async fn the_servers_are_told_again_when_they_change() {
    let door = TestDoor::with(vec![]);
    let host = open(&door).await;
    let friend = join(2, &door, &host).await;
    let mut servers = friend.servers();
    assert_eq!(servers.borrow().as_ref().unwrap().servers[0].id, "one");
    door.told
        .send_replace(told(vec![card("one", vec![]), card("two", vec![])]));
    let two = servers.wait_for(|told| told.as_ref().is_some_and(|told| told.servers.len() == 2));
    timeout(LONG, two).await.unwrap().unwrap();

    // One of another time says which of the two is to be updated.
    door.told.send_modify(|told| told.version = 9);
    let who = mcsm_link::Who::Launcher;
    until(&friend, Linked::Outdated { who }).await;
}

#[tokio::test]
async fn a_slow_reader_holds_up_nobody_else() {
    // It sends without end to whoever comes with an "f", and answers the others.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            tokio::spawn(async move {
                let mut one = [0; 1];
                while stream.read_exact(&mut one).await.is_ok() {
                    if one == *b"f" {
                        while stream.write_all(&[0; 65536]).await.is_ok() {}
                    }
                    stream.write_all(&one).await.ok();
                }
            });
        }
    });
    let door = TestDoor::with(vec![tcp(port)]);
    let host = open(&door).await;
    let slow = join(2, &door, &host).await;
    let other = join(3, &door, &host).await;
    let slow_way = slow.carry("one").await.unwrap();
    let other_way = other.carry("one").await.unwrap();
    let mut unread = vec![];
    for _ in 0..3 {
        let mut game = local(slow_way.port()).await;
        game.write_all(b"f").await.unwrap();
        unread.push(game);
    }
    sleep(Duration::from_millis(500)).await;
    let answers = async {
        for port in [other_way.port(), slow_way.port()] {
            assert_eq!(ask(&mut local(port).await, b"a").await.unwrap(), b"a");
        }
        door.told.send_replace(told(vec![
            card("one", vec![tcp(port)]),
            card("two", vec![]),
        ]));
        for friend in [&slow, &other] {
            let mut servers = friend.servers();
            let two =
                servers.wait_for(|told| told.as_ref().is_some_and(|one| one.servers.len() == 2));
            two.await.unwrap();
        }
    };
    timeout(Duration::from_secs(5), answers).await.unwrap();
}

#[tokio::test]
async fn what_a_server_does_not_read_is_not_held_without_end() {
    // It takes connections, and never reads.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let door = TestDoor::with(vec![tcp(port)]);
    let host = open(&door).await;
    let stranger = Stranger::inside(&host, &door).await;
    let ask = Ask::Game {
        id: "one".into(),
        port,
    };
    let (mut send, _recv) = stranger.say(&ask.frame().unwrap()).await;
    let _unread = listener.accept().await.unwrap();
    let mut sent = 0;
    let piece = vec![0; 64 << 10];
    while let Ok(wrote) = timeout(Duration::from_millis(500), send.write(&piece)).await {
        sent += wrote.unwrap();
        assert!(sent < 16 << 20, "{sent}");
    }
}

#[tokio::test]
async fn a_friend_has_a_hundred_streams() {
    let door = TestDoor::with(vec![]);
    let host = open(&door).await;
    let stranger = Stranger::connect(&host).await;
    let mut open = vec![];
    for at in 0..100 {
        // The first is the one that shows the secret, and counts too.
        let mut bytes = Ask::Watch.frame().unwrap();
        if at == 0 {
            bytes.splice(..0, *door.secret().bytes());
        }
        let (send, mut recv) = stranger.say(&bytes).await;
        let mut head = [0; 4];
        recv.read_exact(&mut head).await.unwrap();
        assert!(body_length(head).unwrap() > 0);
        open.push((send, recv));
    }
    // One more waits, without an error, until others end.
    let more = timeout(Duration::from_millis(300), stranger.connection.open_bi());
    assert!(more.await.is_err());
    // The other side says it only when some have ended.
    open.truncate(80);
    let more = timeout(LONG, stranger.connection.open_bi()).await;
    more.unwrap().unwrap();
}

#[tokio::test]
async fn a_host_that_is_gone_is_noticed_and_found_again() {
    let (port, _comes) = echo().await;
    let door = TestDoor::with(vec![tcp(port)]);
    let host = open(&door).await;
    let at = host.port();
    let friend = join(2, &door, &host).await;
    let carried = friend.carry("one").await.unwrap();
    let mut game = local(carried.port()).await;
    ask(&mut game, b"in").await.unwrap();

    // It takes its leave: known at once.
    let began = Instant::now();
    host.close().await;
    until(&friend, Linked::Away).await;
    assert!(began.elapsed() < Duration::from_secs(3));
    assert_eq!(end_of(&mut game).await, ErrorKind::ConnectionReset);
    // Without a way there the game is told so, and not held.
    let mut game = local(carried.port()).await;
    assert_eq!(end_of(&mut game).await, ErrorKind::ConnectionReset);
    assert!(matches!(friend.pack("one").await, Err(NetError::Away)));

    // This one is gone from one moment to the next, as when its PC loses power.
    let second = door.clone();
    let (opened, opens) = tokio::sync::oneshot::channel();
    let (end, ends) = std::sync::mpsc::channel::<()>();
    let gone = std::thread::spawn(move || {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let host = runtime.block_on(open_at(&second, at));
        opened.send(()).unwrap();
        ends.recv().unwrap();
        runtime.shutdown_background();
        std::mem::forget(host);
    });
    opens.await.unwrap();
    until(&friend, Linked::Direct).await;
    // The same way as before, on the same port here.
    let mut game = local(carried.port()).await;
    ask(&mut game, b"back").await.unwrap();
    let began = Instant::now();
    end.send(()).unwrap();
    gone.join().unwrap();
    until(&friend, Linked::Away).await;
    assert!(began.elapsed() < Duration::from_secs(14), "{began:?}");
    // A game holds longer, as the host could be heard again: for 30 seconds in all.
    let mut byte = [0; 1];
    let end = timeout(Duration::from_secs(40), game.read(&mut byte)).await;
    let end = end.expect("it goes on").unwrap_err();
    assert_eq!(end.kind(), ErrorKind::ConnectionReset);
    let held = began.elapsed().as_secs();
    assert!((25..40).contains(&held), "{held}");
}

#[tokio::test]
async fn cutting_all_after_a_new_secret_keeps_the_old_link_out() {
    let (port, _comes) = echo().await;
    let door = TestDoor::with(vec![tcp(port)]);
    let host = open(&door).await;
    let friend = join(2, &door, &host).await;
    let carried = friend.carry("one").await.unwrap();
    let mut game = local(carried.port()).await;
    ask(&mut game, b"in").await.unwrap();
    // One is at the door with the old secret, and has not said all of it.
    let old = first(&door);
    let half = Stranger::connect(&host).await;
    let (mut send, _recv) = half.say(&old[..31]).await;

    *door.secret.lock().unwrap() = Secret::new([9; 32]);
    host.cut_all();
    assert_eq!(*host.friends().borrow(), 0);
    assert_eq!(end_of(&mut game).await, ErrorKind::ConnectionReset);
    until(&friend, Linked::Refused).await;
    send.write_all(&old[31..]).await.ok();
    half.thrown_out().await;
    assert_eq!(*host.friends().borrow(), 0);

    // The new link lets the same friend in.
    drop(friend);
    join(2, &door, &host).await;
}

#[tokio::test]
async fn nothing_is_left_of_what_has_ended() {
    let (port, _comes) = echo().await;
    // Not one that is in use here, as a server's own would be.
    let free = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let voice = free.local_addr().unwrap().port();
    drop(free);
    let door = TestDoor::with(vec![tcp(port), udp(voice)]);
    let before = tokio::runtime::Handle::current()
        .metrics()
        .num_alive_tasks();
    let host = open(&door).await;
    let friend = join(2, &door, &host).await;

    let carried = friend.carry("one").await.unwrap();
    assert!(carried.taken().is_empty());
    let mut game = local(carried.port()).await;
    ask(&mut game, b"in").await.unwrap();
    let program = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    program.send_to(b"x", ("127.0.0.1", voice)).await.unwrap();
    let here = carried.port();
    drop(carried);
    assert_eq!(end_of(&mut game).await, ErrorKind::ConnectionReset);
    wait("a port is still held", || {
        std::net::TcpListener::bind(("127.0.0.1", here)).is_ok()
            && std::net::UdpSocket::bind(("127.0.0.1", voice)).is_ok()
    })
    .await;

    // The echo of the game is the server's own task.
    friend.close().await;
    let at = host.port();
    assert_eq!(host.close().await, mcsm_link::Released::Free);
    assert!(std::net::UdpSocket::bind(("127.0.0.1", at)).is_ok());
    assert_eq!(Arc::strong_count(&door), 1);
    drop(game);
    wait("a task is still there", || {
        let now = tokio::runtime::Handle::current().metrics();
        now.num_alive_tasks() <= before
    })
    .await;
}

#[tokio::test]
async fn a_first_ask_that_is_none_gets_no_seat() {
    let door = TestDoor::new();
    let host = open(&door).await;
    let wrong = Stranger::connect(&host).await;
    let _wrong = wrong.say(&wrong_secret(&door)).await;
    let wrong = wrong.thrown_out().await;
    let mut friends = host.friends();
    friends.mark_unchanged();
    for ask in [
        &b"\0\0\0\x02{}"[..],
        b"\xff\xff\xff\xff",
        b"\0\0\0\x0f{\"ask\":\"dance\"}",
    ] {
        let stranger = Stranger::connect(&host).await;
        let bytes = [&door.secret().bytes()[..], ask].concat();
        let (_send, _recv) = stranger.say(&bytes).await;
        assert_eq!(stranger.thrown_out().await, wrong);
    }
    assert!(!friends.has_changed().unwrap());
}

fn game(port: u16) -> Vec<u8> {
    let id = "one".into();
    Ask::Game { id, port }.frame().unwrap()
}

fn flow(port: u16, number: u16) -> Vec<u8> {
    let id = "one".into();
    let mut bytes = Ask::Udp { id, port }.frame().unwrap();
    bytes.extend(number.to_be_bytes());
    bytes
}

#[tokio::test]
async fn what_is_carried_ends_with_the_run_of_the_server() {
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = server.local_addr().unwrap().port();
    let (voice, _voices) = echo_udp().await;
    let ports = vec![tcp(port), udp(voice), tcp(1)];
    let door = TestDoor::with(ports.clone());
    let host = open(&door).await;
    let stranger = Stranger::inside(&host, &door).await;
    let reach = |run, ports| {
        let reachable = Reachable::new(run, None, ports);
        door.reach.lock().unwrap().insert("one".into(), reachable);
    };
    let (mut send, mut recv) = stranger.say(&game(port)).await;
    let (mut served, _) = server.accept().await.unwrap();
    let (_flow, mut datagrams) = stranger.say(&flow(voice, 1)).await;
    datagrams.read_exact(&mut [0; 1]).await.unwrap();

    // That another port is taken away is nothing to these.
    reach(1, ports[..2].to_vec());
    sleep(Duration::from_millis(1500)).await;
    send.write_all(b"x").await.unwrap();
    served.read_exact(&mut [0; 1]).await.unwrap();
    served.write_all(b"y").await.unwrap();
    recv.read_exact(&mut [0; 1]).await.unwrap();

    // The same ports, but the server was started again.
    reach(2, ports[..2].to_vec());
    let began = Instant::now();
    assert_eq!(end_of(&mut served).await, ErrorKind::ConnectionReset);
    assert!(recv.read(&mut [0; 1]).await.is_err());
    assert!(datagrams.read(&mut [0; 1]).await.is_err());
    assert!(began.elapsed() < Duration::from_secs(2));

    // One port is taken away from a server that goes on.
    let (_send, mut recv) = stranger.say(&game(port)).await;
    let (mut served, _) = server.accept().await.unwrap();
    reach(2, vec![udp(voice)]);
    assert_eq!(end_of(&mut served).await, ErrorKind::ConnectionReset);
    assert!(recv.read(&mut [0; 1]).await.is_err());

    // It stopped while it was gone to.
    reach(3, ports);
    door.asks.store(1, std::sync::atomic::Ordering::SeqCst);
    let began = Instant::now();
    let (_send, mut recv) = stranger.say(&game(port)).await;
    assert!(
        timeout(LONG, recv.read(&mut [0; 1]))
            .await
            .unwrap()
            .is_err()
    );
    assert!(began.elapsed() < Duration::from_millis(800));
}

/// Whether the other end was reset by itself, and not only once it was written to.
async fn is_reset(stream: &mut TcpStream) {
    sleep(Duration::from_secs(1)).await;
    let wrote = stream.write_all(b"x").await;
    assert!(wrote.is_err(), "it is not reset");
}

#[tokio::test]
async fn a_lost_line_resets_a_game_whatever_state_it_is_in() {
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let door = TestDoor::with(vec![tcp(server.local_addr().unwrap().port())]);
    let host = open(&door).await;
    let friend = join(2, &door, &host).await;
    let carried = friend.carry("one").await.unwrap();
    let tasks = || {
        let now = tokio::runtime::Handle::current().metrics();
        now.num_alive_tasks()
    };
    sleep(Duration::from_millis(300)).await;
    let before = tasks();

    // The server has said all, and the game has not.
    let mut half = local(carried.port()).await;
    half.write_all(b"x").await.unwrap();
    let (mut served_half, _) = server.accept().await.unwrap();
    served_half.shutdown().await.unwrap();
    assert_eq!(half.read(&mut [0; 1]).await.unwrap(), 0);

    // The game does not read, and the server sends on.
    let mut stalled = local(carried.port()).await;
    stalled.write_all(b"x").await.unwrap();
    let (mut served, _) = server.accept().await.unwrap();
    let flood = async { while served.write_all(&[0; 65536]).await.is_ok() {} };
    assert!(timeout(Duration::from_secs(1), flood).await.is_err());

    let at = host.port();
    host.close().await;
    let _host = open_at(&door, at).await;
    is_reset(&mut stalled).await;
    // Windows sends no reset where an end was sent before. But nothing holds this one
    // any more, and what the game writes goes nowhere.
    until(&friend, Linked::Direct).await;
    wait("a game is still held", || tasks() <= before).await;
    half.write_all(b"x").await.ok();
    is_reset(&mut half).await;
}

#[tokio::test]
async fn a_peer_that_goes_resets_a_server_that_does_not_read() {
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = server.local_addr().unwrap().port();
    let door = TestDoor::with(vec![tcp(port)]);
    let host = open(&door).await;
    let stranger = Stranger::inside(&host, &door).await;
    let (mut send, mut recv) = stranger.say(&game(port)).await;
    let (mut served, _) = server.accept().await.unwrap();
    // It has said all, and does not read.
    served.shutdown().await.unwrap();
    assert!(recv.read(&mut [0; 1]).await.unwrap().is_none());
    let flood = async { while send.write_all(&[0; 65536]).await.is_ok() {} };
    assert!(timeout(Duration::from_secs(1), flood).await.is_err());
    send.reset(1u32.into()).unwrap();
    sleep(Duration::from_millis(500)).await;
    // Without having read any of it. What was sent before is gone too.
    let read = timeout(Duration::from_secs(1), served.read(&mut [0; 1])).await;
    let end = read.expect("it waits on").expect_err("it goes on");
    assert_eq!(end.kind(), ErrorKind::ConnectionReset);
}

#[tokio::test]
async fn files_leave_room_on_the_way() {
    const FILE: usize = 3 << 20;
    /// As much as may be on its way, and the byte that says that it comes.
    const FULL: usize = 1 + (256 << 10);
    let door = TestDoor::new();
    let folder = tempfile::tempdir().unwrap();
    std::fs::write(folder.path().join("mod"), noise(FILE)).unwrap();
    door.list([5; 64], folder.path().join("mod"));
    let host = open(&door).await;
    let stranger = Stranger::inside(&host, &door).await;
    let ask = Ask::Bytes {
        sha512: [5; 64],
        from: 0,
    };
    let ask = ask.frame().unwrap();
    /// Takes `all` that is to come, however long a busy PC needs for it, and sees that
    /// nothing follows for a while. Gives how long it was until all had come.
    async fn takes(recv: &mut iroh::endpoint::RecvStream, all: usize) -> Duration {
        let began = Instant::now();
        let mut read = 0;
        while read < all {
            let chunk = timeout(LONG, recv.read_chunk(65536)).await;
            let chunk = chunk.unwrap_or_else(|_| panic!("{read} of {all} came"));
            read += chunk.unwrap().expect("it ends").len();
        }
        let took = began.elapsed();
        assert_eq!(read, all);
        let more = timeout(Duration::from_millis(500), recv.read_chunk(65536)).await;
        assert!(more.is_err(), "{more:?}");
        took
    }
    // Nobody plays. It is read, but not said to be: so it is still on its way as far
    // as the manager knows.
    let mut files = vec![];
    for _ in 0..4 {
        files.push(stranger.say(&ask).await);
    }
    for (_, recv) in &mut files {
        takes(recv, FULL).await;
    }
    // Each byte says that 32 KB were read.
    files[0].0.write_all(&[1; 3]).await.unwrap();
    takes(&mut files[0].1, 3 * (32 << 10)).await;
    // A fifth waits until one of them ends, and comes at once then. The best of three:
    // a busy PC may be late with one.
    let mut all = vec![];
    for _ in 0..3 {
        let mut next = stranger.say(&ask).await;
        takes(&mut next.1, 0).await;
        files.remove(0);
        files.push(next);
        let took = takes(&mut files[3].1, FULL).await;
        if took < Duration::from_millis(500) {
            return;
        }
        all.push(took);
    }
    panic!("the next one waits on: {all:?}");
}

/// How long a file of 1.5 MB takes a friend while a stranger, who does not read what is on
/// its way to them, begins one game after the other.
async fn beside_one_who_does_not_read() -> Duration {
    let (port, mut comes) = echo().await;
    let door = TestDoor::with(vec![tcp(port)]);
    let folder = tempfile::tempdir().unwrap();
    std::fs::write(folder.path().join("mod"), noise(1_500_000)).unwrap();
    door.list([5; 64], folder.path().join("mod"));
    let host = open(&door).await;
    let ask = Ask::Bytes {
        sha512: [5; 64],
        from: 0,
    };
    let ask = ask.frame().unwrap();
    // As much as can be is on its way to this one.
    let stranger = Stranger::inside(&host, &door).await;
    let mut unread = vec![];
    for _ in 0..4 {
        unread.push(stranger.say(&ask).await);
    }
    sleep(Duration::from_millis(300)).await;
    let friend = join(3, &door, &host).await;
    // Somebody plays all the time by another way, so that all of it is at the pace.
    door.told.send_modify(|told| told.servers[0].online = 1);
    let has_come = std::cell::Cell::new(false);
    // Until the file has come, and ten at the least.
    let games = async {
        let mut begun = 0;
        while begun < 10 || !has_come.get() {
            let (_send, _recv) = stranger.say(&game(port)).await;
            begun += 1;
            sleep(Duration::from_millis(100)).await;
        }
        begun
    };
    let began = Instant::now();
    let file = async {
        let mut read = vec![];
        let mut coming = friend.bytes([5; 64], 0).await.unwrap();
        coming.read_to_end(&mut read).await.unwrap();
        assert_eq!(read.len(), 1_500_000);
        has_come.set(true);
        began.elapsed()
    };
    let both = async { tokio::join!(games, file) };
    let both = timeout(Duration::from_secs(60), both).await;
    let (begun, took) = both.expect("it is held up");
    // Each of the games has come to the server.
    for _ in 0..begun {
        let came = timeout(Duration::from_secs(10), comes.recv()).await;
        assert!(
            matches!(came, Ok(Some(_))),
            "a game did not begin: {came:?}"
        );
    }
    took
}

#[tokio::test]
async fn one_who_does_not_read_and_begins_games_holds_up_nobody_else() {
    // The best of three: a busy PC may be late with one.
    let mut all = vec![];
    for _ in 0..3 {
        let took = beside_one_who_does_not_read().await;
        // 1.5 MB at 1 MB/s. The last piece has not to pass before it is there.
        assert!(took > Duration::from_millis(1450), "{took:?}");
        if took < Duration::from_millis(2600) {
            return;
        }
        all.push(took);
    }
    panic!("it is held up: {all:?}");
}

#[tokio::test]
async fn a_flow_does_not_begin_to_a_server_that_has_stopped_meanwhile() {
    let (voice, _voices) = echo_udp().await;
    let door = TestDoor::with(vec![udp(voice)]);
    let host = open(&door).await;
    let stranger = Stranger::inside(&host, &door).await;
    let reach = door.reach.lock().unwrap().clone();
    // It is gone after the first look, or after the second.
    for asks in [1, 2] {
        *door.reach.lock().unwrap() = reach.clone();
        door.asks.store(asks, std::sync::atomic::Ordering::SeqCst);
        let began = Instant::now();
        let (_send, mut recv) = stranger.say(&flow(voice, asks as u16)).await;
        let open = recv.read_exact(&mut [0; 1]).await.is_ok();
        assert!(!open || asks == 2, "it was opened");
        if open {
            let end = timeout(LONG, recv.read(&mut [0; 1])).await.unwrap();
            assert!(end.is_err());
        }
        assert!(began.elapsed() < Duration::from_millis(800), "{asks}");
    }
}

#[tokio::test]
async fn looking_for_files_is_limited_and_waited_for() {
    let door = TestDoor::new();
    let folder = tempfile::tempdir().unwrap();
    std::fs::write(folder.path().join("mod"), b"12345").unwrap();
    door.list([5; 64], folder.path().join("mod"));
    let (go, goes) = std::sync::mpsc::channel();
    *door.hold.lock().unwrap() = Some(Arc::new(std::sync::Mutex::new(goes)));
    let host = open(&door).await;
    let ask = Ask::Bytes {
        sha512: [5; 64],
        from: 0,
    };
    let ask = ask.frame().unwrap();
    let mut strangers = vec![];
    for _ in 0..3 {
        let stranger = Stranger::inside(&host, &door).await;
        let mut files = vec![];
        for _ in 0..4 {
            files.push(stranger.say(&ask).await);
        }
        strangers.push((stranger, files));
    }
    sleep(Duration::from_millis(300)).await;
    let looking = || door.looking.load(std::sync::atomic::Ordering::SeqCst);
    assert_eq!(looking(), 4);
    // Everybody is gone, and those that look are not forgotten.
    host.cut_all();
    let mut close = std::pin::pin!(host.close());
    let early = timeout(Duration::from_millis(500), &mut close).await;
    assert!(early.is_err(), "{} still look", looking());
    drop(go);
    timeout(LONG, close).await.unwrap();
    assert_eq!(looking(), 0);
    assert_eq!(door.most.load(std::sync::atomic::Ordering::SeqCst), 4);
    assert_eq!(Arc::strong_count(&door), 1);
}

#[tokio::test]
async fn the_number_of_a_flow_is_not_used_again_at_once() {
    let (voice, _voices) = echo_udp().await;
    let door = TestDoor::with(vec![udp(voice)]);
    let host = open(&door).await;
    let stranger = Stranger::inside(&host, &door).await;
    let (mut send, mut recv) = stranger.say(&flow(voice, 7)).await;
    recv.read_exact(&mut [0; 1]).await.unwrap();
    send.finish().unwrap();
    assert!(
        timeout(LONG, recv.read(&mut [0; 1]))
            .await
            .unwrap()
            .is_err()
    );
    let began = Instant::now();
    loop {
        let (_send, mut recv) = stranger.say(&flow(voice, 7)).await;
        if timeout(LONG, recv.read_exact(&mut [0; 1]))
            .await
            .unwrap()
            .is_ok()
        {
            break;
        }
        sleep(Duration::from_millis(100)).await;
    }
    let after = began.elapsed();
    assert!(after > Duration::from_secs(4), "{after:?}");
    assert!(after < Duration::from_secs(8), "{after:?}");
}

/// The manager takes a while to look at the server once more after it has said so.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn what_is_sent_as_soon_as_a_flow_is_said_to_be_open_is_taken() {
    let (voice, _voices) = echo_udp().await;
    let door = TestDoor::with(vec![udp(voice)]);
    let host = open(&door).await;
    let stranger = Stranger::inside(&host, &door).await;
    door.slow.store(true, Ordering::SeqCst);
    let (_send, mut recv) = stranger.say(&flow(voice, 7)).await;
    recv.read_exact(&mut [0; 1]).await.unwrap();
    send_parts(&stranger, 7, 1, b"first");
    let back = timeout(Duration::from_secs(3), read_parts(&stranger, 7, 5)).await;
    assert_eq!(back.expect("the first is lost"), b"first");
}

/// The router is not asked for a port: what could do so is not in the program.
#[test]
fn nothing_that_maps_ports_is_compiled_in() {
    let tree = std::process::Command::new(env!("CARGO"))
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .args(["tree", "--package", "mcsm-link", "--features", "net"])
        .args(["--edges", "normal", "--target", "x86_64-pc-windows-msvc"])
        .args(["--prefix", "none", "--format", "{p}"])
        .args(["--offline", "--locked"])
        .output()
        .unwrap();
    let tree = String::from_utf8(tree.stdout).unwrap();
    assert!(tree.contains("iroh v1.7.0"), "{tree}");
    for name in ["portmapper", "igd"] {
        assert!(!tree.contains(name), "{name}");
    }
}

/// `MCSM_LINK_SERVER=127.0.0.1:25565 cargo test -p mcsm-link --test link -- --ignored`
#[tokio::test]
#[ignore = "needs a real server, named by MCSM_LINK_SERVER"]
async fn a_real_server_answers_through_the_connection() {
    let server: std::net::SocketAddr = std::env::var("MCSM_LINK_SERVER")
        .expect("MCSM_LINK_SERVER is an address and a port")
        .parse()
        .unwrap();
    let door = TestDoor::with(vec![tcp(server.port())]);
    let at = Reachable::new(1, Some(server.ip()), vec![tcp(server.port())]);
    door.reach.lock().unwrap().insert("one".into(), at);
    let host = open(&door).await;
    let friend = join(2, &door, &host).await;
    let carried = friend.carry("one").await.unwrap();
    let mut game = local(carried.port()).await;
    // A handshake that asks for the status, of no version, and the question.
    let mut hello = vec![0x00, 0xff, 0xff, 0xff, 0xff, 0x0f, 9];
    hello.extend(b"localhost");
    hello.extend(carried.port().to_be_bytes());
    hello.push(1);
    game.write_all(&[hello.len() as u8]).await.unwrap();
    game.write_all(&hello).await.unwrap();
    game.write_all(&[1, 0]).await.unwrap();
    let mut answer = vec![];
    timeout(LONG, async {
        while !String::from_utf8_lossy(&answer).contains("\"version\"") {
            assert_ne!(game.read_buf(&mut answer).await.unwrap(), 0, "no status");
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn who_plays_is_said_to_the_manager_and_again_on_each_new_link() {
    let door = TestDoor::new();
    let host = common::open(&door).await;
    let friend = dial(2, invite(&door), &host);
    let player = |name: &str, number| {
        let name = name.to_string();
        Some(Player {
            name,
            id: [number; 16],
        })
    };
    // Also before there is a link.
    friend.tell_me(player("Steve", 1));
    let said = || door.said.lock().unwrap().clone();
    wait("who plays was not said", || !said().is_empty()).await;
    let id = Key::new([2; 32]).id();
    let (who, first, one, steve) = said()[0].clone();
    assert_eq!((who, steve), (id, player("Steve", 1)));
    // It is said on the connection whose servers are told.
    assert!(door.watched.lock().unwrap().contains(&first));

    friend.tell_me(player("Alex", 2));
    wait("another login was not said", || said().len() == 2).await;
    let (_, connection, two, alex) = said()[1].clone();
    assert_eq!((connection, alex), (first, player("Alex", 2)));
    assert!(two > one, "{two} after {one}");
    // Also the same again, on the link there is, as after a sleep: the manager can let
    // in others by then.
    friend.hurry();
    friend.tell_me(player("Alex", 2));
    wait("the same was not said again", || said().len() == 3).await;
    let (_, connection, _, alex) = said()[2].clone();
    assert_eq!((connection, alex), (first, player("Alex", 2)));

    host.cut_all();
    wait("the new link was told nothing", || said().len() == 4).await;
    let (_, second, again, alex) = said()[3].clone();
    assert_eq!(alex, player("Alex", 2));
    assert!(second > first, "{second} after {first}");

    friend.tell_me(None);
    wait("that nobody is there was not said", || said().len() == 5).await;
    let (_, connection, last, nobody) = said()[4].clone();
    assert_eq!((connection, nobody), (second, None));
    assert!(last > again, "{last} after {again}");
    host.close().await;
}

/// The door names the ports of a server, and is asked of each connection that is
/// made to one. What it says no to carries nothing either way.
#[tokio::test]
async fn nothing_is_carried_to_a_port_that_is_another_programs() {
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = server.local_addr().unwrap().port();
    let (heard, mut hears) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = server.accept().await {
            stream.write_all(b"hi").await.ok();
            let mut bytes = vec![];
            stream.read_to_end(&mut bytes).await.ok();
            heard.send(bytes).ok();
        }
    });
    let (voice, mut voices) = echo_udp().await;
    let door = TestDoor::with(vec![tcp(port), udp(voice)]);
    door.elsewhere.store(true, Ordering::SeqCst);
    let host = open(&door).await;
    let stranger = Stranger::inside(&host, &door).await;
    let id = || "one".to_string();
    let game = Ask::Game { id: id(), port }.frame().unwrap();
    let mut datagrams = Ask::Udp {
        id: id(),
        port: voice,
    }
    .frame()
    .unwrap();
    datagrams.extend(voice.to_be_bytes());

    let (mut send, mut recv) = stranger.say(&game).await;
    send.write_all(b"in").await.ok();
    let read = timeout(LONG, recv.read(&mut [0; 1])).await.unwrap();
    assert!(read.is_err(), "the game was carried: {read:?}");
    let (_send, mut recv) = stranger.say(&datagrams).await;
    let read = timeout(LONG, recv.read(&mut [0; 1])).await.unwrap();
    assert!(read.is_err(), "the datagrams were carried: {read:?}");
    if let Ok(Some(bytes)) = timeout(Duration::from_secs(1), hears.recv()).await {
        assert!(bytes.is_empty(), "{bytes:?} came to the server");
    }
    assert!(voices.try_recv().is_err());
    host.close().await;
}

#[tokio::test]
async fn the_door_is_asked_about_the_very_connection_that_was_made() {
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = server.local_addr().unwrap();
    let voice = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let voice_at = voice.local_addr().unwrap();
    let door = TestDoor::with(vec![tcp(at.port()), udp(voice_at.port())]);
    let host = open(&door).await;
    let stranger = Stranger::inside(&host, &door).await;
    let asked = || door.asked.lock().unwrap().clone();
    let id = || "one".to_string();

    let game = Ask::Game {
        id: id(),
        port: at.port(),
    };
    let _game = stranger.say(&game.frame().unwrap()).await;
    let accepted = timeout(LONG, server.accept()).await;
    let (_served, peer) = accepted.expect("no connection was made").unwrap();
    wait("the door was not asked", || !asked().is_empty()).await;
    assert_eq!(asked(), [(peer, at, Proto::Tcp)]);

    let ask = Ask::Udp {
        id: id(),
        port: voice_at.port(),
    };
    let mut bytes = ask.frame().unwrap();
    bytes.extend(7u16.to_be_bytes());
    let (_open, mut recv) = stranger.say(&bytes).await;
    recv.read_exact(&mut [0; 1]).await.unwrap();
    send_parts(&stranger, 7, 0, b"voice");
    let came = timeout(LONG, voice.recv_from(&mut [0; 100])).await;
    let (_, from) = came.unwrap().unwrap();
    assert_eq!(asked()[1..], [(from, voice_at, Proto::Udp)]);
    host.close().await;
}

/// A file of eight megabytes, which a friend has begun to take.
async fn begun() -> (Arc<TestDoor>, tempfile::TempDir, Host, Friend, Coming) {
    let door = TestDoor::new();
    let folder = tempfile::tempdir().unwrap();
    std::fs::write(folder.path().join("mod"), noise(8 << 20)).unwrap();
    door.list([5; 64], folder.path().join("mod"));
    let host = open(&door).await;
    let friend = join(2, &door, &host).await;
    let mut coming = friend.bytes([5; 64], 0).await.unwrap();
    coming.read_exact(&mut [0; 4096]).await.unwrap();
    (door, folder, host, friend, coming)
}

#[tokio::test]
async fn a_file_of_a_server_that_is_hidden_meanwhile_is_not_sent_to_its_end() {
    let (door, _folder, host, _friend, mut coming) = begun().await;

    door.hidden.store(true, Ordering::SeqCst);
    // It is looked at once a second.
    sleep(Duration::from_secs(3)).await;

    let mut rest = vec![];
    let ended = timeout(LONG, coming.read_to_end(&mut rest)).await.unwrap();
    assert!(ended.is_err(), "{} bytes more came", rest.len());
    host.close().await;
}

#[tokio::test]
async fn a_file_that_is_replaced_meanwhile_comes_to_its_end() {
    let (door, _folder, host, _friend, mut coming) = begun().await;

    // It is found no more. What is open is read on.
    door.files.lock().unwrap().clear();
    sleep(Duration::from_secs(3)).await;

    let mut rest = vec![];
    let ended = timeout(LONG, coming.read_to_end(&mut rest)).await.unwrap();
    assert!(ended.is_ok(), "{ended:?}");
    assert!(rest == noise(8 << 20)[4096..]);
    host.close().await;
}

#[tokio::test]
async fn each_friend_is_told_of_the_servers_in_their_own_way() {
    let door = TestDoor::new();
    let mut mine = card("one", vec![tcp(1)]);
    mine.let_in = Some(true);
    let own = watch::Sender::new(told(vec![mine.clone()]));
    let id = Key::new([2; 32]).id();
    door.own.lock().unwrap().insert(id, own);
    mine.let_in = Some(false);
    door.told.send_replace(told(vec![mine]));
    let host = common::open(&door).await;

    for (seed, let_in) in [(2, Some(true)), (3, Some(false))] {
        let friend = common::join(seed, &door, &host).await;
        let mut servers = friend.servers();
        let told = timeout(LONG, servers.wait_for(Option::is_some));
        let told = told.await.unwrap().unwrap().clone().unwrap();
        assert_eq!(told.servers[0].let_in, let_in, "friend {seed}");
    }
    host.close().await;
}

/// It is a look at who comes, and no proof of who that is.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn who_connects_is_told_apart_from_who_was_there() {
    let door = TestDoor::with(vec![tcp(25565)]);
    let host = open(&door).await;
    let friend = join(2, &door, &host).await;
    let one = card("one", vec![tcp(25565)]);
    let far = |last| SocketAddr::from(([203, 0, 113, last], 50000));
    let come = |run, from: &[SocketAddr]| {
        *door.came.lock().unwrap() = Some(Comers {
            run,
            port: 25565,
            from: from.iter().copied().collect(),
        });
    };
    // Windows does not tell.
    assert!(friend.sees(&one).await.is_err());

    come(1, &[far(1)]);
    let looks = friend.sees(&one).await.unwrap().unwrap();
    let began = Instant::now();
    assert_eq!(looks.came().await.unwrap(), Some(false));
    // The last look is at the end of the second.
    assert!((950..3000).contains(&began.elapsed().as_millis()));

    let looks = friend.sees(&one).await.unwrap().unwrap();
    // One at a time.
    assert!(friend.sees(&one).await.is_err());
    come(1, &[far(2)]);
    assert_eq!(looks.came().await.unwrap(), Some(true));

    // The server was started anew meanwhile: what came is of no use.
    let looks = friend.sees(&one).await.unwrap().unwrap();
    come(2, &[far(2), far(3)]);
    let reach = |run| {
        let reachable = Reachable::new(run, None, vec![tcp(25565)]);
        door.reach.lock().unwrap().insert("one".into(), reachable);
    };
    reach(2);
    assert_eq!(looks.came().await.unwrap(), None);
    // Or friends are told of another way there.
    let looks = friend.sees(&one).await.unwrap().unwrap();
    come(2, &[far(2), far(3), far(4)]);
    let another = |forward: Option<&str>| {
        let forward = forward.map(str::to_string);
        door.told
            .send_modify(|told| told.servers[0].forward = forward);
    };
    another(Some("198.51.100.7"));
    assert_eq!(looks.came().await.unwrap(), None);
    // Also where that was so before it asked, and where Windows does not tell.
    *door.came.lock().unwrap() = None;
    assert!(friend.sees(&one).await.unwrap().is_none());
    another(None);

    // And not without end. The one beside another did not count.
    for _ in 0..3 {
        come(2, &[]);
        let looks = friend.sees(&one).await.unwrap().unwrap();
        drop(looks);
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(friend.sees(&one).await.is_err());
}

/// What is read late is no answer, also where somebody has come by then.
#[tokio::test]
async fn a_slow_table_tells_nothing_of_who_connects() {
    let door = TestDoor::with(vec![tcp(25565)]);
    let host = open(&door).await;
    let friend = join(2, &door, &host).await;
    let one = card("one", vec![tcp(25565)]);
    let comers = |from: &[SocketAddr]| Comers {
        run: 1,
        port: 25565,
        from: from.iter().copied().collect(),
    };
    *door.came.lock().unwrap() = Some(comers(&[]));
    let looks = friend.sees(&one).await.unwrap().unwrap();
    *door.slow_table.lock().unwrap() = Duration::from_millis(3000);
    *door.came.lock().unwrap() = Some(comers(&[([203, 0, 113, 9], 50000).into()]));
    let began = Instant::now();
    assert!(looks.came().await.is_err());
    assert!(began.elapsed() < Duration::from_millis(2500));
    assert!(friend.sees(&one).await.is_err(), "nor before it");
}

/// The friend hears that on another stream, which can be later.
#[tokio::test]
async fn a_server_that_is_not_offered_any_more_is_another_offer() {
    let door = TestDoor::with(vec![tcp(25565)]);
    let host = open(&door).await;
    let friend = join(2, &door, &host).await;
    let one = card("one", vec![tcp(25565)]);
    *door.came.lock().unwrap() = Some(Comers {
        run: 1,
        port: 25565,
        from: Default::default(),
    });
    let offered = told(vec![one.clone()]);
    // While it is looked at.
    let looks = friend.sees(&one).await.unwrap().unwrap();
    door.told.send_replace(told(vec![]));
    assert_eq!(looks.came().await.unwrap(), None);
    // Before.
    assert!(friend.sees(&one).await.unwrap().is_none());
    // While the table is read for the first time.
    door.told.send_replace(offered);
    *door.slow_table.lock().unwrap() = Duration::from_millis(500);
    let goes = async {
        sleep(Duration::from_millis(200)).await;
        door.told.send_replace(told(vec![]));
    };
    let (looks, ()) = tokio::join!(friend.sees(&one), goes);
    assert!(looks.unwrap().is_none());
}

/// That is no word of another offer: the launcher goes by what it knows then.
#[tokio::test]
async fn where_the_offer_cannot_be_read_nothing_is_said_of_it() {
    let door = TestDoor::with(vec![tcp(25565)]);
    let host = open(&door).await;
    let friend = join(2, &door, &host).await;
    let one = card("one", vec![tcp(25565)]);
    *door.came.lock().unwrap() = Some(Comers {
        run: 1,
        port: 25565,
        from: Default::default(),
    });
    door.unread.store(true, Ordering::SeqCst);
    assert!(friend.sees(&one).await.is_err());
    door.unread.store(false, Ordering::SeqCst);
    let looks = friend.sees(&one).await.unwrap().unwrap();
    door.unread.store(true, Ordering::SeqCst);
    assert!(looks.came().await.is_err());
    door.unread.store(false, Ordering::SeqCst);

    // Or not in time.
    *door.slow_offer.lock().unwrap() = Duration::from_millis(3000);
    let began = Instant::now();
    assert!(friend.sees(&one).await.is_err());
    assert!(began.elapsed() < Duration::from_millis(2500));
}

/// The server is started anew, or gets another port, while the offer is read.
#[tokio::test]
async fn the_run_is_looked_at_after_the_offer_was_read() {
    let door = TestDoor::with(vec![tcp(25565)]);
    let host = open(&door).await;
    let friend = join(2, &door, &host).await;
    let one = card("one", vec![tcp(25565)]);
    let far = SocketAddr::from(([203, 0, 113, 9], 50000));
    let comers = |from: &[SocketAddr]| Comers {
        run: 1,
        port: 25565,
        from: from.iter().copied().collect(),
    };
    let becomes = |run, port| {
        let reachable = Reachable::new(run, None, vec![tcp(port)]);
        door.reach.lock().unwrap().insert("one".into(), reachable);
    };
    let after = async |ms, run, port| {
        sleep(Duration::from_millis(ms)).await;
        becomes(run, port);
    };
    let slow = |ms| *door.slow_offer.lock().unwrap() = Duration::from_millis(ms);
    for (run, port) in [(2, 25565), (1, 25566)] {
        becomes(1, 25565);
        *door.came.lock().unwrap() = Some(comers(&[]));
        // Right before it says that it is ready: the offer is read twice until then.
        slow(400);
        let (looks, ()) = tokio::join!(friend.sees(&one), after(600, run, port));
        assert!(looks.unwrap().is_none(), "run {run}, port {port}");

        becomes(1, 25565);
        slow(0);
        let looks = friend.sees(&one).await.unwrap().unwrap();
        *door.came.lock().unwrap() = Some(comers(&[far]));
        slow(400);
        let (came, ()) = tokio::join!(looks.came(), after(200, run, port));
        assert_eq!(came.unwrap(), None, "run {run}, port {port}");
    }
}

#[tokio::test]
async fn a_look_that_the_friend_has_given_up_is_over() {
    let door = TestDoor::with(vec![tcp(25565)]);
    let host = open(&door).await;
    let friend = join(2, &door, &host).await;
    let one = card("one", vec![tcp(25565)]);
    *door.came.lock().unwrap() = Some(Comers {
        run: 1,
        port: 25565,
        from: Default::default(),
    });
    let looks = friend.sees(&one).await.unwrap().unwrap();
    let slow = |ms| *door.slow_offer.lock().unwrap() = Duration::from_millis(ms);
    slow(900);
    let given_up = timeout(Duration::from_millis(200), looks.came()).await;
    assert!(given_up.is_err());
    slow(0);
    sleep(Duration::from_millis(200)).await;
    // One at a time: it would be refused.
    assert!(friend.sees(&one).await.unwrap().is_some());
}

/// One that was begun before the end of the second has no more time than that.
#[tokio::test]
async fn only_the_last_look_may_take_longer_than_the_second() {
    let door = TestDoor::with(vec![tcp(25565)]);
    let host = open(&door).await;
    let friend = join(2, &door, &host).await;
    let one = card("one", vec![tcp(25565)]);
    let comers = |from: &[SocketAddr]| Comers {
        run: 1,
        port: 25565,
        from: from.iter().copied().collect(),
    };
    *door.came.lock().unwrap() = Some(comers(&[]));
    let looks = friend.sees(&one).await.unwrap().unwrap();
    *door.came.lock().unwrap() = Some(comers(&[([203, 0, 113, 9], 50000).into()]));
    *door.slow_table.lock().unwrap() = Duration::from_millis(1150);
    assert!(looks.came().await.is_err());
}

/// The whole second is looked at.
#[tokio::test]
async fn who_comes_at_the_end_of_the_second_is_seen() {
    let door = TestDoor::with(vec![tcp(25565)]);
    let host = open(&door).await;
    let friend = join(2, &door, &host).await;
    let one = card("one", vec![tcp(25565)]);
    let comers = |from: &[SocketAddr]| Comers {
        run: 1,
        port: 25565,
        from: from.iter().copied().collect(),
    };
    *door.came.lock().unwrap() = Some(comers(&[]));
    let looks = friend.sees(&one).await.unwrap().unwrap();
    let comes = async {
        sleep(Duration::from_millis(920)).await;
        *door.came.lock().unwrap() = Some(comers(&[([203, 0, 113, 9], 50000).into()]));
    };
    let (came, ()) = tokio::join!(looks.came(), comes);
    assert_eq!(came.unwrap(), Some(true));
}

/// The next address of a name is asked about right after the first.
#[tokio::test]
async fn one_look_can_follow_the_other_at_once() {
    let door = TestDoor::with(vec![tcp(25565)]);
    let host = open(&door).await;
    let friend = join(2, &door, &host).await;
    let one = card("one", vec![tcp(25565)]);
    *door.came.lock().unwrap() = Some(Comers {
        run: 1,
        port: 25565,
        from: Default::default(),
    });
    for _ in 0..2 {
        let looks = friend
            .sees(&one)
            .await
            .expect("the one before is over")
            .unwrap();
        assert_eq!(looks.came().await.unwrap(), Some(false));
    }
}

/// Any other byte than those that are agreed on is no word.
#[tokio::test]
async fn a_look_that_is_answered_with_anything_else_is_none() {
    let door = TestDoor::with(vec![tcp(25565)]);
    let host = open(&door).await;
    *door.came.lock().unwrap() = Some(Comers {
        run: 1,
        port: 25565,
        from: Default::default(),
    });
    let stranger = Stranger::inside(&host, &door).await;
    let ask = Ask::Seen {
        id: "one".into(),
        offer: card("one", vec![tcp(25565)]).offer(),
    };
    let ask = ask.frame().unwrap();
    for (said, hears) in [(1, true), (0, false), (7, false)] {
        let (mut send, mut recv) = stranger.say(&ask).await;
        recv.read_exact(&mut [0; 1]).await.unwrap();
        send.write_all(&[said]).await.unwrap();
        let heard = recv.read_exact(&mut [0; 1]).await;
        assert_eq!(heard.is_ok(), hears, "{said}");
    }
}
