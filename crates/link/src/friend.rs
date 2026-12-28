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
    io::{AsyncRead, ReadBuf},
    sync::watch,
    task::JoinSet,
    time::{Instant, sleep_until, timeout},
};
use tokio_util::sync::CancellationToken;

use crate::{
    carry::Carried,
    invite::Invite,
    net::{ALPN, CLOSED, Key, Net, NetError, NetResult, Side, Stream},
    udp::Datagrams,
    words::{self, Ask, MAX_FRAME, Pack, Told, Who},
};

/// How long one attempt may take. It would not see a manager that comes back in the
/// middle.
const ATTEMPT: Duration = Duration::from_secs(3);
/// From the start of one attempt to the start of the next.
const AGAIN: Duration = Duration::from_millis(2500);
/// The same where it was turned away twice in a row, or the versions do not fit. It
/// may be that only the house was full, so it is not given up. Once is not enough: a
/// manager that is just ending looks the same.
const REFUSED_AGAIN: Duration = Duration::from_secs(30);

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

/// Keeps the connection to one manager until it is closed or dropped.
pub struct Friend {
    state: watch::Receiver<Linked>,
    servers: watch::Receiver<Option<Told>>,
    line: watch::Receiver<Option<Line>>,
    stop: CancellationToken,
    /// Ended with this.
    tasks: JoinSet<()>,
}

impl Friend {
    /// Within a tokio runtime. The same `key` each time, by which the manager knows
    /// this friend again.
    pub fn dial(key: Key, invite: Invite, net: Net) -> Friend {
        let (state, states) = watch::channel(Linked::Away);
        let (servers, told) = watch::channel(None);
        let (line, lines) = watch::channel(None);
        let stop = CancellationToken::new();
        let dialer = Dialer {
            key,
            invite,
            net,
            state,
            servers,
            line,
            stop: stop.clone(),
        };
        let mut tasks = JoinSet::new();
        tasks.spawn(dialer.run());
        Friend {
            state: states,
            servers: told,
            line: lines,
            stop,
            tasks,
        }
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
    /// hash: the manager can send anything.
    pub async fn bytes(&self, sha512: [u8; 64], from: u64) -> NetResult<Coming> {
        let line = self.line()?;
        let mut stream = line.ask(&Ask::Bytes { sha512, from }).await?;
        stream.end();
        let begun = stream.recv.read_exact(&mut [0; 1]).await;
        begun.map_err(|_| line.broken())?;
        Ok(Coming(stream))
    }

    /// Opens ports on this PC that lead to those of a server, as long as what is
    /// returned is kept. They stay the same when the connection was gone meanwhile.
    pub async fn carry(&self, id: &str) -> NetResult<Carried> {
        self.line()?;
        Carried::open(id, self.servers(), self.line.clone())
    }

    /// Takes leave of the manager, which so knows at once.
    pub async fn close(mut self) {
        self.stop.cancel();
        while self.tasks.join_next().await.is_some() {}
    }

    fn line(&self) -> NetResult<Line> {
        self.line.borrow().clone().ok_or(NetError::Away)
    }
}

/// A file on its way. It ends with an error if it does not come to its end.
pub struct Coming(Stream);

impl AsyncRead for Coming {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        AsyncRead::poll_read(Pin::new(&mut self.0.recv), cx, buffer)
    }
}

struct Dialer {
    key: Key,
    invite: Invite,
    net: Net,
    state: watch::Sender<Linked>,
    servers: watch::Sender<Option<Told>>,
    line: watch::Sender<Option<Line>>,
    stop: CancellationToken,
}

impl Dialer {
    async fn run(self) {
        let mut endpoint = None;
        let stop = self.stop.clone();
        tokio::select! {
            () = stop.cancelled() => {}
            () = self.dial(&mut endpoint) => {}
        }
        if let Some(line) = self.line.send_replace(None) {
            line.connection.close(CLOSED, b"");
        }
        self.become_(Linked::Away);
        if let Some(endpoint) = endpoint {
            endpoint.close().await;
        }
    }

    async fn dial(&self, endpoint: &mut Option<Endpoint>) {
        let mut before = Linked::Away;
        loop {
            let began = Instant::now();
            if endpoint.is_none() {
                *endpoint = self.net.endpoint(&self.key, Side::Friend).await.ok();
            }
            let ended = match endpoint {
                Some(endpoint) => self.once(endpoint).await,
                None => Linked::Away,
            };
            self.line.send_replace(None);
            self.become_(ended);
            let pause = match ended {
                Linked::Outdated { .. } => REFUSED_AGAIN,
                Linked::Refused if before == Linked::Refused => REFUSED_AGAIN,
                _ => AGAIN,
            };
            before = ended;
            sleep_until(began + pause).await;
        }
    }

    /// One connection, from the first word to its end. Returns how it stands then.
    async fn once(&self, endpoint: &Endpoint) -> Linked {
        let Some(address) = self.address() else {
            return Linked::Refused;
        };
        let connection = timeout(ATTEMPT, endpoint.connect(address, ALPN)).await;
        let Ok(Ok(connection)) = connection else {
            return Linked::Away;
        };
        let line = Line {
            datagrams: Datagrams::new(connection.clone()),
            connection,
        };
        let mut first = self.invite.secret.bytes().to_vec();
        let Ok(watch) = Ask::Watch.frame() else {
            return Linked::Away;
        };
        first.extend(watch);
        let Ok(mut told) = line.open(&first).await else {
            return self.turned_away(&line);
        };
        // Until this the state is as it was, so that it does not flicker.
        match self.hear(&mut told).await {
            Heard::Told => {}
            Heard::Nothing => return self.turned_away(&line),
            Heard::Outdated(who) => return Linked::Outdated { who },
        }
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
        };
        line.connection.close(CLOSED, b"");
        ended
    }

    fn address(&self) -> Option<EndpointAddr> {
        let id = EndpointId::from_bytes(&self.invite.host).ok()?;
        let address = EndpointAddr::new(id);
        Some(match &self.net {
            Net::Real { relay: Some(url) } => address.with_relay_url(RelayUrl::from(url.clone())),
            Net::Real { relay: None } => address,
            Net::Here { host } => address.with_ip_addr(([127, 0, 0, 1], *host).into()),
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
