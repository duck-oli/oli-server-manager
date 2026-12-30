use super::*;

struct Kept(Mutex<HashMap<[u8; 32], Ipv4Addr>>);

#[async_trait]
impl Door for Kept {
    fn secret(&self) -> Secret {
        Secret::new([0; 32])
    }

    fn servers(&self, _: [u8; 32], _: u64) -> watch::Receiver<Told> {
        unreachable!()
    }

    fn me(&self, _: [u8; 32], _: u64, _: u64, _: Option<&Player>) {}

    async fn reaches(&self, _: &str, _: u64, _: SocketAddr, _: SocketAddr, _: Proto) -> bool {
        true
    }

    async fn pack(&self, _: &str) -> Option<Pack> {
        None
    }

    fn bytes(&self, _: [u8; 64]) -> Option<(fs::File, String)> {
        None
    }

    async fn shows(&self, _: &str) -> bool {
        true
    }

    fn ports(&self, _: &str) -> Option<Reachable> {
        None
    }

    fn addresses(&self) -> HashMap<[u8; 32], Ipv4Addr> {
        self.0.lock().unwrap().clone()
    }

    fn keep_address(&self, friend: [u8; 32], address: Ipv4Addr) {
        self.0.lock().unwrap().insert(friend, address);
    }
}

fn id(number: u32) -> [u8; 32] {
    let mut id = [0; 32];
    id[..4].copy_from_slice(&number.to_be_bytes());
    id
}

fn house(kept: usize) -> (Arc<House>, Arc<Kept>) {
    let mut table = HashMap::new();
    for number in 0..kept as u32 {
        let address = address_of(id(number), &HashMap::new());
        table.insert(id(number), address);
    }
    let kept = Arc::new(Kept(Mutex::new(table)));
    (Arc::new(House::new(kept.clone(), Arc::default())), kept)
}

fn sit(house: &Arc<House>, id: [u8; 32]) -> Option<Seat> {
    let cut = CancellationToken::new();
    house.seat(id, Secret::new([0; 32]), &cut)
}

#[test]
fn an_address_is_the_friends_own() {
    let none = HashMap::new();
    let first = address_of(id(0), &none);
    assert_eq!(first, Ipv4Addr::new(127, 1, 0, 1));
    let last = address_of(id(ADDRESSES - 1), &none);
    assert_eq!(last, Ipv4Addr::new(127, 255, 255, 254));
    for number in (0..u32::MAX - 70_000).step_by(65_537) {
        assert!(is_friends(address_of(id(number), &none)), "{number}");
    }

    // Two whose numbers give the same: the second gets the next, and keeps it.
    let mut other = id(0);
    other[31] = 1;
    let mut taken = HashMap::from([(id(0), first)]);
    assert_eq!(address_of(id(0), &taken), first);
    let second = address_of(other, &taken);
    assert_eq!(second, Ipv4Addr::new(127, 1, 0, 2));
    taken.remove(&id(0));
    taken.insert(other, first);
    assert_eq!(address_of(other, &taken), first);
    // After the last comes the first.
    let mut other = id(ADDRESSES - 1);
    other[31] = 1;
    let taken = HashMap::from([(id(ADDRESSES - 1), last)]);
    assert_eq!(address_of(other, &taken), first);
}

#[test]
fn the_table_of_addresses_has_an_end() {
    let (house, kept) = house(MAX_KEPT - 1);
    let last = sit(&house, id(1_000_000)).unwrap();
    assert_eq!(kept.0.lock().unwrap().len(), MAX_KEPT);
    // One more has an address while they are in, which nobody else gets.
    let more = sit(&house, id(2_000_000)).unwrap();
    let mut same = id(2_000_000);
    same[31] = 1;
    let another = sit(&house, same).unwrap();
    assert_ne!(more.address, another.address);
    // Again by the same friend, before the old one is gone.
    let again = sit(&house, id(2_000_000)).unwrap();
    assert_eq!(again.address, more.address);
    drop(more);
    assert_eq!(house.rooms.lock().unwrap().addresses.len(), MAX_KEPT + 2);
    drop((again, another, last));
    assert_eq!(house.rooms.lock().unwrap().addresses.len(), MAX_KEPT);
    assert_eq!(kept.0.lock().unwrap().len(), MAX_KEPT);
    assert_eq!(*house.count.borrow(), 0);
}

#[test]
fn cutting_all_forgets_the_addresses_that_do_not_stay() {
    let (house, _kept) = house(MAX_KEPT);
    let one = sit(&house, id(1_000_000)).unwrap();
    let two = sit(&house, id(2_000_000)).unwrap();
    assert_eq!(house.rooms.lock().unwrap().addresses.len(), MAX_KEPT + 2);
    house.cut_all();
    assert_eq!(house.rooms.lock().unwrap().addresses.len(), MAX_KEPT);
    drop((one, two));
    assert_eq!(house.rooms.lock().unwrap().addresses.len(), MAX_KEPT);
}

#[test]
fn a_store_gives_each_address_once_and_not_more_than_are_kept() {
    let same = Ipv4Addr::new(127, 3, 0, 3);
    let mut kept = HashMap::from([(id(3), same), (id(4), same)]);
    let house = House::new(Arc::new(Kept(Mutex::new(kept.clone()))), Arc::default());
    // Always the same of the two.
    let rooms = house.rooms.lock().unwrap();
    assert_eq!(rooms.addresses, HashMap::from([(id(3), same)]));
    drop(rooms);
    for number in 10..2 * MAX_KEPT as u32 {
        kept.insert(id(number), address_of(id(number), &HashMap::new()));
    }
    let house = House::new(Arc::new(Kept(Mutex::new(kept))), Arc::default());
    assert_eq!(house.rooms.lock().unwrap().addresses.len(), MAX_KEPT);
}

#[test]
fn an_address_that_no_friend_has_is_not_taken_from_the_store() {
    let kept = HashMap::from([
        (id(1), Ipv4Addr::new(127, 0, 0, 1)),
        (id(2), Ipv4Addr::new(192, 168, 0, 2)),
        (id(3), Ipv4Addr::new(127, 3, 0, 3)),
    ]);
    let house = House::new(Arc::new(Kept(Mutex::new(kept))), Arc::default());
    let rooms = house.rooms.lock().unwrap();
    assert_eq!(rooms.addresses.len(), 1);
    assert!(rooms.addresses.contains_key(&id(3)));
}

#[test]
fn what_a_server_listens_on_says_where_friends_come_from() {
    let friend = Ipv4Addr::new(127, 5, 6, 7);
    let of = |ip: &str| Reachable::new(1, ip.parse().ok(), vec![]);
    for (server_ip, at, source, bans) in [
        ("", "127.0.0.1", "127.5.6.7", true),
        ("0.0.0.0", "127.0.0.1", "127.5.6.7", true),
        ("::", "127.0.0.1", "127.5.6.7", true),
        ("::ffff:127.0.0.1", "127.0.0.1", "127.5.6.7", true),
        ("127.0.0.2", "127.0.0.2", "127.5.6.7", true),
        ("192.168.0.2", "192.168.0.2", "192.168.0.2", false),
        ("::1", "::1", "::1", false),
    ] {
        let way = of(server_ip);
        assert_eq!(way.at.to_string(), at);
        assert_eq!(super::source(way.at, friend).to_string(), source);
        assert_eq!(way.bans_by_address(), bans, "{server_ip}");
    }
}

#[tokio::test(start_paused = true)]
async fn whether_the_ports_are_free_is_said_as_it_was_seen() {
    let began = Instant::now();
    let mut looks = 0;
    let soon = released(|| {
        looks += 1;
        Ok(looks < 5)
    });
    assert_eq!(soon.await, Released::Free);
    assert_eq!(released(|| Err(owner::Unknown)).await, Released::Unknown);
    assert!(began.elapsed() < Duration::from_millis(50));
    assert_eq!(released(|| Ok(true)).await, Released::Held);
    assert!(began.elapsed() < Duration::from_millis(1100));
}

#[tokio::test(start_paused = true)]
async fn what_is_sent_to_a_server_ends_when_it_has_stopped() {
    // The door knows of no server.
    let (house, _kept) = house(0);
    let way = Way {
        id: "one".into(),
        port: Port {
            number: 1,
            proto: Proto::Udp,
        },
        run: 1,
        at: Ipv4Addr::LOCALHOST.into(),
    };
    let looked = Instant::now();
    let stuck = house.while_it_holds(&way, looked, std::future::pending::<()>());
    let ended = timeout(Duration::from_secs(5), stuck).await;
    assert_eq!(ended.expect("it is still sent"), None);
    assert!(looked.elapsed() <= Duration::from_millis(1010));
    // What goes at once is not asked for.
    let sent = house.while_it_holds(&way, Instant::now(), async { 5 });
    assert_eq!(sent.await, Some(5));
}

/// All of a reading, and how long each piece of it was.
async fn read_all(house: &House, reading: &mut Reading, length: usize) -> (Vec<u8>, Vec<usize>) {
    let (mut whole, mut pieces) = (Vec::new(), Vec::new());
    while whole.len() < length {
        let piece = reading.next(house).await.unwrap();
        pieces.push(piece.len());
        whole.extend_from_slice(piece);
    }
    (whole, pieces)
}

#[tokio::test]
async fn a_file_is_read_in_few_jobs_and_sent_in_the_same_pieces() {
    let (house, _kept) = house(0);
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("mod");
    // Four times what is read at once, two pieces and a part of one.
    let length = 4 * (64 << 10) + 2 * PIECE + 5000;
    let bytes: Vec<u8> = (0..length).map(|at| (at / 7) as u8).collect();
    fs::write(&path, &bytes).unwrap();

    let mut reading = Reading::new(fs::File::open(&path).unwrap(), length as u64);
    let (whole, pieces) = read_all(&house, &mut reading, length).await;
    assert!(whole == bytes);
    let (last, full) = pieces.split_last().unwrap();
    assert_eq!((full.len(), *last), (18, 5000));
    assert!(full.iter().all(|piece| *piece == PIECE));
    assert_eq!(reading.jobs, 5);

    // From a place in it, and not beyond what it was said to be long.
    let mut file = fs::File::open(&path).unwrap();
    file.seek(SeekFrom::Start(100)).unwrap();
    let mut reading = Reading::new(file, 20_000);
    let (whole, pieces) = read_all(&house, &mut reading, 20_000).await;
    assert!(whole == bytes[100..20_100]);
    assert_eq!((pieces, reading.jobs), (vec![PIECE, 20_000 - PIECE], 1));

    // One that has become shorter meanwhile does not come to its end.
    let mut reading = Reading::new(fs::File::open(&path).unwrap(), length as u64 + 1);
    read_all(&house, &mut reading, length).await;
    assert!(matches!(
        reading.next(&house).await,
        Err(NetError::NotThere)
    ));
}

fn knock(house: &House, number: u64, from: Source) -> CancellationToken {
    let cut = CancellationToken::new();
    house.knocks(number, from, cut.clone());
    cut
}

fn at(address: &str) -> Source {
    Source {
        at: Some(line_of(address.parse().unwrap())),
        id: None,
    }
}

fn through_relay(number: u32) -> Source {
    Source {
        at: None,
        id: Some(id(number)),
    }
}

/// Which of them were put out.
fn out(knocks: &[CancellationToken]) -> Vec<usize> {
    let all = knocks.iter().enumerate();
    let out = all.filter(|(_, cut)| cut.is_cancelled());
    out.map(|(at, _)| at).collect()
}

#[test]
fn a_source_has_few_places_before_the_secret_and_takes_none_of_another() {
    for (one, other) in [
        // All addresses of a line are one source.
        (vec!["2001:db8::1", "2001:db8::2"], "2001:db8:0:1::1"),
        (vec!["203.0.113.1", "::ffff:203.0.113.1"], "203.0.113.2"),
    ] {
        let (house, _) = house(0);
        let friend = knock(&house, 0, at(other));
        let knocks = (1..=40).map(|number| {
            let from = one[number as usize % one.len()];
            knock(&house, number, at(from))
        });
        let knocks: Vec<_> = knocks.collect();
        assert!(!friend.is_cancelled());
        assert_eq!(out(&knocks), Vec::from_iter(0..36));
    }
    // By its number where a relay hides the address.
    let (house, _) = house(0);
    let friend = knock(&house, 0, through_relay(7));
    let knocks: Vec<_> = (1..=40)
        .map(|number| knock(&house, number, through_relay(8)))
        .collect();
    assert!(!friend.is_cancelled());
    assert_eq!(out(&knocks), Vec::from_iter(0..36));
}

#[test]
fn a_number_that_comes_from_many_addresses_is_one_source() {
    let (house, _) = house(0);
    let mut knocks = vec![];
    for number in 1..=6 {
        knocks.push(knock(&house, number, at(&format!("203.0.113.{number}"))));
        house.is_called(number, id(8));
    }
    assert_eq!(out(&knocks), [0, 1]);
}

#[test]
fn where_all_places_are_taken_who_has_the_most_gives_way() {
    let (house, _) = house(0);
    let friend = knock(&house, 0, at("203.0.113.1"));
    let mut knocks = vec![];
    for number in 1..=31 {
        let from = format!("198.51.100.{}", (number - 1) / 4);
        knocks.push(knock(&house, number, at(&from)));
    }
    assert_eq!(out(&knocks), [0; 0]);
    let late = knock(&house, 32, at("203.0.113.2"));
    assert_eq!(out(&knocks), [0]);
    assert!(!friend.is_cancelled() && !late.is_cancelled());
}
