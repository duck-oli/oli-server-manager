//! The two services that are asked about the connection from outside: ipify.org
//! for the address of the home, mcstatus.io for whether it can be reached. They
//! get the address and the port and nothing else, and no address or domain is
//! written to the log or into the text of an error.

use std::net::{IpAddr, Ipv4Addr};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use reqwest::header::HeaderMap;
use serde::{Deserialize, Serialize};

use crate::http::Http;
use crate::plans::unix_seconds;
use crate::reach::object;
use crate::{Error, Result};

const ADDRESS_BASE: &str = "https://api.ipify.org";
const STATUS_BASE: &str = "https://api.mcstatus.io";
/// An address is at most 15 bytes, and a line end.
const MAX_ADDRESS: usize = 64;
/// An answer holds the icon of the server, which is some KB.
const MAX_STATUS: usize = 1 << 20;
/// How long mcstatus.io gives the same answer again.
const KEPT_THERE: Duration = Duration::from_secs(60);
/// The longest a domain can be, and the longest its lookup may take.
const MAX_DOMAIN: usize = 253;
const LOOKUP_LIMIT: Duration = Duration::from_secs(10);

/// Whether the server can be reached from outside.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Answer {
    Open,
    /// The service said that it cannot.
    Closed,
    /// The service did not say either.
    Unknown,
}

/// What one check found.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Checked {
    /// When the service looked, which can be before it was asked.
    #[serde(with = "unix_seconds")]
    pub at: SystemTime,
    pub java: Answer,
    /// `None` if Bedrock was not asked about.
    pub bedrock: Option<Answer>,
    /// The service gave an answer it had already: after this long it looks
    /// anew.
    #[serde(skip)]
    pub again_in: Option<Duration>,
}

pub struct Outside {
    http: Arc<Http>,
    address_base: String,
    status_base: String,
}

impl Outside {
    pub fn new(http: Arc<Http>) -> Outside {
        Outside {
            http,
            address_base: ADDRESS_BASE.to_string(),
            status_base: STATUS_BASE.to_string(),
        }
    }

    /// Replaces the two services, for tests.
    pub fn with_sources(mut self, address: &str, status: &str) -> Outside {
        self.address_base = address.to_string();
        self.status_base = status.to_string();
        self
    }

    /// The address of the home on the internet.
    pub async fn address(&self) -> Result<Ipv4Addr> {
        let url = &self.address_base;
        let answer = self.http.small(url, MAX_ADDRESS).await?;
        std::str::from_utf8(&answer)
            .ok()
            .and_then(|text| text.trim().parse().ok())
            .filter(|address| is_public(*address))
            // Without what was answered: it may be the address.
            .ok_or_else(|| Error::BadAnswer {
                url: url.clone(),
                reason: "it is not a public IPv4 address".to_string(),
            })
    }

    /// Whether `host`, an address or a domain, can be reached at `port`, and
    /// at the port of Bedrock if there is one. What cannot be found out is
    /// `Unknown`. Dropping this ends the requests.
    pub async fn check(&self, host: &str, port: u16, bedrock: Option<u16>) -> Checked {
        let pressed = SystemTime::now();
        // Anything else could make another request of this one.
        let host = is_host(host).then_some(host);
        let (java, bedrock) = tokio::join!(self.status("java", host, port, pressed), async {
            match bedrock {
                Some(port) => Some(self.status("bedrock", host, port, pressed).await),
                None => None,
            }
        });
        let had: Vec<_> = [Some(java), bedrock]
            .into_iter()
            .flatten()
            .filter_map(|status| status.had)
            .collect();
        Checked {
            at: had.iter().map(|(at, _)| *at).min().unwrap_or(pressed),
            java: java.answer,
            bedrock: bedrock.map(|bedrock| bedrock.answer),
            again_in: had.iter().map(|(_, wait)| *wait).max(),
        }
    }

    /// The IPv4 addresses `domain` points to, as this PC finds them; `None` if
    /// that cannot be told now.
    pub async fn points_to(&self, domain: &str) -> Option<Vec<Ipv4Addr>> {
        if !is_host(domain) {
            return None;
        }
        let lookup = tokio::net::lookup_host((domain, 0));
        let found = tokio::time::timeout(LOOKUP_LIMIT, lookup)
            .await
            .ok()?
            .ok()?;
        let mut addresses: Vec<Ipv4Addr> = found
            .filter_map(|address| match address.ip() {
                IpAddr::V4(address) => Some(address),
                IpAddr::V6(_) => None,
            })
            .collect();
        addresses.sort();
        addresses.dedup();
        Some(addresses)
    }

    /// What mcstatus.io says of one port.
    async fn status(
        &self,
        edition: &str,
        host: Option<&str>,
        port: u16,
        pressed: SystemTime,
    ) -> Status {
        let unknown = Status {
            answer: Answer::Unknown,
            had: None,
        };
        let Some(host) = host else {
            return unknown;
        };
        // `query` would have it ask the server for more, which is not needed.
        let query = if edition == "java" {
            "?query=false"
        } else {
            ""
        };
        let url = format!(
            "{}/v2/status/{edition}/{host}:{port}{query}",
            self.status_base
        );
        // The error is let go: it can hold the address.
        let Ok((headers, body)) = self.http.small_with_headers(&url, MAX_STATUS).await else {
            return unknown;
        };
        match object::<Said>(&body) {
            Some(said) if said.port == port => Status {
                answer: match said.online {
                    true => Answer::Open,
                    false => Answer::Closed,
                },
                had: had_already(&headers, &said, pressed),
            },
            _ => unknown,
        }
    }
}

/// What is read of an answer of mcstatus.io. One without these is of a shape
/// that is not known.
#[derive(Deserialize)]
struct Said {
    online: bool,
    port: u16,
    /// Milliseconds since 1970, by the clock of the service.
    retrieved_at: u64,
    expires_at: Option<u64>,
}

#[derive(Clone, Copy)]
struct Status {
    answer: Answer,
    /// When the answer was looked up and how long until it is looked up anew,
    /// if the service had it already.
    had: Option<(SystemTime, Duration)>,
}

/// Whether the answer is one that was there before it was asked for, and then
/// of when it is and how long it stays.
fn had_already(
    headers: &HeaderMap,
    said: &Said,
    pressed: SystemTime,
) -> Option<(SystemTime, Duration)> {
    let text = |name: &str| headers.get(name).and_then(|value| value.to_str().ok());
    let number = |name: &str| text(name).and_then(|value| value.parse::<u64>().ok());
    let retrieved = UNIX_EPOCH.checked_add(Duration::from_millis(said.retrieved_at))?;
    // How long a cache on the way has had it, with the headers of then.
    let passed_on = number("age").unwrap_or(0);
    // The word of the service counts before its time, as the clock of this PC
    // may be wrong.
    let had = passed_on > 0
        || match text("x-cache-hit") {
            Some(hit) => hit.eq_ignore_ascii_case("true"),
            None => retrieved < pressed,
        };
    if !had {
        return None;
    }
    let left = match number("x-cache-time-remaining") {
        Some(seconds) => Duration::from_secs(seconds.saturating_sub(passed_on)),
        None => said
            .expires_at
            .and_then(|at| UNIX_EPOCH.checked_add(Duration::from_millis(at)))
            .map_or(KEPT_THERE, |at| {
                at.duration_since(pressed).unwrap_or_default()
            }),
    };
    // A clock that is behind would give a time that has not been yet.
    let at = retrieved.min(pressed - Duration::from_secs(passed_on.min(KEPT_THERE.as_secs())));
    Some((at, left.clamp(Duration::from_secs(1), KEPT_THERE)))
}

/// Splits what the user wrote as their domain into the name and the port, if
/// one is written. `None` if it is neither: letters, digits, `-` and `.`, at
/// most 253 of them.
pub fn split_domain(text: &str) -> Option<(String, Option<u16>)> {
    let text = text.trim();
    let (host, port) = match text.split_once(':') {
        Some((host, port)) => {
            // `parse` would take a sign.
            if !port.bytes().all(|byte| byte.is_ascii_digit()) {
                return None;
            }
            (host, Some(port.parse().ok().filter(|port| *port > 0)?))
        }
        None => (text, None),
    };
    is_host(host).then(|| (host.to_string(), port))
}

/// Whether this can be the name or the address of a host, and nothing more.
fn is_host(host: &str) -> bool {
    host.len() <= MAX_DOMAIN
        && host.bytes().any(|byte| byte.is_ascii_alphanumeric())
        && host.split('.').all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        })
}

/// Whether an address is one that others on the internet can connect to.
fn is_public(address: Ipv4Addr) -> bool {
    let [first, second, third, _] = address.octets();
    !(address.is_private()
        || address.is_loopback()
        || address.is_link_local()
        || address.is_documentation()
        || address.is_multicast()
        // "This network".
        || first == 0
        // Behind the router of the provider.
        || (first == 100 && (64..128).contains(&second))
        // Kept for protocols, and for measuring.
        || (first == 192 && second == 0 && third == 0)
        || (first == 198 && (18..20).contains(&second))
        // Not used, and the broadcast address.
        || first >= 240)
}
