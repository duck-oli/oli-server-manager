//! The manager's end of the link for friends: what they are told of the servers,
//! who is told that they may join, and where their game goes. Nothing is opened,
//! no socket and no thread, before a link was made.
//!
//! Names of friends, the secret, addresses and paths go into no log.

use std::{
    collections::{HashMap, HashSet},
    fs::File,
    net::{IpAddr, Ipv4Addr},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::{Duration, SystemTime},
};

use async_trait::async_trait;
use mcsm_core::{
    CoreCtx, Error, Result,
    config::Properties,
    friends::{Asked, Friends, Keys},
    model::{Server, ServerKind},
    paths::Paths,
    people::{Account, Gate, Standing},
    reach::{self, Kept, Proto, ServerSays},
    run::{RunSnapshot, RunState, Supervisor},
    store::{Listed, read_up_to},
};
use mcsm_link::{
    Door, Host, Invite, Key, Kind, MAX_PORTS, MAX_SERVERS, Net, Pack, Port, Reachable, Secret,
    ServerCard, State, Told, VERSION, shown_text,
};
use tokio::{
    runtime::Handle,
    sync::{Notify, watch},
    task::JoinSet,
    time::{sleep, timeout},
};
use uuid::Uuid;

use crate::{backend::ports_of, lan::lan_ip};

/// How often what friends are told is looked at while anybody is on.
const LOOK: Duration = Duration::from_secs(1);
/// And while nobody is.
const IDLE: Duration = Duration::from_secs(10);
/// Between two looks, however much is said meanwhile.
const BETWEEN: Duration = Duration::from_millis(200);
/// How often the lists of what a friend needs are made anew where nothing was
/// told to have changed.
const LISTS: Duration = Duration::from_secs(if cfg!(test) { 1 } else { 10 });
/// The same while nobody is on.
const IDLE_LISTS: Duration = Duration::from_secs(60);
/// Above so many, those whom nothing is told any more are forgotten.
const GUESTS: usize = 128;
/// How long the leave of the friends is waited for.
const LEAVE: Duration = Duration::from_secs(2);
/// How often the door is tried where this PC cannot be connected yet.
const AGAIN: Duration = Duration::from_secs(30);
/// What a server takes where its settings do not say.
const MAX_PLAYERS: u32 = 20;

/// The states of a server, as the backend has them.
pub(crate) type States = Arc<dyn Fn(&str) -> watch::Receiver<RunSnapshot> + Send + Sync>;

/// Friends come over the internet. Tests keep to this PC, with no relay and
/// nobody looked up.
fn net() -> Net {
    if cfg!(test) {
        Net::Here { host: 0 }
    } else {
        Net::Real { relay: None }
    }
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    // Nothing behind these is left half done by a panic.
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn broke_off() -> Error {
    Error::Io {
        path: Default::default(),
        source: std::io::Error::other("the task broke off"),
    }
}

/// What all of the link works with.
#[derive(Clone)]
struct Core {
    ctx: CoreCtx,
    supervisor: Arc<Supervisor>,
    states: States,
    runtime: Handle,
}

impl Core {
    fn friends(&self) -> Friends {
        Friends::open(&self.ctx.paths)
    }

    /// Runs what reads or writes the disk.
    async fn blocking<T: Send + 'static>(
        &self,
        work: impl FnOnce(Core) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let core = self.clone();
        let done = self.runtime.spawn_blocking(move || work(core));
        done.await.unwrap_or_else(|_| Err(broke_off()))
    }
}

pub(crate) struct Link {
    core: Core,
    /// How many are on.
    count: Arc<watch::Sender<usize>>,
    open: tokio::sync::Mutex<Option<Open>>,
    /// Whether the start of the app is through with it.
    started: watch::Sender<bool>,
    /// Why nothing was opened then, until it is asked for.
    trouble: Mutex<Option<Error>>,
}

/// The door while it is open.
struct Open {
    host: Host,
    door: Arc<ServerDoor>,
    /// What tells the friends, which ends with this.
    _tasks: JoinSet<()>,
}

impl Link {
    pub(crate) fn new(
        ctx: CoreCtx,
        supervisor: Arc<Supervisor>,
        states: States,
        runtime: Handle,
    ) -> Arc<Link> {
        Arc::new(Link {
            core: Core {
                ctx,
                supervisor,
                states,
                runtime,
            },
            count: Arc::new(watch::Sender::new(0)),
            open: Default::default(),
            started: watch::Sender::new(false),
            trouble: Mutex::default(),
        })
    }

    /// Opens the door if a link was made in an earlier run.
    pub(crate) async fn start(&self) {
        loop {
            let Err(error) = self.open_as_kept().await else {
                break;
            };
            let later = matches!(error, Error::Offline);
            tracing::warn!(kind = error.kind(), "friends cannot come");
            if !later {
                *locked(&self.trouble) = Some(error);
                break;
            }
            self.started.send_replace(true);
            sleep(AGAIN).await;
        }
        self.started.send_replace(true);
    }

    async fn open_as_kept(&self) -> Result<()> {
        // Held from the reading on: a link made anew meanwhile is not undone.
        let mut open = self.open.lock().await;
        match self.core.blocking(|core| core.friends().keys()).await? {
            Some(keys) => self.ensure_open(&mut open, keys).await,
            None => Ok(()),
        }
    }

    /// Why friends cannot come, as the start of the app found it.
    pub(crate) async fn trouble(&self) -> Option<Error> {
        let mut started = self.started.subscribe();
        // The sender is ours, so it does not end.
        let _ = started.wait_for(|started| *started).await;
        locked(&self.trouble).take()
    }

    /// The link that all friends are given, made now if there was none.
    pub(crate) async fn invite(&self) -> Result<String> {
        let mut open = self.open.lock().await;
        let keys = self.core.blocking(|core| core.friends().invite()).await?;
        self.ensure_open(&mut open, keys).await?;
        Ok(link_of(keys))
    }

    /// A link in the place of the one before, by which nobody comes any more.
    pub(crate) async fn renew(&self) -> Result<String> {
        let mut open = self.open.lock().await;
        // Saved before it counts.
        let keys = self.core.blocking(|core| core.friends().renew()).await?;
        match &*open {
            Some(open) => {
                *locked(&open.door.secret) = keys.secret;
                // With the new one in place: who is back with the old one is not let in.
                open.host.cut_all();
            }
            None => self.ensure_open(&mut open, keys).await?,
        }
        Ok(link_of(keys))
    }

    /// How many friends are on.
    pub(crate) fn count(&self) -> watch::Receiver<usize> {
        self.count.subscribe()
    }

    /// Those who came to the server and still are not on its whitelist. Reads the
    /// disk.
    pub(crate) fn asked(&self, id: &str) -> Vec<Asked> {
        let friends = self.core.friends();
        let Ok(mut asked) = friends.asked(id, SystemTime::now()) else {
            return Vec::new();
        };
        // Put on the list since, also while they are not on.
        if let Some(gate) = gate_of(&self.core.ctx, id) {
            let lets = |one: &Asked| gate.standing(&one.name, one.uuid) == Standing::Let;
            let answered: Vec<String> = asked
                .iter()
                .filter(|one| lets(one))
                .map(|one| one.name.clone())
                .collect();
            if !answered.is_empty() {
                asked.retain(|one| !lets(one));
                note(friends.answered(id, &answered));
            }
        }
        asked
    }

    pub(crate) fn forget_asked(&self, id: &str, name: &str) -> Result<()> {
        self.core.friends().answered(id, &[name.to_string()])
    }

    /// Takes leave of the friends, so that they know at once.
    pub(crate) async fn close(&self) {
        let open = self.open.lock().await.take();
        if let Some(Open { host, .. }) = open {
            let _ = timeout(LEAVE, host.close()).await;
            self.count.send_replace(0);
        }
    }

    /// The port the door listens on, 0 while it is shut.
    #[cfg(test)]
    pub(crate) async fn port(&self) -> u16 {
        let open = self.open.lock().await;
        open.as_ref().map_or(0, |open| open.host.port())
    }

    async fn ensure_open(&self, open: &mut Option<Open>, keys: Keys) -> Result<()> {
        if open.is_some() {
            return Ok(());
        }
        let core = self.core.clone();
        let addresses = core.blocking(|core| core.friends().addresses()).await?;
        let door = Arc::new(ServerDoor {
            core: core.clone(),
            secret: Mutex::new(keys.secret),
            addresses: Mutex::new(addresses),
            seen: Mutex::default(),
            changed: Notify::new(),
            stale: Notify::new(),
        });
        // So that what a friend is told first is right.
        let looking = door.clone();
        core.blocking(move |_| {
            looking.look();
            Ok(())
        })
        .await?;
        // Without the text of what went wrong, which can hold an address.
        let host = Host::open(Key::new(keys.key), door.clone(), net()).await;
        let host = host.map_err(|_| Error::Offline)?;
        let mut tasks = JoinSet::new();
        tasks.spawn_on(tell(door.clone(), self.count()), &core.runtime);
        tasks.spawn_on(lists(door.clone(), self.count()), &core.runtime);
        let (on, count) = (host.friends(), self.count.clone());
        tasks.spawn_on(counted(on, count, door.clone()), &core.runtime);
        *open = Some(Open {
            host,
            door,
            _tasks: tasks,
        });
        Ok(())
    }
}

fn link_of(keys: Keys) -> String {
    let invite = Invite {
        host: Key::new(keys.key).id(),
        secret: keys.secret,
    };
    invite.link()
}

/// What could not be written down, without the text of why.
fn note(written: Result<()>) {
    if let Err(error) = written {
        tracing::warn!(kind = error.kind(), "cannot note something of the friends");
    }
}

/// Passes on how many are on.
async fn counted(
    mut on: watch::Receiver<usize>,
    count: Arc<watch::Sender<usize>>,
    door: Arc<ServerDoor>,
) {
    loop {
        count.send_replace(*on.borrow_and_update());
        door.changed.notify_one();
        door.stale.notify_one();
        if on.changed().await.is_err() {
            return;
        }
    }
}

/// Looks at the servers again and again, and tells each friend what has changed.
async fn tell(door: Arc<ServerDoor>, count: watch::Receiver<usize>) {
    loop {
        let looking = door.clone();
        let done = door.core.blocking(move |_| {
            looking.look();
            Ok(())
        });
        note(done.await);
        let wait = if *count.borrow() > 0 { LOOK } else { IDLE };
        tokio::select! {
            () = sleep(wait) => {}
            () = door.changed.notified() => {}
        }
        sleep(BETWEEN).await;
    }
}

/// Keeps the numbers of the lists of what friends need. A list that cannot be
/// made now, as while a backup is put back, is made later.
async fn lists(door: Arc<ServerDoor>, count: watch::Receiver<usize>) {
    let mut content = door.core.ctx.contents.changed();
    loop {
        let ids: Vec<String> = {
            let seen = locked(&door.seen);
            let ids = seen.servers.iter().map(|served| served.card.id.clone());
            ids.collect()
        };
        for id in ids {
            door.list(&id).await;
        }
        let wait = if *count.borrow() > 0 {
            LISTS
        } else {
            IDLE_LISTS
        };
        tokio::select! {
            () = sleep(wait) => {}
            () = door.stale.notified() => {}
            changed = content.changed() => {
                if changed.is_err() {
                    sleep(LISTS).await;
                }
            }
        }
        sleep(BETWEEN).await;
    }
}

/// One server as the last look found it.
struct Served {
    /// Without what is each friend's own, and the number of its list.
    card: ServerCard,
    /// Where friends go to, and the run that it is of, while it runs.
    way: Option<(u64, Reachable)>,
    /// `None` if its lists cannot be read at all.
    gate: Option<Gate>,
}

/// A friend who has been told something.
struct Guest {
    told: watch::Sender<Told>,
    /// Who they say plays on their launcher.
    me: Option<Account>,
    /// Whether they have said so since the last look.
    said: bool,
    /// How they stood with each server at the last look.
    stood: HashMap<String, Standing>,
}

#[derive(Default)]
struct Seen {
    servers: Vec<Served>,
    /// The number of the last list that was made for each server.
    lists: HashMap<String, u64>,
    /// Servers a friend was refused the list of, which could not be made.
    refused: HashSet<String>,
    guests: HashMap<[u8; 32], Guest>,
}

impl Seen {
    /// The servers as `me` is told of them, and how they stand with each.
    fn told(&self, me: Option<&Account>) -> (Told, HashMap<String, Standing>) {
        let mut stood = HashMap::new();
        let servers = self.servers.iter().map(|served| {
            let mut card = served.card.clone();
            card.list = self.lists.get(&card.id).copied().unwrap_or(0);
            let standing = me
                .zip(served.gate.as_ref())
                .map(|(me, gate)| gate.standing(&me.name, me.uuid));
            card.let_in = standing.and_then(|standing| match standing {
                Standing::Let => Some(true),
                Standing::Banned | Standing::NotListed => Some(false),
                Standing::Unknown => None,
            });
            if let Some(standing) = standing {
                stood.insert(card.id.clone(), standing);
            }
            card
        });
        let told = Told {
            version: VERSION,
            servers: servers.collect(),
            left_out: 0,
        };
        (told, stood)
    }

    fn guest(&mut self, friend: [u8; 32]) -> &mut Guest {
        if !self.guests.contains_key(&friend) {
            if self.guests.len() >= GUESTS {
                self.guests
                    .retain(|_, guest| guest.told.receiver_count() > 0);
            }
            let (told, _) = self.told(None);
            let guest = Guest {
                told: watch::Sender::new(told),
                me: None,
                said: false,
                stood: HashMap::new(),
            };
            self.guests.insert(friend, guest);
        }
        self.guests.get_mut(&friend).expect("it was just put in")
    }
}

/// What is to be noted of who came, found by a look.
enum Came {
    /// The launcher says it is this one.
    Says([u8; 32], String),
    /// To a server whose whitelist they are not on.
    Refused(String, [u8; 32], Account),
    /// To one that lets them in.
    Let(String, String),
}

struct ServerDoor {
    core: Core,
    secret: Mutex<Secret>,
    addresses: Mutex<HashMap<[u8; 32], Ipv4Addr>>,
    seen: Mutex<Seen>,
    /// Something of what friends are told may have changed.
    changed: Notify,
    /// The same of the lists of what they need.
    stale: Notify,
}

impl ServerDoor {
    /// Reads how the servers are now and tells each friend. Reads the disk.
    fn look(&self) {
        let friends = self.core.friends();
        let named = locked(&self.seen)
            .guests
            .values()
            .any(|guest| guest.me.is_some());
        let mut lan = None;
        let listed = self.core.ctx.store.servers().into_iter();
        let servers: Vec<Served> = listed
            .filter_map(|listed| match listed {
                Listed::Ok(server) if friends.shown(&server.config.id) => {
                    self.served(&server, named, &mut lan)
                }
                _ => None,
            })
            .take(MAX_SERVERS)
            .collect();

        let mut came = Vec::new();
        {
            let mut seen = locked(&self.seen);
            let known: HashSet<&str> = seen
                .servers
                .iter()
                .map(|one| one.card.id.as_str())
                .collect();
            let new = servers
                .iter()
                .any(|one| !known.contains(one.card.id.as_str()));
            seen.servers = servers;
            if new {
                self.stale.notify_one();
            }
            let mut guests = std::mem::take(&mut seen.guests);
            for (&friend, guest) in &mut guests {
                let (told, stood) = seen.told(guest.me.as_ref());
                let said = std::mem::take(&mut guest.said);
                // Who has left does not come again because a list was changed.
                let is_on = guest.told.receiver_count() > 0;
                if let Some(me) = &guest.me
                    && (said || is_on)
                {
                    if said {
                        came.push(Came::Says(friend, me.name.clone()));
                    }
                    for (id, &standing) in &stood {
                        // Once as they come, not at each look.
                        if !said && guest.stood.get(id) == Some(&standing) {
                            continue;
                        }
                        match standing {
                            Standing::NotListed => {
                                came.push(Came::Refused(id.clone(), friend, me.clone()));
                            }
                            Standing::Let => came.push(Came::Let(id.clone(), me.name.clone())),
                            Standing::Banned | Standing::Unknown => {}
                        }
                    }
                }
                guest.stood = stood;
                guest.told.send_if_modified(|before| {
                    let is_new = *before != told;
                    if is_new {
                        *before = told;
                    }
                    is_new
                });
            }
            seen.guests = guests;
        }
        let now = SystemTime::now();
        for came in came {
            note(match came {
                Came::Says(friend, name) => friends.says(friend, &name),
                Came::Refused(id, friend, who) => friends.came(&id, friend, &who, now),
                Came::Let(id, name) => friends.answered(&id, &[name]),
            });
        }
    }

    /// One server as it is told. `None` for one that no friend could be told of.
    fn served(
        &self,
        server: &Server,
        named: bool,
        lan: &mut Option<Option<Ipv4Addr>>,
    ) -> Option<Served> {
        let ctx = &self.core.ctx;
        let (config, id) = (&server.config, server.config.id.as_str());
        let (state, run) = {
            // Let go before the supervisor is asked for anything.
            let states = (self.core.states)(id);
            let now = states.borrow();
            (now.state.clone(), now.run)
        };
        let runs = runs(&state);
        let kept = ctx.reach.get(id);
        // Of one that does not run its files say all: the supervisor would read
        // every server's to say the same.
        let listens = runs
            .then(|| self.core.supervisor.listening(id).ok())
            .flatten();
        let of_server = match listens {
            Some(_) => ports_of(server, &kept, &self.core.supervisor),
            None => reach::ports(&server.dir, &kept),
        };
        let (game, ip) = match listens {
            Some(listens) => listens,
            None => (of_server.first().map_or(0, |port| port.number), None),
        };
        let mut ports: Vec<Port> = Vec::new();
        for port in of_server {
            let proto = match port.proto {
                Proto::Tcp => mcsm_link::Proto::Tcp,
                Proto::Udp => mcsm_link::Proto::Udp,
            };
            let port_of = Port {
                number: port.number,
                proto,
            };
            if port.open && !ports.contains(&port_of) && ports.len() < MAX_PORTS {
                ports.push(port_of);
            }
        }
        let way = runs.then(|| {
            // One that was left by an earlier run has no number of a run.
            let run = run.unwrap_or(0);
            (run, Reachable::new(run, ip, ports.clone()))
        });
        let players = match runs {
            true => self.core.supervisor.players(id),
            false => Default::default(),
        };
        let max = match players.max {
            0 => max_players(server),
            max => max,
        };
        let card = ServerCard {
            id: id.to_string(),
            name: shown_text(&config.name),
            kind: kind(config.kind),
            game: config.game.clone(),
            loader: ctx.contents.friends_loader(id).ok().flatten(),
            state: match state {
                RunState::Starting { .. } => State::Starting,
                RunState::Running { .. } | RunState::Left { .. } => State::On,
                _ => State::Off,
            },
            online: players.online,
            address: address_of(&kept, server, game, ip, lan),
            ports,
            // Each friend is told these, in `Seen::told`.
            list: 0,
            let_in: None,
            max,
        };
        Some(Served {
            card: sendable(card)?,
            way,
            gate: named
                .then(|| Gate::read(&server.dir, &config.game).ok())
                .flatten(),
        })
    }

    /// Makes the list of what a friend needs of a server, and notes its number.
    async fn list(&self, id: &str) -> Option<Pack> {
        let made = self.core.ctx.contents.for_friends(id).await;
        let pack = made
            .inspect_err(|error| {
                tracing::debug!(kind = error.kind(), "a list cannot be made now");
            })
            .ok()?;
        let mut seen = locked(&self.seen);
        if seen.lists.insert(id.to_string(), pack.list) != Some(pack.list) {
            self.changed.notify_one();
        }
        // Who was told "not now" is told again that it is there.
        if seen.refused.remove(id) {
            for guest in seen.guests.values() {
                guest.told.send_modify(|_| {});
            }
        }
        Some(pack)
    }

    fn serves(core: &Core, id: &str) -> bool {
        core.ctx.store.ids().iter().any(|listed| listed == id) && core.friends().shown(id)
    }
}

#[async_trait]
impl Door for ServerDoor {
    fn secret(&self) -> Secret {
        *locked(&self.secret)
    }

    fn servers(&self, friend: [u8; 32]) -> watch::Receiver<Told> {
        let mut seen = locked(&self.seen);
        seen.guest(friend).told.subscribe()
    }

    fn me(&self, friend: [u8; 32], name: &str, id: [u8; 16]) {
        let mut seen = locked(&self.seen);
        let guest = seen.guest(friend);
        guest.me = Some(Account {
            name: name.to_string(),
            uuid: Uuid::from_bytes(id),
        });
        guest.said = true;
        drop(seen);
        self.changed.notify_one();
    }

    async fn pack(&self, id: &str) -> Option<Pack> {
        let asked = id.to_string();
        let shown = self
            .core
            .blocking(move |core| Ok(ServerDoor::serves(&core, &asked)));
        if !shown.await.unwrap_or(false) {
            return None;
        }
        let pack = self.list(id).await;
        if pack.is_none() {
            locked(&self.seen).refused.insert(id.to_string());
        }
        pack
    }

    fn bytes(&self, sha512: [u8; 64]) -> Option<File> {
        self.core.ctx.contents.friends_bytes(sha512)
    }

    fn ports(&self, id: &str) -> Option<Reachable> {
        let (run, reachable) = {
            let seen = locked(&self.seen);
            let served = seen.servers.iter().find(|served| served.card.id == id)?;
            served.way.clone()?
        };
        // The look can be a moment old: that run may have ended since.
        let states = (self.core.states)(id);
        let now = states.borrow();
        (now.run.unwrap_or(0) == run && runs(&now.state)).then_some(reachable)
    }

    fn addresses(&self) -> HashMap<[u8; 32], Ipv4Addr> {
        locked(&self.addresses).clone()
    }

    fn keep_address(&self, friend: [u8; 32], address: Ipv4Addr) {
        locked(&self.addresses).insert(friend, address);
        let paths: Paths = self.core.ctx.paths.clone();
        // Nothing waits for the disk here.
        self.core.runtime.spawn_blocking(move || {
            note(Friends::open(&paths).keep_address(friend, address));
        });
    }
}

/// Where the game gets to the server without this link, if that is confirmed.
fn address_of(
    kept: &Kept,
    server: &Server,
    port: u16,
    ip: Option<IpAddr>,
    lan: &mut Option<Option<Ipv4Addr>>,
) -> Option<String> {
    // Nothing was ever confirmed of one that was never checked.
    kept.last.as_ref()?;
    let only_here = match ip {
        Some(ip) => ip.to_canonical().is_loopback(),
        None => ServerSays::of(&server.dir).only_here,
    };
    if port == 0 || only_here {
        return None;
    }
    // Windows is asked once for all servers, and only where it is of use.
    kept.confirmed(port, *lan.get_or_insert_with(lan_ip))
}

/// Whether there is a server for friends to go to.
fn runs(state: &RunState) -> bool {
    state.is_ours() || matches!(state, RunState::Left { .. })
}

fn gate_of(ctx: &CoreCtx, id: &str) -> Option<Gate> {
    ctx.store
        .servers()
        .into_iter()
        .find_map(|listed| match listed {
            Listed::Ok(server) if server.config.id == id => {
                Gate::read(&server.dir, &server.config.game).ok()
            }
            _ => None,
        })
}

fn kind(kind: ServerKind) -> Kind {
    match kind {
        ServerKind::Vanilla => Kind::Vanilla,
        ServerKind::Fabric => Kind::Fabric,
        ServerKind::Forge => Kind::Forge,
        ServerKind::NeoForge => Kind::NeoForge,
        ServerKind::Quilt => Kind::Quilt,
        ServerKind::Paper => Kind::Paper,
        ServerKind::Spigot => Kind::Spigot,
        ServerKind::Purpur => Kind::Purpur,
        ServerKind::Arclight => Kind::Arclight,
    }
}

/// How many the settings of a server let on it.
fn max_players(server: &Server) -> u32 {
    let bytes = read_up_to(&server.dir.join("server.properties"), 1 << 20);
    let said = bytes.ok().and_then(|bytes| {
        let properties = Properties::parse(&bytes);
        properties.get("max-players")?.parse().ok()
    });
    said.unwrap_or(MAX_PLAYERS)
}

/// The card as a friend's launcher takes it: one that it would not makes it refuse
/// the whole list. What is not needed to play is left off first.
fn sendable(card: ServerCard) -> Option<ServerCard> {
    let takes = |card: &ServerCard| {
        let told = Told {
            version: VERSION,
            servers: vec![card.clone()],
            left_out: 0,
        };
        told.frame().is_ok()
    };
    let without_address = ServerCard {
        address: None,
        ..card.clone()
    };
    let without_loader = ServerCard {
        loader: None,
        ..without_address.clone()
    };
    let taken = [card, without_address, without_loader]
        .into_iter()
        .find(|card| takes(card));
    if taken.is_none() {
        tracing::warn!("a server cannot be told to friends");
    }
    taken
}

#[cfg(test)]
mod tests;
