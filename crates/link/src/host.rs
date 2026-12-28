//! The manager's end: it lets in who has the secret, tells them of the servers, and
//! carries their game to the server.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    fs,
    net::{IpAddr, Ipv4Addr},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use async_trait::async_trait;
use iroh::{
    Endpoint,
    endpoint::{Connection, Incoming},
};
use tokio::{
    io::{AsyncReadExt, AsyncSeekExt},
    net::{TcpSocket, TcpStream, UdpSocket},
    sync::{Semaphore, watch},
    task::JoinSet,
    time::{MissedTickBehavior, interval, timeout},
};
use tokio_util::sync::CancellationToken;

use crate::{
    carry::{pipe, read_datagram},
    invite::Secret,
    net::{CLOSED, Key, MAX_STREAMS, Net, NetError, NetResult, Side, Stream, WINDOW},
    pace::Pace,
    udp::Datagrams,
    words::{Ask, Pack, Port, Proto, Told},
};

/// How many friends are in at once.
pub const MAX_FRIENDS: usize = 64;
/// How many connections there are that have not shown the secret. One more puts out
/// the oldest: who has the secret shows it at once.
const MAX_STRANGERS: usize = 32;
/// For how long a stranger may take, and a friend to say what a stream is for.
const PATIENCE: Duration = Duration::from_secs(5);
/// For how long a server on this PC may take to answer the knock.
const KNOCK: Duration = Duration::from_secs(5);
/// How many friends' addresses are kept. Whoever has the link can make new keys
/// without end.
const MAX_KEPT: usize = 4096;
/// The longest ask. An id and a SHA-512 are all there is in one.
const MAX_ASK: usize = 4096;
/// How much of a file is sent at a time.
const PIECE: usize = 16 << 10;
/// How often it is asked whether datagrams may still go to a server.
const LOOK: Duration = Duration::from_secs(1);
/// The game goes before the files within a connection.
const GAME_FIRST: i32 = 1;

/// What the manager answers, of the servers that friends may see. All but `pack`
/// and `bytes` are called where nothing may wait.
#[async_trait]
pub trait Door: Send + Sync {
    /// The one in the link that holds now.
    fn secret(&self) -> Secret;
    fn servers(&self) -> watch::Receiver<Told>;
    /// `None` if there is no such server, or its list cannot be made.
    async fn pack(&self, id: &str) -> Option<Pack>;
    /// Only a file that is on a list and `Source::Host`. It may read the disk.
    fn bytes(&self, sha512: [u8; 64]) -> Option<fs::File>;
    /// The game and the extra ports that are on. `None` for a server that does not
    /// run. Asked anew for each connection.
    fn ports(&self, id: &str) -> Option<Reachable>;
    /// The address of each friend, as they were kept. Asked once, by `Host::open`.
    fn addresses(&self) -> HashMap<[u8; 32], Ipv4Addr>;
    /// To be stored for the next `addresses`, so that a ban by address still meets
    /// the same friend after the manager was started anew.
    fn keep_address(&self, friend: [u8; 32], address: Ipv4Addr);
}

/// Where friends come to on this PC.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reachable {
    at: IpAddr,
    ports: Vec<Port>,
}

impl Reachable {
    /// `server_ip` is what the server listens on, `None` for every address.
    pub fn new(server_ip: Option<IpAddr>, ports: Vec<Port>) -> Reachable {
        let at = server_ip.map(|ip| ip.to_canonical());
        let at = at.filter(|ip| !ip.is_unspecified());
        Reachable {
            at: at.unwrap_or(Ipv4Addr::LOCALHOST.into()),
            ports,
        }
    }

    /// Whether the server sees each friend at an address of their own. Where it does
    /// not, a ban by address would shut all of them out.
    pub fn bans_by_address(&self) -> bool {
        self.at.is_ipv4() && self.at.is_loopback()
    }

    /// Where a friend's connection comes from. For a server at another address of
    /// this PC, that same address: Windows takes no other there. And an address that
    /// is not this PC's cannot be come from, so nothing ever goes to another PC.
    fn source(&self, friend: Ipv4Addr) -> IpAddr {
        if self.bans_by_address() {
            friend.into()
        } else {
            self.at
        }
    }
}

/// Runs until it is closed or dropped.
pub struct Host {
    house: Arc<House>,
    endpoint: Endpoint,
    stop: CancellationToken,
    /// Ended with this, and with it all it has started.
    tasks: JoinSet<()>,
}

impl Host {
    pub async fn open(key: Key, door: Arc<dyn Door>, net: Net) -> NetResult<Host> {
        let endpoint = net.endpoint(&key, Side::Host).await?;
        let house = Arc::new(House::new(door));
        let stop = CancellationToken::new();
        let mut tasks = JoinSet::new();
        tasks.spawn(receive(house.clone(), endpoint.clone(), stop.clone()));
        Ok(Host {
            house,
            endpoint,
            stop,
            tasks,
        })
    }

    /// How many are in.
    pub fn friends(&self) -> watch::Receiver<usize> {
        self.house.count.subscribe()
    }

    /// Throws everybody out. They are back at once unless the secret is another by
    /// then. Not to be called under a lock that `Door::secret` takes.
    pub fn cut_all(&self) {
        let (strangers, friends) = {
            let mut rooms = self.house.rooms.lock().unwrap();
            let friends = std::mem::take(&mut rooms.friends);
            self.house.count.send_replace(0);
            (std::mem::take(&mut rooms.strangers), friends)
        };
        let count = friends.len();
        strangers.iter().for_each(|(_, cut)| cut.cancel());
        friends.values().for_each(|friend| friend.cut.cancel());
        tracing::info!(count, "every friend was cut off");
    }

    /// What this PC's line was measured to send, in bytes in a second. Files stay
    /// below it while somebody plays.
    pub fn line_measured(&self, bytes_per_second: u64) {
        self.house.pace.measured(bytes_per_second);
    }

    /// The port it listens on, for `Net::Here`.
    pub fn port(&self) -> u16 {
        let sockets = self.endpoint.bound_sockets();
        sockets.first().map_or(0, |at| at.port())
    }

    /// Takes leave of every friend, so that they know at once, and leaves no port
    /// open: iroh lets go of its own a moment after this returns.
    pub async fn close(mut self) {
        self.stop.cancel();
        while self.tasks.join_next().await.is_some() {}
        self.endpoint.close().await;
    }
}

struct House {
    door: Arc<dyn Door>,
    pace: Pace,
    /// How many games are carried.
    games: AtomicUsize,
    count: watch::Sender<usize>,
    rooms: Mutex<Rooms>,
}

struct Rooms {
    /// Each connection that has not shown the secret, the oldest first.
    strangers: VecDeque<(u64, CancellationToken)>,
    friends: HashMap<[u8; 32], Friend>,
    /// Of every friend there was, up to `MAX_KEPT`, and of those who are in.
    addresses: HashMap<[u8; 32], Ipv4Addr>,
}

struct Friend {
    /// Of the connection.
    number: u64,
    cut: CancellationToken,
    /// Whether the address is forgotten when the friend leaves.
    passing: bool,
}

impl House {
    fn new(door: Arc<dyn Door>) -> House {
        let mut addresses = door.addresses();
        addresses.retain(|_, address| is_friends(*address));
        House {
            door,
            pace: Pace::new(),
            games: AtomicUsize::new(0),
            count: watch::Sender::new(0),
            rooms: Mutex::new(Rooms {
                strangers: VecDeque::new(),
                friends: HashMap::new(),
                addresses,
            }),
        }
    }

    fn knocks(&self, number: u64, cut: CancellationToken) {
        let mut rooms = self.rooms.lock().unwrap();
        rooms.strangers.push_back((number, cut));
        if rooms.strangers.len() > MAX_STRANGERS
            && let Some((_, oldest)) = rooms.strangers.pop_front()
        {
            oldest.cancel();
        }
    }

    fn is_no_stranger(&self, number: u64) {
        let mut rooms = self.rooms.lock().unwrap();
        rooms.strangers.retain(|(other, _)| *other != number);
    }

    /// The seat of one who has shown `secret`. `None` if it does not hold, or all
    /// seats are taken.
    fn seat(
        self: &Arc<Self>,
        id: [u8; 32],
        number: u64,
        secret: Secret,
        cut: &CancellationToken,
    ) -> Option<Seat> {
        let (address, new) = {
            let mut rooms = self.rooms.lock().unwrap();
            // Under the lock that `cut_all` takes after the secret was changed: so
            // one with the old secret is not let in, or is among those cut off.
            if secret != self.door.secret() {
                return None;
            }
            if rooms.friends.len() >= MAX_FRIENDS && !rooms.friends.contains_key(&id) {
                return None;
            }
            let known = rooms.addresses.contains_key(&id);
            let address = address_of(id, &rooms.addresses);
            let stays = rooms.addresses.len() < MAX_KEPT;
            rooms.addresses.insert(id, address);
            let before = rooms.friends.get(&id);
            let passing = before.map_or(!known && !stays, |friend| friend.passing);
            let friend = Friend {
                number,
                cut: cut.clone(),
                passing,
            };
            // The same friend again, whose line broke: the old one is of no use.
            if let Some(before) = rooms.friends.insert(id, friend) {
                before.cut.cancel();
            }
            self.count.send_replace(rooms.friends.len());
            (address, !known && stays)
        };
        if new {
            self.door.keep_address(id, address);
        }
        Some(Seat {
            house: self.clone(),
            id,
            number,
            address,
        })
    }

    /// Whether anybody plays on any server, also by a way that is not this one.
    fn is_played(&self, servers: &watch::Receiver<Told>) -> bool {
        self.games.load(Ordering::Relaxed) > 0
            || servers.borrow().servers.iter().any(|card| card.online > 0)
    }

    /// Where a friend may go, if the server has the port at this moment.
    fn way(&self, id: &str, number: u16, proto: Proto) -> Option<Reachable> {
        let reachable = self.door.ports(id)?;
        let port = Port { number, proto };
        reachable.ports.contains(&port).then_some(reachable)
    }
}

/// Given back when it is dropped.
struct Seat {
    house: Arc<House>,
    id: [u8; 32],
    number: u64,
    address: Ipv4Addr,
}

impl Drop for Seat {
    fn drop(&mut self) {
        let mut rooms = self.house.rooms.lock().unwrap();
        let theirs = rooms.friends.get(&self.id);
        // Not that of a later connection of the same friend.
        if theirs.is_some_and(|friend| friend.number == self.number)
            && let Some(friend) = rooms.friends.remove(&self.id)
        {
            if friend.passing {
                rooms.addresses.remove(&self.id);
            }
            self.house.count.send_replace(rooms.friends.len());
        }
    }
}

async fn receive(house: Arc<House>, endpoint: Endpoint, stop: CancellationToken) {
    let mut connections = JoinSet::new();
    let mut number = 0;
    loop {
        let incoming = tokio::select! {
            () = stop.cancelled() => break,
            Some(_) = connections.join_next() => continue,
            incoming = endpoint.accept() => match incoming {
                Some(incoming) => incoming,
                None => break,
            },
        };
        number += 1;
        let cut = stop.child_token();
        house.knocks(number, cut.clone());
        connections.spawn(connection(house.clone(), incoming, number, cut));
    }
    // Each says goodbye.
    while connections.join_next().await.is_some() {}
}

async fn connection(house: Arc<House>, incoming: Incoming, number: u64, cut: CancellationToken) {
    let met = tokio::select! {
        () = cut.cancelled() => None,
        met = timeout(PATIENCE, meet(incoming)) => met.ok().flatten(),
    };
    house.is_no_stranger(number);
    // Put out without a word, whatever it was. A connection that is dropped closes
    // just as `close` does with `CLOSED`.
    let Some((connection, secret, first)) = met else {
        return;
    };
    let id = *connection.remote_id().as_bytes();
    let Some(seat) = house.seat(id, number, secret, &cut) else {
        return;
    };
    tracing::info!(friends = *house.count.borrow(), "a friend is connected");
    serve(&seat, &connection, first, &cut).await;
    connection.close(CLOSED, b"");
    drop(seat);
    tracing::info!(friends = *house.count.borrow(), "a friend is gone");
}

/// What a stranger shows, before it is looked at. The rest of the first stream is
/// as every other.
async fn meet(incoming: Incoming) -> Option<(Connection, Secret, Stream)> {
    let connection = incoming.accept().ok()?.await.ok()?;
    let mut first = Stream::new(connection.accept_bi().await.ok()?);
    let mut shown = [0; 32];
    first.recv.read_exact(&mut shown).await.ok()?;
    Some((connection, Secret::new(shown), first))
}

async fn serve(seat: &Seat, connection: &Connection, first: Stream, cut: &CancellationToken) {
    connection.set_receive_window(WINDOW.into());
    connection.set_max_concurrent_bi_streams(MAX_STREAMS.into());
    let datagrams = Datagrams::new(connection.clone());
    let guest = Arc::new(Guest {
        house: seat.house.clone(),
        address: seat.address,
        datagrams: datagrams.clone(),
        long: Semaphore::new(1),
    });
    let mut streams = JoinSet::new();
    streams.spawn(guest.clone().answer(first));
    let accept = async {
        loop {
            tokio::select! {
                Some(_) = streams.join_next() => {}
                stream = connection.accept_bi() => match stream {
                    Ok(stream) => {
                        streams.spawn(guest.clone().answer(Stream::new(stream)));
                    }
                    Err(_) => break,
                },
            }
        }
    };
    tokio::select! {
        () = cut.cancelled() => {}
        () = accept => {}
        () = datagrams.run() => {}
    }
    // Nothing goes on behind a friend who is gone.
    streams.shutdown().await;
}

/// A friend who is in, for the streams.
struct Guest {
    house: Arc<House>,
    address: Ipv4Addr,
    datagrams: Arc<Datagrams>,
    /// A list can be of megabytes. A friend has one at a time in the memory, however
    /// many they ask for and do not read.
    long: Semaphore,
}

impl Guest {
    /// One stream. Whatever is wrong with it ends it alone; the friend is not told
    /// what.
    async fn answer(self: Arc<Self>, mut stream: Stream) {
        let Ok(Ok(Some(body))) = timeout(PATIENCE, stream.body(MAX_ASK)).await else {
            return;
        };
        let Ok(ask) = Ask::read(&body) else {
            return;
        };
        drop(body);
        let done = match ask {
            Ask::Servers => self.servers(stream).await,
            Ask::Watch => self.watch(stream).await,
            Ask::Pack { id } => self.pack(stream, &id).await,
            Ask::Bytes { sha512, from } => self.bytes(stream, sha512, from).await,
            Ask::Game { id, port } => self.game(stream, &id, port).await,
            Ask::Udp { id, port } => self.udp(stream, &id, port).await,
        };
        if let Err(NetError::Words(error)) = done {
            // It says what kind of thing is wrong, never what was in it.
            tracing::warn!(%error, "a list cannot be sent to friends");
        }
    }

    async fn servers(&self, mut stream: Stream) -> NetResult<()> {
        let told = self.house.door.servers();
        self.tell(&mut stream, &told).await?;
        stream.end();
        Ok(())
    }

    async fn watch(&self, mut stream: Stream) -> NetResult<()> {
        let mut told = self.house.door.servers();
        loop {
            told.mark_unchanged();
            self.tell(&mut stream, &told).await?;
            let stopped = stream.send.stopped();
            tokio::select! {
                changed = told.changed() => changed.map_err(|_| NetError::NotThere)?,
                _ = stopped => return Ok(()),
            }
        }
    }

    async fn tell(&self, stream: &mut Stream, told: &watch::Receiver<Told>) -> NetResult<()> {
        let _one = self.long.acquire().await;
        let frame = told.borrow().frame()?;
        send(stream, &frame).await
    }

    async fn pack(&self, mut stream: Stream, id: &str) -> NetResult<()> {
        let _one = self.long.acquire().await;
        let pack = self.house.door.pack(id).await.ok_or(NetError::NotThere)?;
        send(&mut stream, &pack.frame()?).await?;
        stream.end();
        Ok(())
    }

    /// One byte that it comes, and then the file.
    async fn bytes(&self, mut stream: Stream, sha512: [u8; 64], from: u64) -> NetResult<()> {
        let door = self.house.door.clone();
        let file = tokio::task::spawn_blocking(move || door.bytes(sha512)).await;
        let mut file = tokio::fs::File::from_std(file.ok().flatten().ok_or(NetError::NotThere)?);
        // As long as it is now: one that grows would not have the hash.
        let length = file.metadata().await?.len();
        let mut left = length.checked_sub(from).ok_or(NetError::NotThere)?;
        file.seek(std::io::SeekFrom::Start(from)).await?;
        send(&mut stream, &[1]).await?;
        let servers = self.house.door.servers();
        let mut piece = vec![0; PIECE];
        while left > 0 {
            let most = left.min(PIECE as u64) as usize;
            let read = file.read(&mut piece[..most]).await?;
            if read == 0 {
                return Err(NetError::NotThere);
            }
            if self.house.is_played(&servers) {
                self.house.pace.take(read).await;
            }
            send(&mut stream, &piece[..read]).await?;
            left -= read as u64;
        }
        stream.end();
        Ok(())
    }

    async fn game(&self, stream: Stream, id: &str, port: u16) -> NetResult<()> {
        let way = self.house.way(id, port, Proto::Tcp);
        let way = way.ok_or(NetError::NotThere)?;
        let _game = Game::begin(&self.house);
        stream.send.set_priority(GAME_FIRST).ok();
        let server = timeout(KNOCK, connect(&way, self.address, port)).await;
        let server = server.map_err(|_| NetError::NotThere)??;
        pipe(server, stream).await;
        Ok(())
    }

    /// After the ask comes the number of the flow; one byte answers that it is open.
    async fn udp(&self, mut stream: Stream, id: &str, port: u16) -> NetResult<()> {
        let mut number = [0; 2];
        let read = timeout(PATIENCE, stream.recv.read_exact(&mut number)).await;
        read.map_err(|_| NetError::NotThere)?
            .map_err(|_| NetError::Away)?;
        let number = u16::from_be_bytes(number);
        let way = self.house.way(id, port, Proto::Udp);
        let way = way.ok_or(NetError::NotThere)?;
        let mut flow = self.datagrams.open(number).ok_or(NetError::NotThere)?;
        let socket = UdpSocket::bind((way.source(self.address), 0)).await?;
        socket.connect((way.at, port)).await?;
        send(&mut stream, &[1]).await?;

        let mut look = interval(LOOK);
        look.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let mut more = [0; 1];
        loop {
            tokio::select! {
                Some(datagram) = flow.next() => {
                    // The server's port can be closed for a moment.
                    socket.send(&datagram).await.ok();
                }
                datagram = read_datagram(&socket) => flow.send(&datagram),
                // The number belongs to another program once the server has stopped.
                _ = look.tick() => {
                    if self.house.way(id, port, Proto::Udp).as_ref() != Some(&way) {
                        return Ok(());
                    }
                }
                // The friend says nothing more here: this is its end.
                _ = stream.recv.read(&mut more) => return Ok(()),
            }
        }
    }
}

async fn send(stream: &mut Stream, bytes: &[u8]) -> NetResult<()> {
    let sent = stream.send.write_all(bytes).await;
    sent.map_err(|_| NetError::Away)
}

async fn connect(way: &Reachable, friend: Ipv4Addr, port: u16) -> NetResult<TcpStream> {
    let socket = match way.at {
        IpAddr::V4(_) => TcpSocket::new_v4()?,
        IpAddr::V6(_) => TcpSocket::new_v6()?,
    };
    socket.bind((way.source(friend), 0).into())?;
    Ok(socket.connect((way.at, port).into()).await?)
}

/// Counted as long as it lives.
struct Game<'a>(&'a House);

impl Game<'_> {
    fn begin(house: &House) -> Game<'_> {
        house.games.fetch_add(1, Ordering::Relaxed);
        Game(house)
    }
}

impl Drop for Game<'_> {
    fn drop(&mut self) {
        self.0.games.fetch_sub(1, Ordering::Relaxed);
    }
}

/// How many addresses friends can have: 127.x.y.z, with x and z from 1 on and z up
/// to 254. So never 127.0.0.z, which the PC itself comes from.
const ADDRESSES: u32 = 255 * 256 * 254;

/// The address a friend comes to the server from: the one in `taken`, or the one
/// that `id` gives, or the next that nobody has.
pub fn address_of(id: [u8; 32], taken: &HashMap<[u8; 32], Ipv4Addr>) -> Ipv4Addr {
    if let Some(address) = taken.get(&id) {
        return *address;
    }
    let others: HashSet<Ipv4Addr> = taken.values().copied().collect();
    let start = u32::from_be_bytes([id[0], id[1], id[2], id[3]]) % ADDRESSES;
    let mut each = (start..ADDRESSES).chain(0..start).map(|at| {
        let (rest, z) = (at / 254, at % 254 + 1);
        Ipv4Addr::new(127, (rest / 256 + 1) as u8, (rest % 256) as u8, z as u8)
    });
    // There are more than anybody keeps.
    each.find(|address| !others.contains(address))
        .unwrap_or(Ipv4Addr::new(127, 1, 0, 1))
}

/// Whether `address_of` could have given it.
fn is_friends(address: Ipv4Addr) -> bool {
    let [first, x, _, z] = address.octets();
    first == 127 && x != 0 && (1..=254).contains(&z)
}

#[cfg(test)]
mod tests;
