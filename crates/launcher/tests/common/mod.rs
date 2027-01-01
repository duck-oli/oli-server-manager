//! A manager of a test's own, for `tests/backend.rs` and the tests within
//! `src/backend.rs`.

use std::{
    collections::HashMap,
    fs,
    net::{Ipv4Addr, SocketAddr},
    sync::{Arc, Mutex},
    time::Duration,
};

use async_trait::async_trait;
use mcsm_link::{
    Comers, Door, Host, Key, Kind, Net, NetError, Pack, Player, Proto, Reachable, Secret,
    ServerCard, State, Told, VERSION,
};
use tokio::{sync::watch, time::timeout};

pub const LONG: Duration = Duration::from_secs(20);

pub struct Manage {
    pub secret: Mutex<Secret>,
    pub told: watch::Sender<Told>,
    /// The friends that came, by their number.
    pub friends: Mutex<Vec<[u8; 32]>>,
    /// Who is on the whitelist. `None` if nothing is said of it.
    pub white: Mutex<Option<Vec<Player>>>,
    /// Who was said to play, on which connection and as the how manieth there.
    pub said: Mutex<Vec<(u64, u64, Option<Player>)>>,
    /// Who is connected to the game's port of each server, one for each look. Where there
    /// is nobody left it is as it was last.
    pub came: Mutex<Vec<Vec<SocketAddr>>>,
    /// Who is connected to it now, where a server of the test's own says so.
    pub connected: Mutex<Option<Arc<Mutex<Vec<SocketAddr>>>>>,
}

impl Manage {
    /// Tells the friend, who is the only one, how they stand with each server.
    pub fn tell(&self) {
        let Some(white) = self.white.lock().unwrap().clone() else {
            return;
        };
        let said = self.said.lock().unwrap();
        let me = said.last().and_then(|(_, _, who)| who.as_ref());
        let let_in = me.map(|me| white.contains(me));
        self.told.send_modify(|told| {
            for card in &mut told.servers {
                (card.let_in, card.max) = (let_in, 20);
            }
        });
    }
}

#[async_trait]
impl Door for Manage {
    fn secret(&self) -> Secret {
        *self.secret.lock().unwrap()
    }

    fn servers(&self, _: [u8; 32], _: u64) -> watch::Receiver<Told> {
        self.told.subscribe()
    }

    fn me(&self, _: [u8; 32], connection: u64, number: u64, who: Option<&Player>) {
        let mut said = self.said.lock().unwrap();
        // Each comes on a stream of its own, so one can come after a later one.
        if said
            .last()
            .is_none_or(|last| (last.0, last.1) < (connection, number))
        {
            said.push((connection, number, who.cloned()));
        }
        drop(said);
        self.tell();
    }

    async fn shows(&self, _: &str) -> bool {
        true
    }

    async fn reaches(&self, _: &str, _: u64, _: SocketAddr, _: SocketAddr, _: Proto) -> bool {
        true
    }

    async fn pack(&self, _: &str) -> Option<Pack> {
        None
    }

    fn bytes(&self, _: [u8; 64]) -> Option<(fs::File, String)> {
        None
    }

    /// It runs, and nothing of it can be reached.
    fn ports(&self, _: &str) -> Option<Reachable> {
        Some(Reachable::new(1, None, Vec::new()))
    }

    async fn offer(&self, id: &str) -> Result<Option<u64>, NetError> {
        let told = self.told.borrow();
        let card = told.servers.iter().find(|card| card.id == id);
        Ok(card.map(ServerCard::offer))
    }

    async fn came(&self, _: &str) -> Option<Comers> {
        if let Some(connected) = &*self.connected.lock().unwrap() {
            return Some(Comers {
                run: 1,
                port: 25565,
                from: connected.lock().unwrap().iter().copied().collect(),
            });
        }
        let mut came = self.came.lock().unwrap();
        let now = match came.len() {
            0 => return None,
            1 => came[0].clone(),
            _ => came.remove(0),
        };
        Some(Comers {
            run: 1,
            port: 25565,
            from: now.into_iter().collect(),
        })
    }

    fn addresses(&self) -> HashMap<[u8; 32], Ipv4Addr> {
        HashMap::new()
    }

    fn keep_address(&self, friend: [u8; 32], _: Ipv4Addr) {
        self.friends.lock().unwrap().push(friend);
    }
}

pub fn card(id: &str, name: &str, state: State) -> ServerCard {
    ServerCard {
        id: id.into(),
        name: name.into(),
        kind: Kind::Fabric,
        game: "26.4.1".into(),
        loader: None,
        state,
        online: 3,
        address: None,
        forward: None,
        ports: Vec::new(),
        list: 1,
        let_in: None,
        max: 0,
    }
}

pub fn told(servers: Vec<ServerCard>) -> Told {
    Told {
        version: VERSION,
        servers,
        left_out: 0,
        sees: false,
    }
}

/// A manager of these servers, within this PC.
pub async fn manager(servers: Vec<ServerCard>) -> (Arc<Manage>, Host, Key) {
    let door = Arc::new(Manage {
        secret: Mutex::new(Secret::new([7; 32])),
        told: watch::Sender::new(told(servers)),
        friends: Mutex::default(),
        white: Mutex::default(),
        said: Mutex::default(),
        came: Mutex::default(),
        connected: Mutex::default(),
    });
    let key = Key::generate();
    let host = Host::open(key.clone(), door.clone(), Net::Here { host: 0 });
    (door, host.await.unwrap(), key)
}

/// Waits until so many friends are in the house of this manager.
pub async fn in_house(host: &Host, friends: usize) -> watch::Receiver<usize> {
    let mut in_house = host.friends();
    let found = timeout(LONG, in_house.wait_for(|now| *now == friends)).await;
    found.expect("it does not come").unwrap();
    in_house
}
