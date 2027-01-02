//! A manager and friends on this PC, which reach nothing outside of it.

#![allow(dead_code)]

use std::{
    collections::{HashMap, HashSet},
    fs,
    net::{Ipv4Addr, SocketAddr},
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
        mpsc,
    },
    time::Duration,
};

use iroh::{
    Endpoint, EndpointAddr, EndpointId, SecretKey,
    endpoint::{Connection, ConnectionError, RecvStream, SendStream, presets},
};
use iroh_relay::server::{RelayConfig, Server, ServerConfig};
use mcsm_link::{
    Ask, Comers, Door, Friend, Host, Invite, Key, Kind, Linked, ListWithin, Net, NetError,
    NetResult, Pack, Player, Port, Proto, Reachable, Secret, ServerCard, State, Told, VERSION,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream, UdpSocket, tcp::OwnedReadHalf, tcp::OwnedWriteHalf},
    sync::watch,
    task::JoinSet,
    time::{Instant, timeout},
};

/// Longer than anything here takes on a busy PC.
pub const LONG: Duration = Duration::from_secs(20);

pub fn tcp(number: u16) -> Port {
    Port {
        number,
        proto: Proto::Tcp,
    }
}

pub fn udp(number: u16) -> Port {
    Port {
        number,
        proto: Proto::Udp,
    }
}

pub fn card(id: &str, ports: Vec<Port>) -> ServerCard {
    ServerCard {
        id: id.into(),
        name: id.into(),
        kind: Kind::Vanilla,
        game: "1.21.1".into(),
        loader: None,
        state: State::On,
        online: 0,
        address: None,
        forward: None,
        ports,
        list: 1,
        let_in: None,
        max: 20,
    }
}

pub fn told(servers: Vec<ServerCard>) -> Told {
    Told {
        version: VERSION,
        servers,
        left_out: 0,
        sees: false,
    }
}

/// What a friend said of who plays: the friend, the connection, the number of
/// what was said on it and who.
pub type Said = ([u8; 32], u64, u64, Option<Player>);

/// What the door was asked of a connection: from where, to where and how.
pub type Asked = (SocketAddr, SocketAddr, Proto);

/// What the manager would answer.
pub struct TestDoor {
    pub secret: Mutex<Secret>,
    pub told: watch::Sender<Told>,
    /// What one friend is told in place of `told`.
    pub own: Mutex<HashMap<[u8; 32], watch::Sender<Told>>>,
    /// Who plays where, as the friends said it, in the order it came.
    pub said: Mutex<Vec<Said>>,
    /// The connections the servers were asked for.
    pub watched: Mutex<Vec<u64>>,
    /// Whether another program has the ports.
    pub elsewhere: AtomicBool,
    pub asked: Mutex<Vec<Asked>>,
    /// Whether the server is hidden by now, for whoever has a file of it.
    pub hidden: AtomicBool,
    pub packs: Mutex<HashMap<String, Pack>>,
    /// Whether the lists are not to be had yet.
    pub not_yet: watch::Sender<bool>,
    /// How long a list may take, if not as long as ever.
    pub within: Mutex<Option<ListWithin>>,
    /// Whether the server of a list is taken from the friends.
    pub withdrawn: watch::Sender<bool>,
    pub files: Mutex<HashMap<[u8; 64], PathBuf>>,
    pub reach: Mutex<HashMap<String, Reachable>>,
    pub kept: Mutex<HashMap<[u8; 32], Ipv4Addr>>,
    /// How often a port is still named before the server is gone.
    pub asks: AtomicUsize,
    /// Whether it takes a while to name the ports.
    pub slow: AtomicBool,
    /// Each look for a file waits for a word from here, if there is one.
    pub hold: Mutex<Option<Arc<Mutex<mpsc::Receiver<()>>>>>,
    /// How many look for a file, and how many did at most.
    pub looking: AtomicUsize,
    pub most: AtomicUsize,
    /// Who is connected to the game's port of each server.
    pub came: Mutex<Option<Comers>>,
    /// How long Windows takes to tell it.
    pub slow_table: Mutex<Duration>,
    /// How long it takes to read what friends are told, and whether it cannot be.
    pub slow_offer: Mutex<Duration>,
    pub unread: AtomicBool,
}

impl TestDoor {
    pub fn new() -> Arc<TestDoor> {
        Arc::new(TestDoor {
            secret: Mutex::new(Secret::new([7; 32])),
            told: watch::Sender::new(told(vec![])),
            own: Mutex::default(),
            said: Mutex::default(),
            watched: Mutex::default(),
            elsewhere: AtomicBool::new(false),
            asked: Mutex::default(),
            hidden: AtomicBool::new(false),
            packs: Mutex::default(),
            not_yet: watch::Sender::new(false),
            within: Mutex::default(),
            withdrawn: watch::Sender::new(false),
            files: Mutex::default(),
            reach: Mutex::default(),
            kept: Mutex::default(),
            asks: AtomicUsize::new(usize::MAX),
            slow: AtomicBool::new(false),
            hold: Mutex::default(),
            looking: AtomicUsize::new(0),
            most: AtomicUsize::new(0),
            came: Mutex::default(),
            slow_table: Mutex::default(),
            slow_offer: Mutex::default(),
            unread: AtomicBool::new(false),
        })
    }

    /// With one server that has these ports.
    pub fn with(ports: Vec<Port>) -> Arc<TestDoor> {
        let door = TestDoor::new();
        door.told
            .send_replace(told(vec![card("one", ports.clone())]));
        let reachable = Reachable::new(1, None, ports);
        door.reach.lock().unwrap().insert("one".into(), reachable);
        door
    }

    /// How many connections friends have had, each with any number of asks.
    pub fn connections(&self) -> usize {
        let watched = self.watched.lock().unwrap();
        watched.iter().collect::<HashSet<_>>().len()
    }

    pub fn list(&self, sha512: [u8; 64], path: PathBuf) {
        self.files.lock().unwrap().insert(sha512, path);
    }
}

#[async_trait::async_trait]
impl Door for TestDoor {
    fn secret(&self) -> Secret {
        *self.secret.lock().unwrap()
    }

    fn servers(&self, friend: [u8; 32], connection: u64) -> watch::Receiver<Told> {
        self.watched.lock().unwrap().push(connection);
        match self.own.lock().unwrap().get(&friend) {
            Some(own) => own.subscribe(),
            None => self.told.subscribe(),
        }
    }

    fn me(&self, friend: [u8; 32], connection: u64, number: u64, who: Option<&Player>) {
        let said = (friend, connection, number, who.cloned());
        self.said.lock().unwrap().push(said);
    }

    async fn reaches(
        &self,
        _: &str,
        _: u64,
        from: SocketAddr,
        to: SocketAddr,
        proto: Proto,
    ) -> bool {
        self.asked.lock().unwrap().push((from, to, proto));
        !self.elsewhere.load(Ordering::SeqCst)
    }

    async fn shows(&self, _: &str) -> bool {
        !self.hidden.load(Ordering::SeqCst)
    }

    fn list_within(&self) -> ListWithin {
        self.within.lock().unwrap().unwrap_or_default()
    }

    async fn withdrawn(&self, _: &str) {
        let mut withdrawn = self.withdrawn.subscribe();
        withdrawn.wait_for(|withdrawn| *withdrawn).await.unwrap();
    }

    async fn ready(&self, _: &str) {
        let mut not_yet = self.not_yet.subscribe();
        not_yet.wait_for(|not_yet| !not_yet).await.unwrap();
    }

    async fn pack(&self, id: &str) -> Option<Pack> {
        self.packs.lock().unwrap().get(id).cloned()
    }

    fn bytes(&self, sha512: [u8; 64]) -> Option<(fs::File, String)> {
        let now = self.looking.fetch_add(1, Ordering::SeqCst) + 1;
        self.most.fetch_max(now, Ordering::SeqCst);
        let hold = self.hold.lock().unwrap().clone();
        if let Some(hold) = hold {
            hold.lock().unwrap().recv().ok();
        }
        self.looking.fetch_sub(1, Ordering::SeqCst);
        let path = self.files.lock().unwrap().get(&sha512).cloned()?;
        let file = fs::File::open(path).ok()?;
        Some((file, "one".into()))
    }

    fn ports(&self, id: &str) -> Option<Reachable> {
        if self.slow.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(150));
        }
        let mut reach = self.reach.lock().unwrap();
        let reachable = reach.get(id).cloned();
        if self.asks.fetch_sub(1, Ordering::SeqCst) == 1 {
            reach.remove(id);
        }
        reachable
    }

    async fn offer(&self, id: &str) -> NetResult<Option<u64>> {
        let slow = *self.slow_offer.lock().unwrap();
        if !slow.is_zero() {
            tokio::time::sleep(slow).await;
        }
        if self.unread.load(Ordering::SeqCst) {
            return Err(NetError::NotThere);
        }
        let told = self.told.borrow();
        let card = told.servers.iter().find(|card| card.id == id);
        Ok(card.map(ServerCard::offer))
    }

    async fn came(&self, _: &str) -> Option<Comers> {
        let slow = *self.slow_table.lock().unwrap();
        if !slow.is_zero() {
            tokio::time::sleep(slow).await;
        }
        self.came.lock().unwrap().clone()
    }

    fn addresses(&self) -> HashMap<[u8; 32], Ipv4Addr> {
        self.kept.lock().unwrap().clone()
    }

    fn keep_address(&self, friend: [u8; 32], address: Ipv4Addr) {
        self.kept.lock().unwrap().insert(friend, address);
    }
}

pub fn host_key() -> Key {
    Key::new([1; 32])
}

pub async fn open(door: &Arc<TestDoor>) -> Host {
    open_at(door, 0).await
}

pub async fn open_at(door: &Arc<TestDoor>, port: u16) -> Host {
    Host::open(host_key(), door.clone(), Net::Here { host: port })
        .await
        .unwrap()
}

pub fn invite(door: &TestDoor) -> Invite {
    Invite {
        host: host_key().id(),
        secret: *door.secret.lock().unwrap(),
    }
}

pub fn dial(seed: u8, invite: Invite, host: &Host) -> Friend {
    let net = Net::Here { host: host.port() };
    Friend::dial(Key::new([seed; 32]), invite, net)
}

/// A friend who is in.
pub async fn join(seed: u8, door: &TestDoor, host: &Host) -> Friend {
    let friend = dial(seed, invite(door), host);
    until(&friend, Linked::Direct).await;
    friend
}

pub async fn until(friend: &Friend, wanted: Linked) {
    let mut state = friend.state();
    let seen = timeout(LONG, state.wait_for(|state| *state == wanted)).await;
    let Ok(Ok(_)) = seen else {
        panic!("{wanted:?} did not come: {:?}", *friend.state().borrow());
    };
}

/// Until `done` holds.
pub async fn wait(what: &str, mut done: impl FnMut() -> bool) {
    let waited = timeout(LONG, async {
        while !done() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    });
    assert!(waited.await.is_ok(), "{what}");
}

/// A program that is not the launcher but knows how to connect.
pub struct Stranger {
    pub endpoint: Endpoint,
    pub connection: Connection,
}

impl Stranger {
    pub async fn connect(host: &Host) -> Stranger {
        let net = Net::Here { host: 0 };
        let endpoint = net.raw(&Key::generate()).await.unwrap();
        Stranger::through(endpoint, host).await
    }

    /// One at another address of this PC, `127.0.0.<last>`: to the host it is
    /// somebody else's.
    pub async fn from(last: u8, host: &Host) -> Stranger {
        let endpoint = Endpoint::builder(presets::Minimal)
            .secret_key(SecretKey::from_bytes(&Key::generate().bytes()))
            .clear_ip_transports()
            .bind_addr((Ipv4Addr::new(127, 0, 0, last), 0))
            .unwrap();
        Stranger::through(endpoint.bind().await.unwrap(), host).await
    }

    async fn through(endpoint: Endpoint, host: &Host) -> Stranger {
        let at = SocketAddr::from((Ipv4Addr::LOCALHOST, host.port()));
        let id = EndpointId::from_bytes(&host_key().id()).unwrap();
        let address = EndpointAddr::new(id).with_ip_addr(at);
        let connection = endpoint.connect(address, b"oli/1").await.unwrap();
        Stranger {
            endpoint,
            connection,
        }
    }

    pub async fn say(&self, bytes: &[u8]) -> (SendStream, RecvStream) {
        let (mut send, recv) = self.connection.open_bi().await.unwrap();
        send.write_all(bytes).await.unwrap();
        (send, recv)
    }

    /// One who has shown the secret, and asked for the servers with it.
    pub async fn inside(host: &Host, door: &TestDoor) -> Stranger {
        let stranger = Stranger::connect(host).await;
        let (_, mut recv) = stranger.say(&first(door)).await;
        assert!(!recv.read_to_end(1 << 20).await.unwrap().is_empty());
        stranger
    }

    /// Asks for the list of a server and reads what comes at this pace. Gives how much
    /// came, and whether it came to its end and did not break off.
    pub async fn reads_list(&self, id: &str, bytes_a_second: usize) -> (usize, bool) {
        let ask = Ask::Pack { id: id.into() };
        let (_send, mut recv) = self.say(&ask.frame().unwrap()).await;
        let (mut read, mut piece) = (0, vec![0; 64 << 10]);
        let began = std::time::Instant::now();
        loop {
            match recv.read(&mut piece).await {
                Ok(Some(more)) => read += more,
                Ok(None) => return (read, true),
                Err(_) => return (read, false),
            }
            let due = Duration::from_secs_f64(read as f64 / bytes_a_second as f64);
            tokio::time::sleep(due.saturating_sub(began.elapsed())).await;
        }
    }

    /// How it was thrown out, in full.
    pub async fn thrown_out(&self) -> String {
        let reason = timeout(LONG, self.connection.closed()).await.unwrap();
        let ConnectionError::ApplicationClosed(_) = reason else {
            panic!("not closed by the host: {reason:?}");
        };
        format!("{reason:?}")
    }
}

/// All is right but the secret.
pub fn wrong(door: &TestDoor) -> Vec<u8> {
    let mut bytes = first(door);
    bytes[31] ^= 1;
    bytes
}

/// The secret, and the first thing that is asked.
pub fn first(door: &TestDoor) -> Vec<u8> {
    let secret = *door.secret.lock().unwrap();
    let mut bytes = secret.bytes().to_vec();
    bytes.extend(Ask::Servers.frame().unwrap());
    bytes
}

/// A relay on this PC. The manager and the friends are behind wires that a test can make
/// slow or hold.
pub struct Relay {
    server: Server,
    pub wire: Arc<Wire>,
    /// The one wire of the manager, which all friends at the relay share.
    pub hosts_wire: Arc<Wire>,
    /// Where the friend goes, and the manager.
    at: u16,
    hosts_at: u16,
    _tasks: [JoinSet<()>; 2],
}

/// What goes over a wire, each way for itself.
pub struct Wire {
    /// How many bytes go in a second. 0 for as many as there are.
    pub rate: AtomicU64,
    /// Nothing goes while it is, and nothing is lost by that.
    pub still: watch::Sender<bool>,
    /// How many ms it takes each way. What waits is as much as there is, and not lost.
    pub late: AtomicU64,
}

impl Wire {
    fn new() -> Arc<Wire> {
        Arc::new(Wire {
            rate: AtomicU64::new(0),
            still: watch::Sender::new(false),
            late: AtomicU64::new(0),
        })
    }

    async fn goes(&self) {
        let mut still = self.still.subscribe();
        still.wait_for(|still| !still).await.unwrap();
    }

    async fn carry(self: Arc<Wire>, mut from: OwnedReadHalf, mut to: OwnedWriteHalf) {
        let (queue, mut queued) = tokio::sync::mpsc::unbounded_channel::<(_, Vec<u8>)>();
        let takes = async {
            let mut piece = vec![0; 2 << 10];
            while let Ok(read @ 1..) = from.read(&mut piece).await {
                queue.send((Instant::now(), piece[..read].to_vec())).ok();
            }
            drop(queue);
        };
        let gives = async {
            let mut free = Instant::now();
            while let Some((came, piece)) = queued.recv().await {
                let rate = self.rate.load(Ordering::SeqCst);
                free = free.max(came);
                if rate > 0 {
                    free += Duration::from_secs_f64(piece.len() as f64 / rate as f64);
                }
                let late = Duration::from_millis(self.late.load(Ordering::SeqCst));
                tokio::time::sleep_until(free + late).await;
                self.goes().await;
                if to.write_all(&piece).await.is_err() {
                    return;
                }
            }
        };
        tokio::join!(takes, gives);
    }
}

/// A wire to the relay, and the port where it begins.
async fn wire_to(to: SocketAddr) -> (Arc<Wire>, u16, JoinSet<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let wire = Wire::new();
    let mut tasks = JoinSet::new();
    let over = wire.clone();
    tasks.spawn(async move {
        let mut ways = JoinSet::new();
        while let Ok((end, _)) = listener.accept().await {
            let Ok(relay) = TcpStream::connect(to).await else {
                continue;
            };
            end.set_nodelay(true).unwrap();
            relay.set_nodelay(true).unwrap();
            let ((a, b), (c, d)) = (end.into_split(), relay.into_split());
            ways.spawn(over.clone().carry(a, d));
            ways.spawn(over.clone().carry(c, b));
        }
    });
    (wire, port, tasks)
}

impl Relay {
    pub async fn open() -> Relay {
        let mut config = ServerConfig::default();
        config.relay = Some(RelayConfig::new((Ipv4Addr::LOCALHOST, 0)));
        let server = Server::spawn(config).await.unwrap();
        let to = server.http_addr().unwrap();
        let (wire, at, friends) = wire_to(to).await;
        let (hosts_wire, hosts_at, hosts) = wire_to(to).await;
        Relay {
            server,
            wire,
            hosts_wire,
            at,
            hosts_at,
            _tasks: [friends, hosts],
        }
    }

    pub async fn host(&self, door: &Arc<TestDoor>) -> Host {
        let relay = format!("http://127.0.0.1:{}", self.hosts_at);
        let relay = relay.parse().unwrap();
        Host::open(host_key(), door.clone(), Net::Through { relay })
            .await
            .unwrap()
    }

    /// A friend who looks for a manager, and has no other way than this relay.
    pub fn dial(&self, seed: u8, door: &TestDoor) -> Friend {
        dial_at(self.at, seed, door)
    }

    /// The same, and who is in.
    pub async fn join(&self, seed: u8, door: &TestDoor) -> Friend {
        self.join_at(self.at, seed, door).await
    }

    /// And one who has a wire of their own, as long as what comes with them is kept.
    pub async fn join_alone(&self, seed: u8, door: &TestDoor) -> (Friend, Arc<Wire>, JoinSet<()>) {
        let (wire, at, tasks) = wire_to(self.server.http_addr().unwrap()).await;
        (self.join_at(at, seed, door).await, wire, tasks)
    }

    async fn join_at(&self, at: u16, seed: u8, door: &TestDoor) -> Friend {
        let friend = dial_at(at, seed, door);
        until(&friend, Linked::Relayed).await;
        friend
    }
}

fn dial_at(at: u16, seed: u8, door: &TestDoor) -> Friend {
    let relay = format!("http://127.0.0.1:{at}").parse().unwrap();
    Friend::dial(Key::new([seed; 32]), invite(door), Net::Through { relay })
}

/// A direct way from a friend at ::1 to a manager at 127.0.0.1, which a test lays and
/// cuts. Each sees the other at an address of this PC.
pub struct Direct {
    /// Where the friend would go.
    pub at: SocketAddr,
    pub wire: Arc<Wire>,
    /// How many datagrams went.
    pub went: Arc<AtomicUsize>,
    _tasks: JoinSet<()>,
}

impl Direct {
    pub async fn lay(host: u16) -> Direct {
        let friends = Arc::new(UdpSocket::bind("[::1]:0").await.unwrap());
        let managers = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
        managers.connect(("127.0.0.1", host)).await.unwrap();
        let (wire, went) = (Wire::new(), Arc::new(AtomicUsize::new(0)));
        let friend = Arc::new(Mutex::new(None));
        let at = friends.local_addr().unwrap();
        let mut tasks = JoinSet::new();
        let (cut, count) = (wire.clone(), went.clone());
        let (from, to, who) = (friends.clone(), managers.clone(), friend.clone());
        tasks.spawn(async move {
            let mut room = vec![0; 65536];
            loop {
                let Ok((read, by)) = from.recv_from(&mut room).await else {
                    continue;
                };
                *who.lock().unwrap() = Some(by);
                // What is sent while it is cut is lost.
                if !*cut.still.borrow() {
                    count.fetch_add(1, Ordering::SeqCst);
                    to.send(&room[..read]).await.ok();
                }
            }
        });
        let (cut, count) = (wire.clone(), went.clone());
        tasks.spawn(async move {
            let mut room = vec![0; 65536];
            loop {
                let Ok(read) = managers.recv(&mut room).await else {
                    continue;
                };
                let to = *friend.lock().unwrap();
                if let Some(to) = to.filter(|_| !*cut.still.borrow()) {
                    count.fetch_add(1, Ordering::SeqCst);
                    friends.send_to(&room[..read], to).await.ok();
                }
            }
        });
        Direct {
            at,
            wire,
            went,
            _tasks: tasks,
        }
    }
}

/// A server that sends back what comes to it, and its port.
pub async fn echo() -> (u16, JoinSet<()>) {
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = server.local_addr().unwrap().port();
    let mut tasks = JoinSet::new();
    tasks.spawn(async move {
        let mut friends = JoinSet::new();
        while let Ok((mut tcp, _)) = server.accept().await {
            tcp.set_nodelay(true).unwrap();
            friends.spawn(async move {
                let (mut from, mut to) = tcp.split();
                tokio::io::copy(&mut from, &mut to).await.ok();
            });
        }
    });
    (port, tasks)
}
