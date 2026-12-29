//! Downloads from addresses somebody else wrote: https only, and only from hosts
//! on the internet, so that a link cannot make the app reach into this computer
//! or the home network. That holds for every address it is sent on to, and for
//! what a name stands for.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use reqwest::Url;
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use reqwest::redirect::Policy;

use super::{Http, MAX_REDIRECTS, client, request_error};
use crate::Result;

impl Http {
    /// The same downloads, for one address of somebody else's. `trusted` is the
    /// server of a test, as `http://host:port/`, which is neither https nor on
    /// the internet.
    ///
    /// No proxy is used: one would look the names up itself, past the check of
    /// what they stand for.
    pub(crate) fn for_public(&self, trusted: Option<&str>) -> Result<Http> {
        let refused = Arc::new(AtomicBool::new(false));
        let names = Names {
            refused: refused.clone(),
        };
        let trusted = trusted.map(str::to_string);
        let client = client(&self.agent)
            .no_proxy()
            .dns_resolver(names)
            .redirect(Policy::custom(move |attempt| {
                let followed = attempt.previous().len() <= MAX_REDIRECTS
                    && may_ask(attempt.url(), trusted.as_deref());
                match followed {
                    true => attempt.follow(),
                    false => attempt.error("an address that is not followed"),
                }
            }))
            .build()
            .map_err(request_error)?;
        Ok(Http {
            client,
            refused: Some(refused),
            ..self.clone()
        })
    }
}

impl Http {
    /// The same small answers from these places only, each given as the
    /// beginning of an address: what is asked for has to begin with one, and so
    /// has whatever it is sent on to.
    pub(crate) fn only_from<'a>(&self, places: impl Iterator<Item = &'a str>) -> Result<Http> {
        let places: Vec<String> = places.map(str::to_string).collect();
        let client = client(&self.agent)
            .redirect(Policy::custom(move |attempt| {
                let url = attempt.url().as_str();
                let followed = attempt.previous().len() <= MAX_REDIRECTS
                    && places.iter().any(|place| url.starts_with(place));
                match followed {
                    true => attempt.follow(),
                    false => attempt.error("an address that is not followed"),
                }
            }))
            .build()
            .map_err(request_error)?;
        Ok(Http {
            client,
            ..self.clone()
        })
    }
}

/// Whether the address is one [`Http::for_public`] asks. What a name stands for
/// is only seen when it is asked.
pub(crate) fn may_ask(url: &Url, trusted: Option<&str>) -> bool {
    // A name and a password would be told to the host, and whoever pasted the
    // address may not know that they are in it.
    if !url.username().is_empty() || url.password().is_some() {
        return false;
    }
    if trusted.is_some_and(|trusted| url.as_str().starts_with(trusted)) {
        return true;
    }
    let Some(host) = url.host_str() else {
        return false;
    };
    // An address in numbers, which is not looked up. IPv6 is in brackets.
    let number = host.trim_start_matches('[').trim_end_matches(']');
    url.scheme() == "https" && number.parse::<IpAddr>().map_or(true, is_public)
}

/// Whether this is an address of the internet: not of this computer, of the home
/// network, or of no single host.
fn is_public(address: IpAddr) -> bool {
    // An IPv4 address written as one of IPv6 is that address.
    match address.to_canonical() {
        IpAddr::V4(v4) => is_public_v4(v4),
        IpAddr::V6(v6) => {
            !(v6.is_unspecified()
                || v6.is_loopback()
                || v6.is_unique_local()
                || v6.is_unicast_link_local()
                || v6.is_multicast()
                || carried(v6).is_some_and(|v4| !is_public_v4(v4)))
        }
    }
}

fn is_public_v4(v4: Ipv4Addr) -> bool {
    let [first, second, third, _] = v4.octets();
    !(first == 0
        || v4.is_loopback()
        || v4.is_private()
        || v4.is_link_local()
        || v4.is_broadcast()
        || v4.is_multicast()
        // What a provider shares among homes (100.64/10), also Tailscale's.
        || (first == 100 && (64..128).contains(&second))
        // For measurements (198.18/15) and for protocols (192.0.0/24).
        || (first == 198 && (18..20).contains(&second))
        || (first, second, third) == (192, 0, 0)
        // Kept for later (240/4).
        || first >= 240)
}

/// The IPv4 address that one of IPv6 is taken on to by a translator: after
/// 64:ff9b::/96, or right after 2002::/16.
fn carried(v6: Ipv6Addr) -> Option<Ipv4Addr> {
    let octets = v6.octets();
    let at = |from: usize| {
        let four: [u8; 4] = octets[from..from + 4].try_into().ok()?;
        Some(Ipv4Addr::from(four))
    };
    match v6.segments() {
        [0x64, 0xff9b, 0, 0, 0, 0, ..] => at(12),
        [0x2002, ..] => at(2),
        _ => None,
    }
}

/// Looks names up, and gives only what is on the internet.
struct Names {
    /// Set when a name stood for nothing else than what is not.
    refused: Arc<AtomicBool>,
}

impl Resolve for Names {
    fn resolve(&self, name: Name) -> Resolving {
        let host = name.as_str().to_string();
        let refused = self.refused.clone();
        Box::pin(async move {
            let found = tokio::net::lookup_host((host, 0)).await?;
            let public = public_of(found, &refused);
            if public.is_empty() {
                return Err("an address that is not asked".into());
            }
            Ok(Box::new(public.into_iter()) as Addrs)
        })
    }
}

/// What is asked of the addresses a name stands for. `refused` is set where it
/// stands for some, and for none of the internet.
fn public_of(found: impl Iterator<Item = SocketAddr>, refused: &AtomicBool) -> Vec<SocketAddr> {
    let found: Vec<SocketAddr> = found.collect();
    let none = found.is_empty();
    let public: Vec<SocketAddr> = found.into_iter().filter(|at| is_public(at.ip())).collect();
    if public.is_empty() && !none {
        refused.store(true, Ordering::Release);
    }
    public
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_addresses_of_the_internet_are_public() {
        for address in [
            "1.1.1.1",
            "172.15.0.1",
            "172.32.0.1",
            "192.169.0.1",
            "2606:4700::1111",
            "::ffff:8.8.8.8",
            // Just beside what is not.
            "100.63.255.255",
            "100.128.0.1",
            "198.17.255.255",
            "198.20.0.1",
            "192.0.1.1",
            "223.255.255.255",
            "64:ff9b::808:808",
            "2002:808:808::1",
        ] {
            assert!(is_public(address.parse().unwrap()), "{address}");
        }
        for address in [
            "0.0.0.0",
            "0.1.2.3",
            "10.255.0.1",
            "127.0.0.2",
            "169.254.0.1",
            "172.16.0.1",
            "172.31.255.255",
            "192.168.1.1",
            "224.0.0.1",
            "255.255.255.255",
            "::",
            "::1",
            "fc00::1",
            "fdff::1",
            "fe80::1",
            "ff02::1",
            "::ffff:127.0.0.1",
            "::ffff:10.0.0.1",
            // What a provider shares among homes, also Tailscale.
            "100.64.0.1",
            "100.127.255.255",
            // For measurements, and for the protocols.
            "198.18.0.1",
            "198.19.255.255",
            "192.0.0.1",
            // Kept for no one yet.
            "240.0.0.1",
            "254.255.255.255",
            // An IPv4 address of the home in one of IPv6, as translators take it.
            "64:ff9b::7f00:1",
            "64:ff9b::a00:1",
            "2002:c0a8:101::1",
            "2002:7f00:1::",
        ] {
            assert!(!is_public(address.parse().unwrap()), "{address}");
        }
    }

    #[test]
    fn only_a_name_that_stands_for_something_else_is_refused() {
        let asked = |addresses: &[&str]| {
            let refused = AtomicBool::new(false);
            let found = addresses.iter().map(|at| at.parse().unwrap());
            let public = public_of(found, &refused);
            (public.len(), refused.into_inner())
        };
        assert_eq!(asked(&["1.1.1.1:0", "127.0.0.1:0"]), (1, false));
        assert_eq!(asked(&["127.0.0.1:0", "[::1]:0"]), (0, true));
        // A name with no address at all is one that cannot be reached.
        assert_eq!(asked(&[]), (0, false));
    }

    /// What it holds would be told to the host, and by a redirect to another.
    #[test]
    fn an_address_with_a_name_or_a_password_is_not_asked() {
        let may = |url: &str| may_ask(&url.parse().unwrap(), None);
        assert!(may("https://files.invalid/a.jar"));
        assert!(may("https://files.invalid/a@b.jar"));
        for address in [
            "https://name@files.invalid/a.jar",
            "https://name:word@files.invalid/a.jar",
            "https://:word@files.invalid/a.jar",
        ] {
            assert!(!may(address), "{address}");
        }
    }

    #[test]
    fn a_test_server_is_the_only_exception() {
        let may = |url: &str, trusted| may_ask(&url.parse().unwrap(), trusted);
        assert!(may("https://files.invalid/a.jar", None));
        assert!(!may("http://files.invalid/a.jar", None));
        assert!(!may("https://127.0.0.1:9/a.jar", None));
        let trusted = Some("http://127.0.0.1:9/");
        assert!(may("http://127.0.0.1:9/a.jar", trusted));
        assert!(!may("http://127.0.0.1:90/a.jar", trusted));
        assert!(!may("http://127.0.0.1/a.jar", trusted));
    }
}
