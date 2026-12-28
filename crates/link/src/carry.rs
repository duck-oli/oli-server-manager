//! What a server's ports become on the friend's PC, and the way of one TCP
//! connection through the other.

use std::{
    collections::HashMap,
    io,
    net::{Ipv4Addr, SocketAddr},
    os::windows::io::AsRawSocket,
    sync::Arc,
    time::Duration,
};

use bytes::Bytes;
use socket2::{Domain, SockRef, Socket, Type};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream, UdpSocket},
    sync::watch,
    task::JoinSet,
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
/// After this without a datagram, either way, a flow ends.
const QUIET: Duration = Duration::from_secs(60);
/// How long a flow that was refused is not asked for again.
const REFUSED: Duration = Duration::from_secs(1);
/// How long the manager may take to answer.
const PATIENCE: Duration = Duration::from_secs(5);

/// A port that another program of this PC has.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Taken {
    pub port: Port,
    /// The file name of the program, if Windows tells it. For the screen, not for
    /// the log.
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
        let ports = ports_of(&servers, id).ok_or(NetError::NotThere)?;
        let game = game_of(&ports).ok_or(NetError::NotThere)?;
        let way = Arc::new(Way {
            id: id.to_string(),
            servers,
            line,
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
            if let Some(owner) = owner::of(port) {
                let by = owner.program();
                taken.push(Taken { port, by });
                continue;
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

/// Which server, and how to get there at this moment.
struct Way {
    id: String,
    servers: watch::Receiver<Option<Told>>,
    line: watch::Receiver<Option<Line>>,
}

impl Way {
    fn line(&self) -> NetResult<Line> {
        self.line.borrow().clone().ok_or(NetError::Away)
    }

    async fn game(&self, extra: Option<u16>) -> NetResult<Stream> {
        // The game's port can have changed since.
        let ports = || ports_of(&self.servers, &self.id);
        let port = extra.or_else(|| Some(game_of(&ports()?)?.number));
        let ask = Ask::Game {
            id: self.id.clone(),
            port: port.ok_or(NetError::NotThere)?,
        };
        self.line()?.ask(&ask).await
    }
}

/// One of the server's TCP ports: `extra`, or the game's.
async fn listen(way: Arc<Way>, listener: TcpListener, extra: Option<u16>) {
    let mut connections = JoinSet::new();
    loop {
        let tcp = tokio::select! {
            Some(_) = connections.join_next() => continue,
            tcp = listener.accept() => match tcp {
                Ok((tcp, _)) => tcp,
                // One that was gone before it was taken.
                Err(_) => {
                    sleep(Duration::from_millis(10)).await;
                    continue;
                }
            },
        };
        // Whatever happens to it from here on, it does not end as if all were said.
        tcp.set_zero_linger().ok();
        if connections.len() >= MAX_CONNECTIONS {
            continue;
        }
        let way = way.clone();
        connections.spawn(async move {
            if let Ok(stream) = way.game(extra).await {
                pipe(tcp, stream).await;
            }
        });
    }
}

/// Carries both ways until both have ended, each by itself. When one breaks off, all
/// of it does: the TCP connection is reset, and so the one at the other end.
pub(crate) async fn pipe(mut tcp: TcpStream, mut stream: Stream) {
    // A game sends little at a time and waits for the answer.
    tcp.set_nodelay(true).ok();
    // So that it is reset wherever this stops, also from outside.
    tcp.set_zero_linger().ok();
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
            to.write_all(&chunk).await.map_err(drop)?;
        }
        to.shutdown().await.map_err(drop)
    };
    if tokio::try_join!(out, back).is_ok() {
        // What is still on its way arrives.
        SockRef::from(&tcp).set_linger(None).ok();
        stream.end();
    }
}

/// The next datagram of a socket. That another port is closed is told as an error
/// here, and is none.
pub(crate) async fn read_datagram(socket: &UdpSocket) -> Bytes {
    read_datagram_from(socket).await.0
}

async fn read_datagram_from(socket: &UdpSocket) -> (Bytes, SocketAddr) {
    loop {
        // Room only for one that is there, not for every flow that waits.
        if socket.readable().await.is_ok() {
            let mut datagram = Vec::with_capacity(65536);
            match socket.try_recv_buf_from(&mut datagram) {
                Ok((_, from)) => return (Bytes::copy_from_slice(&datagram), from),
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => continue,
                Err(_) => {}
            }
        }
        sleep(Duration::from_millis(1)).await;
    }
}

/// One of the server's UDP ports: a flow for each program that sends to it.
async fn gather(way: Arc<Way>, socket: UdpSocket, port: u16) {
    let socket = Arc::new(socket);
    let mut flows: HashMap<SocketAddr, Inlet> = HashMap::new();
    let mut tasks = JoinSet::new();
    loop {
        let (datagram, from) = tokio::select! {
            Some(_) = tasks.join_next() => {
                flows.retain(|_, inlet| !inlet.is_closed());
                continue;
            }
            read = read_datagram_from(&socket) => read,
        };
        if let Some(inlet) = flows.get(&from) {
            inlet.put(datagram);
        } else if flows.len() < MAX_FLOWS {
            let (inlet, outlet) = udp::queue();
            inlet.put(datagram);
            flows.insert(from, inlet);
            tasks.spawn(flow(way.clone(), socket.clone(), from, port, outlet));
        }
    }
}

async fn flow(
    way: Arc<Way>,
    socket: Arc<UdpSocket>,
    program: SocketAddr,
    port: u16,
    mut outlet: Outlet,
) {
    if go(&way, &socket, program, port, &mut outlet).await.is_err() {
        // The program goes on sending. It would be asked for each datagram.
        sleep(REFUSED).await;
    }
}

/// Until it has been quiet, or the other end breaks off.
async fn go(
    way: &Way,
    socket: &UdpSocket,
    program: SocketAddr,
    port: u16,
    outlet: &mut Outlet,
) -> NetResult<()> {
    let line = way.line()?;
    let ask = Ask::Udp {
        id: way.id.clone(),
        port,
    };
    let mut flow = line.datagrams.open_next();
    let mut stream = line.ask(&ask).await?;
    let number = flow.number.to_be_bytes();
    let sent = stream.send.write_all(&number).await;
    sent.map_err(|_| NetError::Away)?;
    let mut open = [0; 1];
    let answer = timeout(PATIENCE, stream.recv.read_exact(&mut open)).await;
    answer
        .map_err(|_| NetError::Away)?
        .map_err(|_| NetError::NotThere)?;
    let mut last = Instant::now();
    loop {
        tokio::select! {
            Some(datagram) = outlet.next() => flow.send(&datagram),
            Some(datagram) = flow.next() => {
                socket.send_to(&datagram, program).await.ok();
            }
            () = sleep_until(last + QUIET) => return Ok(()),
            _ = stream.recv.read(&mut open) => return Err(NetError::NotThere),
        }
        last = Instant::now();
    }
}
