//! What the demo has of the connection: what is kept of each server, what the
//! ports of it are and what the firewall says, and what a check comes to. A wish
//! changes what is kept as the real backend does; nothing is asked of anyone.

use std::{
    collections::HashMap,
    net::Ipv4Addr,
    path::Path,
    time::{Duration, SystemTime},
};

use mcsm_core::{
    Error, Result,
    reach::{
        Answer, Checked, Found, Held, Kept, News, NotAllowed, Port, PortKey, Proto, ServerSays,
        Wall, What, firewall::Asked,
    },
};
use tokio::sync::watch;

use super::{Call, DemoBackend, Inner, past, ready};
use crate::backend::{AddressNews, Connection, ConnectionChange, Fut};

/// The address of the home in the mockup, which is one for examples.
pub const DEMO_OUTSIDE: Ipv4Addr = Ipv4Addr::new(203, 0, 113, 7);
const LAN: Ipv4Addr = Ipv4Addr::new(192, 168, 0, 10);
const ROUTER: Ipv4Addr = Ipv4Addr::new(192, 168, 0, 1);

#[derive(Default)]
pub(super) struct DemoReach {
    known: HashMap<String, Known>,
    /// What the next checks find instead of the mockup's.
    finds: Option<Found>,
    held_checks: Option<watch::Sender<bool>>,
    held_reads: Option<watch::Sender<bool>>,
    held_allows: Option<watch::Sender<bool>>,
    /// What others have of the ports of each server.
    held: HashMap<String, Vec<Held>>,
    held_looks: Option<watch::Sender<bool>>,
    /// What the next call of the firewall answers.
    allow_error: Option<Error>,
    reads: usize,
}

/// What is known of the connection of a server.
#[derive(Clone)]
struct Known {
    kept: Kept,
    says: ServerSays,
    /// Those of the game and its add-ons, with whether each is open on its own.
    ports: Vec<Port>,
    bedrock: Option<u16>,
    taken: Vec<Option<String>>,
    lan: Option<Ipv4Addr>,
    gateway: Option<Ipv4Addr>,
    java: bool,
    wall: Wall,
    /// The ports that rules of the app let in.
    ours: Vec<PortKey>,
    /// Those that the server listens at now.
    listens: Vec<PortKey>,
    /// The port that friends come to.
    friends: Option<u16>,
}

fn port(what: What, name: &str, number: u16, proto: Proto, open: bool) -> Port {
    Port {
        what,
        name: name.to_string(),
        number,
        proto,
        open,
    }
}

impl Default for Known {
    /// The server of the mockup: the whitelist is on, so that nothing is said of
    /// it.
    fn default() -> Known {
        Known {
            kept: Kept::default(),
            says: ServerSays {
                only_here: false,
                answers: true,
                online_mode: true,
                whitelist_on: Some(true),
            },
            ports: vec![
                port(What::Server, "마인크래프트", 25565, Proto::Tcp, true),
                port(
                    What::VoiceChat,
                    "Simple Voice Chat",
                    24454,
                    Proto::Udp,
                    true,
                ),
                port(What::BlueMap, "BlueMap", 8100, Proto::Tcp, false),
            ],
            bedrock: None,
            taken: Vec::new(),
            lan: Some(LAN),
            gateway: Some(ROUTER),
            java: true,
            wall: Wall::Blocked { by_rule: false },
            ours: Vec::new(),
            listens: Vec::new(),
            friends: None,
        }
    }
}

impl Known {
    /// The ports as the core lists them: those of the files, then the user's,
    /// with what the user said of opening each.
    fn ports(&self) -> Vec<Port> {
        let own = self
            .kept
            .extra
            .iter()
            .map(|own| port(What::Own, &own.name, own.number, own.proto, true));
        let mut ports: Vec<Port> = self.ports.iter().cloned().chain(own).collect();
        for port in ports.iter_mut().filter(|port| port.what != What::Server) {
            let key = PortKey {
                number: port.number,
                proto: port.proto,
            };
            if self.kept.closed().contains(&key) {
                port.open = false;
            } else if self.kept.opened().contains(&key) {
                port.open = true;
            }
        }
        ports
    }

    /// No file is looked at: the Java of the demo has no place.
    fn asked(&self) -> Option<Asked> {
        self.java.then(|| Asked::of(Path::new(""), &self.ports()))
    }

    fn left_open(&self) -> Vec<PortKey> {
        let asked = self.asked();
        let mut left = self.ours.clone();
        left.retain(|key| {
            asked
                .as_ref()
                .is_some_and(|asked| !asked.ports().contains(key))
        });
        left
    }

    fn left_in_use(&self) -> Vec<PortKey> {
        let mut left = self.left_open();
        left.retain(|key| self.listens.contains(key));
        left
    }

    fn server_port(&self) -> u16 {
        self.ports.first().map_or(25565, |port| port.number)
    }

    fn shut_here(&self) -> bool {
        let blocked = self.java && matches!(self.wall, Wall::Blocked { .. });
        self.says.only_here || blocked
    }

    fn shown(&self) -> Connection {
        let ports = self.ports();
        let mut taken = self.taken.clone();
        taken.resize(ports.len(), None);
        let open = self
            .kept
            .checked(self.server_port())
            .is_some_and(|checked| checked.java == Answer::Open);
        Connection {
            kept: self.kept.clone(),
            says: self.says,
            ports,
            bedrock: self.bedrock,
            taken,
            lan: self.lan,
            gateway: self.gateway,
            asked: self.asked(),
            left_open: self.left_open(),
            left_in_use: self.left_in_use(),
            wall: (self.java && !open).then_some(self.wall),
            friends: self.friends,
        }
    }

    /// What the mockup's check finds: the server can be reached at the port it
    /// is asked about.
    fn found(&self) -> Found {
        Found {
            at_home: Some(DEMO_OUTSIDE),
            port: self.kept.asked_port(self.server_port()),
            checked: Checked {
                at: SystemTime::now(),
                java: Answer::Open,
                bedrock: self.bedrock.map(|_| Answer::Open),
                again_in: None,
            },
            astray: None,
            domain: self.kept.domain.clone(),
            shut_here: self.shut_here(),
            repeat: false,
        }
    }
}

fn known<'a>(inner: &'a mut Inner, id: &str) -> Result<&'a mut Known> {
    if !inner.servers.iter().any(|server| server.config.id == id) {
        return Err(Error::UnknownServer(id.to_string()));
    }
    Ok(inner.reach.known.entry(id.to_string()).or_default())
}

pub(super) fn connection(demo: &DemoBackend, id: &str) -> Fut<Result<Connection>> {
    let mut inner = demo.lock();
    inner.reach.reads += 1;
    let shown = known(&mut inner, id).map(|known| known.shown());
    let gate = inner
        .reach
        .held_reads
        .as_ref()
        .map(watch::Sender::subscribe);
    past(gate, shown)
}

pub(super) fn check_outside(demo: &DemoBackend, id: &str) -> Fut<Result<Found>> {
    demo.call(Call::CheckOutside(id.to_string()));
    let mut inner = demo.lock();
    let finds = inner.reach.finds.clone();
    let found = known(&mut inner, id).map(|known| {
        let mut found = finds.unwrap_or_else(|| known.found());
        // Of what is kept and seen at the time of asking, as it is for real.
        found.domain = known.kept.domain.clone();
        found.shut_here = known.shut_here();
        found
    });
    let gate = inner
        .reach
        .held_checks
        .as_ref()
        .map(watch::Sender::subscribe);
    past(gate, found)
}

pub(super) fn note_check(demo: &DemoBackend, id: &str, found: Found) -> Fut<Result<()>> {
    demo.call(Call::NoteCheck(id.to_string()));
    let mut inner = demo.lock();
    ready(known(&mut inner, id).map(|known| {
        let lan = known.lan;
        known.kept.note(&found, lan);
    }))
}

pub(super) fn change(demo: &DemoBackend, id: &str, change: ConnectionChange) -> Fut<Result<()>> {
    demo.call(Call::ChangeConnection(id.to_string(), change.clone()));
    let mut inner = demo.lock();
    ready(known(&mut inner, id).map(|known| match change {
        ConnectionChange::Domain(domain) => known.kept.set_domain(domain),
        ConnectionChange::AddPort(port) => {
            known.kept.add_port(port);
        }
        ConnectionChange::RemovePort(key) => known.kept.remove_port(key),
        ConnectionChange::OpenPort(key, open) => known.kept.set_open(key, open),
    }))
}

/// Which question of Windows is answered.
pub(super) enum Wish {
    Allow { over_block: bool },
    Close(PortKey),
}

pub(super) fn rules(demo: &DemoBackend, id: &str, asked: &Asked, wish: Wish) -> Fut<Result<()>> {
    let same = known(&mut demo.lock(), id).is_ok_and(|known| match wish {
        Wish::Allow { .. } => known.asked().as_ref() == Some(asked),
        Wish::Close(port) => known.left_open().contains(&port) && !known.listens.contains(&port),
    });
    // Windows is not asked then.
    if !same {
        return ready(Err(Error::Firewall(NotAllowed::Changed)));
    }
    demo.call(match wish {
        Wish::Allow { over_block } => Call::Allow(id.to_string(), over_block),
        Wish::Close(port) => Call::Close(id.to_string(), port),
    });
    let mut inner = demo.lock();
    let error = inner.reach.allow_error.take();
    let gate = inner
        .reach
        .held_allows
        .as_ref()
        .map(watch::Sender::subscribe);
    let done = match error {
        Some(error) => Err(error),
        None => known(&mut inner, id).and_then(|known| match (wish, known.wall) {
            (Wish::Close(port), _) => {
                known.ours.retain(|other| *other != port);
                Ok(())
            }
            (Wish::Allow { over_block: false }, Wall::Blocked { by_rule: true }) => {
                Err(Error::Firewall(NotAllowed::ThisJava))
            }
            (Wish::Allow { .. }, _) => {
                known.wall = Wall::Open;
                known.ours = asked.ports().to_vec();
                Ok(())
            }
        }),
    };
    past(gate, done)
}

pub(super) fn ports_held(demo: &DemoBackend, id: &str) -> Fut<Vec<Held>> {
    demo.call(Call::PortsHeld(id.to_string()));
    let inner = demo.lock();
    let held = inner.reach.held.get(id).cloned().unwrap_or_default();
    let gate = inner
        .reach
        .held_looks
        .as_ref()
        .map(watch::Sender::subscribe);
    past(gate, held)
}

impl DemoBackend {
    /// What others have of the ports of a server, as asked before a start.
    pub fn set_held(&self, id: &str, held: Vec<Held>) {
        self.lock().reach.held.insert(id.to_string(), held);
    }

    /// From now on the connection is not given until it is let go.
    pub fn hold_reads(&self) {
        self.lock().reach.held_reads = Some(watch::Sender::new(true));
    }

    pub fn release_reads(&self) {
        if let Some(gate) = self.lock().reach.held_reads.take() {
            gate.send_replace(false);
        }
    }

    pub fn hold_held(&self) {
        self.lock().reach.held_looks = Some(watch::Sender::new(true));
    }

    pub fn release_held(&self) {
        if let Some(held) = self.lock().reach.held_looks.take() {
            held.send_replace(false);
        }
    }

    /// What a start of a server found of its address.
    pub fn tell_address(&self, id: &str, news: News) {
        let server = id.to_string();
        // Nobody listens before the app is up.
        let _ = self.address_news.send(AddressNews { server, news });
    }

    fn change_known(&self, id: &str, change: impl FnOnce(&mut Known)) {
        let mut inner = self.lock();
        let known = inner.reach.known.entry(id.to_string()).or_default();
        change(known);
    }

    /// What is kept of the connection of a server.
    pub fn kept(&self, id: &str) -> Kept {
        self.lock()
            .reach
            .known
            .get(id)
            .map(|known| known.kept.clone())
            .unwrap_or_default()
    }

    /// The address outside, where the demo's last check found it to work.
    pub(super) fn confirmed_outside(&self, id: &str) -> Option<String> {
        let inner = self.lock();
        let known = inner.reach.known.get(id)?;
        known.kept.confirmed(25565, known.lan)
    }

    pub fn change_kept(&self, id: &str, change: impl FnOnce(&mut Kept)) {
        self.change_known(id, |known| change(&mut known.kept));
    }

    /// Keeps what a check found `ago`, as if the page had been used then.
    pub fn found_before(&self, id: &str, java: Answer, ago: Duration) {
        self.change_known(id, |known| {
            let mut found = known.found();
            found.checked.java = java;
            found.checked.at = SystemTime::now()
                .checked_sub(ago)
                .unwrap_or(found.checked.at);
            let lan = known.lan;
            known.kept.note(&found, lan);
        });
    }

    pub fn set_says(&self, id: &str, change: impl FnOnce(&mut ServerSays)) {
        self.change_known(id, |known| change(&mut known.says));
    }

    pub fn set_wall(&self, id: &str, wall: Wall) {
        self.change_known(id, |known| known.wall = wall);
    }

    /// The ports that rules of the app let in, from when they were allowed.
    pub fn set_ours(&self, id: &str, ours: Vec<PortKey>) {
        self.change_known(id, |known| known.ours = ours);
    }

    /// The ports the server listens at, beside that of the game.
    pub fn set_listens(&self, id: &str, listens: Vec<PortKey>) {
        self.change_known(id, |known| known.listens = listens);
    }

    pub fn set_java(&self, id: &str, there: bool) {
        self.change_known(id, |known| known.java = there);
    }

    pub fn set_lan(&self, id: &str, lan: Option<Ipv4Addr>) {
        self.change_known(id, |known| known.lan = lan);
    }

    /// The port of the manager that friends come to.
    pub fn set_friends_port(&self, id: &str, port: Option<u16>) {
        self.change_known(id, |known| known.friends = port);
    }

    /// The names of running servers that have the ports, one for each.
    pub fn set_taken(&self, id: &str, taken: Vec<Option<String>>) {
        self.change_known(id, |known| known.taken = taken);
    }

    /// The ports of the files of a server, with that of Geyser asked about at
    /// `bedrock`.
    pub fn set_ports(&self, id: &str, ports: Vec<Port>, bedrock: Option<u16>) {
        self.change_known(id, |known| (known.ports, known.bedrock) = (ports, bedrock));
    }

    /// What the checks from now on find.
    pub fn set_finds(&self, found: Found) {
        self.lock().reach.finds = Some(found);
    }

    /// The mockup's check of the server, as it would be found.
    pub fn finds(&self, id: &str, java: Answer) -> Found {
        let inner = self.lock();
        let known = inner.reach.known.get(id).cloned().unwrap_or_default();
        let mut found = known.found();
        found.checked.java = java;
        found
    }

    pub fn hold_checks(&self) {
        self.lock().reach.held_checks = Some(watch::Sender::new(true));
    }

    pub fn release_checks(&self) {
        if let Some(held) = self.lock().reach.held_checks.take() {
            held.send_replace(false);
        }
    }

    pub fn hold_allows(&self) {
        self.lock().reach.held_allows = Some(watch::Sender::new(true));
    }

    pub fn release_allows(&self) {
        if let Some(held) = self.lock().reach.held_allows.take() {
            held.send_replace(false);
        }
    }

    pub fn fail_allow(&self, error: Error) {
        self.lock().reach.allow_error = Some(error);
    }

    /// How often the connection was read.
    pub fn connection_reads(&self) -> usize {
        self.lock().reach.reads
    }

    /// The version of the game of a server, for before the app reads the list.
    pub fn set_game(&self, id: &str, game: &str) {
        self.with_server_mut(id, |server| server.config.game = game.to_string());
    }

    /// The server of the mockup of the page of the connection,
    /// `docs/design/connection.html`.
    pub fn reach_mockup() -> DemoBackend {
        let demo = DemoBackend::mockup();
        demo.lock()
            .reach
            .known
            .insert("oak".to_string(), Known::default());
        demo
    }
}
