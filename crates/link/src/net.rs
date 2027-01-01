//! What both ends of the connection have in common: the key of a PC, the way out,
//! the limits, and a stream that does not end as if it were whole when it is not.

use std::{
    fmt, io,
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
    time::Duration,
};

use futures_util::StreamExt;
use iroh::{
    Endpoint, EndpointId, RelayMode, RelayUrl, SecretKey,
    address_lookup::{DnsAddressLookup, PkarrPublisher, PkarrResolver},
    dns::DnsResolver,
    endpoint::{
        Builder, PortmapperConfig, QuicTransportConfig, RecvStream, SendStream, VarInt, presets,
    },
};
use tokio::{
    io::AsyncReadExt,
    time::{Instant, timeout},
};
use url::Url;

use crate::words;

/// The name of what is spoken.
pub(crate) const ALPN: &[u8] = b"oli/1";
/// For how long one end hears nothing before the connection ends, and a game with it: as
/// long as iroh holds a way over a relay. What no game goes over ends sooner, see
/// `Silence`. Of two ends the shorter time holds, and it was 10 seconds before.
const IDLE: Duration = Duration::from_secs(30);
/// The game goes before the files within a connection.
pub(crate) const GAME_FIRST: i32 = 1;
/// How long it may take to look up where a manager is.
const LOOKUP: Duration = Duration::from_secs(10);
/// How many streams a friend has at once.
pub(crate) const MAX_STREAMS: u32 = 100;
/// What is held of the other side for a connection until it is read.
pub(crate) const WINDOW: u32 = 16 << 20;
/// And of one stream of it. Even when nobody reads any stream of a friend's, these
/// do not fill `WINDOW`. What a friend sends is a game's: little.
const HOST_STREAM_WINDOW: u32 = 128 << 10;
/// The friend takes files, and so has room for a long way.
const FRIEND_STREAM_WINDOW: u32 = 1 << 20;
const _: () = assert!(HOST_STREAM_WINDOW * MAX_STREAMS <= WINDOW);
/// What one is given who has not shown the secret: room for it and one ask.
const STRANGER_WINDOW: u32 = 4 << 10;
const STRANGER_STREAMS: u32 = 1;
/// What a connection has on its way at most, sent or not. Where it is full, nothing
/// can be written, however urgent.
const SEND_WINDOW: u64 = 2 << 20;
/// So one file has only this part of it on its way, and a friend so many files at a
/// time. The other half is the game's.
pub(crate) const FILE_ON_WAY: usize = 256 << 10;
pub(crate) const FILES: usize = 4;
const _: () = assert!((FILE_ON_WAY * FILES) as u64 * 2 <= SEND_WINDOW);
/// The friend says with one byte that so much of a file was read.
pub(crate) const FILE_READ: usize = 32 << 10;
/// Two of the largest datagrams. When more wait, the oldest are thrown away.
const DATAGRAM_BUFFER: usize = 128 << 10;

/// The code of a stream that ends in the middle. The other side is told no reason.
const BROKEN: VarInt = VarInt::from_u32(1);
/// The code of every connection that is closed, whatever the reason is.
pub(crate) const CLOSED: VarInt = VarInt::from_u32(0);

/// Without the text of what went wrong below, which can hold an address.
#[derive(Debug, thiserror::Error)]
pub enum NetError {
    #[error("this PC cannot be connected")]
    NoNet,
    #[error("the other side is not reached")]
    Away,
    /// Or it may not be had.
    #[error("the other side does not have it")]
    NotThere,
    #[error(transparent)]
    Words(#[from] words::Error),
    #[error("a port of this PC cannot be used")]
    Port(#[from] io::Error),
}

pub type NetResult<T> = std::result::Result<T, NetError>;

/// What a PC proves with that it is the one it says. Whoever has it can pass for
/// that PC.
#[derive(Clone)]
pub struct Key(SecretKey);

impl Key {
    /// A new one, that no other PC has.
    pub fn generate() -> Key {
        Key(SecretKey::generate())
    }

    pub fn new(bytes: [u8; 32]) -> Key {
        Key(SecretKey::from_bytes(&bytes))
    }

    /// To be stored where only this user reads.
    pub fn bytes(&self) -> [u8; 32] {
        self.0.to_bytes()
    }

    /// The number the others know this PC by: `Invite::host` of a manager.
    pub fn id(&self) -> [u8; 32] {
        *self.0.public().as_bytes()
    }
}

impl fmt::Debug for Key {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("Key(..)")
    }
}

/// Which way the two find each other.
#[derive(Debug, Clone)]
pub enum Net {
    /// Through the internet, with a relay where there is no direct way.
    Real {
        /// `None` for the public ones of iroh. Both sides need the same.
        relay: Option<Url>,
        /// The UDP port of the manager's end, which stays the same so that a router
        /// can let it through. 0 for any, as at the friend's end, and any other is
        /// taken where another program has this one.
        port: u16,
    },
    /// Only within this PC, for tests: without relay and without looking anybody
    /// up. `host` is the port the manager listens on, and 0 there for a free one.
    Here { host: u16 },
    /// `Here` for the friend's end with more than one manager: the port of each by
    /// its number. For tests.
    #[doc(hidden)]
    Among(std::sync::Arc<[([u8; 32], u16)]>),
    /// Through a relay on this PC, for tests. The manager is at 127.0.0.1 and the
    /// friend at ::1, so that there is no direct way but one that a test lays. The
    /// relay is the one the manager is at now.
    #[doc(hidden)]
    Through {
        relay: tokio::sync::watch::Receiver<Url>,
    },
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Side {
    Host,
    Friend,
}

impl Net {
    /// The friend's end by itself, for a test that speaks as a stranger would.
    #[doc(hidden)]
    pub async fn raw(&self, key: &Key) -> NetResult<Endpoint> {
        self.endpoint(key, Side::Friend).await
    }

    pub(crate) async fn endpoint(&self, key: &Key, side: Side) -> NetResult<Endpoint> {
        let port = match self {
            Net::Real { port, .. } if side == Side::Host => *port,
            _ => 0,
        };
        bound_at(port, |port| self.builder(key, side, port)).await
    }

    /// The relay that the manager of this number is at now, as it would be found by a new
    /// dial. `None` where that is not told, or cannot be another.
    pub(crate) async fn relay_of(&self, id: EndpointId, endpoint: &Endpoint) -> Option<RelayUrl> {
        match self {
            Net::Real { relay: None, .. } => {
                let found = endpoint.address_lookup().ok()?.resolve(id);
                let mut found = std::pin::pin!(found);
                let first = async {
                    while let Some(found) = found.next().await {
                        if let Ok(Ok(found)) = found {
                            return found.into_endpoint_addr().relay_urls().next().cloned();
                        }
                    }
                    None
                };
                timeout(LOOKUP, first).await.ok().flatten()
            }
            Net::Through { relay } => Some(relay.borrow().clone().into()),
            _ => None,
        }
    }

    /// `port` is that of a real one.
    fn builder(&self, key: &Key, side: Side, port: u16) -> NetResult<Builder> {
        let builder = Endpoint::builder(presets::Minimal)
            .secret_key(key.0.clone())
            .transport_config(transport(side))
            // The router is not asked for an open port.
            .portmapper_config(PortmapperConfig::Disabled)
            // No other company's DNS is asked when the PC's own fails.
            .dns_resolver(
                DnsResolver::builder()
                    .with_system_defaults()
                    .disable_fallback()
                    .build(),
            );
        let builder = match side {
            Side::Host => builder.alpns(vec![ALPN.to_vec()]),
            Side::Friend => builder,
        };
        let here = IpAddr::from(Ipv4Addr::LOCALHOST);
        let (builder, at) = match self {
            Net::Real { relay, .. } => {
                let builder = real(builder, relay.as_ref(), side);
                // The other family goes without one that stays.
                let builder = builder.bind_addr((Ipv4Addr::UNSPECIFIED, port));
                return builder.map_err(|_| NetError::NoNet);
            }
            Net::Here { host } if side == Side::Host => (builder, (here, *host)),
            Net::Here { .. } | Net::Among(_) => (builder, (here, 0)),
            Net::Through { relay } => {
                let at = match side {
                    Side::Host => here,
                    Side::Friend => Ipv6Addr::LOCALHOST.into(),
                };
                let relay = RelayMode::custom([RelayUrl::from(relay.borrow().clone())]);
                (builder.relay_mode(relay), (at, 0))
            }
        };
        builder
            .clear_ip_transports()
            .bind_addr(at)
            .map_err(|_| NetError::NoNet)
    }
}

/// At this port, or at any where that is not to be had.
async fn bound_at(port: u16, builder: impl Fn(u16) -> NetResult<Builder>) -> NetResult<Endpoint> {
    if port != 0 {
        match builder(port)?.bind().await {
            Ok(endpoint) => return Ok(endpoint),
            Err(_) => tracing::warn!("the port of the connection is taken: any other is used"),
        }
    }
    let any = builder(0)?.bind().await;
    any.map_err(|_| NetError::NoNet)
}

/// The manager only says where it is, and the friend only asks: a friend's record
/// would tell others when the launcher runs.
fn real(builder: Builder, relay: Option<&Url>, side: Side) -> Builder {
    let builder = builder.relay_mode(match relay {
        Some(url) => RelayMode::custom([RelayUrl::from(url.clone())]),
        None => RelayMode::Default,
    });
    match side {
        Side::Host => builder.address_lookup(PkarrPublisher::n0_dns()),
        Side::Friend => builder
            .address_lookup(PkarrResolver::n0_dns())
            .address_lookup(DnsAddressLookup::n0_dns()),
    }
}

fn transport(side: Side) -> QuicTransportConfig {
    let (streams, window, stream_window) = match side {
        Side::Host => (STRANGER_STREAMS, STRANGER_WINDOW, HOST_STREAM_WINDOW),
        // A manager opens no streams.
        Side::Friend => (0, WINDOW, FRIEND_STREAM_WINDOW),
    };
    let idle = VarInt::from_u32(IDLE.as_millis() as u32);
    QuicTransportConfig::builder()
        .max_idle_timeout(Some(idle.into()))
        .max_concurrent_bidi_streams(streams.into())
        .max_concurrent_uni_streams(0u32.into())
        .receive_window(window.into())
        .stream_receive_window(stream_window.into())
        .send_window(SEND_WINDOW)
        .datagram_receive_buffer_size(Some(DATAGRAM_BUFFER))
        .datagram_send_buffer_size(DATAGRAM_BUFFER)
        .build()
}

/// A stream both ways. Dropped before `end`, it breaks off at the other side too:
/// on its own it would end there as if all had been said.
pub(crate) struct Stream {
    pub send: SendStream,
    pub recv: RecvStream,
    /// When it was opened, or came.
    pub since: Instant,
    whole: bool,
}

impl Stream {
    pub fn new((send, recv): (SendStream, RecvStream)) -> Stream {
        Stream {
            send,
            recv,
            since: Instant::now(),
            whole: false,
        }
    }

    /// All has been said.
    pub fn end(&mut self) {
        self.send.finish().ok();
        self.whole = true;
    }

    /// Breaks it off, also after `end`: what has not arrived yet does not any more, and
    /// the other side sees no end but a break.
    pub fn break_off(&mut self) {
        self.send.reset(BROKEN).ok();
        self.whole = true;
    }

    /// The body of a message of at most `most` bytes. Room is taken only for what
    /// comes. `None` if the stream ends or breaks off.
    pub async fn body(&mut self, most: usize) -> words::Result<Option<Vec<u8>>> {
        let mut head = [0; 4];
        if self.recv.read_exact(&mut head).await.is_err() {
            return Ok(None);
        }
        let length = words::body_length(head)?;
        if length > most {
            return Err(words::Error::TooLong);
        }
        let mut body = Vec::new();
        let read = (&mut self.recv)
            .take(length as u64)
            .read_to_end(&mut body)
            .await;
        Ok((read.is_ok() && body.len() == length).then_some(body))
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        if !self.whole {
            self.send.reset(BROKEN).ok();
        }
    }
}

/// Where iroh and what it is made of write their log from.
const LOUD: [&str; 7] = [
    "iroh",
    "n0_",
    "netdev",
    "netwatch",
    "noq",
    "pkarr",
    "portmapper",
];

/// Whether a line of the log from `target` may be written. iroh's own lines hold
/// addresses and the numbers of PCs, at every level. An app that connects puts this
/// before its log, as a filter over all of it, and writes nothing below `INFO`: there
/// the HTTP crates name the servers they go to.
///
/// ```
/// use tracing_subscriber::{filter::filter_fn, layer::SubscriberExt};
///
/// let log = tracing_subscriber::fmt()
///     .finish()
///     .with(filter_fn(|line| mcsm_link::may_log(line.target())));
/// # drop(log);
/// ```
pub fn may_log(target: &str) -> bool {
    !LOUD.iter().any(|name| target.starts_with(name))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::common::LONG;

    #[test]
    fn iroh_is_given_the_limits() {
        // What is set is only to be seen this way.
        let host = format!("{:?}", transport(Side::Host));
        let friend = format!("{:?}", transport(Side::Friend));
        for (settings, streams, window, each) in [
            (host, 1, 4 << 10, 128 << 10),
            (friend, 0, 16 << 20, 1 << 20),
        ] {
            for said in [
                "max_idle_timeout: Some(30000)".to_string(),
                format!("max_concurrent_bidi_streams: {streams},"),
                "max_concurrent_uni_streams: 0,".to_string(),
                format!(" receive_window: {window},"),
                format!("stream_receive_window: {each},"),
                format!(" send_window: {},", 2 << 20),
                format!("datagram_receive_buffer_size: Some({})", 128 << 10),
                format!("datagram_send_buffer_size: {},", 128 << 10),
            ] {
                assert!(settings.contains(&said), "{said}: {settings}");
            }
        }
        // And a friend who is in.
        assert_eq!((MAX_STREAMS, WINDOW), (100, 16 << 20));
    }

    #[test]
    fn the_router_is_asked_for_nothing() {
        let key = Key::new([1; 32]);
        let real = Net::Real {
            relay: None,
            port: 0,
        };
        for net in [real, Net::Here { host: 0 }] {
            for side in [Side::Host, Side::Friend] {
                let builder = format!("{:?}", net.builder(&key, side, 0).ok().unwrap());
                assert!(builder.contains("portmapper_config: Disabled"), "{builder}");
            }
        }
    }

    #[tokio::test]
    async fn the_port_stays_unless_another_has_it() {
        let free = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let port = free.local_addr().unwrap().port();
        let key = Key::new([1; 32]);
        let open = || bound_at(port, |host| Net::Here { host }.builder(&key, Side::Host, 0));
        let at = |endpoint: &Endpoint| endpoint.bound_sockets()[0].port();
        let other = open().await.ok().unwrap();
        assert!(at(&other) != port && at(&other) != 0);
        drop(free);
        for _ in 0..2 {
            let endpoint = open().await.ok().unwrap();
            assert_eq!(at(&endpoint), port);
            endpoint.close().await;
            drop(endpoint);
            crate::common::wait("it is not let go", || {
                std::net::UdpSocket::bind(("127.0.0.1", port)).is_ok()
            })
            .await;
        }
    }

    #[test]
    fn a_real_end_is_at_the_port_that_stays() {
        let key = Key::new([1; 32]);
        let net = Net::Real {
            relay: None,
            port: 23456,
        };
        let builder = net.builder(&key, Side::Host, 23456).ok().unwrap();
        let builder = format!("{builder:?}");
        assert!(
            builder.contains("0.0.0.0/0, port: 23456, is_required: true, is_default: true"),
            "{builder}"
        );
    }

    #[tokio::test]
    async fn what_a_friend_does_not_read_ends_at_the_window() {
        let here = Net::Here { host: 0 };
        let host = here.endpoint(&Key::new([1; 32]), Side::Host).await.ok();
        let host = host.unwrap();
        let friend = here.endpoint(&Key::new([2; 32]), Side::Friend).await.ok();
        let friend = friend.unwrap();
        let address = iroh::EndpointAddr::new(host.id()).with_ip_addr(host.bound_sockets()[0]);
        let (here, there) = tokio::join!(friend.connect(address, ALPN), async {
            host.accept().await.unwrap().await.unwrap()
        });
        let here = here.unwrap();
        there.set_max_concurrent_bi_streams(MAX_STREAMS.into());
        there.set_receive_window(WINDOW.into());
        let mut streams = Vec::new();
        for _ in 0..20 {
            let (mut send, recv) = here.open_bi().await.unwrap();
            send.write_all(b"x").await.unwrap();
            streams.push((send, recv, there.accept_bi().await.unwrap().0));
        }
        // Each of them has room for more than its part of the whole.
        let piece = vec![0; 64 << 10];
        let mut sent = 0;
        let pause = Duration::from_millis(200);
        for (_, _, send) in &mut streams {
            while let Ok(wrote) = timeout(pause, send.write(&piece)).await {
                sent += wrote.unwrap();
            }
        }
        assert_eq!(sent, WINDOW as usize);
        // What is read makes room again, for a stream that had none. That is said once
        // it is an eighth of the whole.
        for (_, recv, _) in &mut streams[..3] {
            recv.read_exact(&mut vec![0; 1 << 20]).await.unwrap();
        }
        let last = &mut streams[19].2;
        timeout(LONG, last.write_all(&piece))
            .await
            .unwrap()
            .unwrap();
    }
}
