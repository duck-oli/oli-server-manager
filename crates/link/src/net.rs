//! What both ends of the connection have in common: the key of a PC, the way out,
//! the limits, and a stream that does not end as if it were whole when it is not.

use std::{fmt, io, net::Ipv4Addr, time::Duration};

use iroh::{
    Endpoint, RelayMode, RelayUrl, SecretKey,
    address_lookup::{DnsAddressLookup, PkarrPublisher, PkarrResolver},
    dns::DnsResolver,
    endpoint::{
        Builder, PortmapperConfig, QuicTransportConfig, RecvStream, SendStream, VarInt, presets,
    },
};
use tokio::io::AsyncReadExt;
use url::Url;

use crate::words;

/// The name of what is spoken.
pub(crate) const ALPN: &[u8] = b"oli/1";
/// For how long one end hears nothing before it takes the other for gone. At 5
/// seconds quiet connections broke, as iroh gives a sign of life every 5.
const IDLE: Duration = Duration::from_secs(10);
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
/// What waits for a slow line. More would only be older once it is sent.
const SEND_WINDOW: u64 = 1 << 20;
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
    },
    /// Only within this PC, for tests: without relay and without looking anybody
    /// up. `host` is the port the manager listens on, and 0 there for a free one.
    Here { host: u16 },
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Side {
    Host,
    Friend,
}

impl Net {
    pub(crate) async fn endpoint(&self, key: &Key, side: Side) -> NetResult<Endpoint> {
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
        let builder = match self {
            Net::Real { relay } => real(builder, relay.as_ref(), side),
            Net::Here { host } => {
                let port = if side == Side::Host { *host } else { 0 };
                builder
                    .clear_ip_transports()
                    .bind_addr((Ipv4Addr::LOCALHOST, port))
                    .map_err(|_| NetError::NoNet)?
            }
        };
        builder.bind().await.map_err(|_| NetError::NoNet)
    }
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
    whole: bool,
}

impl Stream {
    pub fn new((send, recv): (SendStream, RecvStream)) -> Stream {
        Stream {
            send,
            recv,
            whole: false,
        }
    }

    /// All has been said.
    pub fn end(&mut self) {
        self.send.finish().ok();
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
