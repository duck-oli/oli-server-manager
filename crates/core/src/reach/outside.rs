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
use crate::reach::{Astray, Found, object};
use crate::{Error, Result};

const ADDRESS_BASE: &str = "https://api.ipify.org";
const STATUS_BASE: &str = "https://api.mcstatus.io";
/// An address is at most 15 bytes, and a line end.
const MAX_ADDRESS: usize = 64;
/// An answer holds the icon of the server, which is some KB.
const MAX_STATUS: usize = 1 << 20;
/// How long mcstatus.io gives the same answer again.
pub(super) const KEPT_THERE: Duration = Duration::from_secs(60);
/// The longest an answer of either service may take.
const ANSWER_LIMIT: Duration = Duration::from_secs(30);
/// The longest a domain and one label of it can be, and the longest its lookup
/// may take.
const MAX_DOMAIN: usize = 253;
const MAX_LABEL: usize = 63;
const LOOKUP_LIMIT: Duration = Duration::from_secs(10);
/// Where a name points, for tests that ask no one.
type Names = fn(&str) -> Option<Vec<Ipv4Addr>>;

/// Whether the server can be reached from outside.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Answer {
    Open,
    /// The service said that it cannot.
    Closed,
    /// The service did not say either. Also what a newer version has noted
    /// and this one does not know.
    #[serde(other)]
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
    limit: Duration,
    names: Option<Names>,
}

impl Outside {
    pub fn new(http: Arc<Http>) -> Outside {
        Outside {
            http,
            address_base: ADDRESS_BASE.to_string(),
            status_base: STATUS_BASE.to_string(),
            limit: ANSWER_LIMIT,
            names: None,
        }
    }

    /// Replaces the two services, for tests.
    pub fn with_sources(mut self, address: &str, status: &str) -> Outside {
        self.address_base = address.to_string();
        self.status_base = status.to_string();
        self
    }

    /// Replaces how long an answer may take, for tests.
    pub fn with_limit(mut self, limit: Duration) -> Outside {
        self.limit = limit;
        self
    }

    /// Replaces how names are looked up, for tests.
    pub fn with_names(mut self, names: Names) -> Outside {
        self.names = Some(names);
        self
    }

    /// The one press of the page: learns the address of the home, and then asks
    /// whether `port` can be reached by it, or by `domain`. `answers` is whether
    /// the server tells of itself; without that, no answer means nothing.
    ///
    /// Where the address cannot be learned and there is no domain, nothing is
    /// asked about. Dropping this ends the requests.
    pub async fn look(
        &self,
        domain: Option<&str>,
        port: u16,
        bedrock: Option<u16>,
        answers: bool,
    ) -> Found {
        let at_home = self.address().await.ok();
        let astray = self.astray(domain, at_home).await;
        self.look_from((at_home, astray), domain, port, bedrock, answers)
            .await
    }

    /// Why the domain does not lead to the home. `None` also where there is none, or the
    /// home is not known.
    pub async fn astray(&self, domain: Option<&str>, home: Option<Ipv4Addr>) -> Option<Astray> {
        let (domain, home) = domain.zip(home)?;
        Astray::of(self.points_to(domain).await.as_deref(), home)
    }

    /// The same as [`look`](Outside::look) where the address of the home was asked for
    /// already, and whether the domain leads there.
    pub async fn look_from(
        &self,
        (at_home, astray): (Option<Ipv4Addr>, Option<Astray>),
        domain: Option<&str>,
        port: u16,
        bedrock: Option<u16>,
        answers: bool,
    ) -> Found {
        let host = domain
            .map(str::to_string)
            .or_else(|| at_home.map(|address| address.to_string()));
        let mut checked = match host {
            Some(host) => self.check(&host, port, bedrock).await,
            None => Checked {
                at: SystemTime::now(),
                java: Answer::Unknown,
                bedrock: bedrock.map(|_| Answer::Unknown),
                again_in: None,
            },
        };
        if !answers && checked.java == Answer::Closed {
            checked.java = Answer::Unknown;
        }
        Found {
            at_home,
            port,
            checked,
            astray,
            domain: domain.map(str::to_string),
            // The firewall is not for this to look at.
            shut_here: false,
            repeat: false,
        }
    }

    /// The address of the home on the internet.
    pub async fn address(&self) -> Result<Ipv4Addr> {
        let url = &self.address_base;
        let (_, answer) = self.ask(url, MAX_ADDRESS).await?;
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

    /// Whether `host`, a public address or a domain, can be reached at `port`,
    /// and at the port of Bedrock if there is one. What cannot be found out is
    /// `Unknown`, and nothing is asked about an address or a name of the home.
    /// Dropping this ends the requests.
    pub async fn check(&self, host: &str, port: u16, bedrock: Option<u16>) -> Checked {
        let pressed = SystemTime::now();
        // What is only of the home is nobody's business, and anything that is
        // no name could make another request of this one.
        let of_the_internet = match host.parse() {
            Ok(address) => is_public(address),
            Err(_) => is_domain(host),
        };
        let host = of_the_internet.then_some(host);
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

    /// The IPv4 addresses `domain` points to, as this PC finds them; none of
    /// them if it has only others. `None` if that cannot be told: also for a
    /// name that does not exist, so it is not to be read as nothing being wrong
    /// with the domain.
    pub async fn points_to(&self, domain: &str) -> Option<Vec<Ipv4Addr>> {
        if let Some(names) = self.names {
            return names(domain);
        }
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

    /// A small answer and its headers. One that takes too long is none.
    async fn ask(&self, url: &str, max: usize) -> Result<(HeaderMap, Vec<u8>)> {
        let answer = self.http.small_with_headers(url, max);
        tokio::time::timeout(self.limit, answer)
            .await
            .unwrap_or(Err(Error::Offline))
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
        let Some(host) = host.filter(|_| port > 0) else {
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
        let Ok((headers, body)) = self.ask(&url, MAX_STATUS).await else {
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
/// of when it is and how long it stays. The clock of this PC may be wrong, so
/// its age is told by what the service says of its own time where it can be.
fn had_already(
    headers: &HeaderMap,
    said: &Said,
    pressed: SystemTime,
) -> Option<(SystemTime, Duration)> {
    let text = |name: &str| headers.get(name).and_then(|value| value.to_str().ok());
    let seconds = |name: &str| {
        let count = text(name).and_then(|value| value.parse().ok());
        count.map(Duration::from_secs)
    };
    // `None` if it is past what a time can be here.
    let retrieved = UNIX_EPOCH.checked_add(Duration::from_millis(said.retrieved_at));
    // How long a cache on the way has had it, with the headers of then.
    let passed_on = seconds("age").unwrap_or_default().min(KEPT_THERE);
    let had = !passed_on.is_zero()
        || match text("x-cache-hit") {
            Some(hit) => hit.eq_ignore_ascii_case("true"),
            None => retrieved.is_some_and(|at| at < pressed),
        };
    if !had {
        return None;
    }
    // How long the service gives this answer, by its own two times.
    let lifetime = said
        .expires_at
        .and_then(|end| end.checked_sub(said.retrieved_at))
        .filter(|millis| *millis > 0)
        .map_or(KEPT_THERE, Duration::from_millis)
        .min(KEPT_THERE);
    let before = |ago| pressed.checked_sub(ago).unwrap_or(pressed);
    let (at, left) = match seconds("x-cache-time-remaining") {
        Some(left) => {
            let left = left.saturating_sub(passed_on).min(lifetime);
            (before(lifetime.saturating_sub(left)), left)
        }
        // Only its time tells, which is held to what it can be. How long is
        // left of it is not told: the whole of it is safe to wait.
        None => {
            let latest = before(passed_on);
            let at = retrieved.unwrap_or(latest);
            let at = at.max(before(KEPT_THERE)).min(latest);
            (at, lifetime.saturating_sub(passed_on))
        }
    };
    Some((at, left.clamp(Duration::from_secs(1), KEPT_THERE)))
}

/// Splits what the user wrote as their domain into the name, in small letters,
/// and the port, if one is written. `None` if it is neither: a domain has a dot
/// and is no address, so that nothing of the home is taken for one.
pub fn split_domain(text: &str) -> Option<(String, Option<u16>)> {
    // Blanks only: a line end or a tab is refused like any other character.
    let text = text.trim_matches(' ');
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
    // As the records of DNS write a name.
    let host = host.strip_suffix('.').unwrap_or(host);
    is_domain(host).then(|| (host.to_ascii_lowercase(), port))
}

/// Whether this is the name of a host on the internet: not one of this PC or of
/// the home, such as `my-pc`, and no address.
fn is_domain(host: &str) -> bool {
    // An address ends in a number in every way it can be written, a name of the
    // internet never does.
    let named = |last: &str| last.starts_with(|c: char| c.is_ascii_alphabetic());
    is_host(host) && host.rsplit_once('.').is_some_and(|(_, last)| named(last))
}

/// Whether this can be the name or the address of a host, and nothing more.
fn is_host(host: &str) -> bool {
    host.len() <= MAX_DOMAIN
        && host.split('.').all(|label| {
            (1..=MAX_LABEL).contains(&label.len())
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::may_follow;

    /// No test server speaks https, so the two halves are looked at apart.
    #[test]
    fn a_redirect_of_either_service_to_http_is_not_followed() {
        for base in [ADDRESS_BASE, STATUS_BASE] {
            let asked = base.parse().unwrap();
            let plain = base.replacen("https:", "http:", 1).parse().unwrap();
            assert!(base.starts_with("https://"), "{base}");
            assert!(!may_follow(&[asked], &plain), "{base}");
        }
    }
}
