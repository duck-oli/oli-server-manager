//! What a server's ports become on the friend's PC, and the way of one TCP
//! connection through the other.

use std::{
    collections::HashMap,
    future::pending,
    io,
    net::{Ipv4Addr, SocketAddr},
    os::windows::io::AsRawSocket,
    sync::Arc,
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
    owner,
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
/// How long a flow goes on before Windows is asked again whose its socket is.
const LOOK_AGAIN: Duration = Duration::from_secs(1);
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

pub(crate) fn game_of(ports: &[Port]) -> Option<Port> {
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
    let Ok(here) = socket.local_addr() else {
        return;
    };
    let mut flows: HashMap<SocketAddr, Inlet> = HashMap::new();
    // Who was refused, and when: not asked about again for each datagram.
    let mut strangers: HashMap<SocketAddr, Instant> = HashMap::new();
    let mut tasks = JoinSet::new();
    let mut room = Room::default();
    // How much waits of all programs at this port.
    let waiting = udp::Count::default();
    loop {
        tokio::select! {
            Some(ended) = tasks.join_next() => {
                reap(&mut flows, ended.ok());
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
        } else if flows.len() < MAX_FLOWS {
            // Whose the program is, is asked of Windows here, for its first
            // datagram, and again while its flow carries anything, see `Looks`: its
            // port can be another program's a moment later.
            let now = Instant::now();
            strangers.retain(|_, since| now.duration_since(*since) < REFUSED);
            if strangers.contains_key(&from) {
                continue;
            }
            if !(way.ours)(from, here, Proto::Udp) {
                if strangers.len() < MAX_FLOWS {
                    strangers.insert(from, now);
                }
                continue;
            }
            let (inlet, outlet) = udp::queue(&waiting);
            inlet.put(Instant::now(), Bytes::copy_from_slice(datagram));
            flows.insert(from, inlet);
            let looks = Looks::new(way.ours, from, here);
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

/// Looks again whose the socket of a flow is, while the flow carries anything. A
/// flow is let in for the socket that its first datagram came from: once that is
/// closed, Windows can give its address to a program of another account, which
/// would go on with what the user was let in for.
struct Looks {
    ours: Ours,
    program: SocketAddr,
    /// The launcher's port that the program sends to.
    here: SocketAddr,
    /// When Windows was last asked.
    last: Instant,
    /// What is asked now, on a thread of its own: the datagrams of a voice chat
    /// do not wait for Windows.
    looking: Option<JoinHandle<bool>>,
}

impl Looks {
    /// For a program that was just looked at.
    fn new(ours: Ours, program: SocketAddr, here: SocketAddr) -> Looks {
        Looks {
            ours,
            program,
            here,
            last: Instant::now(),
            looking: None,
        }
    }

    /// To be told of every datagram that is carried, either way: Windows is asked
    /// again if it was not for `LOOK_AGAIN`.
    fn carried(&mut self) {
        let now = Instant::now();
        if self.looking.is_none() && now.duration_since(self.last) >= LOOK_AGAIN {
            self.last = now;
            let (ours, program, here) = (self.ours, self.program, self.here);
            let look = move || ours(program, here, Proto::Udp);
            self.looking = Some(tokio::task::spawn_blocking(look));
        }
    }

    /// Ends once the socket is gone or another account's. Never, as long as it is
    /// the user's.
    async fn lost(&mut self) {
        loop {
            let Some(looking) = &mut self.looking else {
                return std::future::pending().await;
            };
            // A look that did not come to its end has not said that it is the user's.
            let ours = looking.await.unwrap_or(false);
            self.looking = None;
            if !ours {
                return;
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

/// Until the program has been quiet, or the other end breaks off.
async fn go(
    way: &Way,
    socket: &UdpSocket,
    looks: &mut Looks,
    port: u16,
    outlet: &mut Outlet,
) -> NetResult<()> {
    let program = looks.program;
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
        tokio::select! {
            Some(datagram) = outlet.next() => {
                flow.send(&datagram);
                last = Instant::now();
                looks.carried();
            }
            Some(datagram) = flow.next() => {
                socket.send_to(&datagram, program).await.ok();
                looks.carried();
            }
            // Nothing goes either way any more: the flow ends, and with it the one
            // at the manager.
            () = looks.lost() => return Err(NetError::NotThere),
            () = sleep_until(last + way.quiet) => return Ok(()),
            _ = stream.recv.read(&mut more) => return Err(NetError::NotThere),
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
        let (_, servers) = watch::channel(None);
        let (_, line) = watch::channel(None);
        Arc::new(Way {
            id: "one".to_string(),
            servers,
            line,
            quiet: QUIET,
            ours,
        })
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
        fn known(_: SocketAddr, _: SocketAddr, proto: Proto) -> bool {
            assert_eq!(proto, Proto::Udp);
            ASKED.fetch_add(1, SeqCst);
            true
        }
        fn stranger(_: SocketAddr, _: SocketAddr, _: Proto) -> bool {
            STRANGERS.fetch_add(1, SeqCst);
            false
        }
        for (ours, asked) in [(known as Ours, &ASKED), (stranger, &STRANGERS)] {
            let socket = UdpSocket::from_std(bind(Type::DGRAM, 0).unwrap().into()).unwrap();
            let to = socket.local_addr().unwrap();
            let _gathering = tokio::spawn(gather(way(ours), socket, to.port()));
            let program = UdpSocket::bind("127.0.0.1:0").await.unwrap();
            for number in 0..20 {
                program.send_to(&[number; 8], to).await.unwrap();
            }
            // Until all were taken.
            sleep(Duration::from_millis(300)).await;
            assert_eq!(asked.load(SeqCst), 1);
        }
    }

    #[tokio::test]
    async fn a_flow_ends_once_its_socket_is_no_longer_the_users() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
        static ASKED: AtomicUsize = AtomicUsize::new(0);
        static OURS: AtomicBool = AtomicBool::new(true);
        fn ours(from: SocketAddr, to: SocketAddr, proto: Proto) -> bool {
            assert_eq!((from.port(), to.port(), proto), (5, 6, Proto::Udp));
            ASKED.fetch_add(1, SeqCst);
            OURS.load(SeqCst)
        }
        let at = |port| SocketAddr::from((Ipv4Addr::LOCALHOST, port));
        let mut looks = Looks::new(ours, at(5), at(6));
        let lost = async |looks: &mut Looks| timeout(LOOK_AGAIN / 4, looks.lost()).await.is_ok();
        // It was looked at when it was let in: not again for each datagram.
        for _ in 0..100 {
            looks.carried();
        }
        assert!(!lost(&mut looks).await);
        assert_eq!(ASKED.load(SeqCst), 0);
        // A flow that carries nothing asks nothing.
        sleep(LOOK_AGAIN).await;
        assert!(!lost(&mut looks).await);
        assert_eq!(ASKED.load(SeqCst), 0);
        // Once, however many datagrams go meanwhile.
        for _ in 0..100 {
            looks.carried();
        }
        assert!(!lost(&mut looks).await);
        assert_eq!(ASKED.load(SeqCst), 1);
        // The socket is closed, and another account has its address.
        OURS.store(false, SeqCst);
        looks.carried();
        assert!(!lost(&mut looks).await);
        assert_eq!(ASKED.load(SeqCst), 1);
        sleep(LOOK_AGAIN).await;
        looks.carried();
        assert!(lost(&mut looks).await);
        assert_eq!(ASKED.load(SeqCst), 2);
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
