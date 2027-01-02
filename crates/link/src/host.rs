//! The manager's end: it lets in who has the secret, tells them of the servers, and
//! carries their game to the server.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    fs,
    io::{self, Read, Seek, SeekFrom},
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
    time::Duration,
};

use async_trait::async_trait;
use iroh::{
    Endpoint,
    endpoint::{Connection, Incoming, IncomingAddr},
};
use tokio::{
    net::{TcpSocket, TcpStream, UdpSocket},
    sync::{Semaphore, oneshot, watch},
    task::JoinSet,
    time::{Instant, sleep, sleep_until, timeout, timeout_at},
};
use tokio_util::{sync::CancellationToken, task::TaskTracker};

use crate::{
    carry::{AMISS, Room, datagram_comes, game_of, pipe},
    games::Games,
    invite::Secret,
    net::{
        FILE_ON_WAY, FILE_READ, FILES, GAME_FIRST, Key, MAX_STREAMS, Net, NetError, NetResult,
        Side, Stream, WINDOW,
    },
    owner,
    pace::{Backlog, OnWay, Pace},
    relayed::Relayed,
    sight::{self, Counted, Farewell, Seen, Silence},
    udp::Datagrams,
    words::{Ask, Pack, Player, Port, Proto, Told},
};

/// How many friends are in at once.
pub const MAX_FRIENDS: usize = 64;
/// How many connections there are that have not shown the secret. One more puts out
/// the oldest of whoever has the most: who has the secret shows it at once.
const MAX_STRANGERS: usize = 32;
/// How many of them are of one source. One more puts out the oldest of that source:
/// the number of this PC stays when the link is exchanged, so who had an old link
/// can knock without end.
const MAX_OF_ONE: usize = 4;
/// For how long a stranger may take, and a friend to say what a stream is for.
const PATIENCE: Duration = Duration::from_secs(5);
/// For how long a server on this PC may take to answer the knock.
const KNOCK: Duration = Duration::from_secs(5);
/// How long the ports are waited for at the end.
const RELEASE: Duration = Duration::from_secs(1);
/// How long the endpoint may take to end whole, where nobody is waited for.
const WHOLE: Duration = Duration::from_millis(300);
/// How many friends' addresses are kept. Whoever has the link can make new keys
/// without end.
const MAX_KEPT: usize = 4096;
/// The longest ask. An id and a SHA-512 are all there is in one.
const MAX_ASK: usize = 4096;
/// How much of a file is sent at a time.
const PIECE: usize = 16 << 10;
/// How much of it is read at a time, by one job that may wait for the disk: some
/// pieces, so that there are fewer jobs than pieces.
const READ: usize = 4 * PIECE;
/// How many files are looked for on the disk at once, of all friends.
const LOOKS: usize = 4;
/// How often it is asked whether what is carried may still go to its server.
const LOOK: Duration = Duration::from_secs(1);

/// How often a friend may ask in a minute who came to a server, and how long it is waited
/// between two looks.
const SEEN_A_MINUTE: usize = 8;
const MINUTE: Duration = Duration::from_secs(60);
const SEEN_AGAIN: Duration = Duration::from_millis(200);
/// How long the last look, which begins at the end of `LOOK`, may take.
const LAST_LOOK: Duration = Duration::from_millis(300);
/// For an answer of `Ask::Seen`: friends are told of another way there by now, or the run of
/// the server is over.
pub(crate) const ANOTHER: u8 = 2;

/// How long the answer to a friend who asks for a list may take, from when they ask.
#[derive(Debug, Clone, Copy)]
pub struct ListWithin {
    /// Until the list is made, with all that is waited for.
    pub made: Duration,
    /// Until the last byte of it has arrived.
    pub sent: Duration,
}

impl Default for ListWithin {
    /// A launcher gives up on one that has not come to its end in half a minute, and
    /// asks again for one that was refused.
    fn default() -> ListWithin {
        ListWithin {
            made: Duration::from_secs(20),
            sent: Duration::from_secs(27),
        }
    }
}

/// What the manager answers, of the servers that friends may see. All but `pack`,
/// `reaches` and `bytes` are called where nothing may wait.
#[async_trait]
pub trait Door: Send + Sync {
    /// The one in the link that holds now.
    fn secret(&self) -> Secret;
    /// The servers as `friend` is told of them on this connection: how they stand
    /// with each is their own. `connection` is larger for each that is let in
    /// later, and each begins with nobody said to play.
    fn servers(&self, friend: [u8; 32], connection: u64) -> watch::Receiver<Told>;
    /// Waits until there is a first list at all. Until then a friend is told none.
    async fn looked(&self) {}
    /// Who `friend` says on this connection plays on their launcher, or that
    /// nobody does.
    /// `number` is larger for each that is said on a connection, and they can
    /// come out of order.
    fn me(&self, friend: [u8; 32], connection: u64, number: u64, who: Option<&Player>);
    /// After which time a friend who asks for a list is refused.
    fn list_within(&self) -> ListWithin {
        ListWithin::default()
    }
    /// Returns once friends do not see the server any more. Who waits for its list is
    /// refused then, wherever that is by then.
    async fn withdrawn(&self, _id: &str) {
        std::future::pending().await
    }
    /// Waits for what the list of the server still lacks. It is asked before each
    /// list, and nothing of the friend's waits with it. Dropped if they do not wait
    /// any more.
    async fn ready(&self, _id: &str) {}
    /// `None` if there is no such server, or its list cannot be made. Dropped if that
    /// takes too long.
    async fn pack(&self, id: &str) -> Option<Pack>;
    /// Only a file that is on a list and `Source::Host`, and the id of the
    /// server it is given for. It may read the disk.
    fn bytes(&self, sha512: [u8; 64]) -> Option<(fs::File, String)>;
    /// Whether friends still see the server, which is there. Asked once a second
    /// while a file of it is sent.
    async fn shows(&self, id: &str) -> bool;
    /// The game and the extra ports that are on. `None` for a server that does not
    /// run. Asked anew for each connection, and once a second for each that is open.
    fn ports(&self, id: &str) -> Option<Reachable>;
    /// Whether what goes from `from` to `to`, a port of the server's, gets to
    /// the run `run` of it and to no other program. Asked as each stream is
    /// opened, once this end is connected and before a byte goes either way; it
    /// may ask Windows.
    async fn reaches(
        &self,
        id: &str,
        run: u64,
        from: SocketAddr,
        to: SocketAddr,
        proto: Proto,
    ) -> bool;
    /// Who is connected to the game's port of a server that runs, from outside of this PC.
    /// `None` where Windows does not tell. Asked some times for each `Ask::Seen`.
    async fn came(&self, _id: &str) -> Option<Comers> {
        None
    }
    /// `ServerCard::offer` of what friends are told now of a server. `None` of one that they
    /// are not told of, and an error where that cannot be told just now.
    async fn offer(&self, _id: &str) -> NetResult<Option<u64>> {
        Ok(None)
    }
    /// The address of each friend, as they were kept. Asked once, by `Host::open`.
    fn addresses(&self) -> HashMap<[u8; 32], Ipv4Addr>;
    /// To be stored for the next `addresses`, so that a ban by address still meets
    /// the same friend after the manager was started anew.
    fn keep_address(&self, friend: [u8; 32], address: Ipv4Addr);
}

/// Who is connected to the game's port of a server, as Windows tells it at one moment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Comers {
    pub run: u64,
    pub port: u16,
    /// The far ends that are not of this PC.
    pub from: HashSet<SocketAddr>,
}

/// Where friends come to on this PC.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reachable {
    run: u64,
    at: IpAddr,
    ports: Vec<Port>,
}

impl Reachable {
    /// `run` is another number each time the server is started: what was carried to
    /// the run before ends. `server_ip` is what the server listens on, `None` for
    /// every address.
    pub fn new(run: u64, server_ip: Option<IpAddr>, ports: Vec<Port>) -> Reachable {
        let at = server_ip.map(|ip| ip.to_canonical());
        let at = at.filter(|ip| !ip.is_unspecified());
        Reachable {
            run,
            at: at.unwrap_or(Ipv4Addr::LOCALHOST.into()),
            ports,
        }
    }

    /// Whether the server sees each friend at an address of their own. Where it does
    /// not, a ban by address would shut all of them out.
    pub fn bans_by_address(&self) -> bool {
        is_apart(self.at)
    }

    /// The port that the game goes to.
    pub fn game(&self) -> Option<u16> {
        game_of(&self.ports).map(|port| port.number)
    }

    /// The address of this PC that what is carried goes to.
    pub fn at(&self) -> IpAddr {
        self.at
    }
}

/// Runs until it is closed or dropped.
pub struct Host {
    house: Arc<House>,
    moves: Arc<AtomicU64>,
    endpoint: Endpoint,
    stop: CancellationToken,
    /// Ended with this, and with it all it has started.
    tasks: JoinSet<()>,
}

impl Host {
    pub async fn open(key: Key, door: Arc<dyn Door>, net: Net) -> NetResult<Host> {
        Host::open_with(key, door, net, Arc::default()).await
    }

    /// With who counts the games, which can be asked and shut before this is open.
    pub async fn open_with(
        key: Key,
        door: Arc<dyn Door>,
        net: Net,
        open: Arc<Games>,
    ) -> NetResult<Host> {
        let endpoint = net.endpoint(&key, Side::Host).await?;
        let stays = match &net {
            Net::Real { port, .. } => Some(*port),
            _ => None,
        };
        let house = Arc::new(House::new(door, open));
        let stop = CancellationToken::new();
        let mut tasks = JoinSet::new();
        tasks.spawn(receive(house.clone(), endpoint.clone(), stop.clone()));
        let relay = sight::tell_of_relay(endpoint.clone());
        let stopped = stop.clone();
        tasks.spawn(async move {
            stopped.run_until_cancelled_owned(relay).await;
        });
        let moves = Arc::new(AtomicU64::new(0));
        if let Some(port) = stays {
            // Any other than the one that stays is let through by no router.
            let port = Some(port).filter(|port| *port != 0 && *port == port_of(&endpoint));
            let says = sight::say_where(endpoint.clone(), port, moves.clone());
            let stopped = stop.clone();
            tasks.spawn(async move {
                stopped.run_until_cancelled_owned(says).await;
            });
        }
        Ok(Host {
            house,
            moves,
            endpoint,
            stop,
            tasks,
        })
    }

    /// How often this PC was seen from outside at another address than before. It is the
    /// one that the relays see, which need not be that of the home.
    pub fn moves(&self) -> Arc<AtomicU64> {
        self.moves.clone()
    }

    /// How many are in.
    pub fn friends(&self) -> watch::Receiver<usize> {
        self.house.count.subscribe()
    }

    /// Throws everybody out. They are back at once unless the secret is another by
    /// then. Not to be called under a lock that `Door::secret` takes.
    pub fn cut_all(&self) {
        self.house.cut_all();
    }

    /// The port it listens on, for `Net::Here`.
    pub fn port(&self) -> u16 {
        port_of(&self.endpoint)
    }

    /// Takes leave of every friend, so that they know at once, and leaves no port
    /// open. A file that is being looked for is waited for. iroh lets go of the ports
    /// in a task of its own, which is waited for up to `RELEASE`, a second: only with
    /// `Released::Free` was each of them seen to be let go.
    pub async fn close(mut self) -> Released {
        self.stop.cancel();
        while self.tasks.join_next().await.is_some() {}
        // What looks at the disk cannot be stopped. Nobody waits for it any more.
        self.house.disk.close();
        self.house.disk.wait().await;
        let sockets = self.endpoint.bound_sockets();
        self.house.farewell.heard(&self.endpoint, WHOLE).await;
        drop(self.endpoint);
        let released = released(|| owner::has_any(&sockets)).await;
        if released != Released::Free {
            tracing::warn!(?released, "a port of the connection may still be open");
        }
        released
    }
}

fn port_of(endpoint: &Endpoint) -> u16 {
    let sockets = endpoint.bound_sockets();
    let port = sockets.iter().find(|at| at.is_ipv4());
    port.map_or(0, |at| at.port())
}

/// What was seen of the ports after `Host::close`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Released {
    Free,
    /// This program still had one after `RELEASE`.
    Held,
    /// Windows does not tell, or another program has one by now.
    Unknown,
}

async fn released(mut held: impl FnMut() -> Result<bool, owner::Unknown>) -> Released {
    let end = Instant::now() + RELEASE;
    loop {
        match held() {
            Ok(false) => return Released::Free,
            Err(owner::Unknown) => return Released::Unknown,
            Ok(true) if Instant::now() >= end => return Released::Held,
            Ok(true) => sleep(Duration::from_millis(2)).await,
        }
    }
}

struct House {
    door: Arc<dyn Door>,
    pace: Pace,
    relayed: Relayed,
    /// How many games are carried.
    games: AtomicUsize,
    /// How often the last game has ended.
    play: AtomicU64,
    looks: Arc<Semaphore>,
    /// Everything that reads the disk, also for friends who are gone meanwhile.
    disk: TaskTracker,
    count: watch::Sender<usize>,
    farewell: Farewell,
    /// Who has one open.
    open: Arc<Games>,
    rooms: Mutex<Rooms>,
    /// How many were let in.
    let_in: AtomicU64,
}

struct Rooms {
    /// Each connection that has not shown the secret, the oldest first.
    strangers: VecDeque<Stranger>,
    friends: HashMap<[u8; 32], Friend>,
    /// Of every friend there was, up to `MAX_KEPT`, and of those who are in.
    addresses: HashMap<[u8; 32], Ipv4Addr>,
}

struct Stranger {
    /// Of the connection.
    number: u64,
    from: Source,
    cut: CancellationToken,
}

/// Where a connection comes from, as far as iroh tells.
#[derive(Clone, Copy, Default)]
struct Source {
    /// Not told of what comes through a relay.
    at: Option<IpAddr>,
    /// The number of the PC. Of a direct connection it is known once that stands.
    id: Option<[u8; 32]>,
}

impl Source {
    fn of(incoming: &Incoming) -> Source {
        match incoming.remote_addr() {
            IncomingAddr::Ip(from) => Source {
                at: Some(line_of(from.ip())),
                id: None,
            },
            IncomingAddr::Relay { endpoint_id, .. } => Source {
                at: None,
                id: Some(*endpoint_id.as_bytes()),
            },
            _ => Source::default(),
        }
    }

    fn is_same(&self, other: &Source) -> bool {
        let same_line = self.at.is_some() && self.at == other.at;
        same_line || self.id.is_some() && self.id == other.id
    }
}

/// The address by which one line is known: a home has 2^64 of IPv6.
fn line_of(at: IpAddr) -> IpAddr {
    match at.to_canonical() {
        IpAddr::V6(at) => Ipv6Addr::from_bits(at.to_bits() >> 64 << 64).into(),
        at => at,
    }
}

struct Friend {
    /// Of the connection.
    number: u64,
    cut: CancellationToken,
    /// Whether the address is forgotten when the friend leaves.
    passing: bool,
}

impl Rooms {
    /// Puts out a stranger if there are too many of `from`, who came last, or of all.
    fn make_room(&mut self, from: &Source) {
        let of = |from: &Source| {
            let same = self.strangers.iter().filter(|one| one.from.is_same(from));
            same.count()
        };
        let out = if of(from) > MAX_OF_ONE {
            self.strangers.iter().position(|one| one.from.is_same(from))
        } else if self.strangers.len() > MAX_STRANGERS {
            // The first of those with as many is the oldest.
            let counts = self.strangers.iter().map(|one| of(&one.from));
            let counts: Vec<usize> = counts.collect();
            let most = counts.iter().max();
            counts.iter().position(|count| Some(count) == most)
        } else {
            None
        };
        if let Some(stranger) = out.and_then(|at| self.strangers.remove(at)) {
            stranger.cut.cancel();
        }
    }
}

impl House {
    fn new(door: Arc<dyn Door>, open: Arc<Games>) -> House {
        let addresses = restored(door.addresses());
        House {
            door,
            pace: Pace::new(),
            relayed: Relayed::new(),
            games: AtomicUsize::new(0),
            play: AtomicU64::new(0),
            looks: Arc::new(Semaphore::new(LOOKS)),
            disk: TaskTracker::new(),
            count: watch::Sender::new(0),
            farewell: Farewell::default(),
            open,
            rooms: Mutex::new(Rooms {
                strangers: VecDeque::new(),
                friends: HashMap::new(),
                addresses,
            }),
            let_in: AtomicU64::new(0),
        }
    }

    fn cut_all(&self) {
        let (strangers, friends) = {
            let mut rooms = self.rooms.lock().unwrap();
            let friends = std::mem::take(&mut rooms.friends);
            for (id, _) in friends.iter().filter(|(_, friend)| friend.passing) {
                rooms.addresses.remove(id);
            }
            self.count.send_replace(0);
            (std::mem::take(&mut rooms.strangers), friends)
        };
        let count = friends.len();
        strangers.iter().for_each(|one| one.cut.cancel());
        friends.values().for_each(|friend| friend.cut.cancel());
        tracing::info!(count, "every friend was cut off");
    }

    fn knocks(&self, number: u64, from: Source, cut: CancellationToken) {
        let mut rooms = self.rooms.lock().unwrap();
        rooms.strangers.push_back(Stranger { number, from, cut });
        rooms.make_room(&from);
    }

    /// The connection of a stranger stands, by which the number of their PC is known.
    fn is_called(&self, number: u64, id: [u8; 32]) {
        let mut rooms = self.rooms.lock().unwrap();
        let known = rooms.strangers.iter_mut().find(|one| one.number == number);
        if let Some(stranger) = known {
            stranger.from.id = Some(id);
            let from = stranger.from;
            rooms.make_room(&from);
        }
    }

    fn is_no_stranger(&self, number: u64) {
        let mut rooms = self.rooms.lock().unwrap();
        rooms.strangers.retain(|one| one.number != number);
    }

    /// The seat of one who has shown `secret`. `None` if it does not hold, or all
    /// seats are taken.
    fn seat(
        self: &Arc<Self>,
        id: [u8; 32],
        secret: Secret,
        cut: &CancellationToken,
    ) -> Option<Seat> {
        let (address, new, number) = {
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
            // Beyond this end the address is only lent: the next time another friend of
            // the same number can have it, and with it a ban. That takes 4096 friends.
            let stays = rooms.addresses.len() < MAX_KEPT;
            rooms.addresses.insert(id, address);
            // Under the lock: the later of two has the larger number.
            let number = self.let_in.fetch_add(1, Ordering::SeqCst) + 1;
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
            (address, !known && stays, number)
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

    /// While anybody plays on any server, also by a way that is not this one: a number
    /// that is another after nobody did.
    fn play(&self, servers: &watch::Receiver<Told>) -> Option<u64> {
        let plays = self.games.load(Ordering::SeqCst) > 0 || is_online(servers);
        plays.then(|| self.play.load(Ordering::SeqCst))
    }

    /// Whether somebody may play who does not come over a relay, or looks at a map: then
    /// the line is kept free as ever. Who plays over a relay is among those online too.
    fn plays_elsewhere(&self, servers: &watch::Receiver<Told>) -> bool {
        let relayed = self.relayed.plays();
        let servers = servers.borrow();
        let online: u64 = servers.servers.iter().map(|card| card.online as u64).sum();
        self.games.load(Ordering::SeqCst) > relayed || online > relayed as u64
    }

    /// Where a friend may go, if the server has the port at this moment.
    fn way(&self, id: &str, number: u16, proto: Proto) -> NetResult<Way> {
        let reachable = self.door.ports(id).ok_or(NetError::NotThere)?;
        let port = Port { number, proto };
        if !reachable.ports.contains(&port) {
            return Err(NetError::NotThere);
        }
        Ok(Way {
            id: id.to_string(),
            port,
            run: reachable.run,
            at: reachable.at,
        })
    }

    /// Whether it still leads to the same run of the server. The number of a port can
    /// be another program's by now.
    fn holds(&self, way: &Way) -> bool {
        let now = self.way(&way.id, way.port.number, way.port.proto);
        now.is_ok_and(|now| now == *way)
    }

    /// Until a way does not hold any more, looked at once a second.
    async fn withdrawn(&self, way: &Way) {
        while self.holds(way) {
            sleep(LOOK).await;
        }
    }

    /// Does something that goes this way, as long as it holds. It was last looked at
    /// at `looked`.
    async fn while_it_holds<T>(
        &self,
        way: &Way,
        looked: Instant,
        work: impl Future<Output = T>,
    ) -> Option<T> {
        let withdrawn = async {
            sleep_until(looked + LOOK).await;
            self.withdrawn(way).await;
        };
        tokio::select! {
            biased;
            done = work => Some(done),
            () = withdrawn => None,
        }
    }

    /// `None` if there is no such file, or nobody waits for it any more.
    async fn look_for(&self, sha512: [u8; 64]) -> Option<(fs::File, String)> {
        let look = self.looks.clone().acquire_owned().await.ok()?;
        let (found, finds) = oneshot::channel();
        let door = self.door.clone();
        self.disk.spawn_blocking(move || {
            if !found.is_closed() {
                found.send(door.bytes(sha512)).ok();
            }
            drop(look);
        });
        finds.await.ok()?
    }

    /// Does something with a file where it holds up nothing.
    async fn on_disk<T: Send + 'static>(
        &self,
        work: impl FnOnce() -> io::Result<T> + Send + 'static,
    ) -> NetResult<T> {
        let done = self.disk.spawn_blocking(work).await;
        Ok(done.map_err(|_| NetError::NotThere)??)
    }
}

/// To one port of one run of a server.
#[derive(PartialEq)]
struct Way {
    id: String,
    port: Port,
    run: u64,
    at: IpAddr,
}

/// What was stored, if friends can have it: each address once, and not more than are
/// kept. A friend who is left out is stored anew when they come.
fn restored(stored: HashMap<[u8; 32], Ipv4Addr>) -> HashMap<[u8; 32], Ipv4Addr> {
    let count = stored.len();
    let mut stored: Vec<_> = stored.into_iter().collect();
    // So that of two with one address it is always the same who keeps it.
    stored.sort_unstable();
    let mut seen = HashSet::new();
    stored.retain(|(_, address)| is_friends(*address) && seen.insert(*address));
    stored.truncate(MAX_KEPT);
    let left_out = count - stored.len();
    if left_out > 0 {
        tracing::warn!(left_out, "stored addresses of friends are of no use");
    }
    stored.into_iter().collect()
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
        house.knocks(number, Source::of(&incoming), cut.clone());
        connections.spawn(connection(house.clone(), incoming, number, cut));
    }
    // Each says goodbye.
    while connections.join_next().await.is_some() {}
}

async fn connection(house: Arc<House>, incoming: Incoming, number: u64, cut: CancellationToken) {
    let met = tokio::select! {
        () = cut.cancelled() => None,
        met = timeout(PATIENCE, meet(&house, incoming, number)) => met.ok().flatten(),
    };
    house.is_no_stranger(number);
    // Put out without a word, whatever it was. A connection that is dropped closes
    // just as one that is taken leave of does.
    let Some((connection, secret, ask, first)) = met else {
        return;
    };
    let id = *connection.remote_id().as_bytes();
    let Some(seat) = house.seat(id, secret, &cut) else {
        return;
    };
    tracing::info!(friends = *house.count.borrow(), "a friend is connected");
    serve(&seat, &connection, (ask, first), &cut).await;
    house.farewell.say(&connection);
    drop(seat);
    tracing::info!(friends = *house.count.borrow(), "a friend is gone");
}

/// What a stranger shows, before it is looked at: the secret, and what is asked first
/// as on every other stream.
async fn meet(
    house: &House,
    incoming: Incoming,
    number: u64,
) -> Option<(Connection, Secret, Ask, Stream)> {
    let connection = incoming.accept().ok()?.await.ok()?;
    house.is_called(number, *connection.remote_id().as_bytes());
    let mut first = Stream::new(connection.accept_bi().await.ok()?);
    let mut shown = [0; 32];
    first.recv.read_exact(&mut shown).await.ok()?;
    let ask = first.body(MAX_ASK).await.ok()??;
    let ask = Ask::read(&ask).ok()?;
    Some((connection, Secret::new(shown), ask, first))
}

async fn serve(
    seat: &Seat,
    connection: &Connection,
    (ask, first): (Ask, Stream),
    cut: &CancellationToken,
) {
    connection.set_receive_window(WINDOW.into());
    connection.set_max_concurrent_bi_streams(MAX_STREAMS.into());
    let datagrams = Datagrams::new(connection.clone());
    let guest = Arc::new(Guest {
        id: seat.id,
        connection_number: seat.number,
        house: seat.house.clone(),
        address: seat.address,
        connection: connection.clone(),
        datagrams: datagrams.clone(),
        room: Mutex::default(),
        long: Semaphore::new(1),
        files: Semaphore::new(FILES),
        backlog: Backlog::new(),
        games: AtomicUsize::new(0),
        plays: Arc::default(),
        seeing: Semaphore::new(1),
        seen: Mutex::default(),
    });
    let mut streams = JoinSet::new();
    streams.spawn(guest.clone().answer(ask, first));
    let accept = async {
        loop {
            tokio::select! {
                Some(_) = streams.join_next() => {}
                stream = connection.accept_bi() => match stream {
                    Ok(stream) => {
                        streams.spawn(guest.clone().listen(Stream::new(stream)));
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
        () = guest.falls_silent() => {}
        () = guest.house.relayed.follow(seat.number, connection, &guest.plays) => {}
        () = sight::tell_of(seat.number, connection, &guest.games) => {}
    }
    // Nothing goes on behind a friend who is gone.
    streams.shutdown().await;
}

/// A friend who is in, for the streams.
struct Guest {
    /// The number of the friend's end.
    id: [u8; 32],
    /// The number of this connection among those that were let in.
    connection_number: u64,
    house: Arc<House>,
    address: Ipv4Addr,
    connection: Connection,
    datagrams: Arc<Datagrams>,
    /// What a server sends to this friend is read into it: one room for all their
    /// flows, not one for each that waits.
    room: Mutex<Room>,
    /// A list can be of megabytes. A friend has one at a time in the memory, however
    /// many they ask for and do not read.
    long: Semaphore,
    /// How many files come at a time.
    files: Semaphore,
    backlog: Backlog,
    /// How many games go over this connection.
    games: AtomicUsize,
    /// And how many of them are games: the rest goes to other ports.
    plays: Arc<AtomicUsize>,
    /// Held while it is looked who comes to a server, and when that was of late.
    seeing: Semaphore,
    seen: Mutex<VecDeque<Instant>>,
}

impl Guest {
    /// Until nothing has come for a while and no game would end with the connection:
    /// one goes on if the friend is heard again in time.
    async fn falls_silent(&self) {
        let mut silence = Silence::new();
        loop {
            let silent = silence.look(&self.connection).await;
            if silent && self.games.load(Ordering::SeqCst) == 0 {
                break;
            }
        }
    }

    /// One stream. Whatever is wrong with it ends it alone; the friend is not told
    /// what.
    async fn listen(self: Arc<Self>, mut stream: Stream) {
        let Ok(Ok(Some(body))) = timeout(PATIENCE, stream.body(MAX_ASK)).await else {
            return;
        };
        let Ok(ask) = Ask::read(&body) else {
            return;
        };
        drop(body);
        self.answer(ask, stream).await;
    }

    async fn answer(self: Arc<Self>, ask: Ask, stream: Stream) {
        let done = match ask {
            Ask::Servers | Ask::Watch => self.list(ask, stream).await,
            Ask::Pack { id } => self.pack(stream, &id).await,
            Ask::Bytes { sha512, from } => self.bytes(stream, sha512, from).await,
            Ask::Game { id, port } => self.game(stream, &id, port).await,
            Ask::Udp { id, port } => self.udp(stream, &id, port).await,
            Ask::Seen { id, offer } => self.seen(stream, &id, offer).await,
            Ask::Me { number, who } => {
                self.me(stream, number, who.as_ref());
                Ok(())
            }
        };
        if let Err(NetError::Words(error)) = done {
            // It says what kind of thing is wrong, never what was in it.
            tracing::warn!(%error, "a list cannot be sent to friends");
        }
    }

    fn me(&self, mut stream: Stream, number: u64, who: Option<&Player>) {
        let door = &self.house.door;
        door.me(self.id, self.connection_number, number, who);
        stream.end();
    }

    /// One byte that what is there is known, one of the friend that they are connected,
    /// and one whether anybody new is. That can be somebody else who came in that moment.
    /// Where friends are told of another way by now than `offer`, or of none, `ANOTHER` comes in the
    /// place of the next byte. Where it cannot be told the stream breaks off.
    async fn seen(&self, mut stream: Stream, id: &str, offer: u64) -> NetResult<()> {
        let stopped = stream.send.stopped();
        let said = tokio::select! {
            said = self.look(&mut stream, id, offer) => said?,
            // The friend does not wait for it any more.
            _ = stopped => return Ok(()),
        };
        answer(stream, said).await
    }

    /// The last byte of `seen`.
    async fn look(&self, stream: &mut Stream, id: &str, offer: u64) -> NetResult<u8> {
        let door = &self.house.door;
        if self.is_another(id, offer, None).await? {
            return Ok(ANOTHER);
        }
        // Until this returns: who hears the answer may ask for the next at once.
        let _one = self.seeing.try_acquire().map_err(|_| NetError::NotThere)?;
        {
            let mut seen = self.seen.lock().unwrap();
            seen.retain(|at| at.elapsed() < MINUTE);
            if seen.len() >= SEEN_A_MINUTE {
                return Err(NetError::NotThere);
            }
            seen.push_back(Instant::now());
        }
        let before = timeout(LOOK, door.came(id)).await.ok().flatten();
        if self.is_another(id, offer, before.as_ref()).await? {
            return Ok(ANOTHER);
        }
        let before = before.ok_or(NetError::NotThere)?;
        send(stream, &[1]).await?;
        let mut said = [0; 1];
        let connected = stream.recv.read_exact(&mut said);
        let connected = timeout(PATIENCE, connected).await;
        connected
            .map_err(|_| NetError::NotThere)?
            .map_err(|_| NetError::Away)?;
        if said != [1] {
            return Err(NetError::NotThere);
        }
        let end = Instant::now() + LOOK;
        loop {
            let is_last = Instant::now() >= end;
            let until = if is_last { end + LAST_LOOK } else { end };
            let now = timeout_at(until, door.came(id)).await;
            // One that is late says nothing, also where it has come by now.
            let is_late = now.is_err() || Instant::now() > until;
            let now = now.ok().flatten();
            let other_port = now.as_ref().is_some_and(|now| now.port != before.port);
            if other_port || self.is_another(id, offer, Some(&before)).await? {
                return Ok(ANOTHER);
            }
            if is_late && !is_last {
                continue;
            }
            let now = now.filter(|_| !is_late).ok_or(NetError::NotThere)?;
            if !now.from.is_subset(&before.from) {
                return Ok(1);
            }
            if is_last {
                return Ok(0);
            }
            sleep_until(end.min(Instant::now() + SEEN_AGAIN)).await;
        }
    }

    /// Whether friends are told of another way to the server by now than `offer`, or of none,
    /// or the run and the port of `before` are over. Without it, any run will do. An error
    /// where that cannot be told.
    async fn is_another(&self, id: &str, offer: u64, before: Option<&Comers>) -> NetResult<bool> {
        let door = &self.house.door;
        let now = timeout(LOOK, door.offer(id)).await;
        // After that was waited for, as the run can end meanwhile.
        let goes_on = door.ports(id).is_some_and(|there| {
            before.is_none_or(|before| {
                there.run == before.run && there.game().is_none_or(|port| port == before.port)
            })
        });
        if !goes_on {
            return Ok(true);
        }
        Ok(now.map_err(|_| NetError::NotThere)?? != Some(offer))
    }

    /// The servers as they are told on this connection.
    fn told(&self) -> watch::Receiver<Told> {
        self.house.door.servers(self.id, self.connection_number)
    }

    /// Asks the door whether what goes this way still gets to the server.
    async fn reaches(&self, way: &Way, from: SocketAddr) -> NetResult<()> {
        let door = &self.house.door;
        let to = (way.at, way.port.number).into();
        let reaches = door.reaches(&way.id, way.run, from, to, way.port.proto);
        reaches.await.then_some(()).ok_or(NetError::NotThere)
    }

    async fn list(&self, ask: Ask, stream: Stream) -> NetResult<()> {
        let stopped = stream.send.stopped();
        tokio::select! {
            () = self.house.door.looked() => {}
            _ = stopped => return Ok(()),
        }
        match ask {
            Ask::Watch => self.watch(stream).await,
            _ => self.servers(stream).await,
        }
    }

    async fn servers(&self, mut stream: Stream) -> NetResult<()> {
        let told = self.told();
        self.tell(&mut stream, &told).await?;
        stream.end();
        Ok(())
    }

    async fn watch(&self, mut stream: Stream) -> NetResult<()> {
        let mut told = self.told();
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
        let door = &self.house.door;
        let (within, since) = (door.list_within(), stream.since);
        let stopped = stream.send.stopped();
        // All of it, from when it was asked until the last byte is there.
        let sent = async {
            let made = async {
                door.ready(id).await;
                let one = self.long.acquire().await;
                Some((one, door.pack(id).await?))
            };
            let made = timeout_at(since + within.made, made).await;
            let (one, pack) = made.ok().flatten().ok_or(NetError::NotThere)?;
            send(&mut stream, &pack.frame()?).await?;
            drop(one);
            stream.end();
            stream.send.stopped().await.ok();
            Ok(())
        };
        let sent = tokio::select! {
            sent = timeout_at(since + within.sent, sent) => sent.unwrap_or(Err(NetError::NotThere)),
            _ = stopped => Ok(()),
            () = door.withdrawn(id) => Err(NetError::NotThere),
        };
        if sent.is_err() {
            stream.break_off();
        }
        sent
    }

    /// One byte that it comes, and then the file. The friend says how much was read, so
    /// that no more than `FILE_ON_WAY` is on its way.
    async fn bytes(&self, mut stream: Stream, sha512: [u8; 64], from: u64) -> NetResult<()> {
        let house = &self.house;
        let _file = self.files.acquire().await;
        let found = house.look_for(sha512).await;
        let (file, server) = found.ok_or(NetError::NotThere)?;
        let begin = move || {
            let mut file = file;
            // As long as it is now: one that grows would not have the hash.
            let length = file.metadata()?.len();
            file.seek(SeekFrom::Start(from))?;
            Ok((file, length))
        };
        let (file, length) = house.on_disk(begin).await?;
        let left = length.checked_sub(from).ok_or(NetError::NotThere)?;
        // Asked of the server it was opened for, not of the file: that can be
        // replaced meanwhile, and what is open is read on.
        let taken_back = async {
            loop {
                sleep(LOOK).await;
                if !house.door.shows(&server).await {
                    break;
                }
            }
        };
        let servers = self.told();
        let played = || house.play(&servers).is_some();
        // One that waits for room writes nothing, and would not see it.
        let stopped = stream.send.stopped();
        let stopped = async {
            if matches!(stopped.await, Ok(None)) {
                std::future::pending::<()>().await;
            }
        };
        let sent = tokio::select! {
            biased;
            sent = self.send_file(&mut stream, file, left) => Some(sent),
            () = stopped => None,
            () = taken_back => None,
            () = self.backlog.feel(|| Seen::of(&self.connection), played) => None,
        };
        sent.unwrap_or_else(|| {
            stream.send.reset(0u8.into()).ok();
            Err(NetError::NotThere)
        })
    }

    async fn send_file(&self, stream: &mut Stream, file: fs::File, mut left: u64) -> NetResult<()> {
        let house = &self.house;
        send(stream, &[1]).await?;
        let servers = self.told();
        let play = || house.play(&servers);
        let mut on_way = OnWay::new(&self.backlog);
        let room = house.relayed.file(self.connection_number);
        let mut reading = Reading::new(file, left);
        while left > 0 {
            while on_way.bytes() + PIECE > FILE_ON_WAY {
                let mut said = [0; 16];
                let read = stream.recv.read(&mut said).await;
                let read = read.ok().flatten().ok_or(NetError::Away)?;
                on_way.read(read * FILE_READ);
            }
            let mut rest = reading.next(house).await?;
            left -= rest.len() as u64;
            while !rest.is_empty() {
                let to = &mut stream.send;
                let line = house.plays_elsewhere(&servers).then_some(&house.pace);
                let wrote = match on_way.write_in_room(&room, line, to, rest).await {
                    Ok(None) => on_way.write(&house.pace, to, rest, play).await,
                    Ok(Some(wrote)) => Ok(wrote),
                    Err(error) => Err(error),
                };
                let wrote = wrote.map_err(|_| NetError::Away)?;
                rest = &rest[wrote..];
            }
        }
        stream.end();
        // Until all has arrived it has its part of what may be on its way.
        stream.send.stopped().await.ok();
        Ok(())
    }

    async fn game(&self, stream: Stream, id: &str, port: u16) -> NetResult<()> {
        let way = self.house.way(id, port, Proto::Tcp)?;
        stream.send.set_priority(GAME_FIRST).ok();
        let server = timeout(KNOCK, connect(&way, self.address)).await;
        let server = server.map_err(|_| NetError::NotThere)??;
        server.set_zero_linger().ok();
        // Of this very connection, before a byte goes either way.
        self.reaches(&way, server.local_addr()?).await?;
        let _game = Game::begin(&self.house, self.told());
        let _here = Counted::one(&self.games);
        // Another port of a server can be that of a map in the browser.
        let is_game = is_game(&self.told(), id, port);
        let _plays = is_game.then(|| Counted::one(&self.plays));
        let _open = match is_game {
            true => Some(
                self.house
                    .open
                    .begin(id, self.id)
                    .ok_or(NetError::NotThere)?,
            ),
            false => None,
        };
        // Asked at once again, as it took a while to get there.
        tokio::select! {
            biased;
            () = self.house.withdrawn(&way) => {}
            () = pipe(server, stream, &self.connection) => {}
        }
        Ok(())
    }

    /// After the ask comes the number of the flow; one byte answers that it is open.
    async fn udp(&self, mut stream: Stream, id: &str, port: u16) -> NetResult<()> {
        let mut number = [0; 2];
        let read = timeout(PATIENCE, stream.recv.read_exact(&mut number)).await;
        read.map_err(|_| NetError::NotThere)?
            .map_err(|_| NetError::Away)?;
        let number = u16::from_be_bytes(number);
        let way = self.house.way(id, port, Proto::Udp)?;
        let mut flow = self.datagrams.open(number).ok_or(NetError::NotThere)?;
        let socket = UdpSocket::bind((source(way.at, self.address), 0)).await?;
        socket.connect((way.at, port)).await?;
        // Before the first packet.
        self.reaches(&way, socket.local_addr()?).await?;
        // Asked again at once, as that can take a while. Then it is taken in for the
        // flow, before the friend is told so: what they send as soon as they hear it
        // finds the way open. Until here nothing was taken, whatever they sent.
        if !self.house.holds(&way) {
            return Ok(());
        }
        flow.allow();
        // And asked once more, as a friend may not even let the answer through.
        let answer = timeout(PATIENCE, send(&mut stream, &[1]));
        tokio::select! {
            biased;
            () = self.house.withdrawn(&way) => return Ok(()),
            sent = answer => sent.map_err(|_| NetError::Away)??,
        }
        if !self.house.holds(&way) {
            return Ok(());
        }

        let mut looked = Instant::now();
        let mut more = [0; 1];
        loop {
            // `None` where the server has sent something.
            let to_server = tokio::select! {
                Some(datagram) = flow.next() => Some(Some(datagram)),
                () = datagram_comes(&socket) => None,
                () = sleep_until(looked + LOOK) => Some(None),
                // The friend says nothing more here: this is its end.
                _ = stream.recv.read(&mut more) => return Ok(()),
            };
            // Before anything goes on, also where this PC slept in between.
            if looked.elapsed() >= LOOK {
                if !self.house.holds(&way) {
                    return Ok(());
                }
                looked = Instant::now();
            }
            match to_server {
                // The server's port can be closed for a moment.
                Some(Some(datagram)) => {
                    let sent = socket.send(&datagram);
                    if self
                        .house
                        .while_it_holds(&way, looked, sent)
                        .await
                        .is_none()
                    {
                        return Ok(());
                    }
                }
                Some(None) => {}
                None => {
                    // Read and sent on in one go, which never waits.
                    let amiss = {
                        let mut room = self.room.lock().unwrap();
                        match room.take(&socket) {
                            Ok(Some((datagram, _))) => {
                                flow.send(datagram);
                                false
                            }
                            Ok(None) => false,
                            Err(_) => true,
                        }
                    };
                    if amiss {
                        sleep(AMISS).await;
                    }
                }
            }
        }
    }
}

/// A file that is sent: read `READ` at a time, and given out a `PIECE` at a time.
struct Reading {
    /// `None` while a job has it, and after one that did not come back.
    file: Option<fs::File>,
    /// How much of the file is still to be read.
    left: u64,
    read: Vec<u8>,
    /// What of `read` is still to be given out.
    rest: std::ops::Range<usize>,
    /// How many jobs have read.
    #[cfg(test)]
    jobs: usize,
}

impl Reading {
    /// `left` bytes of the file, from where it stands.
    fn new(file: fs::File, left: u64) -> Reading {
        Reading {
            file: Some(file),
            left,
            read: vec![0; left.min(READ as u64) as usize],
            rest: 0..0,
            #[cfg(test)]
            jobs: 0,
        }
    }

    /// The next piece. An error if the file has ended before all of it was read.
    async fn next(&mut self, house: &House) -> NetResult<&[u8]> {
        if self.rest.is_empty() {
            let file = self.file.take().ok_or(NetError::NotThere)?;
            let mut read = std::mem::take(&mut self.read);
            let most = self.left.min(read.len() as u64) as usize;
            let job = move || {
                let mut file = file;
                let count = file.read(&mut read[..most])?;
                Ok((file, read, count))
            };
            let (file, read, count) = house.on_disk(job).await?;
            #[cfg(test)]
            {
                self.jobs += 1;
            }
            if count == 0 {
                return Err(NetError::NotThere);
            }
            (self.file, self.read) = (Some(file), read);
            self.left -= count as u64;
            self.rest = 0..count;
        }
        let piece = self.rest.start..self.rest.end.min(self.rest.start + PIECE);
        self.rest.start = piece.end;
        Ok(&self.read[piece])
    }
}

async fn send(stream: &mut Stream, bytes: &[u8]) -> NetResult<()> {
    let sent = stream.send.write_all(bytes).await;
    sent.map_err(|_| NetError::Away)
}

/// The last byte of a stream that says no more.
async fn answer(mut stream: Stream, byte: u8) -> NetResult<()> {
    send(&mut stream, &[byte]).await?;
    stream.end();
    stream.send.stopped().await.ok();
    Ok(())
}

async fn connect(way: &Way, friend: Ipv4Addr) -> NetResult<TcpStream> {
    let socket = match way.at {
        IpAddr::V4(_) => TcpSocket::new_v4()?,
        IpAddr::V6(_) => TcpSocket::new_v6()?,
    };
    socket.bind((source(way.at, friend), 0).into())?;
    Ok(socket.connect((way.at, way.port.number).into()).await?)
}

/// Whether a server at this address sees each friend at one of their own.
fn is_apart(at: IpAddr) -> bool {
    at.is_ipv4() && at.is_loopback()
}

/// Where a friend's connection to it comes from. For a server at another address of
/// this PC, that same address: Windows takes no other there. And an address that is
/// not this PC's cannot be come from, so nothing ever goes to another PC.
fn source(at: IpAddr, friend: Ipv4Addr) -> IpAddr {
    if is_apart(at) { friend.into() } else { at }
}

/// Whether the servers tell of anybody who plays.
fn is_online(servers: &watch::Receiver<Told>) -> bool {
    servers.borrow().servers.iter().any(|card| card.online > 0)
}

/// Whether this is the port the game goes to, as the launcher takes it from the same
/// list.
fn is_game(servers: &watch::Receiver<Told>, id: &str, port: u16) -> bool {
    let servers = servers.borrow();
    let card = servers.servers.iter().find(|card| card.id == id);
    card.and_then(|card| game_of(&card.ports))
        .is_some_and(|game| game.number == port)
}

/// Counted as long as it lives.
struct Game<'a> {
    house: &'a House,
    servers: watch::Receiver<Told>,
}

impl Game<'_> {
    fn begin(house: &House, servers: watch::Receiver<Told>) -> Game<'_> {
        house.games.fetch_add(1, Ordering::SeqCst);
        Game { house, servers }
    }
}

impl Drop for Game<'_> {
    fn drop(&mut self) {
        let last = self.house.games.fetch_sub(1, Ordering::SeqCst) == 1;
        if last && !is_online(&self.servers) {
            self.house.play.fetch_add(1, Ordering::SeqCst);
        }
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
#[cfg(test)]
mod ways;
