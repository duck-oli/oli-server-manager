//! The launcher's end: it finds the manager, and finds it again when it was gone.

use std::{
    io,
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
    time::Duration,
};

use futures_util::StreamExt;
use iroh::{
    Endpoint, EndpointAddr, EndpointId, RelayUrl,
    endpoint::{Connection, ConnectionError},
};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    sync::{Mutex, watch},
    task::JoinSet,
    time::{Instant, sleep_until, timeout},
};
use tokio_util::sync::CancellationToken;

use crate::{
    carry::Carried,
    invite::Invite,
    net::{ALPN, CLOSED, FILE_READ, Key, Net, NetError, NetResult, Side, Stream},
    udp::Datagrams,
    words::{self, Ask, MAX_FRAME, Pack, Player, Told, Who},
};

/// How long an attempt may take, up to the first list of servers, where there was a
/// link before. It would not see a manager that comes back in the middle.
const ATTEMPT: Duration = Duration::from_secs(3);
/// And for the first link: to look the manager up and to reach a relay takes longer.
const FIRST_ATTEMPT: Duration = Duration::from_secs(10);
/// Between two attempts.
const AGAIN: Duration = Duration::from_millis(2500);
/// The same after `REFUSALS` in a row. It may be that only the house is full, so it is
/// not given up.
const REFUSED_AGAIN: Duration = Duration::from_secs(10);
const REFUSALS: u32 = 4;
/// The same where one of the two is to be updated first.
const OUTDATED_AGAIN: Duration = Duration::from_secs(30);

/// How long an attempt may take.
fn limit(linked_before: bool) -> Duration {
    if linked_before {
        ATTEMPT
    } else {
        FIRST_ATTEMPT
    }
}

/// How long to wait after so many refusals in a row.
fn pause(ended: Linked, refusals: u32) -> Duration {
    match ended {
        Linked::Outdated { .. } => OUTDATED_AGAIN,
        Linked::Refused if refusals >= REFUSALS => REFUSED_AGAIN,
        _ => AGAIN,
    }
}

/// When the next attempt is, after a link that began then has just ended.
fn after_a_link(began: Instant, ended: Linked) -> Instant {
    match ended {
        // It was told just now, however long the link had held.
        Linked::Outdated { .. } => Instant::now() + pause(ended, 0),
        _ => began + pause(ended, 0),
    }
}

/// How it stands with the manager.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Linked {
    /// Not reached. It is tried on and on.
    Away,
    /// The link does not hold any more, or too many are in: that is not told.
    Refused,
    Outdated {
        who: Who,
    },
    Direct,
    /// Through a relay.
    Relayed,
}

/// The connection there is, for all that goes through it.
#[derive(Clone)]
pub(crate) struct Line {
    pub connection: Connection,
    pub datagrams: Arc<Datagrams>,
}

impl Line {
    pub async fn ask(&self, ask: &Ask) -> NetResult<Stream> {
        self.open(&ask.frame()?).await
    }

    async fn open(&self, first: &[u8]) -> NetResult<Stream> {
        let stream = self.connection.open_bi().await;
        let mut stream = Stream::new(stream.map_err(|_| NetError::Away)?);
        let sent = stream.send.write_all(first).await;
        sent.map_err(|_| NetError::Away)?;
        Ok(stream)
    }

    /// Why a stream broke off.
    fn broken(&self) -> NetError {
        match self.connection.close_reason() {
            Some(_) => NetError::Away,
            None => NetError::NotThere,
        }
    }
}

/// The launcher's end towards all its managers: one number, and so one endpoint of
/// iroh, however many managers there are. A relay knows an end by its number, so
/// that with an endpoint each they would push one another off it.
#[derive(Clone)]
pub struct Way(Arc<Shared>);

struct Shared {
    key: Key,
    net: Net,
    end: Mutex<End>,
}

enum End {
    /// Made by the first attempt that gets so far.
    Unmade,
    Made(Endpoint),
    Closed,
}

impl Way {
    /// The same `key` each time, by which the managers know this friend again.
    pub fn new(key: Key, net: Net) -> Way {
        let end = Mutex::new(End::Unmade);
        Way(Arc::new(Shared { key, net, end }))
    }

    /// Keeps a connection to the manager of a link. Within a tokio runtime.
    pub fn dial(&self, invite: Invite) -> Friend {
        let (state, states) = watch::channel(Linked::Away);
        let (servers, told) = watch::channel(None);
        let (line, lines) = watch::channel(None);
        let me = watch::Sender::new(None);
        let stop = CancellationToken::new();
        let dialer = Dialer {
            way: self.clone(),
            invite,
            state,
            servers,
            line,
            me: me.subscribe(),
            stop: stop.clone(),
        };
        let mut tasks = JoinSet::new();
        tasks.spawn(dialer.run());
        Friend {
            state: states,
            servers: told,
            line: lines,
            me,
            stop,
            tasks,
            own: None,
        }
    }

    /// Ends the endpoint, once its friends are closed: what they said last is on
    /// its way then. Nothing is dialled over it any more.
    pub async fn close(&self) {
        let end = std::mem::replace(&mut *self.0.end.lock().await, End::Closed);
        if let End::Made(endpoint) = end {
            endpoint.close().await;
        }
    }

    async fn endpoint(&self) -> Option<Endpoint> {
        let mut end = self.0.end.lock().await;
        if let End::Unmade = *end {
            let made = self.0.net.endpoint(&self.0.key, Side::Friend).await;
            *end = End::Made(made.ok()?);
        }
        match &*end {
            End::Made(endpoint) => Some(endpoint.clone()),
            End::Unmade | End::Closed => None,
        }
    }
}

/// Keeps the connection to one manager until it is closed or dropped.
pub struct Friend {
    state: watch::Receiver<Linked>,
    servers: watch::Receiver<Option<Told>>,
    line: watch::Receiver<Option<Line>>,
    /// Who plays here, for each link there is.
    me: watch::Sender<Option<Ask>>,
    stop: CancellationToken,
    /// Ended with this.
    tasks: JoinSet<()>,
    /// The endpoint of one that was dialled by itself, which ends with it.
    own: Option<Way>,
}

impl Friend {
    /// For one that knows one manager only, over a [`Way`] of its own. Who may
    /// know more dials each over the same one.
    pub fn dial(key: Key, invite: Invite, net: Net) -> Friend {
        let way = Way::new(key, net);
        let mut friend = way.dial(invite);
        friend.own = Some(way);
        friend
    }

    pub fn state(&self) -> watch::Receiver<Linked> {
        self.state.clone()
    }

    /// What was told last, also while the manager is away. `None` before the first.
    pub fn servers(&self) -> watch::Receiver<Option<Told>> {
        self.servers.clone()
    }

    /// What the game needs for a server.
    pub async fn pack(&self, id: &str) -> NetResult<Pack> {
        let line = self.line()?;
        let mut stream = line.ask(&Ask::Pack { id: id.into() }).await?;
        stream.end();
        let body = stream.body(MAX_FRAME).await?;
        Ok(Pack::read(&body.ok_or_else(|| line.broken())?)?)
    }

    /// A file of a list, from this byte on. Whoever reads it checks the size and the
    /// hash: the manager can send anything. Four come at a time, and a fifth waits here
    /// until one of them ends or is dropped.
    pub async fn bytes(&self, sha512: [u8; 64], from: u64) -> NetResult<Coming> {
        let line = self.line()?;
        let mut stream = line.ask(&Ask::Bytes { sha512, from }).await?;
        let begun = stream.recv.read_exact(&mut [0; 1]).await;
        begun.map_err(|_| line.broken())?;
        Ok(Coming { stream, unsaid: 0 })
    }

    /// Opens ports on this PC that lead to those of a server, as long as what is
    /// returned is kept. They stay the same when the connection was gone meanwhile.
    pub async fn carry(&self, id: &str) -> NetResult<Carried> {
        self.line()?;
        Carried::open(id, self.servers(), self.line.clone())
    }

    /// Says who plays here, or with `None` that nobody is signed in: now, if the
    /// manager is reached, and again on each link that is made anew. A name that
    /// is none of Minecraft's is not said.
    pub fn tell_me(&self, who: Option<Player>) {
        self.me.send_modify(|said| {
            let before = match said {
                Some(Ask::Me { number, .. }) => *number,
                _ => 0,
            };
            let number = before + 1;
            *said = Some(Ask::Me { number, who });
        });
    }

    /// Takes leave of the manager, which so knows at once.
    pub async fn close(mut self) {
        self.stop.cancel();
        while self.tasks.join_next().await.is_some() {}
        if let Some(way) = self.own.take() {
            way.close().await;
        }
    }

    fn line(&self) -> NetResult<Line> {
        self.line.borrow().clone().ok_or(NetError::Away)
    }
}

/// A file on its way. It ends with an error if it does not come to its end.
pub struct Coming {
    stream: Stream,
    /// How much was read since the manager was last told.
    unsaid: usize,
}

impl AsyncRead for Coming {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let before = buffer.filled().len();
        let read = AsyncRead::poll_read(Pin::new(&mut self.stream.recv), cx, buffer);
        self.unsaid += buffer.filled().len() - before;
        while self.unsaid >= FILE_READ {
            let said = Pin::new(&mut self.stream.send);
            match AsyncWrite::poll_write(said, cx, &[1]) {
                Poll::Ready(Ok(_)) => self.unsaid -= FILE_READ,
                // At the end of the file the manager listens no more.
                Poll::Ready(Err(_)) => self.unsaid = 0,
                Poll::Pending => break,
            }
        }
        read
    }
}

struct Dialer {
    way: Way,
    invite: Invite,
    state: watch::Sender<Linked>,
    servers: watch::Sender<Option<Told>>,
    line: watch::Sender<Option<Line>>,
    me: watch::Receiver<Option<Ask>>,
    stop: CancellationToken,
}

impl Dialer {
    async fn run(self) {
        let stop = self.stop.clone();
        tokio::select! {
            () = stop.cancelled() => {}
            () = self.dial() => {}
        }
        if let Some(line) = self.line.send_replace(None) {
            line.connection.close(CLOSED, b"");
        }
        self.become_(Linked::Away);
    }

    async fn dial(&self) {
        let mut linked = false;
        let mut refusals = 0;
        loop {
            let began = Instant::now();
            let begun = timeout(limit(linked), self.begin()).await;
            let (ended, wait) = match begun.unwrap_or(Err(Linked::Away)) {
                Ok((line, told)) => {
                    linked = true;
                    refusals = 0;
                    let ended = self.stay(line, told).await;
                    // A line that is lost is looked for at once, if it has held.
                    (ended, after_a_link(began, ended))
                }
                Err(ended) => {
                    refusals = match ended {
                        Linked::Refused => refusals + 1,
                        _ => 0,
                    };
                    (ended, Instant::now() + pause(ended, refusals))
                }
            };
            self.line.send_replace(None);
            self.become_(ended);
            sleep_until(wait).await;
        }
    }

    /// One attempt, up to the first list of servers. Until then the state is as it
    /// was, so that it does not flicker.
    async fn begin(&self) -> Result<(Line, Stream), Linked> {
        let address = self.address().ok_or(Linked::Refused)?;
        let endpoint = self.way.endpoint().await.ok_or(Linked::Away)?;
        let connection = endpoint.connect(address, ALPN).await;
        let connection = connection.map_err(|_| Linked::Away)?;
        let line = Line {
            datagrams: Datagrams::new(connection.clone()),
            connection,
        };
        let watch = Ask::Watch.frame().map_err(|_| Linked::Away)?;
        let first = [&self.invite.secret.bytes()[..], &watch].concat();
        let told = line.open(&first).await;
        let mut told = told.map_err(|_| self.turned_away(&line))?;
        match self.hear(&mut told).await {
            Heard::Told => Ok((line, told)),
            Heard::Nothing => Err(self.turned_away(&line)),
            Heard::Outdated(who) => Err(Linked::Outdated { who }),
        }
    }

    /// As long as the connection holds. Returns how it stands then.
    async fn stay(&self, line: Line, mut told: Stream) -> Linked {
        self.line.send_replace(Some(line.clone()));
        let path = async {
            let mut paths = std::pin::pin!(line.connection.paths_stream());
            while paths.next().await.is_some() {
                self.look_at(&line.connection);
            }
            line.connection.closed().await;
        };
        self.look_at(&line.connection);
        let listen = async {
            loop {
                match self.hear(&mut told).await {
                    Heard::Told => {}
                    Heard::Nothing => return Linked::Away,
                    Heard::Outdated(who) => return Linked::Outdated { who },
                }
            }
        };
        let ended = tokio::select! {
            ended = listen => ended,
            _ = path => Linked::Away,
            () = line.datagrams.run() => Linked::Away,
            () = self.say_who(&line) => Linked::Away,
        };
        line.connection.close(CLOSED, b"");
        ended
    }

    /// Says who plays here on this link, and again when that is another. It does
    /// not come back.
    async fn say_who(&self, line: &Line) {
        let mut me = self.me.clone();
        // Also what was said before this link.
        me.mark_changed();
        while me.changed().await.is_ok() {
            let said = me.borrow_and_update().clone();
            if let Some(said) = said
                && let Ok(mut stream) = line.ask(&said).await
            {
                stream.end();
            }
        }
        std::future::pending().await
    }

    fn address(&self) -> Option<EndpointAddr> {
        let id = EndpointId::from_bytes(&self.invite.host).ok()?;
        let address = EndpointAddr::new(id);
        Some(match &self.way.0.net {
            Net::Real { relay: Some(url) } => address.with_relay_url(RelayUrl::from(url.clone())),
            Net::Real { relay: None } => address,
            Net::Here { host } => address.with_ip_addr(([127, 0, 0, 1], *host).into()),
            Net::Among(ports) => {
                let (_, port) = ports.iter().find(|(host, _)| *host == self.invite.host)?;
                address.with_ip_addr(([127, 0, 0, 1], *port).into())
            }
        })
    }

    /// The next list of servers.
    async fn hear(&self, stream: &mut Stream) -> Heard {
        let told = match stream.body(MAX_FRAME).await {
            Ok(Some(body)) => Told::read(&body),
            Ok(None) => return Heard::Nothing,
            Err(error) => Err(error),
        };
        match told {
            Ok(told) => {
                self.servers.send_replace(Some(told));
                Heard::Told
            }
            Err(words::Error::Outdated { who }) => Heard::Outdated(who),
            Err(error) => {
                tracing::warn!(%error, "the list of servers is not taken");
                Heard::Nothing
            }
        }
    }

    /// Closed by the manager itself before anything was told: it does not let this
    /// one in.
    fn turned_away(&self, line: &Line) -> Linked {
        match line.connection.close_reason() {
            Some(ConnectionError::ApplicationClosed(_)) => Linked::Refused,
            _ => Linked::Away,
        }
    }

    fn look_at(&self, connection: &Connection) {
        let paths = connection.paths();
        // Between two paths none is chosen.
        if let Some(path) = paths.iter().find(|path| path.is_selected()) {
            self.become_(if path.is_relay() {
                Linked::Relayed
            } else {
                Linked::Direct
            });
        }
    }

    fn become_(&self, now: Linked) {
        let changed = self.state.send_if_modified(|state| {
            let changed = *state != now;
            *state = now;
            changed
        });
        if changed {
            tracing::info!(?now, "the connection to a manager");
        }
    }
}

enum Heard {
    Told,
    Nothing,
    Outdated(Who),
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        common::{self, LONG, TestDoor, tcp, udp},
        words::VERSION,
    };
    use iroh::endpoint::IncomingAddr;
    use tokio::net::UdpSocket;

    #[test]
    fn it_is_tried_again_soon_and_seldom_only_where_it_is_of_no_use() {
        assert_eq!(limit(false), Duration::from_secs(10));
        assert_eq!(limit(true), Duration::from_secs(3));
        let ms = Duration::from_millis;
        assert_eq!(pause(Linked::Away, 0), ms(2500));
        for refusals in 1..4 {
            assert_eq!(pause(Linked::Refused, refusals), ms(2500));
        }
        assert_eq!(pause(Linked::Refused, 4), ms(10_000));
        assert_eq!(pause(Linked::Refused, 9), ms(10_000));
        let who = Who::Manager;
        assert_eq!(pause(Linked::Outdated { who }, 0), ms(30_000));
        assert_eq!(VERSION, 1);
    }

    #[tokio::test(start_paused = true)]
    async fn a_link_that_held_is_looked_for_at_once_unless_it_is_outdated() {
        let began = Instant::now();
        tokio::time::advance(Duration::from_secs(100)).await;
        assert!(after_a_link(began, Linked::Away) <= Instant::now());
        let who = Who::Launcher;
        let next = after_a_link(began, Linked::Outdated { who });
        assert_eq!(next - Instant::now(), Duration::from_secs(30));
        // One that was lost as soon as it was there is not.
        let next = after_a_link(Instant::now(), Linked::Away);
        assert_eq!(next - Instant::now(), Duration::from_millis(2500));
    }

    /// It lets nobody open a second stream.
    #[tokio::test]
    async fn a_flow_that_does_not_open_is_given_up() {
        let here = Net::Here { host: 0 };
        let host = here.endpoint(&common::host_key(), Side::Host).await;
        let host = host.ok().unwrap();
        let port = host.bound_sockets()[0].port();
        let free = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let voice = free.local_addr().unwrap().port();
        drop(free);
        let door = TestDoor::new();
        let net = Net::Here { host: port };
        let friend = Friend::dial(Key::new([2; 32]), common::invite(&door), net);
        let connection = host.accept().await.unwrap().await.unwrap();
        let (mut send, _recv) = connection.accept_bi().await.unwrap();
        let card = common::card("one", vec![tcp(1), udp(voice)]);
        let told = common::told(vec![card]).frame().unwrap();
        send.write_all(&told).await.unwrap();
        common::until(&friend, Linked::Direct).await;
        let _carried = friend.carry("one").await.unwrap();
        let program = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        program.send_to(b"x", ("127.0.0.1", voice)).await.unwrap();
        let line = friend.line().ok().unwrap();
        common::wait("no flow", || line.datagrams.count() == 1).await;
        let began = Instant::now();
        common::wait("it is still held", || line.datagrams.count() == 0).await;
        let after = began.elapsed().as_secs();
        assert!((9..12).contains(&after), "{after}");
    }

    /// A relay knows an end by its number: two ends of one number push one another
    /// off it.
    #[tokio::test]
    async fn all_managers_are_dialled_from_one_end() {
        let here = Net::Here { host: 0 };
        let mut managers = Vec::new();
        for seed in [1, 3] {
            let host = here.endpoint(&Key::new([seed; 32]), Side::Host).await;
            managers.push((Key::new([seed; 32]).id(), host.ok().unwrap()));
        }
        let ports: Vec<([u8; 32], u16)> = managers
            .iter()
            .map(|(id, host)| (*id, host.bound_sockets()[0].port()))
            .collect();
        let way = Way::new(Key::new([2; 32]), Net::Among(ports.into()));
        let mut friends = Vec::new();
        let mut from = Vec::new();
        for (id, host) in &managers {
            let secret = crate::Secret::new([9; 32]);
            friends.push(way.dial(Invite { host: *id, secret }));
            let incoming = timeout(LONG, host.accept()).await.unwrap().unwrap();
            let IncomingAddr::Ip(address) = incoming.remote_addr() else {
                panic!("not from this PC");
            };
            from.push(address);
        }
        assert_eq!(from[0], from[1]);
    }

    /// It is there, as its signs of life say, and answers nothing.
    #[tokio::test]
    async fn a_manager_that_says_nothing_is_given_up_and_tried_again() {
        let here = Net::Here { host: 0 };
        let host = here.endpoint(&common::host_key(), Side::Host).await;
        let host = host.ok().unwrap();
        let port = host.bound_sockets()[0].port();
        let door = TestDoor::new();
        let net = Net::Here { host: port };
        let friend = Friend::dial(Key::new([2; 32]), common::invite(&door), net);
        let first = host.accept().await.unwrap().await.unwrap();
        let began = Instant::now();
        timeout(LONG, first.closed())
            .await
            .expect("it is not given up");
        let given_up = began.elapsed();
        assert!((9..12).contains(&given_up.as_secs()), "{given_up:?}");
        let second = timeout(LONG, host.accept()).await.unwrap().unwrap();
        let after = began.elapsed() - given_up;
        assert!((2..5).contains(&after.as_secs()), "{after:?}");
        drop(second);
        assert_eq!(*friend.state().borrow(), Linked::Away);
    }

    /// A voice server goes on sending to who is gone.
    #[tokio::test]
    async fn a_flow_ends_when_the_program_is_quiet_whatever_comes() {
        let server = UdpSocket::bind("127.0.0.2:0").await.unwrap();
        let voice = server.local_addr().unwrap().port();
        let ports = vec![tcp(1), udp(voice)];
        let door = TestDoor::with(ports.clone());
        let at = crate::Reachable::new(1, Some([127, 0, 0, 2].into()), ports);
        door.reach.lock().unwrap().insert("one".into(), at);
        let host = common::open(&door).await;
        let friend = common::join(2, &door, &host).await;
        let quiet = Duration::from_millis(500);
        let carried =
            Carried::open_until("one", friend.servers(), friend.line.clone(), quiet).unwrap();
        assert!(carried.taken().is_empty());
        let program = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        program.send_to(b"x", ("127.0.0.1", voice)).await.unwrap();
        let (_, from) = server.recv_from(&mut [0; 9]).await.unwrap();
        let sends = async {
            loop {
                server.send_to(b"y", from).await.ok();
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        };
        let ends = async {
            let mut byte = [0; 9];
            while timeout(Duration::from_millis(400), program.recv(&mut byte))
                .await
                .is_ok()
            {}
        };
        let ended = tokio::select! {
            () = sends => unreachable!(),
            ended = timeout(Duration::from_secs(4), ends) => ended,
        };
        assert!(ended.is_ok(), "it goes on");
    }
}
