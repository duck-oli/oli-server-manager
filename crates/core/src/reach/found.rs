//! What one press of the page came to, and what of it is kept: the rules by
//! which a check becomes the address to give and the words about it.

use std::net::Ipv4Addr;
use std::time::SystemTime;

use serde::{Deserialize, Serialize};

use crate::reach::outside::KEPT_THERE;
use crate::reach::{Answer, Checked, Itself, Kept, News, OwnPort, PortKey};

/// The port of the game, which an address does not say.
const GAME_PORT: u16 = 25565;

/// An address as friends type it: the port only where it is not that of the game.
fn written(host: String, port: u16) -> String {
    match port {
        GAME_PORT => host,
        port => format!("{host}:{port}"),
    }
}

/// What the starts of servers have told the user of, for all servers together,
/// so that one change of an address is news once.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct Told {
    /// The other address of this PC at home.
    home: Option<Ipv4Addr>,
    /// The new address of the home.
    outside: Option<Ipv4Addr>,
    /// The new address of the home that a domain did not lead to.
    astray: Option<Ipv4Addr>,
}

impl Told {
    /// Takes note of the address of this PC as a server with `kept` is started.
    /// Whether it is news that the router leads elsewhere.
    pub(super) fn at_home(&mut self, kept: &Kept, lan: Ipv4Addr) -> bool {
        if kept.moved_at_home(Some(lan)) {
            return self.home.replace(lan) != Some(lan);
        }
        // Back where the router sends friends: to go again is news again. Not
        // so for a server that never connected, which says nothing of that.
        if kept.inside == Some(lan) && self.home != Some(lan) {
            self.home = None;
        }
        false
    }

    /// Takes note that `home` is told of as the new address of the home, with a
    /// domain that does not lead there if `astray`. Whether that was told before.
    pub(super) fn of_outside(&mut self, home: Ipv4Addr, astray: bool) -> bool {
        let address = self.outside.replace(home) == Some(home);
        if !astray {
            return address;
        }
        // The domain is more to say than the address alone.
        self.astray.replace(home) == Some(home)
    }
}

/// Why a domain does not lead to the home.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Astray {
    /// It points to another address, or to none of the kind the home has.
    Elsewhere,
    /// Where it points could not be found: it may not exist.
    Unfound,
}

impl Astray {
    /// `points` is where the domain points, `None` if that cannot be told.
    pub fn of(points: Option<&[Ipv4Addr]>, home: Ipv4Addr) -> Option<Astray> {
        match points {
            None => Some(Astray::Unfound),
            Some(points) if points.contains(&home) => None,
            Some(_) => Some(Astray::Elsewhere),
        }
    }
}

/// What a check found. `Debug` of `Kept` names no address, and nothing of this
/// is for the log either.
#[derive(Clone, PartialEq, Eq)]
pub struct Found {
    /// The address of the home, if it could be learned.
    pub at_home: Option<Ipv4Addr>,
    /// The port that was asked about.
    pub port: u16,
    pub checked: Checked,
    /// Of a domain that was asked about, where the address of the home is
    /// known.
    pub astray: Option<Astray>,
    /// The domain that was asked about, if one was.
    pub domain: Option<String>,
    /// This PC itself kept friends out while it was asked: its firewall, or a
    /// `server-ip` for this PC only.
    pub shut_here: bool,
    /// The automatic one that follows an answer the site had already.
    pub repeat: bool,
}

impl std::fmt::Debug for Found {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Found")
            .field("at_home", &self.at_home.is_some())
            .field("port", &self.port)
            .field("checked", &self.checked)
            .field("astray", &self.astray)
            .field("domain", &self.domain.is_some())
            .field("shut_here", &self.shut_here)
            .field("repeat", &self.repeat)
            .finish()
    }
}

impl Kept {
    /// The port a check asks about for a server of this port: the one written
    /// with the domain, if one is.
    pub fn asked_port(&self, server_port: u16) -> u16 {
        self.domain
            .as_ref()
            .and(self.domain_port)
            .unwrap_or(server_port)
    }

    /// The last check, if it is of the address and port that would be asked
    /// about now.
    pub fn checked(&self, server_port: u16) -> Option<&Checked> {
        let of = self.asked_port(server_port);
        self.last.as_ref().filter(|_| self.asked_port == Some(of))
    }

    /// What to give to friends: the domain, else the address of the home, with
    /// the port where it is not that of the game.
    pub fn address(&self, server_port: u16) -> Option<String> {
        let host = match &self.domain {
            Some(domain) => domain.clone(),
            None => self.outside?.to_string(),
        };
        Some(written(host, self.asked_port(server_port)))
    }

    /// Takes note of the address of the home as a start of the server learned
    /// it, and gives what the user is to be told of it. `astray` is why the
    /// domain does not lead there.
    pub(super) fn started_outside(
        &mut self,
        home: Ipv4Addr,
        astray: Option<Astray>,
        server_port: u16,
        now: SystemTime,
    ) -> Option<News> {
        let of_before = |it: &Itself| it.outside.is_some_and(|outside| outside != home);
        if self.itself.as_ref().is_some_and(of_before) {
            self.itself = None;
        }
        if self.outside? == home {
            // A domain that was found to lead elsewhere has followed meanwhile.
            if astray.is_none() && self.astray.is_some() {
                self.moved = None;
                self.astray = None;
            }
            return None;
        }
        self.outside = Some(home);
        self.astray = astray;
        // Friends go on using a domain that leads here.
        if self.domain.is_some() && astray.is_none() {
            self.moved = None;
            return None;
        }
        self.moved = Some(now);
        Some(News::Moved {
            home,
            address: written(home.to_string(), self.asked_port(server_port)),
            astray,
            again: false,
        })
    }

    /// Whether this PC has another address at home than `lan` had when friends
    /// could last connect. The router still leads to the one before.
    pub fn moved_at_home(&self, lan: Option<Ipv4Addr>) -> bool {
        self.inside.zip(lan).is_some_and(|(then, now)| then != now)
    }

    /// The address, only where the last check found friends to get in by it and
    /// this PC is still where the router sends them. `lan` is its address now.
    pub fn confirmed(&self, server_port: u16, lan: Option<Ipv4Addr>) -> Option<String> {
        // An address that a start found anew was never asked about.
        let open = self.checked(server_port).is_some_and(|checked| {
            checked.java == Answer::Open && self.moved.is_none_or(|since| checked.at >= since)
        });
        let there = open && !self.moved_at_home(lan);
        there.then(|| self.address(server_port)).flatten()
    }

    /// The address that friends were given and that still holds, by what the user has
    /// checked. What the app finds by itself does not take it back, unless the home is at
    /// another address. Nor does it bring one back that a start found to lead elsewhere:
    /// only a domain can, once it was seen to lead home and friends get in by it.
    pub fn confirmed_by_hand(&self, server_port: u16, lan: Option<Ipv4Addr>) -> Option<String> {
        let by_hand = self.confirmed(server_port, lan);
        let Some(itself) = &self.itself else {
            return by_hand;
        };
        if self.domain.is_some() {
            let given = self.checked(server_port);
            let given = given.is_some_and(|checked| checked.java == Answer::Open);
            let again = || self.offered(server_port, lan);
            return by_hand.or_else(|| given.then(again).flatten());
        }
        let is_there = itself.outside.is_none() || itself.outside == self.outside;
        by_hand.filter(|_| is_there)
    }

    /// The address of [`newest`](Kept::newest) as friends may be told of it: a domain that
    /// was found moved only where that check itself saw it lead home.
    pub fn offered(&self, server_port: u16, lan: Option<Ipv4Addr>) -> Option<String> {
        let unseen = self.itself.as_ref().is_some_and(|itself| !itself.seen_now);
        if self.domain.is_some() && self.moved.is_some() && unseen {
            return None;
        }
        self.newest().confirmed(server_port, lan)
    }

    /// Keeps what the app found by itself. It counts as no try of the user's.
    pub fn note_by_itself(&mut self, found: &Found, inside: Option<Ipv4Addr>) {
        if found.domain != self.domain {
            return;
        }
        let before = self.itself.take();
        let led_here = before.as_ref().is_some_and(|it| it.leads_here);
        let (outside, was_inside) = before.map_or((None, None), |it| (it.outside, it.inside));
        let seen_now = found.at_home.is_some() && found.domain.is_some() && found.astray.is_none();
        self.itself = Some(Itself {
            inside: match found.checked.java {
                Answer::Open => inside.or(was_inside),
                _ => was_inside,
            },
            checked: found.checked.clone(),
            port: found.port,
            outside: found.at_home.or(outside),
            astray: found.astray,
            // Without the address of the home it stays as it was seen last.
            leads_here: seen_now || found.at_home.is_none() && led_here,
            seen_now,
            shut_here: found.shut_here,
        });
    }

    /// This with what the app has found by itself since, as the page shows it. That the
    /// address changed is told on: friends still have the one before, unless it is a domain
    /// that leads here again. As long as it was not seen to, whoever answers there may be
    /// somebody else: what the user has checked is shown then.
    pub fn newest(&self) -> Kept {
        let mut kept = self.clone();
        let Some(itself) = kept.itself.take() else {
            return kept;
        };
        let open = itself.checked.java == Answer::Open;
        let is_back = itself.leads_here;
        if open && kept.domain.is_some() && kept.moved.is_some() && !is_back {
            return kept;
        }
        kept.last = Some(itself.checked);
        kept.asked_port = Some(itself.port);
        kept.outside = itself.outside.or(kept.outside);
        kept.inside = itself.inside.or(kept.inside);
        kept.astray = itself.astray;
        kept.shut_here = itself.shut_here;
        if open {
            kept.fails = 0;
            let since = |moved| kept.last.as_ref().is_some_and(|last| last.at >= moved);
            kept.moved = kept.moved.filter(|at| !is_back || !since(*at));
        }
        kept
    }

    /// Whether a "no" of the last check says nothing of the router: the firewall
    /// of this PC or a domain that does not lead here is reason enough for it.
    pub fn explained(&self) -> bool {
        self.shut_here || self.astray.is_some()
    }

    /// Whether the last check found a "no" that may be the router's.
    fn router_in_doubt(&self) -> bool {
        let closed = |checked: &Checked| checked.java == Answer::Closed;
        self.last.as_ref().is_some_and(closed) && !self.explained()
    }

    /// Keeps what a check found. `inside` is the address of this PC at home.
    /// What was asked of another domain than the one kept now is dropped.
    pub fn note(&mut self, found: &Found, inside: Option<Ipv4Addr>) {
        if found.domain != self.domain {
            return;
        }
        // One press counts once: not again with the repeat that follows it.
        let counted = found.repeat && self.router_in_doubt();
        // A "no" the site had already may be from before what stood in the way
        // was seen to: until the repeat, the check before still speaks for it.
        let checked = &found.checked;
        let no = checked.java == Answer::Closed || checked.bedrock == Some(Answer::Closed);
        let from_before = no
            && !found.repeat
            && checked.again_in.is_some()
            && self.last.as_ref().is_some_and(|last| {
                let since = checked.at.duration_since(last.at);
                since.unwrap_or_default() <= KEPT_THERE
            });
        self.itself = None;
        self.outside = found.at_home.or(self.outside);
        self.last = Some(found.checked.clone());
        self.asked_port = Some(found.port);
        self.astray = found.astray.or(self.astray.filter(|_| from_before));
        self.shut_here = found.shut_here || from_before && self.shut_here;
        // Only a look at the address can take back that it changed.
        if found.at_home.is_some() {
            self.moved = None;
        }
        match found.checked.java {
            Answer::Open => {
                self.fails = 0;
                self.inside = inside.or(self.inside);
            }
            Answer::Closed if !counted && self.router_in_doubt() => {
                self.fails = self.fails.saturating_add(1);
            }
            // It says nothing of the router, either way.
            Answer::Closed | Answer::Unknown => {}
        }
    }

    /// Sets the domain, or takes it away. What was found was of the address
    /// given before.
    pub fn set_domain(&mut self, domain: Option<(String, Option<u16>)>) {
        (self.domain, self.domain_port) = match domain {
            Some((host, port)) => (Some(host), port),
            None => (None, None),
        };
        self.itself = None;
        self.last = None;
        self.asked_port = None;
        self.astray = None;
        self.shut_here = false;
        self.moved = None;
        self.fails = 0;
    }

    /// Adds a port of the user's, unless one of the same number and kind was
    /// added already.
    pub fn add_port(&mut self, port: OwnPort) -> bool {
        let same = |own: &OwnPort| own.number == port.number && own.proto == port.proto;
        if self.extra.iter().any(same) {
            return false;
        }
        self.taken_out
            .retain(|other| (other.number, other.proto) != (port.number, port.proto));
        self.extra.push(port);
        true
    }

    /// Takes away a port the user added, with what was said of opening it.
    pub fn remove_port(&mut self, key: PortKey) {
        let before = self.extra.len();
        self.extra
            .retain(|own| (own.number, own.proto) != (key.number, key.proto));
        if self.extra.len() != before {
            self.closed.retain(|other| *other != key);
            self.opened.retain(|other| *other != key);
            // Only as long as it is out, and each once.
            self.taken_out.push(key);
        }
    }
}
