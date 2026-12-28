//! What the screens ask of the managers. [`Real`] holds a connection to each;
//! tests and `--demo` use [`crate::demo::Demo`].
//!
//! The screens never wait for anything here but the two changes, which run on tokio
//! whoever awaits them. What a later part of the launcher asks of a manager, such as
//! its list of files or its ports, goes through the connection that [`Real`] holds
//! for it (Tasks 7 to 10).

use std::{
    collections::HashMap,
    io::ErrorKind,
    path::Path,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use async_trait::async_trait;
use mcsm_core::store::{read_up_to, write_atomic};
use mcsm_link::{Friend, Invite, Key, Kind, Linked, Net, ServerCard, Told, Who};
use tokio::{runtime::Handle, sync::watch, task::JoinHandle};
use tokio_util::sync::CancellationToken;

use crate::{
    Error, Result,
    paths::Paths,
    servers::{Kept, Known, Servers, put_aside},
};

/// How long a manager is called connecting that has not answered yet, which is
/// what the first attempt may take.
const CONNECTING: Duration = Duration::from_secs(10);
/// The key of this PC in the folder of state: the manager knows the friend by it.
const KEY: &str = "key";

/// How it stands with a manager.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reach {
    /// Looked for, and not heard of yet.
    Connecting,
    There {
        relayed: bool,
    },
    /// Not reached. It is tried on and on.
    Away,
    /// The link does not hold any more.
    Refused,
    /// The one named is to be updated first.
    Outdated(Who),
}

/// A server of a manager. What the manager said last is kept while it is away.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Server {
    pub id: String,
    pub name: String,
    pub kind: Kind,
    pub game: String,
    /// What the manager says of it now: only while it is there.
    pub card: Option<ServerCard>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Manager {
    /// The number of the manager, which its link holds.
    pub host: [u8; 32],
    pub reach: Reach,
    pub servers: Vec<Server>,
}

#[async_trait]
pub trait Backend: Send + Sync + 'static {
    /// The managers in the order they were added, as they are now.
    fn managers(&self) -> watch::Receiver<Vec<Manager>>;
    /// Whether the list that was kept could not be read, and was put aside.
    fn list_set_aside(&self) -> bool;
    /// Adds the manager of a link, or takes a new link of one that is there.
    /// Nothing is fetched or started by it.
    async fn add(&self, invite: Invite) -> Result<()>;
    async fn remove(&self, host: [u8; 32]) -> Result<()>;
    /// Takes leave of the managers, which so know at once.
    async fn close(&self);
}

/// The managers kept in [`crate::servers::Servers`], each with a connection of its own.
pub struct Real {
    handle: Handle,
    inner: Arc<Inner>,
}

struct Inner {
    net: Net,
    key: Key,
    shown: watch::Sender<Vec<Manager>>,
    set_aside: bool,
    /// Held by each change and by what keeps what was told, only on threads that
    /// may wait: the list is written to the disk.
    servers: Mutex<Servers>,
    /// The connections, by the number of the manager. Held over each change, so
    /// that one is done at a time.
    links: tokio::sync::Mutex<HashMap<[u8; 32], Link>>,
}

/// The task that keeps the connection to one manager.
struct Link {
    invite: Invite,
    stop: CancellationToken,
    task: JoinHandle<()>,
}

impl Link {
    /// Takes leave of the manager.
    async fn end(self) {
        self.stop.cancel();
        let _ = self.task.await;
    }
}

impl Real {
    /// Within a tokio runtime, which the connections then run on. Reads what is
    /// kept, which takes a moment, and connects to every manager in it.
    pub async fn open(paths: &Paths, net: Net) -> Result<Real> {
        let state = paths.state.clone();
        let servers = Servers::open(paths)?;
        let kept = servers.all().to_vec();
        let inner = Arc::new(Inner {
            net,
            key: key(&state)?,
            shown: watch::Sender::new(kept.iter().map(waiting).collect()),
            set_aside: servers.set_aside(),
            servers: Mutex::new(servers),
            links: tokio::sync::Mutex::default(),
        });
        let real = Real {
            handle: Handle::current(),
            inner,
        };
        let mut links = real.inner.links.lock().await;
        for one in kept {
            links.insert(one.invite.host, follow(&real.inner, one.invite));
        }
        drop(links);
        Ok(real)
    }
}

impl Inner {
    fn servers(&self) -> MutexGuard<'_, Servers> {
        self.servers.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Changes the list on a thread that may wait.
    async fn change<T: Send + 'static>(
        self: &Arc<Self>,
        change: impl FnOnce(&mut Servers) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let inner = self.clone();
        let done = tokio::task::spawn_blocking(move || change(&mut inner.servers()));
        done.await.map_err(|_| Error::NotWritten)?
    }

    /// What is shown of the manager `host`, if it is still there.
    fn show(&self, host: [u8; 32], now: Manager) {
        self.shown
            .send_if_modified(|list| match list.iter_mut().find(|one| one.host == host) {
                Some(one) if *one != now => {
                    *one = now;
                    true
                }
                _ => false,
            });
    }
}

#[async_trait]
impl Backend for Real {
    fn managers(&self) -> watch::Receiver<Vec<Manager>> {
        self.inner.shown.subscribe()
    }

    fn list_set_aside(&self) -> bool {
        self.inner.set_aside
    }

    async fn add(&self, invite: Invite) -> Result<()> {
        let inner = self.inner.clone();
        let done = self.handle.spawn(async move { add(&inner, invite).await });
        done.await.map_err(|_| Error::NotWritten)?
    }

    async fn remove(&self, host: [u8; 32]) -> Result<()> {
        let inner = self.inner.clone();
        let done = self.handle.spawn(async move {
            let mut links = inner.links.lock().await;
            inner.change(move |servers| servers.remove(host)).await?;
            if let Some(link) = links.remove(&host) {
                link.end().await;
            }
            inner
                .shown
                .send_modify(|list| list.retain(|one| one.host != host));
            Ok(())
        });
        done.await.map_err(|_| Error::NotWritten)?
    }

    async fn close(&self) {
        let inner = self.inner.clone();
        let done = self.handle.spawn(async move {
            let links: Vec<_> = inner.links.lock().await.drain().collect();
            let mut ending = tokio::task::JoinSet::new();
            for (_, link) in links {
                ending.spawn(link.end());
            }
            ending.join_all().await;
        });
        let _ = done.await;
    }
}

/// The same link again leaves the connection, and the game that goes through it,
/// as it is.
async fn add(inner: &Arc<Inner>, invite: Invite) -> Result<()> {
    let mut links = inner.links.lock().await;
    let host = invite.host;
    if links.get(&host).is_some_and(|link| link.invite == invite) {
        return Ok(());
    }
    let added = invite.clone();
    let kept = inner
        .change(move |servers| {
            servers.add(added)?;
            let all = servers.all().iter();
            Ok(all.into_iter().find(|one| one.invite.host == host).cloned())
        })
        .await?;
    // Before it is shown anew, so that the old one does not show itself after.
    if let Some(old) = links.remove(&host) {
        old.end().await;
    }
    let shown = waiting(&kept.ok_or(Error::NotWritten)?);
    inner
        .shown
        .send_modify(|list| match list.iter_mut().find(|one| one.host == host) {
            Some(one) => *one = shown,
            None => list.push(shown),
        });
    links.insert(host, follow(inner, invite));
    Ok(())
}

/// How a manager looks before anything is heard of it.
fn waiting(kept: &Kept) -> Manager {
    Manager {
        host: kept.invite.host,
        reach: Reach::Connecting,
        servers: kept.servers.iter().map(away).collect(),
    }
}

/// A server whose manager says nothing of it now.
fn away(known: &Known) -> Server {
    Server {
        id: known.id.clone(),
        name: known.name.clone(),
        kind: known.kind,
        game: known.game.clone(),
        card: None,
    }
}

fn live(card: &ServerCard) -> Server {
    Server {
        card: Some(card.clone()),
        ..away(&Known::from(card))
    }
}

/// Connects to a manager, and shows what comes of it until it is told to stop.
/// Within the runtime.
fn follow(inner: &Arc<Inner>, invite: Invite) -> Link {
    let stop = CancellationToken::new();
    let task = tokio::spawn(watch(inner.clone(), invite.clone(), stop.clone()));
    Link { invite, stop, task }
}

async fn watch(inner: Arc<Inner>, invite: Invite, stop: CancellationToken) {
    let host = invite.host;
    let friend = Friend::dial(inner.key.clone(), invite, inner.net.clone());
    let mut state = friend.state();
    let mut told = friend.servers();
    let kept = inner.change(move |servers| {
        let all = servers.all().iter();
        let one = all.into_iter().find(|one| one.invite.host == host);
        Ok(one.map(|one| one.servers.clone()).unwrap_or_default())
    });
    let mut kept: Vec<Known> = kept.await.unwrap_or_default();
    let mut waited = false;
    let connecting = tokio::time::sleep(CONNECTING);
    tokio::pin!(connecting);
    loop {
        let linked = *state.borrow_and_update();
        // Once something came of an attempt, it is not looked for the first time.
        waited |= linked != Linked::Away;
        let heard: Option<Told> = told.borrow_and_update().clone();
        if let Some(heard) = &heard {
            let now: Vec<Known> = heard.servers.iter().map(Known::from).collect();
            if now != kept {
                let cards = heard.servers.clone();
                let saved = inner
                    .change(move |servers| servers.keep(host, &cards))
                    .await;
                match saved {
                    Ok(()) => kept = now,
                    Err(_) => tracing::warn!("what a manager told is not kept"),
                }
            }
        }
        let now = reach(linked, waited);
        let there = matches!(now, Reach::There { .. });
        let servers = match &heard {
            Some(heard) if there => heard.servers.iter().map(live).collect(),
            _ => kept.iter().map(away).collect(),
        };
        inner.show(
            host,
            Manager {
                host,
                reach: now,
                servers,
            },
        );
        tokio::select! {
            () = stop.cancelled() => break,
            changed = state.changed() => if changed.is_err() { break },
            changed = told.changed() => if changed.is_err() { break },
            () = &mut connecting, if !waited => waited = true,
        }
    }
    friend.close().await;
}

/// The key of this PC, made once. One that cannot be read is put aside.
fn key(state: &Path) -> Result<Key> {
    let file = state.join(KEY);
    match read_up_to(&file, 32) {
        Ok(bytes) => match <[u8; 32]>::try_from(bytes.as_slice()) {
            Ok(bytes) => return Ok(Key::new(bytes)),
            Err(_) => put_aside(&file)?,
        },
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(error) if error.kind() == ErrorKind::FileTooLarge => put_aside(&file)?,
        Err(source) => {
            let path = file.clone();
            return Err(mcsm_core::Error::Io { path, source }.into());
        }
    }
    let key = Key::generate();
    write_atomic(&file, &key.bytes())?;
    Ok(key)
}

/// What is said of a connection. `waited` once the first attempt has had its time,
/// or has ended.
fn reach(linked: Linked, waited: bool) -> Reach {
    match linked {
        Linked::Away if !waited => Reach::Connecting,
        Linked::Away => Reach::Away,
        Linked::Refused => Reach::Refused,
        Linked::Outdated { who } => Reach::Outdated(who),
        Linked::Direct => Reach::There { relayed: false },
        Linked::Relayed => Reach::There { relayed: true },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_manager_is_connecting_until_the_first_attempt_is_over() {
        assert_eq!(reach(Linked::Away, false), Reach::Connecting);
        assert_eq!(reach(Linked::Away, true), Reach::Away);
        for waited in [false, true] {
            assert_eq!(reach(Linked::Refused, waited), Reach::Refused);
            let who = Who::Launcher;
            assert_eq!(
                reach(Linked::Outdated { who }, waited),
                Reach::Outdated(who)
            );
            assert_eq!(
                reach(Linked::Direct, waited),
                Reach::There { relayed: false }
            );
            assert_eq!(
                reach(Linked::Relayed, waited),
                Reach::There { relayed: true }
            );
        }
    }
}
