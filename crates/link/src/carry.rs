//! What a server's ports become on the friend's PC, and the way of one TCP
//! connection through the other.

use std::{
    collections::HashMap,
    future::pending,
    io,
    net::{Ipv4Addr, SocketAddr},
    os::windows::io::AsRawSocket,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use bytes::Bytes;
use iroh::endpoint::{Connection, RecvStream};
use socket2::{Domain, SockRef, Socket, Type};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream, UdpSocket},
    sync::watch,
    task::{JoinHandle, JoinSet},
    time::{Instant, sleep, sleep_until, timeout},
};
use windows_sys::Win32::Networking::WinSock::{SO_EXCLUSIVEADDRUSE, SOL_SOCKET, setsockopt};

use crate::{
    friend::Line,
    net::{NetError, NetResult, Stream},
    owner::{self, Sender},
    udp::{self, Inlet, Outlet},
    words::{Ask, Port, Proto, Told},
};

/// How much is taken from a TCP connection at a time.
const PIECE: usize = 16 << 10;
/// And from the other side.
const CHUNK: usize = 64 << 10;
/// How many programs at the friend's PC send to one port.
const MAX_FLOWS: usize = 16;
/// How many connections there are to one port. Those of a game and what looks at the
/// server's state are a few.
const MAX_CONNECTIONS: usize = 32;
/// After this without a datagram of the program's a flow ends, whatever comes for it:
/// it may be gone, and its port another program's.
const QUIET: Duration = Duration::from_secs(60);
/// How long a flow that was refused is not asked for again.
const REFUSED: Duration = Duration::from_secs(1);
/// How old what Windows said of the socket of a flow may be: nothing goes either
/// way on an older answer. While a flow carries it is asked every `GOOD - EARLY`,
/// the shortest that keeps the asking below 0.05 % of one core: a look took up to
/// 152 millionths of a second of a processor in a release build here, see
/// `how_long_a_flow_takes_to_have_windows_asked_again`.
const GOOD: Duration = Duration::from_millis(500);
/// How long before an answer runs out Windows is asked again while the flow
/// carries, so that nothing waits for the answer: the 99th of a hundred looks took
/// 22 thousandths of a second by the clock while the PC was busy.
const EARLY: Duration = Duration::from_millis(100);
/// How long a flow may take to open, up to the manager's answer.
const OPENING: Duration = Duration::from_secs(10);
/// More than the largest datagram there is.
const ROOM: usize = 65536;
/// How long it is waited after a socket told of something amiss.
pub(crate) const AMISS: Duration = Duration::from_millis(1);

/// A port that another program of this PC has.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Taken {
    pub port: Port,
    /// The file name of the program. `None` if Windows does not tell it, or not even
    /// whether there is one. For the screen, not for the log.
    pub by: Option<String>,
}

/// A server's ports on this PC. Dropped, all of it ends: the ports are free again,
/// and what went through them is reset.
pub struct Carried {
    port: u16,
    taken: Vec<Taken>,
    _tasks: JoinSet<()>,
}

impl Carried {
    pub(crate) fn open(
        id: &str,
        servers: watch::Receiver<Option<Told>>,
        line: watch::Receiver<Option<Line>>,
    ) -> NetResult<Carried> {
        Carried::open_until(id, servers, line, QUIET)
    }

    /// `quiet` is how long a flow lives without anything from the program.
    pub(crate) fn open_until(
        id: &str,
        servers: watch::Receiver<Option<Told>>,
        line: watch::Receiver<Option<Line>>,
        quiet: Duration,
    ) -> NetResult<Carried> {
        let ports = ports_of(&servers, id).ok_or(NetError::NotThere)?;
        let game = game_of(&ports).ok_or(NetError::NotThere)?;
        let way = Arc::new(Way {
            id: id.to_string(),
            servers,
            line,
            quiet,
            ours: owner::is_ours,
            asks: Asks::OF_WINDOWS,
        });
        // Any number does for the game, which is told it.
        let listener = TcpListener::from_std(bind(Type::STREAM, 0)?.into())?;
        let port = listener.local_addr()?.port();
        let mut tasks = JoinSet::new();
        tasks.spawn(listen(way.clone(), listener, None));
        let mut taken = Vec::new();
        // A mod goes to the number it knows, so that has to be the same here.
        for port in ports {
            if port == game {
                continue;
            }
            match owner::of(port) {
                Ok(None) => {}
                Ok(Some(owner)) => {
                    let by = owner.program();
                    taken.push(Taken { port, by });
                    continue;
                }
                // It could be taken away from another program.
                Err(owner::Unknown) => {
                    taken.push(Taken { port, by: None });
                    continue;
                }
            }
            let opened = match port.proto {
                Proto::Tcp => bind(Type::STREAM, port.number)
                    .and_then(|socket| TcpListener::from_std(socket.into()))
                    .map(|socket| tasks.spawn(listen(way.clone(), socket, Some(port.number)))),
                Proto::Udp => bind(Type::DGRAM, port.number)
                    .and_then(|socket| UdpSocket::from_std(socket.into()))
                    .map(|socket| tasks.spawn(gather(way.clone(), socket, port.number))),
            };
            if opened.is_err() {
                // Such as one that Windows keeps for itself.
                taken.push(Taken { port, by: None });
            }
        }
        if !taken.is_empty() {
            tracing::warn!(
                count = taken.len(),
                "ports of a server are taken on this PC"
            );
        }
        Ok(Carried {
            port,
            taken,
            _tasks: tasks,
        })
    }

    /// Where the game goes, on 127.0.0.1.
    pub fn port(&self) -> u16 {
        self.port
    }

    /// The extra ports that do not work, because other programs have them.
    pub fn taken(&self) -> &[Taken] {
        &self.taken
    }
}

fn ports_of(servers: &watch::Receiver<Option<Told>>, id: &str) -> Option<Vec<Port>> {
    let servers = servers.borrow();
    let card = servers.as_ref()?.servers.iter().find(|card| card.id == id);
    Some(card?.ports.clone())
}

fn game_of(ports: &[Port]) -> Option<Port> {
    ports.iter().copied().find(|port| port.proto == Proto::Tcp)
}

/// A port of 127.0.0.1 that no other program can take part in.
fn bind(kind: Type, port: u16) -> io::Result<Socket> {
    let socket = Socket::new(Domain::IPV4, kind, None)?;
    let on = 1i32;
    // SAFETY: the socket is open, and `on` is as large as is said.
    let set = unsafe {
        setsockopt(
            socket.as_raw_socket() as usize,
            SOL_SOCKET,
            SO_EXCLUSIVEADDRUSE,
            (&raw const on).cast(),
            size_of_val(&on) as i32,
        )
    };
    if set != 0 {
        return Err(io::Error::last_os_error());
    }
    socket.set_nonblocking(true)?;
    socket.bind(&SocketAddr::from((Ipv4Addr::LOCALHOST, port)).into())?;
    if kind == Type::STREAM {
        socket.listen(MAX_CONNECTIONS as i32)?;
    }
    Ok(socket)
}

type Ours = fn(SocketAddr, SocketAddr, Proto) -> bool;

/// How Windows is asked whose the UDP socket is that something came from.
#[derive(Clone, Copy)]
struct Asks {
    /// The first time: the sockets it can have come from, if all are the user's.
    first: fn(SocketAddr) -> Option<Sender>,
    /// From then on: whether they are still the very same.
    again: fn(&Sender, SocketAddr) -> bool,
}

impl Asks {
    const OF_WINDOWS: Asks = Asks {
        first: owner::sender,
        again: Sender::still,
    };
}

/// Which server, and how to get there at this moment.
struct Way {
    id: String,
    servers: watch::Receiver<Option<Told>>,
    line: watch::Receiver<Option<Line>>,
    quiet: Duration,
    /// Whether what came from the first address to the second, which is the
    /// launcher's, is a program of this Windows user: nobody else on this PC goes
    /// through. The tests have their own.
    ours: Ours,
    /// The same for UDP, where it is asked again and again.
    asks: Asks,
}

impl Way {
    fn line(&self) -> NetResult<Line> {
        self.line.borrow().clone().ok_or(NetError::Away)
    }

    async fn game(&self, extra: Option<u16>) -> NetResult<(Line, Stream)> {
        // The game's port can have changed since.
        let ports = || ports_of(&self.servers, &self.id);
        let port = extra.or_else(|| Some(game_of(&ports()?)?.number));
        let ask = Ask::Game {
            id: self.id.clone(),
            port: port.ok_or(NetError::NotThere)?,
        };
        let line = self.line()?;
        let stream = line.ask(&ask).await?;
        Ok((line, stream))
    }
}

/// One of the server's TCP ports: `extra`, or the game's.
async fn listen(way: Arc<Way>, listener: TcpListener, extra: Option<u16>) {
    let mut connections = JoinSet::new();
    loop {
        let (tcp, from) = tokio::select! {
            Some(_) = connections.join_next() => continue,
            tcp = listener.accept() => match tcp {
                Ok(accepted) => accepted,
                // One that was gone before it was taken.
                Err(_) => {
                    sleep(Duration::from_millis(10)).await;
                    continue;
                }
            },
        };
        // Whatever happens to it from here on, it does not end as if all were said.
        tcp.set_zero_linger().ok();
        // Another account of this PC gets to 127.0.0.1 too: it is not let through to
        // the server with what this user was let in for.
        let ours = |to| (way.ours)(from, to, Proto::Tcp);
        if connections.len() >= MAX_CONNECTIONS || !tcp.local_addr().is_ok_and(ours) {
            continue;
        }
        let way = way.clone();
        connections.spawn(async move {
            if let Ok((line, stream)) = way.game(extra).await {
                pipe(tcp, stream, &line.connection).await;
            }
        });
    }
}

/// Carries both ways until both have ended, each by itself. When one breaks off, or
/// the connection or the other end is gone, all of it does: the TCP connection is
/// reset, and so the one at the other end. Only where its end was sent already Windows
/// sends no reset; there the next that is written to it brings one.
pub(crate) async fn pipe(mut tcp: TcpStream, mut stream: Stream, connection: &Connection) {
    // A game sends little at a time and waits for the answer.
    tcp.set_nodelay(true).ok();
    // So that it is reset wherever this stops, also from outside.
    tcp.set_zero_linger().ok();
    let stopped = stream.send.stopped();
    let (mut from, mut to) = tcp.split();
    let (send, recv) = (&mut stream.send, &mut stream.recv);
    let out = async {
        let mut piece = vec![0; PIECE];
        loop {
            match from.read(&mut piece).await {
                Ok(0) => return send.finish().map_err(drop),
                Ok(read) => send.write_all(&piece[..read]).await.map_err(drop)?,
                Err(_) => return Err(()),
            }
        }
    };
    let back = async {
        while let Some(chunk) = recv.read_chunk(CHUNK).await.map_err(drop)? {
            // Where nobody reads, the write tells nothing of a reset.
            tokio::select! {
                wrote = to.write_all(&chunk) => wrote.map_err(drop)?,
                () = broken(recv) => return Err(()),
            }
        }
        to.shutdown().await.map_err(drop)
    };
    // Either way can wait for this PC's side alone, so these are looked at besides.
    let gone = async {
        // That all was read there is not the end.
        if matches!(stopped.await, Ok(None)) {
            pending::<()>().await;
        }
    };
    let whole = tokio::select! {
        both = async { tokio::try_join!(out, back) } => both.is_ok(),
        _ = connection.closed() => false,
        () = gone => false,
    };
    if whole {
        // What is still on its way arrives.
        SockRef::from(&tcp).set_linger(None).ok();
        stream.end();
    }
}

/// Until the other end breaks the stream off.
async fn broken(recv: &mut RecvStream) {
    if matches!(recv.received_reset().await, Ok(None)) {
        pending::<()>().await;
    }
}

/// Until a datagram may be there.
pub(crate) async fn datagram_comes(socket: &UdpSocket) {
    while socket.readable().await.is_err() {
        sleep(AMISS).await;
    }
}

/// The room that datagrams are read into, one after the other: each is used, or
/// copied as long as it is, before the next one is read. Nothing is taken from the
/// memory before the first comes.
#[derive(Default)]
pub(crate) struct Room(Vec<u8>);

impl Room {
    /// The datagram that is there, and where from. `None` if there is none after
    /// all. That another port is closed is told as an error here, and is none: after
    /// one it is waited for `AMISS`.
    pub fn take(&mut self, socket: &UdpSocket) -> io::Result<Option<(&[u8], SocketAddr)>> {
        self.0.clear();
        self.0.reserve(ROOM);
        match socket.try_recv_buf_from(&mut self.0) {
            Ok((_, from)) => Ok(Some((&self.0, from))),
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => Ok(None),
            Err(error) => Err(error),
        }
    }
}

/// One of the server's UDP ports: a flow for each program that sends to it.
async fn gather(way: Arc<Way>, socket: UdpSocket, port: u16) {
    let socket = Arc::new(socket);
    let mut flows: HashMap<SocketAddr, Inlet> = HashMap::new();
    // Which of them Windows has said to be the user's.
    let mut let_in: HashMap<SocketAddr, Arc<AtomicBool>> = HashMap::new();
    let mut tasks = JoinSet::new();
    let mut room = Room::default();
    // How much waits of all programs at this port.
    let waiting = udp::Count::default();
    loop {
        tokio::select! {
            Some(ended) = tasks.join_next() => {
                reap(&mut flows, ended.ok());
                let_in.retain(|program, _| flows.contains_key(program));
                continue;
            }
            () = datagram_comes(&socket) => {}
        }
        let (datagram, from) = match room.take(&socket) {
            Ok(Some(taken)) => taken,
            Ok(None) => continue,
            Err(_) => {
                sleep(AMISS).await;
                continue;
            }
        };
        // Only what waits has a piece of the memory of its own, as long as it is.
        if let Some(inlet) = flows.get(&from) {
            inlet.put(Instant::now(), Bytes::copy_from_slice(datagram));
            continue;
        }
        // Those that Windows was not yet asked about, or said no to, do not take
        // the places of those that go.
        let going = let_in.values().filter(|it| it.load(Ordering::Relaxed));
        let going = going.count();
        if going < MAX_FLOWS && flows.len() - going < MAX_FLOWS {
            // Whose the program is, is asked of Windows by its flow, off this loop:
            // what it sends waits for the answer there, and what the others send
            // goes on meanwhile. A flow that is refused rests, and is not asked
            // for again for each datagram.
            let (inlet, outlet) = udp::queue(&waiting);
            inlet.put(Instant::now(), Bytes::copy_from_slice(datagram));
            flows.insert(from, inlet);
            let looks = Looks::new(way.asks, from);
            let_in.insert(from, looks.let_in.clone());
            tasks.spawn(flow(way.clone(), socket.clone(), looks, port, outlet));
        }
    }
}

/// Forgets the flow of the program whose task has ended, and no other: one that
/// rests after a refusal takes nothing either, and is still not asked for again.
/// `None` for a task that did not come to its end.
fn reap(flows: &mut HashMap<SocketAddr, Inlet>, ended: Option<SocketAddr>) {
    match ended {
        Some(program) => drop(flows.remove(&program)),
        None => flows.retain(|_, inlet| !inlet.is_closed()),
    }
}

/// Whose the socket of a flow is. A flow is let in for the very socket that its
/// first datagram came from: once that is closed, Windows can give its address to
/// a program of another account, which would go on with what the user was let in
/// for. So nothing goes either way on an answer of Windows that is older than
/// `GOOD`, and the flow ends as soon as the process that has the socket does.
struct Looks {
    asks: Asks,
    program: SocketAddr,
    /// The sockets the flow is let in for.
    sender: Option<Arc<Sender>>,
    /// When Windows was asked what it last said of them.
    asked: Option<Instant>,
    /// What is asked now and since when, on a thread of its own: the datagrams of
    /// other programs do not wait for Windows.
    looking: Option<(Instant, JoinHandle<Option<Arc<Sender>>>)>,
    /// Set once Windows has said that it is the user's.
    let_in: Arc<AtomicBool>,
}

/// What became of the socket of a flow.
#[derive(Debug, PartialEq)]
enum Whose {
    /// It is the user's, as Windows just said.
    Ours,
    /// It is gone, another one, or not the user's, or the process that had it has
    /// ended.
    Lost,
}

impl Looks {
    /// For a program that Windows was not asked about yet.
    fn new(asks: Asks, program: SocketAddr) -> Looks {
        Looks {
            asks,
            program,
            sender: None,
            asked: None,
            looking: None,
            let_in: Arc::default(),
        }
    }

    /// Whether what Windows said is young enough to carry on.
    fn fresh(&self) -> bool {
        self.asked.is_some_and(|asked| asked.elapsed() < GOOD)
    }

    /// When what Windows said becomes too old.
    fn runs_out(&self) -> Option<Instant> {
        self.asked.map(|asked| asked + GOOD)
    }

    fn is_looking(&self) -> bool {
        self.looking.is_some()
    }

    /// To be told of every datagram that is carried, either way: Windows is asked
    /// again before its answer runs out, so that a flow that goes on never waits.
    fn carried(&mut self) {
        if self
            .asked
            .is_some_and(|asked| asked.elapsed() >= GOOD - EARLY)
        {
            self.look();
        }
    }

    /// Asks Windows, if it is not being asked.
    fn look(&mut self) {
        if self.looking.is_some() {
            return;
        }
        let (asks, program, sender) = (self.asks, self.program, self.sender.clone());
        let look = move || match sender {
            None => (asks.first)(program).map(Arc::new),
            Some(sender) => (asks.again)(&sender, program).then_some(sender),
        };
        self.looking = Some((Instant::now(), tokio::task::spawn_blocking(look)));
    }

    /// The next that is known of the socket: what Windows says, once it does, or
    /// that its process has ended. Never, while neither happens.
    async fn told(&mut self) -> Whose {
        let ended = async {
            match &self.sender {
                Some(sender) => sender.ended().await,
                None => pending().await,
            }
        };
        let answer = async {
            match &mut self.looking {
                // A look that did not come to its end has not said that it is the
                // user's.
                Some((_, looking)) => looking.await.ok().flatten(),
                None => pending().await,
            }
        };
        let answer = tokio::select! {
            () = ended => return Whose::Lost,
            answer = answer => answer,
        };
        let begun = self.looking.take().map(|(begun, _)| begun);
        match (answer, begun) {
            (Some(sender), Some(begun)) => {
                // Good from when Windows was asked, not from when it answered.
                self.sender = Some(sender);
                self.asked = Some(begun);
                self.let_in.store(true, Ordering::Relaxed);
                Whose::Ours
            }
            _ => {
                self.asked = None;
                Whose::Lost
            }
        }
    }
}

/// Returns whose it was.
async fn flow(
    way: Arc<Way>,
    socket: Arc<UdpSocket>,
    mut looks: Looks,
    port: u16,
    mut outlet: Outlet,
) -> SocketAddr {
    let program = looks.program;
    let gone = go(&way, &socket, &mut looks, port, &mut outlet).await;
    ended(gone, outlet).await;
    program
}

/// What waited for a flow counts no longer as soon as the flow has ended, however it
/// did. Apart from that, one that was refused or did not open rests.
async fn ended(gone: NetResult<()>, outlet: Outlet) {
    drop(outlet);
    if gone.is_err() {
        // The program goes on sending. It would be asked for each datagram.
        sleep(REFUSED).await;
    }
}

/// Until the program has been quiet, or the other end breaks off, or its socket
/// is no longer the one that was let in.
async fn go(
    way: &Way,
    socket: &UdpSocket,
    looks: &mut Looks,
    port: u16,
    outlet: &mut Outlet,
) -> NetResult<()> {
    let program = looks.program;
    // Whose it is comes before all else. What it sends meanwhile waits, and what
    // becomes too old for that is let go.
    looks.look();
    let whose = tokio::select! {
        whose = looks.told() => whose,
        never = outlet.shed() => match never {},
    };
    if whose == Whose::Lost {
        return Err(NetError::NotThere);
    }
    let line = way.line()?;
    let ask = Ask::Udp {
        id: way.id.clone(),
        port,
    };
    let mut flow = line.datagrams.open_next();
    let open = async {
        let mut stream = line.ask(&ask).await?;
        let number = flow.number.to_be_bytes();
        let sent = stream.send.write_all(&number).await;
        sent.map_err(|_| NetError::Away)?;
        let answer = stream.recv.read_exact(&mut [0; 1]).await;
        answer.map_err(|_| NetError::NotThere)?;
        Ok::<_, NetError>(stream)
    };
    // Nothing is sent meanwhile: what becomes too old for it is let go.
    let opened = tokio::select! {
        opened = timeout(OPENING, open) => opened,
        never = outlet.shed() => match never {},
    };
    // The flow is free again if it does not open.
    let mut stream = opened.map_err(|_| NetError::Away)??;
    // Only now can the manager send anything for it.
    flow.allow();
    let mut more = [0; 1];
    let mut last = Instant::now();
    loop {
        let quiet = sleep_until(last + way.quiet);
        let whose = match looks.runs_out().filter(|_| looks.fresh()) {
            Some(runs_out) => tokio::select! {
                Some(datagram) = outlet.next() => {
                    flow.send(&datagram);
                    last = Instant::now();
                    looks.carried();
                    continue;
                }
                Some(datagram) = flow.next() => {
                    socket.send_to(&datagram, program).await.ok();
                    looks.carried();
                    continue;
                }
                // From then on as below.
                () = sleep_until(runs_out) => continue,
                whose = looks.told() => whose,
                () = quiet => return Ok(()),
                _ = stream.recv.read(&mut more) => return Err(NetError::NotThere),
            },
            // What Windows said is too old to go on by: nothing goes either way
            // until it has said it again. What comes has it asked, and waits; what
            // becomes too old meanwhile is let go.
            None if looks.is_looking() => tokio::select! {
                whose = looks.told() => whose,
                never = outlet.shed() => match never {},
                () = quiet => return Ok(()),
                _ = stream.recv.read(&mut more) => return Err(NetError::NotThere),
            },
            None => tokio::select! {
                () = outlet.waits() => {
                    looks.look();
                    continue;
                }
                () = flow.waits() => {
                    looks.look();
                    continue;
                }
                whose = looks.told() => whose,
                () = quiet => return Ok(()),
                _ = stream.recv.read(&mut more) => return Err(NetError::NotThere),
            },
        };
        // The flow ends both ways, and with it the one at the manager. Without a
        // rest: whatever sends from that address next is a new flow, and Windows is
        // asked about it anew.
        if whose == Whose::Lost {
            return Ok(());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::counted;

    #[tokio::test]
    async fn what_comes_to_a_socket_is_read_into_one_room() {
        let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let program = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let to = socket.local_addr().unwrap();
        let mut room = Room::default();
        let before = counted::large();
        assert!(room.take(&socket).unwrap().is_none());
        assert_eq!(counted::large() - before, 1);
        for number in 0..50 {
            program.send_to(&[number; 200], to).await.unwrap();
            datagram_comes(&socket).await;
            let (datagram, from) = room.take(&socket).unwrap().unwrap();
            assert_eq!(datagram[..], [number; 200]);
            assert_eq!(from, program.local_addr().unwrap());
        }
        // The largest there is has room, too.
        program.send_to(&[7; 65_507], to).await.unwrap();
        datagram_comes(&socket).await;
        let (datagram, _) = room.take(&socket).unwrap().unwrap();
        assert_eq!(datagram.len(), 65_507);
        assert_eq!(counted::large() - before, 1);
    }

    /// A way to nowhere, on which `ours` says who may go.
    fn way(ours: Ours) -> Arc<Way> {
        way_with(ours, Asks::OF_WINDOWS)
    }

    fn way_with(ours: Ours, asks: Asks) -> Arc<Way> {
        let (_, servers) = watch::channel(None);
        let (_, line) = watch::channel(None);
        Arc::new(Way {
            id: "one".to_string(),
            servers,
            line,
            quiet: QUIET,
            ours,
            asks,
        })
    }

    /// For TCP, which is not asked about here.
    fn never(_: SocketAddr, _: SocketAddr, _: Proto) -> bool {
        unreachable!()
    }

    /// A socket of this program, opened at `since`.
    fn own(since: u64) -> Option<Sender> {
        Sender::of(vec![(std::process::id(), since)], Vec::new()).ok()
    }

    #[tokio::test]
    async fn a_tcp_connection_is_asked_about_before_anything_is_carried() {
        use std::sync::Mutex;
        static ASKED: Mutex<Vec<(SocketAddr, SocketAddr, Proto)>> = Mutex::new(Vec::new());
        fn stranger(from: SocketAddr, to: SocketAddr, proto: Proto) -> bool {
            ASKED.lock().unwrap().push((from, to, proto));
            false
        }
        let listener = TcpListener::from_std(bind(Type::STREAM, 0).unwrap().into()).unwrap();
        let to = listener.local_addr().unwrap();
        let _listening = tokio::spawn(listen(way(stranger), listener, None));
        let mut other = TcpStream::connect(to).await.unwrap();
        let from = other.local_addr().unwrap();
        // Reset, and never as if all were said.
        assert!(other.read(&mut [0; 1]).await.is_err());
        // About the connection between the two, not about a port alone.
        assert_eq!(*ASKED.lock().unwrap(), [(from, to, Proto::Tcp)]);
    }

    #[tokio::test]
    async fn a_udp_program_is_asked_about_once_and_not_for_each_datagram() {
        use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
        static ASKED: AtomicUsize = AtomicUsize::new(0);
        static STRANGERS: AtomicUsize = AtomicUsize::new(0);
        fn known(_: SocketAddr) -> Option<Sender> {
            ASKED.fetch_add(1, SeqCst);
            own(1)
        }
        fn stranger(_: SocketAddr) -> Option<Sender> {
            STRANGERS.fetch_add(1, SeqCst);
            None
        }
        fn again(_: &Sender, _: SocketAddr) -> bool {
            unreachable!()
        }
        type First = fn(SocketAddr) -> Option<Sender>;
        for (first, asked) in [(known as First, &ASKED), (stranger, &STRANGERS)] {
            let socket = UdpSocket::from_std(bind(Type::DGRAM, 0).unwrap().into()).unwrap();
            let to = socket.local_addr().unwrap();
            let way = way_with(never, Asks { first, again });
            let _gathering = tokio::spawn(gather(way, socket, to.port()));
            let program = UdpSocket::bind("127.0.0.1:0").await.unwrap();
            for number in 0..20 {
                program.send_to(&[number; 8], to).await.unwrap();
            }
            // Until all were taken.
            sleep(Duration::from_millis(300)).await;
            assert_eq!(asked.load(SeqCst), 1);
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_look_that_takes_long_holds_up_no_other_program() {
        use std::sync::Mutex;
        use std::sync::atomic::{AtomicU16, Ordering::SeqCst};
        static SLOW: AtomicU16 = AtomicU16::new(0);
        static ASKED: Mutex<Vec<u16>> = Mutex::new(Vec::new());
        fn slow(from: SocketAddr) -> Option<Sender> {
            ASKED.lock().unwrap().push(from.port());
            if from.port() == SLOW.load(SeqCst) {
                std::thread::sleep(Duration::from_millis(600));
            }
            own(1)
        }
        fn again(_: &Sender, _: SocketAddr) -> bool {
            true
        }
        let socket = UdpSocket::from_std(bind(Type::DGRAM, 0).unwrap().into()).unwrap();
        let to = socket.local_addr().unwrap();
        let way = way_with(never, Asks { first: slow, again });
        let _gathering = tokio::spawn(gather(way, socket, to.port()));
        let held = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let other = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let ports = [&held, &other].map(|program| program.local_addr().unwrap().port());
        SLOW.store(ports[0], SeqCst);
        held.send_to(&[1; 8], to).await.unwrap();
        sleep(Duration::from_millis(100)).await;
        // Windows is still being asked about the first.
        other.send_to(&[2; 8], to).await.unwrap();
        sleep(Duration::from_millis(200)).await;
        assert_eq!(*ASKED.lock().unwrap(), ports);
    }

    #[tokio::test]
    async fn nothing_goes_on_what_windows_said_too_long_ago() {
        use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
        static FIRST: AtomicUsize = AtomicUsize::new(0);
        static AGAIN: AtomicUsize = AtomicUsize::new(0);
        fn first(from: SocketAddr) -> Option<Sender> {
            assert_eq!(from.port(), 5);
            FIRST.fetch_add(1, SeqCst);
            own(1)
        }
        fn again(_: &Sender, from: SocketAddr) -> bool {
            assert_eq!(from.port(), 5);
            AGAIN.fetch_add(1, SeqCst);
            true
        }
        let asked = || (FIRST.load(SeqCst), AGAIN.load(SeqCst));
        let program = SocketAddr::from((Ipv4Addr::LOCALHOST, 5));
        let mut looks = Looks::new(Asks { first, again }, program);
        // Nothing before Windows has said whose it is.
        assert!(!looks.fresh());
        assert!(!looks.let_in.load(SeqCst));
        looks.look();
        looks.look();
        assert_eq!(looks.told().await, Whose::Ours);
        assert!(looks.fresh() && looks.let_in.load(SeqCst));
        assert_eq!(asked(), (1, 0));
        // A flow that carries nothing asks nothing, and its answer runs out.
        sleep(GOOD).await;
        assert!(!looks.fresh());
        assert_eq!(asked(), (1, 0));
        // What comes then waits until Windows has said it again.
        looks.look();
        assert!(looks.is_looking() && !looks.fresh());
        assert_eq!(looks.told().await, Whose::Ours);
        assert!(looks.fresh());
        assert_eq!(asked(), (1, 1));
        // While it carries, Windows is asked before the answer runs out, and no
        // more often than that: nothing ever waits.
        let since = Instant::now();
        let mut renewed = 0;
        while since.elapsed() < 4 * GOOD {
            assert!(looks.fresh(), "after {:?}", since.elapsed());
            looks.carried();
            if timeout(Duration::from_millis(5), looks.told())
                .await
                .is_ok()
            {
                renewed += 1;
            }
        }
        let most = (4 * GOOD).as_millis() / (GOOD - EARLY).as_millis() + 1;
        assert!((2..=most).contains(&renewed), "{renewed} of at most {most}");
        assert_eq!(asked(), (1, 1 + renewed as usize));
    }

    #[tokio::test]
    async fn a_flow_ends_once_its_socket_is_no_longer_the_one_let_in() {
        use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
        static STILL: AtomicBool = AtomicBool::new(true);
        fn first(_: SocketAddr) -> Option<Sender> {
            own(1)
        }
        fn again(_: &Sender, _: SocketAddr) -> bool {
            STILL.load(SeqCst)
        }
        let program = SocketAddr::from((Ipv4Addr::LOCALHOST, 5));
        let mut looks = Looks::new(Asks { first, again }, program);
        looks.look();
        assert_eq!(looks.told().await, Whose::Ours);
        // The socket is closed, and another has its address.
        STILL.store(false, SeqCst);
        sleep(GOOD - EARLY).await;
        looks.carried();
        assert_eq!(looks.told().await, Whose::Lost);
        assert!(!looks.fresh());
        // One that Windows says no to from the first is never let in.
        fn stranger(_: SocketAddr) -> Option<Sender> {
            None
        }
        let mut looks = Looks::new(
            Asks {
                first: stranger,
                again,
            },
            program,
        );
        looks.look();
        assert_eq!(looks.told().await, Whose::Lost);
        assert!(!looks.fresh() && !looks.let_in.load(SeqCst));
    }

    #[tokio::test]
    async fn a_flow_ends_at_once_when_the_program_ends() {
        use std::os::windows::io::AsHandle;
        use std::os::windows::process::CommandExt;
        use std::sync::Mutex;
        static PROGRAM: Mutex<Option<Sender>> = Mutex::new(None);
        fn first(_: SocketAddr) -> Option<Sender> {
            PROGRAM.lock().unwrap().take()
        }
        fn again(_: &Sender, _: SocketAddr) -> bool {
            true
        }
        // Without a window, and for longer than this test.
        let mut child = std::process::Command::new("ping")
            .args(["-n", "60", "127.0.0.1"])
            .stdout(std::process::Stdio::null())
            .creation_flags(0x0800_0000)
            .spawn()
            .unwrap();
        let process = child.as_handle().try_clone_to_owned().unwrap();
        let let_in = Sender::of(vec![(child.id(), 1)], vec![process]).unwrap();
        *PROGRAM.lock().unwrap() = Some(let_in);
        let program = SocketAddr::from((Ipv4Addr::LOCALHOST, 5));
        let mut looks = Looks::new(Asks { first, again }, program);
        looks.look();
        assert_eq!(looks.told().await, Whose::Ours);
        assert!(
            timeout(Duration::from_millis(100), looks.told())
                .await
                .is_err()
        );
        // No datagram is carried and Windows is not asked: it is told by itself.
        child.kill().unwrap();
        let whose = timeout(Duration::from_millis(100), looks.told()).await;
        assert_eq!(whose, Ok(Whose::Lost));
        child.wait().unwrap();
    }

    /// What it costs a flow to have Windows asked again, on a thread of its own:
    /// how long it takes by the clock, which `EARLY` is set by, and how much of a
    /// processor, which the time between two looks is set by. Prints every time in
    /// microseconds, for the record of the measurement.
    #[tokio::test]
    #[ignore = "measures, and says nothing of right or wrong"]
    async fn how_long_a_flow_takes_to_have_windows_asked_again() {
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn QueryProcessCycleTime(process: *mut std::ffi::c_void, cycles: *mut u64) -> i32;
        }
        const LOOKS: u32 = 3000;
        // What all threads of this program have used of the processors, in cycles.
        let used = || -> u64 {
            let mut cycles = 0u64;
            // SAFETY: the handle of this process needs no closing, and `cycles`
            // outlives the call.
            assert_ne!(
                unsafe { QueryProcessCycleTime(GetCurrentProcess(), &mut cycles) },
                0
            );
            cycles
        };
        // How many cycles a microsecond of work is: this thread works for a while.
        let (since, before) = (std::time::Instant::now(), used());
        while since.elapsed() < Duration::from_millis(300) {
            std::hint::spin_loop();
        }
        let a_microsecond = (used() - before) as f64 / since.elapsed().as_micros() as f64;
        let voice = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let mut looks = Looks::new(Asks::OF_WINDOWS, voice.local_addr().unwrap());
        looks.look();
        assert_eq!(looks.told().await, Whose::Ours);
        // As between two looks of a flow: the thread that asks has gone to rest.
        let rest = Duration::from_millis(2);
        // The same without asking, to take away what the waiting alone costs.
        let before = used();
        for _ in 0..LOOKS {
            sleep(rest).await;
        }
        let waiting = used() - before;
        let mut took = Vec::new();
        let before = used();
        for _ in 0..LOOKS {
            let since = std::time::Instant::now();
            looks.look();
            assert_eq!(looks.told().await, Whose::Ours);
            took.push(since.elapsed().as_nanos() / 100);
            sleep(rest).await;
        }
        let asking = used() - before;
        let each = asking.saturating_sub(waiting) as f64 / f64::from(LOOKS) / a_microsecond;
        println!(
            "cycles: {a_microsecond:.0} a microsecond, {waiting} for {LOOKS} waits, \
             {asking} for {LOOKS} waits with a look each"
        );
        println!("a look, of a processor, us: {each:.1}");
        let tenths = |took: &u128| format!("{:.1}", *took as f64 / 10.0);
        let all: Vec<String> = took.iter().map(tenths).collect();
        println!("a look, by the clock, us: {}", all.join(" "));
        took.sort_unstable();
        let at = |part: usize| tenths(&took[(took.len() * part / 100).min(took.len() - 1)]);
        let mean = took.iter().sum::<u128>() as f64 / took.len() as f64 / 10.0;
        println!(
            "a look, by the clock, us: mean {mean:.1}, median {}, P95 {}, P99 {}, highest {}",
            at(50),
            at(95),
            at(99),
            at(100)
        );
    }

    #[test]
    fn the_end_of_one_flow_takes_away_nothing_of_another_that_rests() {
        let waiting = udp::Count::default();
        let program = |port| SocketAddr::from((Ipv4Addr::LOCALHOST, port));
        let mut flows = HashMap::new();
        let mut outlets = Vec::new();
        for port in 1..=3 {
            let (inlet, outlet) = udp::queue(&waiting);
            flows.insert(program(port), inlet);
            outlets.push(outlet);
        }
        // The first was refused and rests, the second has ended.
        outlets.drain(..2);
        reap(&mut flows, Some(program(2)));
        let mut left: Vec<u16> = flows.keys().map(SocketAddr::port).collect();
        left.sort_unstable();
        assert_eq!(left, [1, 3]);
        reap(&mut flows, Some(program(1)));
        assert_eq!(flows.len(), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn a_flow_that_was_refused_lets_go_at_once_and_rests_apart_from_that() {
        use std::sync::atomic::Ordering::SeqCst;
        let waiting = udp::Count::default();
        for (gone, rests) in [(Err(NetError::NotThere), true), (Ok(()), false)] {
            let (inlet, outlet) = udp::queue(&waiting);
            for _ in 0..4 {
                inlet.put(Instant::now(), Bytes::from_static(&[0; 65_507]));
            }
            assert_eq!(waiting.load(SeqCst), 4 * 65_507);
            let began = Instant::now();
            let mut ended = std::pin::pin!(ended(gone, outlet));
            let at_once = timeout(Duration::from_millis(1), &mut ended).await;
            assert_eq!(at_once.is_err(), rests);
            assert_eq!(waiting.load(SeqCst), 0);
            // What the program sends on meanwhile is not held either.
            inlet.put(Instant::now(), Bytes::from_static(&[0; 100]));
            assert_eq!(waiting.load(SeqCst), 0);
            if rests {
                ended.await;
                assert_eq!(began.elapsed(), REFUSED);
            }
        }
    }
}
