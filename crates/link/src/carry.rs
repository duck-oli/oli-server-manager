//! What a server's ports become on the friend's PC, and the way of one TCP
//! connection through the other.

use std::{
    collections::{HashMap, VecDeque},
    future::pending,
    io,
    net::{Ipv4Addr, SocketAddr},
    os::windows::io::AsRawSocket,
    pin::pin,
    sync::Arc,
    time::Duration,
};

use bytes::Bytes;
use iroh::endpoint::{Connection, RecvStream};
use socket2::{Domain, SockRef, Socket, Type};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream, UdpSocket},
    sync::{Semaphore, watch},
    task::JoinSet,
    time::{Instant, sleep, sleep_until, timeout, timeout_at},
};
use windows_sys::Win32::Networking::WinSock::{SO_EXCLUSIVEADDRUSE, SOL_SOCKET, setsockopt};

use crate::{
    friend::Line,
    net::{GAME_FIRST, NetError, NetResult, Stream},
    owner::{self, Answer, GOOD, Keeps, Kept},
    sight::{Counted, Held},
    udp::{self, Inlet, Outlet, Stamp},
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
/// How long a program whose flow was refused is not asked about again.
const REFUSED: Duration = Duration::from_secs(1);
/// How many such programs are remembered at a port.
const MAX_RESTING: usize = 64;
/// How long a new flow has, from its first datagram, until Windows has said
/// whose its socket is. An answer after that does not count.
const LET_IN: Duration = Duration::from_secs(2);
/// How far the two clocks may be apart between a datagram and an answer, for the
/// datagram to be put in order with the opening of a socket. More than one takes
/// to read after the other, on a PC that is busy.
const CLOCKS: Duration = Duration::from_millis(50);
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
    /// As long as it is kept the connection is not made anew for a better way.
    pub(crate) held: Option<Held>,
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
            keeper: owner::keeper(),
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
            held: None,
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

type IsOurs = fn(SocketAddr, SocketAddr, Proto) -> bool;

/// Which server, and how to get there at this moment.
struct Way {
    id: String,
    servers: watch::Receiver<Option<Told>>,
    line: watch::Receiver<Option<Line>>,
    quiet: Duration,
    /// Whether what came from the first address to the second, which is the
    /// launcher's, is a program of this Windows user: nobody else on this PC goes
    /// through. The tests have their own.
    ours: IsOurs,
    /// The same for UDP, where it is asked again and again.
    keeper: Arc<dyn Keeps>,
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
        stream.send.set_priority(GAME_FIRST).ok();
        Ok((line, stream))
    }
}

#[cfg(test)]
impl crate::Friend {
    pub(crate) async fn priority_of_a_game(&self, id: &str) -> i32 {
        let way = Way {
            id: id.to_string(),
            servers: self.servers(),
            line: self.lines(),
            quiet: QUIET,
            ours: owner::is_ours,
            keeper: owner::keeper(),
        };
        let (_line, stream) = way.game(None).await.unwrap();
        stream.send.priority().unwrap()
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
                let _game = Counted::one(&line.games);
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
    /// The same, with the moment right behind the read.
    pub fn take_at(
        &mut self,
        socket: &UdpSocket,
    ) -> io::Result<Option<(&[u8], SocketAddr, Stamp)>> {
        let taken = self.take(socket);
        let came = Stamp::now();
        Ok(taken?.map(|(datagram, from)| (datagram, from, came)))
    }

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

/// The programs at a port whose flow was refused or did not open, each until its
/// rest is over. They go on sending, and Windows would be asked about each
/// datagram. Apart from the places of the flows: one that rests takes none.
#[derive(Default)]
struct Resting(VecDeque<(SocketAddr, Instant)>);

impl Resting {
    /// From `now` on. Where there are too many the oldest is forgotten.
    fn rest(&mut self, program: SocketAddr, now: Instant) {
        if self.0.len() == MAX_RESTING {
            self.0.pop_front();
        }
        self.0.push_back((program, now + REFUSED));
    }

    fn rests(&mut self, program: SocketAddr, now: Instant) -> bool {
        while self.0.front().is_some_and(|(_, until)| *until <= now) {
            self.0.pop_front();
        }
        self.0.iter().any(|(resting, _)| *resting == program)
    }
}

/// One of the server's UDP ports: a flow for each program that sends to it.
async fn gather(way: Arc<Way>, socket: UdpSocket, port: u16) {
    let socket = Arc::new(socket);
    let mut flows: HashMap<SocketAddr, Inlet> = HashMap::new();
    let mut resting = Resting::default();
    // A place for each flow that is let in, from then until it has ended and what
    // was held of Windows for it is taken down.
    let places = Arc::new(Semaphore::new(MAX_FLOWS));
    let mut tasks = JoinSet::new();
    let mut room = Room::default();
    // How much waits of all programs at this port.
    let waiting = udp::Count::default();
    loop {
        tokio::select! {
            Some(ended) = tasks.join_next() => {
                let ended: Option<(SocketAddr, bool)> = ended.ok();
                reap(&mut flows, ended.map(|(program, _)| program));
                if let Some((program, true)) = ended {
                    resting.rest(program, Instant::now());
                }
                continue;
            }
            () = datagram_comes(&socket) => {}
        }
        // When it came is taken right behind the read, once, and goes with it:
        // what is done before it waits takes time, in which its socket can become
        // another's.
        let (datagram, from, came) = match room.take_at(&socket) {
            Ok(Some(taken)) => taken,
            Ok(None) => continue,
            Err(_) => {
                sleep(AMISS).await;
                continue;
            }
        };
        // Only what waits has a piece of the memory of its own, as long as it is.
        if let Some(inlet) = flows.get(&from) {
            inlet.put_at(came, Bytes::copy_from_slice(datagram));
            continue;
        }
        if resting.rests(from, came.at) {
            continue;
        }
        // Those that Windows has not said to be the user's do not take the places
        // of those that go, and are no more than those.
        let going = MAX_FLOWS - places.available_permits();
        if going < MAX_FLOWS && flows.len().saturating_sub(going) < MAX_FLOWS {
            // Whose the program is, is asked of Windows off this loop: what it
            // sends waits for the answer in its flow, and what the others send
            // goes on meanwhile.
            let (inlet, outlet) = udp::queue(&waiting);
            inlet.put_at(came, Bytes::copy_from_slice(datagram));
            flows.insert(from, inlet);
            let looks = Looks::new(&*way.keeper, from, came.at);
            let places = places.clone();
            tasks.spawn(flow(
                way.clone(),
                socket.clone(),
                looks,
                places,
                port,
                outlet,
            ));
        }
    }
}

/// Forgets the flow of the program whose task has ended, and no other. `None` for
/// a task that did not come to its end.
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
///
/// Windows does not tell which socket a datagram came from, only whose the port
/// is when it is asked. What comes between two answers goes on the one before.
struct Looks {
    program: SocketAddr,
    kept: Kept,
    /// Since when Windows is being asked because something waits for its answer.
    asked: Option<Instant>,
    /// Until when the first answer counts.
    until: Instant,
}

impl Looks {
    /// For a program that Windows is asked about from here on, whose first
    /// datagram came at `came`: its time is counted from then, not from when the
    /// keeper has taken it up.
    fn new(keeper: &dyn Keeps, program: SocketAddr, came: Instant) -> Looks {
        let until = came + LET_IN;
        Looks {
            program,
            kept: keeper.keep(program),
            asked: None,
            until,
        }
    }

    /// Until when what Windows said is young enough to carry on by, if it is now.
    fn runs_out(&self) -> Option<Instant> {
        let answer = self.kept.answers.borrow();
        Some(answer.good()?.taken.at + GOOD)
    }

    /// Whether the flow is over: the socket is no longer the one that was let in,
    /// or its process has ended.
    fn lost(&self) -> bool {
        self.kept.answers.borrow().lost()
    }

    /// Whether a datagram that came then may go, at this very moment: this is
    /// looked at right before each sending, which does not wait.
    ///
    /// What was read before the answer was there can be of the socket that had
    /// the port before the one the answer is about: it may go only if that one
    /// was opened before it came. That is told by the clock of the day: where the
    /// two clocks do not agree on how long it was from the datagram to the
    /// answer, the clock was set or the PC slept in between, and the datagram is
    /// thrown away.
    fn passes(&self, came: &Stamp) -> bool {
        let answer = self.kept.answers.borrow();
        answer.good().is_some_and(|ours| {
            if came.at > ours.there.at {
                return true;
            }
            let by_clock = ours.there.at - came.at;
            // How far the clock of the day is from that, either way.
            let apart = match ours.there.day.duration_since(came.day) {
                Ok(by_day) => by_day.abs_diff(by_clock),
                Err(back) => back.duration() + by_clock,
            };
            apart <= CLOCKS && ours.opened <= came.day
        })
    }

    /// Has Windows asked now, if it is not being asked.
    fn ask(&mut self) {
        if self.asked.is_none() {
            self.ask_again();
        }
    }

    /// Has Windows asked, though it is being asked: if the thread that asks hangs,
    /// this has another one begun.
    fn ask_again(&mut self) {
        self.asked = Some(Instant::now());
        self.kept.look();
    }

    /// Until the next that is known of the socket: what Windows says, or that
    /// its process has ended.
    async fn changed(&mut self) {
        if self.kept.answers.changed().await.is_err() {
            // Nobody answers any more: nothing goes.
            pending::<()>().await;
        }
        self.asked = None;
    }

    async fn until_lost(&mut self) {
        while !self.lost() {
            self.changed().await;
        }
    }
}

/// Returns whose it was, and whether it was refused or did not open: then the
/// program rests.
async fn flow(
    way: Arc<Way>,
    socket: Arc<UdpSocket>,
    mut looks: Looks,
    places: Arc<Semaphore>,
    port: u16,
    mut outlet: Outlet,
) -> (SocketAddr, bool) {
    let program = looks.program;
    let gone = go(&way, &socket, &mut looks, &places, port, &mut outlet).await;
    (program, gone.is_err())
}

/// Until Windows has said that the socket is the user's, and there is a place
/// for the flow, which is the keeper's from then on. What the program sends
/// meanwhile waits, and what becomes too old for that is let go.
async fn let_in(looks: &mut Looks, outlet: &mut Outlet, places: &Arc<Semaphore>) -> NetResult<()> {
    let until = looks.until;
    let first = async {
        while matches!(*looks.kept.answers.borrow(), Answer::Asked) {
            tokio::select! {
                () = looks.changed() => {}
                () = sleep(GOOD) => looks.ask_again(),
            }
        }
    };
    tokio::select! {
        biased;
        told = timeout_at(until, first) => told.map_err(|_| NetError::NotThere)?,
        never = outlet.shed() => match never {},
    }
    // An answer after its time does not count, however late this is looked at.
    if Instant::now() >= until || looks.runs_out().is_none() {
        return Err(NetError::NotThere);
    }
    let place = places.clone().try_acquire_owned();
    looks
        .kept
        .give(Box::new(place.map_err(|_| NetError::NotThere)?));
    Ok(())
}

/// Until the way of a flow is open at the manager, which `open` does. `None` if
/// the socket is no longer the one that was let in, or its process has ended,
/// before that. Nothing is sent meanwhile: what becomes too old for it is let go.
/// The flow is free again if it does not open in time.
async fn opening<T>(
    looks: &mut Looks,
    outlet: &mut Outlet,
    open: impl Future<Output = NetResult<T>>,
) -> NetResult<Option<T>> {
    tokio::select! {
        biased;
        () = looks.until_lost() => Ok(None),
        opened = timeout(OPENING, open) => Ok(Some(opened.map_err(|_| NetError::Away)??)),
        never = outlet.shed() => match never {},
    }
}

/// Until the program has been quiet, or the other end breaks off, or its socket
/// is no longer the one that was let in.
async fn go(
    way: &Way,
    socket: &UdpSocket,
    looks: &mut Looks,
    places: &Arc<Semaphore>,
    port: u16,
    outlet: &mut Outlet,
) -> NetResult<()> {
    let program = looks.program;
    // Whose it is comes before all else.
    let_in(looks, outlet, places).await?;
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
    // Without a rest, as when it ends later.
    let Some(mut stream) = opening(looks, outlet, open).await? else {
        return Ok(());
    };
    // Only now can the manager send anything for it.
    flow.allow();
    let (back, to_manager) = flow.ends();
    let to_program = |datagram: &[u8]| {
        // One that cannot go at once is thrown away.
        socket.try_send_to(datagram, program).ok();
    };
    let broken = async {
        stream.recv.read(&mut [0; 1]).await.ok();
    };
    carry(
        looks, outlet, back, to_manager, to_program, way.quiet, broken,
    )
    .await
}

/// Until a datagram waits in a queue, which stays there. With `shed`, Windows is
/// being asked: never, and what becomes too old meanwhile is let go.
async fn waits(outlet: &mut Outlet, shed: bool) {
    match shed {
        true => match outlet.shed().await {},
        false => outlet.waits().await,
    }
}

/// Until a datagram waits in one of the queues: whether it is the one of the
/// program. Where both have one, it is the one of the program if `up`.
async fn either(
    from_program: &mut Outlet,
    from_manager: &mut Outlet,
    shed: bool,
    up: bool,
) -> bool {
    match up {
        true => tokio::select! {
            biased;
            () = waits(from_program, shed) => true,
            () = waits(from_manager, shed) => false,
        },
        false => tokio::select! {
            biased;
            () = waits(from_manager, shed) => false,
            () = waits(from_program, shed) => true,
        },
    }
}

/// Carries what the program sends to the manager and what comes back to the
/// program, until the program has been `quiet`, or `broken` ends, or the socket is
/// no longer the one that was let in.
///
/// First comes the end of the process, then the end of the answer, and only then
/// a datagram, of the two directions in turn: one that is ready together with one
/// of those does not go. A datagram is taken from its queue only while the answer
/// is young enough, and that is looked at again right before it is sent:
/// otherwise it stays, has Windows asked, and waits for the answer.
async fn carry(
    looks: &mut Looks,
    from_program: &mut Outlet,
    from_manager: &mut Outlet,
    mut to_manager: impl FnMut(&[u8]),
    mut to_program: impl FnMut(&[u8]),
    quiet: Duration,
    broken: impl Future<Output = ()>,
) -> NetResult<()> {
    let mut broken = pin!(broken);
    let mut last = Instant::now();
    // Which direction is looked at first.
    let mut up = true;
    loop {
        // The flow ends both ways, and with it the one at the manager. Without a
        // rest: whatever sends from that address next is a new flow, and Windows is
        // asked about it anew.
        if looks.lost() {
            return Ok(());
        }
        let runs_out = looks.runs_out();
        let asked = looks.asked.filter(|_| runs_out.is_none());
        let shed = asked.is_some();
        tokio::select! {
            biased;
            () = looks.changed() => {}
            // From then on nothing is taken.
            () = sleep_until(runs_out.unwrap_or(last)), if runs_out.is_some() => {}
            // No answer for so long: asked again.
            () = sleep_until(asked.unwrap_or(last) + GOOD), if shed => looks.ask_again(),
            () = sleep_until(last + quiet) => return Ok(()),
            () = &mut broken => return Err(NetError::NotThere),
            program = either(from_program, from_manager, shed, up) => {
                // The flow may have been woken late.
                if looks.runs_out().is_none() {
                    looks.ask();
                } else if program {
                    if let Some((came, datagram)) = from_program.taken() {
                        last = Instant::now();
                        up = false;
                        if looks.passes(&came) {
                            to_manager(&datagram);
                            looks.kept.carried();
                        }
                    }
                } else if let Some((came, datagram)) = from_manager.taken() {
                    up = true;
                    if looks.passes(&came) {
                        to_program(&datagram);
                        looks.kept.carried();
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        sync::{
            Mutex,
            atomic::{AtomicBool, Ordering::SeqCst},
        },
        time::SystemTime,
    };

    use super::*;
    use crate::{
        counted,
        owner::{Ours, Place, Want},
    };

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
    fn way(ours: IsOurs) -> Arc<Way> {
        way_with(ours, owner::keeper())
    }

    fn way_with(ours: IsOurs, keeper: Arc<dyn Keeps>) -> Arc<Way> {
        let (_, servers) = watch::channel(None);
        let (_, line) = watch::channel(None);
        Arc::new(Way {
            id: "one".to_string(),
            servers,
            line,
            quiet: QUIET,
            ours,
            keeper,
        })
    }

    /// For TCP, which is not asked about here.
    fn never(_: SocketAddr, _: SocketAddr, _: Proto) -> bool {
        unreachable!()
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

    /// A keeper whose answers the test gives.
    #[derive(Default)]
    struct MadeUp {
        flows: Mutex<Vec<(SocketAddr, Arc<watch::Sender<Answer>>)>>,
        wants: Arc<Mutex<Vec<(SocketAddr, Want)>>>,
        /// Whether each is said to be the user's as soon as it comes.
        at_once: AtomicBool,
        /// The places it was given, each until the flow has ended.
        places: Arc<Mutex<Vec<(SocketAddr, Place)>>>,
        /// Whether it keeps them after that: as while it takes something down.
        keeps_places: Arc<AtomicBool>,
        /// Whether it takes a while to take a flow up.
        slow: AtomicBool,
    }

    impl Keeps for MadeUp {
        fn keep(&self, from: SocketAddr) -> Kept {
            if self.slow.load(SeqCst) {
                std::thread::sleep(Duration::from_millis(50));
            }
            let (tell, answers) = watch::channel(Answer::Asked);
            if self.at_once.load(SeqCst) {
                tell.send_replace(ours(SystemTime::UNIX_EPOCH).0);
            }
            self.flows.lock().unwrap().push((from, Arc::new(tell)));
            let (wants, places) = (self.wants.clone(), self.places.clone());
            let (given, keeps) = (self.places.clone(), self.keeps_places.clone());
            let wants = move |want| {
                wants.lock().unwrap().push((from, want));
                if want == Want::Gone && !keeps.load(SeqCst) {
                    places.lock().unwrap().retain(|(of, _)| *of != from);
                }
            };
            let gives = move |place| given.lock().unwrap().push((from, place));
            Kept::new(answers, Box::new(wants), Box::new(gives))
        }
    }

    impl MadeUp {
        fn tell(&self, from: SocketAddr, answer: Answer) {
            for (_, tell) in self.flows.lock().unwrap().iter().filter(|it| it.0 == from) {
                tell.send_replace(answer.clone());
            }
        }

        fn kept(&self) -> usize {
            self.flows.lock().unwrap().len()
        }

        fn wanted(&self, want: Want) -> usize {
            let wants = self.wants.lock().unwrap();
            wants.iter().filter(|(_, it)| *it == want).count()
        }
    }

    /// The answer that sockets opened at `opened` are the user's, as of now, and
    /// what tells that their process has ended.
    fn ours(opened: SystemTime) -> (Answer, Arc<AtomicBool>) {
        let ended = Arc::<AtomicBool>::default();
        let ours = Ours {
            taken: Stamp::now(),
            there: Stamp::now(),
            opened,
            ended: ended.clone(),
        };
        (Answer::Ours(Arc::new(ours)), ended)
    }

    /// Both clocks go on by so much, as they do while the PC is awake.
    async fn advance(by: Duration) {
        owner::AHEAD.set(owner::AHEAD.get() + by);
        tokio::time::advance(by).await;
    }

    const LONG_AGO: SystemTime = SystemTime::UNIX_EPOCH;
    const PROGRAM: SocketAddr = SocketAddr::new(std::net::IpAddr::V4(Ipv4Addr::LOCALHOST), 5);

    /// A flow as it carries, between two queues and two lists of what was sent on:
    /// of each datagram its first byte.
    struct Carrying {
        keeper: Arc<MadeUp>,
        program: Inlet,
        manager: Inlet,
        to_manager: Arc<Mutex<Vec<u8>>>,
        to_program: Arc<Mutex<Vec<u8>>>,
        /// Both, in the order they went.
        order: Arc<Mutex<Vec<u8>>>,
        waiting: udp::Count,
        task: tokio::task::JoinHandle<NetResult<()>>,
    }

    fn carrying() -> Carrying {
        let keeper = Arc::new(MadeUp::default());
        let waiting = udp::Count::default();
        let (program, mut from_program) = udp::queue(&waiting);
        let (manager, mut from_manager) = udp::queue(&waiting);
        let mut looks = Looks::new(&*keeper, PROGRAM, Instant::now());
        let to_manager = Arc::<Mutex<Vec<u8>>>::default();
        let to_program = Arc::<Mutex<Vec<u8>>>::default();
        let order = Arc::<Mutex<Vec<u8>>>::default();
        let (up, down) = (to_manager.clone(), to_program.clone());
        let (first, second) = (order.clone(), order.clone());
        let task = tokio::spawn(async move {
            let places = Arc::new(Semaphore::new(MAX_FLOWS));
            let_in(&mut looks, &mut from_program, &places).await?;
            let up = |datagram: &[u8]| {
                up.lock().unwrap().push(datagram[0]);
                first.lock().unwrap().push(datagram[0]);
            };
            let down = |datagram: &[u8]| {
                down.lock().unwrap().push(datagram[0]);
                second.lock().unwrap().push(datagram[0]);
            };
            let (program, manager) = (&mut from_program, &mut from_manager);
            carry(&mut looks, program, manager, up, down, QUIET, pending()).await
        });
        Carrying {
            keeper,
            program,
            manager,
            to_manager,
            to_program,
            order,
            waiting,
            task,
        }
    }

    impl Carrying {
        fn tell(&self, answer: Answer) {
            self.keeper.tell(PROGRAM, answer);
        }

        fn program_sends(&self, datagram: u8) {
            self.program
                .put(Instant::now(), Bytes::from(vec![datagram; 100]));
        }

        fn manager_sends(&self, datagram: u8) {
            self.manager
                .put(Instant::now(), Bytes::from(vec![datagram; 100]));
        }

        /// What went to the manager and what to the program, once the flow has
        /// done all it can without the clock going on.
        async fn went(&self) -> (Vec<u8>, Vec<u8>) {
            for _ in 0..20 {
                tokio::task::yield_now().await;
            }
            let (up, down) = (self.to_manager.lock(), self.to_program.lock());
            (up.unwrap().clone(), down.unwrap().clone())
        }

        /// How the flow ended. It has to have.
        async fn ended(self) -> NetResult<()> {
            let ended = timeout(Duration::from_secs(60), self.task).await;
            ended.expect("the flow goes on").unwrap()
        }
    }

    #[tokio::test]
    async fn a_udp_program_is_asked_about_once_and_not_for_each_datagram() {
        for known in [true, false] {
            let keeper = Arc::new(MadeUp::default());
            let socket = UdpSocket::from_std(bind(Type::DGRAM, 0).unwrap().into()).unwrap();
            let to = socket.local_addr().unwrap();
            let way = way_with(never, keeper.clone());
            let _gathering = tokio::spawn(gather(way, socket, to.port()));
            let program = UdpSocket::bind("127.0.0.1:0").await.unwrap();
            let from = program.local_addr().unwrap();
            for number in 0..20 {
                program.send_to(&[number; 8], to).await.unwrap();
                if number == 10 {
                    sleep(Duration::from_millis(50)).await;
                    let answer = match known {
                        true => ours(LONG_AGO).0,
                        false => Answer::Lost,
                    };
                    keeper.tell(from, answer);
                }
            }
            // Until all were taken.
            sleep(Duration::from_millis(300)).await;
            assert_eq!(keeper.kept(), 1);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_datagram_that_is_ready_when_the_answer_has_run_out_does_not_go() {
        let flow = carrying();
        flow.tell(ours(LONG_AGO).0);
        flow.program_sends(1);
        flow.manager_sends(11);
        assert_eq!(flow.went().await, (vec![1], vec![11]));
        // The keeper is told that it carries, and is not asked for a look.
        assert!(flow.keeper.wanted(Want::Carried) >= 2);
        assert_eq!(flow.keeper.wanted(Want::Look), 0);
        // Woken late: the answer has run out, and a datagram is ready each way.
        let late = Duration::from_millis(100);
        advance(GOOD - late).await;
        flow.program_sends(2);
        flow.manager_sends(12);
        advance(late).await;
        assert_eq!(flow.went().await, (vec![1], vec![11]));
        // They have Windows asked, once, and wait for what it says.
        assert_eq!(flow.keeper.wanted(Want::Look), 1);
        flow.tell(ours(LONG_AGO).0);
        assert_eq!(flow.went().await, (vec![1, 2], vec![11, 12]));
    }

    #[tokio::test(start_paused = true)]
    async fn nothing_goes_once_the_program_has_ended_though_a_datagram_is_ready() {
        // Windows has told it, and a datagram is ready each way.
        let flow = carrying();
        let (answer, ended) = ours(LONG_AGO);
        flow.tell(answer);
        flow.program_sends(1);
        assert_eq!(flow.went().await.0, [1]);
        flow.program_sends(2);
        flow.manager_sends(12);
        ended.store(true, SeqCst);
        flow.tell(Answer::Lost);
        assert_eq!(flow.went().await, (vec![1], vec![]));
        // Over, and without a rest.
        assert!(flow.ended().await.is_ok());
        // The flow has not heard of it yet: it sees it right before it sends.
        let flow = carrying();
        let (answer, ended) = ours(LONG_AGO);
        flow.tell(answer);
        assert_eq!(flow.went().await, (vec![], vec![]));
        flow.program_sends(2);
        flow.manager_sends(12);
        ended.store(true, SeqCst);
        assert_eq!(flow.went().await, (vec![], vec![]));
        assert!(flow.ended().await.is_ok());
        // The socket is another's by now.
        let flow = carrying();
        flow.tell(ours(LONG_AGO).0);
        assert_eq!(flow.went().await, (vec![], vec![]));
        flow.manager_sends(12);
        flow.tell(Answer::Lost);
        assert_eq!(flow.went().await, (vec![], vec![]));
        assert!(flow.ended().await.is_ok());
    }

    #[tokio::test(start_paused = true)]
    async fn what_waited_for_an_answer_goes_only_if_the_socket_is_older_than_it() {
        let later = || SystemTime::now() + Duration::from_secs(3600);
        // The socket that Windows tells of was opened after the datagram came:
        // another one sent that. It is the same after the clock was set back.
        let flow = carrying();
        flow.program_sends(1);
        assert_eq!(flow.went().await.0, [0u8; 0]);
        flow.tell(ours(later()).0);
        assert_eq!(flow.went().await.0, [0u8; 0]);
        // What comes after the answer goes on it.
        advance(Duration::from_millis(1)).await;
        flow.program_sends(2);
        assert_eq!(flow.went().await.0, [2]);
        // The same after a pause, both ways.
        advance(GOOD).await;
        flow.program_sends(3);
        flow.manager_sends(13);
        assert_eq!(flow.went().await, (vec![2], vec![]));
        flow.tell(ours(later()).0);
        assert_eq!(flow.went().await, (vec![2], vec![]));
        advance(Duration::from_millis(1)).await;
        flow.program_sends(4);
        flow.manager_sends(14);
        assert_eq!(flow.went().await, (vec![2, 4], vec![14]));
        // The socket had the port when the datagram came: it goes.
        let flow = carrying();
        flow.program_sends(1);
        flow.tell(ours(LONG_AGO).0);
        assert_eq!(flow.went().await.0, [1]);
    }

    #[tokio::test(start_paused = true)]
    async fn after_the_pc_slept_nothing_goes_on_what_was_said_before() {
        let flow = carrying();
        flow.tell(ours(LONG_AGO).0);
        flow.program_sends(1);
        assert_eq!(flow.went().await.0, [1]);
        // The clock that only goes on did not count the sleep.
        owner::AHEAD.set(Duration::from_secs(600));
        flow.program_sends(2);
        flow.manager_sends(12);
        assert_eq!(flow.went().await, (vec![1], vec![]));
        flow.program_sends(3);
        assert_eq!(flow.went().await, (vec![1], vec![]));
        assert_eq!(flow.keeper.wanted(Want::Look), 1);
        // They waited, and go with the answer that is from after the sleep.
        flow.tell(ours(LONG_AGO).0);
        assert_eq!(flow.went().await, (vec![1, 2, 3], vec![12]));
        owner::AHEAD.set(Duration::ZERO);
    }

    #[tokio::test(start_paused = true)]
    async fn both_queues_let_go_of_what_is_too_old_while_windows_is_asked() {
        use std::sync::atomic::Ordering::SeqCst;
        let flow = carrying();
        flow.tell(ours(LONG_AGO).0);
        assert_eq!(flow.went().await, (vec![], vec![]));
        advance(GOOD).await;
        for number in 0..60 {
            flow.program_sends(number);
            flow.manager_sends(number);
        }
        assert_eq!(flow.went().await, (vec![], vec![]));
        assert_eq!(flow.keeper.wanted(Want::Look), 1);
        assert_eq!(flow.waiting.load(SeqCst), 120 * 100);
        // Windows does not answer. Nothing of it is held for longer than it is of
        // any use, on either side.
        advance(Duration::from_millis(501)).await;
        assert_eq!(flow.went().await, (vec![], vec![]));
        assert_eq!(flow.waiting.load(SeqCst), 0);
        // So what comes now has room, and goes with the answer.
        flow.program_sends(100);
        flow.manager_sends(101);
        flow.tell(ours(LONG_AGO).0);
        assert_eq!(flow.went().await, (vec![100], vec![101]));
    }

    #[tokio::test(start_paused = true)]
    async fn a_new_flow_has_its_time_to_be_let_in_and_a_place_only_once_it_is() {
        use std::sync::atomic::Ordering::SeqCst;
        let keeper = MadeUp::default();
        let places = Arc::new(Semaphore::new(MAX_FLOWS));
        let waiting = udp::Count::default();
        let limit = Duration::from_secs(60);
        // Windows does not answer: the flow gives up, and held no place.
        let (inlet, mut outlet) = udp::queue(&waiting);
        inlet.put(Instant::now(), Bytes::from_static(&[0; 100]));
        let mut looks = Looks::new(&keeper, PROGRAM, Instant::now());
        let began = Instant::now();
        let refused = timeout(limit, let_in(&mut looks, &mut outlet, &places)).await;
        let refused = refused.expect("it waits on");
        assert!(matches!(refused, Err(NetError::NotThere)));
        assert_eq!(began.elapsed(), LET_IN);
        assert_eq!(places.available_permits(), MAX_FLOWS);
        // What it sent meanwhile was not held for longer than it is of use.
        assert_eq!(waiting.load(SeqCst), 0);
        // It asked again by itself while it waited: if the thread that asks
        // hangs, that has another one begun.
        assert!(keeper.wanted(Want::Look) >= 3);
        // Its time is counted from when it came. An answer after that does not
        // count, though it is there when the flow looks.
        let mut looks = Looks::new(&keeper, PROGRAM, Instant::now());
        advance(LET_IN).await;
        keeper.tell(PROGRAM, ours(LONG_AGO).0);
        assert!(let_in(&mut looks, &mut outlet, &places).await.is_err());
        assert_eq!(places.available_permits(), MAX_FLOWS);
        // Not the user's: refused at once.
        let mut looks = Looks::new(&keeper, PROGRAM, Instant::now());
        keeper.tell(PROGRAM, Answer::Lost);
        let began = Instant::now();
        assert!(let_in(&mut looks, &mut outlet, &places).await.is_err());
        assert_eq!(began.elapsed(), Duration::ZERO);
        drop(looks);
        // Forty that Windows answers for at the same moment: sixteen go.
        let mut all: Vec<Looks> = (0..40)
            .map(|_| Looks::new(&keeper, PROGRAM, Instant::now()))
            .collect();
        keeper.tell(PROGRAM, ours(LONG_AGO).0);
        let mut let_go = 0;
        for looks in &mut all {
            let_go += usize::from(let_in(looks, &mut outlet, &places).await.is_ok());
        }
        assert_eq!(let_go, MAX_FLOWS);
        assert_eq!(places.available_permits(), 0);
        // The places are the keeper's: while it has something to take down for a
        // flow that has ended, the place is not free.
        keeper.keeps_places.store(true, SeqCst);
        all.clear();
        assert_eq!(places.available_permits(), 0);
        let mut next = Looks::new(&keeper, PROGRAM, Instant::now());
        keeper.tell(PROGRAM, ours(LONG_AGO).0);
        assert!(let_in(&mut next, &mut outlet, &places).await.is_err());
        // It gives them back.
        keeper.places.lock().unwrap().clear();
        assert_eq!(places.available_permits(), MAX_FLOWS);
        let mut next = Looks::new(&keeper, PROGRAM, Instant::now());
        keeper.tell(PROGRAM, ours(LONG_AGO).0);
        assert!(let_in(&mut next, &mut outlet, &places).await.is_ok());
    }

    #[tokio::test(start_paused = true)]
    async fn what_was_read_before_the_answer_was_there_is_held_against_the_socket() {
        let later = || SystemTime::now() + Duration::from_secs(3600);
        let flow = carrying();
        flow.tell(ours(LONG_AGO).0);
        assert_eq!(flow.went().await, (vec![], vec![]));
        advance(GOOD).await;
        // Windows is being asked. A datagram comes after that began, and before
        // the look at the sockets: of a socket that is closed right after.
        let taken = Stamp::now();
        let ten = Duration::from_millis(10);
        advance(ten).await;
        flow.program_sends(1);
        assert_eq!(flow.went().await.0, [0u8; 0]);
        advance(ten).await;
        // The answer is about the socket that has the port now, opened since.
        let answer = |opened| Ours {
            taken,
            there: Stamp::now(),
            opened,
            ended: Arc::default(),
        };
        flow.tell(Answer::Ours(Arc::new(answer(later()))));
        assert_eq!(flow.went().await.0, [0u8; 0]);
        // Had the socket been there before, it would have gone.
        advance(GOOD).await;
        let taken = Stamp::now();
        advance(ten).await;
        flow.program_sends(2);
        assert_eq!(flow.went().await.0, [0u8; 0]);
        advance(ten).await;
        flow.tell(Answer::Ours(Arc::new(Ours {
            taken,
            ..answer(LONG_AGO)
        })));
        assert_eq!(flow.went().await.0, [2]);
    }

    #[tokio::test(start_paused = true)]
    async fn what_came_before_an_answer_is_thrown_away_if_the_clocks_went_apart() {
        let flow = carrying();
        flow.tell(ours(LONG_AGO).0);
        assert_eq!(flow.went().await, (vec![], vec![]));
        advance(GOOD).await;
        // The clock of the day is set back right after a datagram came.
        let ahead = owner::AHEAD.get();
        owner::AHEAD.set(ahead + Duration::from_secs(10));
        flow.program_sends(1);
        assert_eq!(flow.went().await.0, [0u8; 0]);
        owner::AHEAD.set(ahead);
        // The socket that has the port now was opened since: after the datagram,
        // but before it by the clock of the day.
        flow.tell(ours(owner::day()).0);
        assert_eq!(flow.went().await.0, [0u8; 0]);
        // Where the clocks agree, what waited goes.
        advance(GOOD).await;
        flow.program_sends(2);
        assert_eq!(flow.went().await.0, [0u8; 0]);
        flow.tell(ours(LONG_AGO).0);
        assert_eq!(flow.went().await.0, [2]);
    }

    #[tokio::test]
    async fn the_time_of_a_new_flow_is_counted_from_when_its_first_datagram_was_read() {
        let keeper = MadeUp::default();
        keeper.slow.store(true, SeqCst);
        let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let program = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let before = Stamp::now();
        program
            .send_to(&[1; 8], socket.local_addr().unwrap())
            .await
            .unwrap();
        datagram_comes(&socket).await;
        let mut room = Room::default();
        let (_, _, came) = room.take_at(&socket).unwrap().unwrap();
        // The moment right behind the read, by both clocks.
        assert!(before.at <= came.at && came.at <= Instant::now());
        assert!(before.day <= came.day && came.day <= owner::day());
        // The keeper takes its time to take the flow up: that is not added.
        let looks = Looks::new(&keeper, PROGRAM, came.at);
        assert_eq!(looks.until, came.at + LET_IN);
    }

    #[tokio::test(start_paused = true)]
    async fn a_flow_that_waits_for_an_answer_asks_again_by_itself() {
        let flow = carrying();
        flow.tell(ours(LONG_AGO).0);
        assert_eq!(flow.went().await, (vec![], vec![]));
        advance(GOOD).await;
        flow.program_sends(1);
        flow.went().await;
        assert_eq!(flow.keeper.wanted(Want::Look), 1);
        // Nothing comes, and nobody else asks.
        for asked in 2..5 {
            advance(GOOD).await;
            flow.went().await;
            assert_eq!(flow.keeper.wanted(Want::Look), asked);
        }
        // With the answer it is quiet again.
        flow.tell(ours(LONG_AGO).0);
        advance(4 * GOOD).await;
        flow.went().await;
        assert_eq!(flow.keeper.wanted(Want::Look), 4);
    }

    #[tokio::test(start_paused = true)]
    async fn the_two_directions_take_turns() {
        let flow = carrying();
        flow.tell(ours(LONG_AGO).0);
        assert_eq!(flow.went().await, (vec![], vec![]));
        // Both have more waiting than goes at once.
        for number in 1..=5 {
            flow.program_sends(number);
            flow.manager_sends(10 + number);
        }
        flow.went().await;
        let order = flow.order.lock().unwrap().clone();
        assert_eq!(order, [1, 11, 2, 12, 3, 13, 4, 14, 5, 15]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_flow_that_loses_its_socket_while_it_opens_ends_at_once() {
        use std::sync::atomic::Ordering::SeqCst;
        let keeper = MadeUp::default();
        let waiting = udp::Count::default();
        let (inlet, mut outlet) = udp::queue(&waiting);
        let second = Duration::from_secs(1);
        // The manager says nothing, and the program ends meanwhile.
        let mut looks = Looks::new(&keeper, PROGRAM, Instant::now());
        let (answer, ended) = ours(LONG_AGO);
        keeper.tell(PROGRAM, answer);
        inlet.put(Instant::now(), Bytes::from_static(&[0; 100]));
        let ends = async {
            sleep(second).await;
            // Nothing is held for longer than it is of use while it opens.
            assert_eq!(waiting.load(SeqCst), 0);
            ended.store(true, SeqCst);
            keeper.tell(PROGRAM, Answer::Lost);
        };
        let began = Instant::now();
        let never = pending::<NetResult<()>>();
        let (opened, ()) = tokio::join!(opening(&mut looks, &mut outlet, never), ends);
        assert!(matches!(opened, Ok(None)));
        assert_eq!(began.elapsed(), second);
        // The same when the socket is another's by then.
        let mut looks = Looks::new(&keeper, PROGRAM, Instant::now());
        keeper.tell(PROGRAM, ours(LONG_AGO).0);
        let lost = async {
            sleep(second).await;
            keeper.tell(PROGRAM, Answer::Lost);
        };
        let began = Instant::now();
        let never = pending::<NetResult<()>>();
        let (opened, ()) = tokio::join!(opening(&mut looks, &mut outlet, never), lost);
        assert!(matches!(opened, Ok(None)));
        assert_eq!(began.elapsed(), second);
        // An answer that only becomes old ends nothing: the manager has its time,
        // and no more.
        let mut looks = Looks::new(&keeper, PROGRAM, Instant::now());
        keeper.tell(PROGRAM, ours(LONG_AGO).0);
        let began = Instant::now();
        let never = pending::<NetResult<()>>();
        let opened = opening(&mut looks, &mut outlet, never).await;
        assert!(matches!(opened, Err(NetError::Away)));
        assert_eq!(began.elapsed(), OPENING);
        // And what the manager says is taken.
        let answers = async { Ok(7) };
        let opened = opening(&mut looks, &mut outlet, answers).await;
        assert!(matches!(opened, Ok(Some(7))));
    }

    #[tokio::test]
    async fn a_keeper_that_does_not_answer_takes_no_place_from_those_that_come_later() {
        let keeper = Arc::new(MadeUp::default());
        let socket = UdpSocket::from_std(bind(Type::DGRAM, 0).unwrap().into()).unwrap();
        let to = socket.local_addr().unwrap();
        let _gathering = tokio::spawn(gather(way_with(never, keeper.clone()), socket, to.port()));
        // Forty programs at once, and Windows says nothing of any.
        let mut programs = Vec::new();
        for _ in 0..40 {
            let program = UdpSocket::bind("127.0.0.1:0").await.unwrap();
            program.send_to(&[1; 8], to).await.unwrap();
            programs.push(program);
        }
        sleep(Duration::from_millis(200)).await;
        for program in &programs {
            program.send_to(&[2; 8], to).await.unwrap();
        }
        sleep(Duration::from_millis(200)).await;
        // No more wait than can go at a time, and none is asked about twice.
        assert_eq!(keeper.kept(), MAX_FLOWS);
        // Their time is over, counted from when each came: sixteen that Windows
        // answers for all find a place, while the first still rest.
        sleep(LET_IN - Duration::from_millis(400) + Duration::from_millis(200)).await;
        // Those that were refused rest, and are not asked about again meanwhile.
        let refused: Vec<SocketAddr> = {
            let flows = keeper.flows.lock().unwrap();
            flows.iter().map(|(program, _)| *program).collect()
        };
        for program in &programs {
            if refused.contains(&program.local_addr().unwrap()) {
                program.send_to(&[4; 8], to).await.unwrap();
            }
        }
        keeper.at_once.store(true, SeqCst);
        let mut good = Vec::new();
        for _ in 0..MAX_FLOWS {
            let program = UdpSocket::bind("127.0.0.1:0").await.unwrap();
            program.send_to(&[3; 8], to).await.unwrap();
            good.push(program);
        }
        sleep(Duration::from_millis(300)).await;
        assert_eq!(keeper.kept(), 2 * MAX_FLOWS);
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

    #[test]
    fn a_program_that_was_refused_rests_apart_from_the_places_and_few_are_remembered() {
        let program = |port| SocketAddr::from((Ipv4Addr::LOCALHOST, port));
        let now = Instant::now();
        let mut resting = Resting::default();
        assert!(!resting.rests(program(1), now));
        resting.rest(program(1), now);
        assert!(resting.rests(program(1), now));
        assert!(!resting.rests(program(2), now));
        // Until its rest is over, and no longer.
        let nearly = now + REFUSED - Duration::from_millis(1);
        assert!(resting.rests(program(1), nearly));
        assert!(!resting.rests(program(1), now + REFUSED));
        assert!(resting.0.is_empty());
        // Where more are refused than are remembered, the oldest are forgotten.
        for port in 0..100 {
            resting.rest(program(port), now);
        }
        assert_eq!(resting.0.len(), MAX_RESTING);
        assert!(!resting.rests(program(35), now));
        assert!(resting.rests(program(36), now) && resting.rests(program(99), now));
    }
}
