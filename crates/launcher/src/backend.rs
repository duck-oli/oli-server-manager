//! What the screens ask of the managers. [`Real`] holds a connection to each;
//! tests and `--demo` use [`crate::demo::Demo`].
//!
//! The screens never wait for anything here but the changes, which run on tokio
//! whoever awaits them. The list of files of a server, its files and its ports are
//! asked through the connection that [`Real`] holds for its manager, see
//! [`Real::friends`].

use std::{
    collections::HashMap,
    io::ErrorKind,
    path::Path,
    sync::{Arc, Mutex, MutexGuard, PoisonError, Weak},
    time::Duration,
};

use async_trait::async_trait;
use mcsm_core::store::{read_up_to, write_atomic};
use mcsm_link::{Friend, Invite, Key, Kind, Linked, Net, ServerCard, Told, Way, Who};
use tokio::{
    runtime::Handle,
    sync::watch,
    task::JoinHandle,
    time::{Instant, sleep_until, timeout_at},
};
use tokio_util::sync::CancellationToken;

use crate::{
    Error, Result,
    account::Player,
    paths::Paths,
    servers::{Kept, Known, Servers, put_aside},
};

/// How long a manager is called connecting that has not answered yet, which is
/// what the first attempt may take.
const CONNECTING: Duration = Duration::from_secs(10);
/// The key of this PC in the folder of state: the manager knows the friend by it.
pub(crate) const KEY: &str = "key";
/// How long leave of the managers is waited for at the end.
const LEAVE: Duration = Duration::from_secs(2);
/// Of that, what is left for the endpoint however long a watcher holds on.
const LAST: Duration = Duration::from_millis(500);
/// How long after another plays here a manager is asked anew, whatever it has told.
const SAME: Duration = Duration::from_secs(2);
/// How long it is waited for what comes of a new link of a manager that is there. A second
/// start waits for the answer.
const TRIED: Duration = Duration::from_secs(4);
/// How long a connection that is left is waited for by who still asks through it.
const LET_GO: Duration = Duration::from_secs(1);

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
    /// The place of its colour among those of the tiles, where that is not its
    /// place in the rail.
    pub color: Option<u8>,
    /// What the manager says of it now: only while it is there.
    pub card: Option<ServerCard>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Manager {
    /// The number of the manager, which its link holds.
    pub host: [u8; 32],
    pub reach: Reach,
    pub servers: Vec<Server>,
    /// Who played here as it told that: what it says of being let in is of them.
    pub told_for: Option<Player>,
    /// What it told last could not be saved.
    pub unsaved: bool,
}

/// What came of a link.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Added {
    /// Its manager was not there.
    New,
    /// A new link of one that is there.
    Changed,
    /// The very link that is there.
    Same,
    /// A new link of one that is there, which cannot be reached now. The old one stays
    /// until the new one has connected, as long as the launcher runs.
    Later,
    /// The manager does not take this link. The one that is there stays.
    Refused,
}

#[async_trait]
pub trait Backend: Send + Sync + 'static {
    /// The managers in the order they were added, as they are now.
    fn managers(&self) -> watch::Receiver<Vec<Manager>>;
    /// The managers as they were kept when this began, in whose place there can be others by
    /// now.
    fn kept(&self) -> Vec<Manager>;
    /// Whether the list that was kept could not be read, and was put aside.
    fn list_set_aside(&self) -> bool;
    /// Adds the manager of a link, or takes a new link of one that is there once that has
    /// connected.
    /// Nothing is fetched or started by it.
    async fn add(&self, invite: Invite) -> Result<Added>;
    /// The same only if the manager is in the list, and else nothing: `None`.
    async fn add_known(&self, invite: Invite) -> Result<Option<Added>>;
    async fn remove(&self, host: [u8; 32]) -> Result<()>;
    /// Looks for a manager anew that is not reached, without waiting for the next
    /// time. What went through the connection to it ends.
    async fn again(&self, host: [u8; 32]);
    /// Looks for this manager now, or with `None` for all of them, where one is not
    /// reached and waited to be looked for; and soon again from then on. What goes
    /// through a connection there is stays as it is.
    fn hurry(&self, _host: Option<[u8; 32]>) {}
    /// Says to all managers who plays here, `None` for nobody, now and on each
    /// connection that is made from here on.
    fn tell_me(&self, player: Option<Player>);
    /// Takes leave of the managers, which so know at once. From here on no work
    /// is taken: what was begun on what is kept is finished before this returns,
    /// and nothing is written after.
    async fn close(&self);
}

/// The managers kept in [`crate::servers::Servers`], each with a connection of its own.
pub struct Real {
    handle: Handle,
    kept: Vec<Manager>,
    inner: Arc<Inner>,
}

struct Inner {
    /// Over which every manager is dialled.
    way: Way,
    shown: watch::Sender<Vec<Manager>>,
    set_aside: bool,
    /// Held by each change and by what keeps what was told, only on threads that
    /// may wait: the list is written to the disk.
    servers: Mutex<Servers>,
    /// The connections, by the number of the manager. Held over each change, so
    /// that one is done at a time. `None` once closing: no change is taken then.
    links: tokio::sync::Mutex<Option<HashMap<[u8; 32], Link>>>,
    friends: Friends,
    /// Who plays here.
    me: watch::Sender<Option<Player>>,
}

/// The connections as they are now, for what is asked through them. Whoever asks
/// takes one for no longer than that.
#[derive(Clone, Default)]
pub struct Friends(Arc<Mutex<HashMap<[u8; 32], Weak<Friend>>>>);

impl Friends {
    /// `None` if there is no such manager any more.
    pub fn of(&self, host: &[u8; 32]) -> Option<Arc<Friend>> {
        self.lock().get(host)?.upgrade()
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<[u8; 32], Weak<Friend>>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The task that keeps the connection to one manager.
struct Link {
    invite: Invite,
    stop: CancellationToken,
    task: JoinHandle<()>,
    /// Another link of the same manager, which is tried out.
    next: Option<Next>,
}

impl Link {
    /// Takes leave of the manager.
    async fn end(self) {
        self.stop.cancel();
        if let Some(next) = self.next {
            next.end().await;
        }
        let _ = self.task.await;
    }
}

/// A link that takes the place of another once it has connected.
struct Next {
    invite: Invite,
    stop: CancellationToken,
    task: JoinHandle<()>,
    /// What came of it.
    came: watch::Receiver<Option<Came>>,
}

#[derive(Clone, Copy)]
enum Came {
    /// It has the place of the other.
    Holds,
    Refused,
    /// It holds, and could not be written down.
    NotKept,
}

impl Next {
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
        let began: Vec<Manager> = kept.iter().map(waiting).collect();
        let inner = Arc::new(Inner {
            way: Way::new(key(&state)?, net),
            shown: watch::Sender::new(began.clone()),
            set_aside: servers.set_aside(),
            servers: Mutex::new(servers),
            links: tokio::sync::Mutex::default(),
            friends: Friends::default(),
            me: watch::Sender::new(None),
        });
        let follows = kept
            .into_iter()
            .map(|one| (one.invite.host, follow(&inner, one.invite)));
        *inner.links.lock().await = Some(follows.collect());
        Ok(Real {
            handle: Handle::current(),
            kept: began,
            inner,
        })
    }

    /// For what is asked of the managers beside this.
    pub fn friends(&self) -> Friends {
        self.inner.friends.clone()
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

    fn kept(&self) -> Vec<Manager> {
        self.kept.clone()
    }

    fn list_set_aside(&self) -> bool {
        self.inner.set_aside
    }

    async fn add(&self, invite: Invite) -> Result<Added> {
        let inner = self.inner.clone();
        let done = self
            .handle
            .spawn(async move { add(&inner, invite, false).await });
        let added = done.await.map_err(|_| Error::NotWritten)??;
        // Only what is to be there already can be missing.
        added.ok_or(Error::NotWritten)
    }

    async fn add_known(&self, invite: Invite) -> Result<Option<Added>> {
        let inner = self.inner.clone();
        let done = self
            .handle
            .spawn(async move { add(&inner, invite, true).await });
        done.await.map_err(|_| Error::NotWritten)?
    }

    async fn remove(&self, host: [u8; 32]) -> Result<()> {
        let inner = self.inner.clone();
        let done = self.handle.spawn(async move {
            let mut links = inner.links.lock().await;
            let links = links.as_mut().ok_or(Error::Closed)?;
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

    async fn again(&self, host: [u8; 32]) {
        let inner = self.inner.clone();
        let done = self.handle.spawn(async move {
            let mut links = inner.links.lock().await;
            let Some(links) = links.as_mut() else {
                return;
            };
            let Some(old) = links.remove(&host) else {
                return;
            };
            let invite = old.invite.clone();
            let tried = old.next.as_ref().map(|next| next.invite.clone());
            old.end().await;
            let mut link = follow(&inner, invite);
            // What is tried out is looked for anew, too.
            link.next = tried.map(|invite| try_out(&inner, invite));
            links.insert(host, link);
        });
        let _ = done.await;
    }

    fn hurry(&self, host: Option<[u8; 32]>) {
        let friends = self.inner.friends.lock();
        let asked = friends
            .iter()
            .filter(|(of, _)| host.is_none_or(|host| host == **of));
        for friend in asked.filter_map(|(_, friend)| friend.upgrade()) {
            friend.hurry();
        }
    }

    fn tell_me(&self, player: Option<Player>) {
        // Also what was said before is said again: the answer may have changed.
        self.inner.me.send_replace(player);
    }

    async fn close(&self) {
        let inner = self.inner.clone();
        let done = self.handle.spawn(async move {
            // After the change that is being made: each that comes later is refused.
            let links = inner.links.lock().await.take().unwrap_or_default();
            // All are told at once, so that none goes on while another is waited
            // for.
            for link in links.values() {
                link.stop.cancel();
                if let Some(next) = &link.next {
                    next.stop.cancel();
                }
            }
            // Not for good: a manager that does not hear it notices by itself.
            let until = Instant::now() + LEAVE;
            let watchers = async {
                for link in links.into_values() {
                    link.end().await;
                }
            };
            let _ = timeout_at(until - LAST, watchers).await;
            // Begun also where one holds on, as while it saves: the managers hear
            // of the end, and nothing is dialled any more.
            let way = inner.way.clone();
            let closed = tokio::spawn(async move { way.close().await });
            let _ = timeout_at(until, closed).await;
            // The disk however is waited for, and nothing is written after.
            let sealed = inner.change(|servers| {
                servers.close();
                Ok(())
            });
            let _ = sealed.await;
        });
        let _ = done.await;
    }
}

/// The same link again leaves the connection, and the game that goes through it,
/// as it is. `None` if `only_known` and the manager is not in the list: that is looked at
/// under the lock that each change holds, also one that takes it out.
async fn add(inner: &Arc<Inner>, invite: Invite, only_known: bool) -> Result<Option<Added>> {
    let mut came = {
        let mut links = inner.links.lock().await;
        let links = links.as_mut().ok_or(Error::Closed)?;
        match links.get_mut(&invite.host) {
            Some(link) if link.invite == invite => return Ok(Some(Added::Same)),
            // Whoever sends one can have an old one, or none that ever held: that is no
            // reason to leave a manager. Nor is it that the link there was turned away,
            // which a manager also does while its house is full.
            Some(link) => {
                let same = link.next.as_ref().filter(|next| next.invite == invite);
                match same.map(|next| next.came.clone()) {
                    Some(came) => came,
                    None => {
                        if let Some(next) = link.next.take() {
                            next.end().await;
                        }
                        let next = link.next.insert(try_out(inner, invite));
                        next.came.clone()
                    }
                }
            }
            None if only_known => return Ok(None),
            None => return add_new(inner, links, invite).await.map(Some),
        }
    };
    // Not under the lock, which what is tried out takes, too.
    let came = timeout_at(Instant::now() + TRIED, came.wait_for(Option::is_some)).await;
    Ok(Some(match came {
        Ok(Ok(came)) => match *came {
            Some(Came::NotKept) => return Err(Error::NotWritten),
            Some(Came::Holds) => Added::Changed,
            Some(Came::Refused) => Added::Refused,
            None => Added::Later,
        },
        Ok(Err(_)) => return Err(Error::Closed),
        Err(_) => Added::Later,
    }))
}

/// Tries a link of a manager that is there already, beside the one it has. Nobody is told
/// who plays here before it holds.
fn try_out(inner: &Arc<Inner>, invite: Invite) -> Next {
    let stop = CancellationToken::new();
    let (comes, came) = watch::channel(None);
    let task = {
        let (inner, invite, stop) = (inner.clone(), invite.clone(), stop.clone());
        tokio::spawn(async move {
            let friend = inner.way.dial(invite.clone());
            let holds = stop.run_until_cancelled(holds(&friend)).await;
            let links = stop.run_until_cancelled(inner.links.lock()).await;
            let (Some(holds), Some(mut links)) = (holds, links) else {
                return friend.close().await;
            };
            // It can have been given up while the others were waited for.
            let host = invite.host;
            let links = links.as_mut().filter(|_| !stop.is_cancelled());
            let Some(links) = links.filter(|links| links.contains_key(&host)) else {
                return friend.close().await;
            };
            // This very task, which nobody is to wait for.
            if let Some(link) = links.get_mut(&host) {
                link.next = None;
            }
            let kept = invite.clone();
            let not = match holds {
                true => {
                    let kept = inner.change(move |servers| servers.add(kept)).await;
                    kept.is_err().then_some(Came::NotKept)
                }
                false => Some(Came::Refused),
            };
            if not.is_some() {
                tracing::info!(holds, "a link does not take the place of another");
                comes.send_replace(not);
                return friend.close().await;
            }
            // Before the new one shows itself.
            if let Some(old) = links.remove(&host) {
                old.end().await;
            }
            links.insert(host, follow_by(&inner, invite, friend));
            comes.send_replace(Some(Came::Holds));
        })
    };
    Next {
        invite,
        stop,
        task,
        came,
    }
}

/// Waits until a manager has taken a link or turned it away.
async fn holds(friend: &Friend) -> bool {
    let mut state = friend.state();
    let known = |now: &Linked| matches!(now, Linked::Direct | Linked::Relayed | Linked::Refused);
    let now = state.wait_for(known).await.map(|now| *now);
    now.is_ok_and(|now| now != Linked::Refused)
}

/// Takes the link of a manager that is not there yet.
async fn add_new(
    inner: &Arc<Inner>,
    links: &mut HashMap<[u8; 32], Link>,
    invite: Invite,
) -> Result<Added> {
    let host = invite.host;
    let added = invite.clone();
    let kept = inner
        .change(move |servers| {
            servers.add(added)?;
            let all = servers.all().iter();
            Ok(all.into_iter().find(|one| one.invite.host == host).cloned())
        })
        .await?;
    let shown = waiting(&kept.ok_or(Error::NotWritten)?);
    inner
        .shown
        .send_modify(|list| match list.iter_mut().find(|one| one.host == host) {
            Some(one) => *one = shown,
            None => list.push(shown),
        });
    links.insert(host, follow(inner, invite));
    Ok(Added::New)
}

/// How a manager looks before anything is heard of it.
fn waiting(kept: &Kept) -> Manager {
    Manager {
        host: kept.invite.host,
        reach: Reach::Connecting,
        servers: kept.servers.iter().map(away).collect(),
        told_for: None,
        unsaved: false,
    }
}

/// A server whose manager says nothing of it now.
fn away(known: &Known) -> Server {
    Server {
        id: known.id.clone(),
        name: known.name.clone(),
        kind: known.kind,
        game: known.game.clone(),
        color: None,
        card: None,
    }
}

fn live(card: &ServerCard) -> Server {
    Server {
        card: Some(card.clone()),
        ..away(&Known::from(card))
    }
}

/// Says who plays here to a manager. The connection says it again by itself each
/// time it is made anew.
fn say(friend: &Friend, me: Option<&Player>) {
    friend.tell_me(me.map(|me| mcsm_link::Player {
        name: me.name.clone(),
        id: me.id.into_bytes(),
    }));
}

/// Connects to a manager, and shows what comes of it until it is told to stop.
/// Within the runtime.
fn follow(inner: &Arc<Inner>, invite: Invite) -> Link {
    let friend = inner.way.dial(invite.clone());
    follow_by(inner, invite, friend)
}

/// The same by a connection that there is.
fn follow_by(inner: &Arc<Inner>, invite: Invite, friend: Friend) -> Link {
    let stop = CancellationToken::new();
    let task = tokio::spawn(watch(inner.clone(), invite.host, friend, stop.clone()));
    Link {
        invite,
        stop,
        task,
        next: None,
    }
}

/// The lists of a manager, each with who was said to play as it came.
struct Lists {
    told: watch::Receiver<Option<Told>>,
    /// Who is said to play now.
    who: Option<Player>,
    told_for: Option<Player>,
}

impl Lists {
    /// What was told last. The only place where a list is taken as read, so that none is
    /// without the one it was told for.
    fn read(&mut self) -> Option<Told> {
        let told = self.told.borrow_and_update();
        if told.has_changed() {
            self.told_for.clone_from(&self.who);
        }
        told.clone()
    }

    /// Waits for a list that is still to be read. `false` once none comes any more.
    async fn comes(&mut self) -> bool {
        let comes = self.told.changed().await.is_ok();
        self.told.mark_changed();
        comes
    }
}

async fn watch(inner: Arc<Inner>, host: [u8; 32], friend: Friend, stop: CancellationToken) {
    let friend = Arc::new(friend);
    inner.friends.lock().insert(host, Arc::downgrade(&friend));
    let mut me = inner.me.subscribe();
    let who = me.borrow_and_update().clone();
    say(&friend, who.as_ref());
    let mut lists = Lists {
        told: friend.servers(),
        told_for: who.clone(),
        who,
    };
    // When it is said again, once, that another plays.
    let mut again = None;
    let mut state = friend.state();
    let kept = inner.change(move |servers| {
        let all = servers.all().iter();
        let one = all.into_iter().find(|one| one.invite.host == host);
        Ok(one.map(|one| one.servers.clone()).unwrap_or_default())
    });
    let mut kept: Vec<Known> = kept.await.unwrap_or_default();
    // Whether what was told last is not on the disk.
    let mut unsaved = false;
    let mut waited = false;
    let connecting = tokio::time::sleep(CONNECTING);
    tokio::pin!(connecting);
    loop {
        let linked = *state.borrow_and_update();
        // Once something came of an attempt, it is not looked for the first time.
        waited |= linked != Linked::Away;
        let heard = lists.read();
        if let Some(heard) = &heard {
            let now: Vec<Known> = heard.servers.iter().map(Known::from).collect();
            if now == kept {
                unsaved = false;
            } else {
                let cards = heard.servers.clone();
                let saved = inner
                    .change(move |servers| servers.keep(host, &cards))
                    .await;
                match saved {
                    Ok(()) => (kept, unsaved) = (now, false),
                    // It is told again the next time.
                    Err(Error::Closed) => {}
                    Err(_) => {
                        unsaved = true;
                        tracing::warn!("what a manager told is not kept");
                    }
                }
            }
        }
        let now = reach(linked, waited, heard.is_some());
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
                told_for: lists.told_for.clone(),
                unsaved,
            },
        );
        tokio::select! {
            () = stop.cancelled() => break,
            changed = state.changed() => if changed.is_err() { break },
            comes = lists.comes() => if !comes { break },
            // The one who tells lives as long as this.
            _ = me.changed() => {
                let now = me.borrow_and_update().clone();
                if now != lists.who {
                    again = Some(Instant::now() + SAME);
                }
                lists.who = now;
                say(&friend, lists.who.as_ref());
            }
            // A manager that finds the same for them as for the one before tells it only
            // when it is asked anew. And a list that came meanwhile can be one that was on
            // its way before.
            () = sleep_until(again.unwrap_or_else(Instant::now)), if again.is_some() => {
                again = None;
                say(&friend, lists.who.as_ref());
            }
            () = &mut connecting, if !waited => waited = true,
        }
    }
    inner.friends.lock().remove(&host);
    leave(friend).await;
}

/// Takes leave of a manager once nobody asks through the connection any more.
async fn leave(mut friend: Arc<Friend>) {
    let until = Instant::now() + LET_GO;
    loop {
        match Arc::try_unwrap(friend) {
            Ok(friend) => return friend.close().await,
            // It ends with the last who holds it.
            Err(_) if Instant::now() >= until => return,
            Err(held) => friend = held,
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// The key of this PC, made once. One that cannot be read is put aside.
fn key(state: &Path) -> Result<Key> {
    let file = state.join(KEY);
    mcsm_core::rights::keep_closed(&file)?;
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
/// or has ended, and `heard` once there was a first list: until then nothing is known of
/// the servers.
fn reach(linked: Linked, waited: bool, heard: bool) -> Reach {
    match linked {
        Linked::Away if !waited => Reach::Connecting,
        Linked::Away => Reach::Away,
        Linked::Refused => Reach::Refused,
        Linked::Outdated { who } => Reach::Outdated(who),
        Linked::Direct | Linked::Relayed if !heard => Reach::Connecting,
        Linked::Direct => Reach::There { relayed: false },
        Linked::Relayed => Reach::There { relayed: true },
    }
}

#[cfg(test)]
#[path = "../tests/common/mod.rs"]
mod common;

#[cfg(test)]
mod tests {
    use super::common::{self, LONG};
    use super::*;
    use crate::servers::tests::invite;
    use mcsm_link::State;
    use tokio::time::{sleep, timeout};

    const SHORT: Duration = Duration::from_millis(300);

    async fn launcher(temp: &tempfile::TempDir) -> (Paths, Arc<Real>) {
        let paths = Paths::under(temp.path());
        paths.make().unwrap();
        // Nobody is at that port: what is asked here is what goes to the disk.
        let real = Real::open(&paths, Net::Here { host: 1 }).await.unwrap();
        (paths, Arc::new(real))
    }

    /// Holds the list as one does who writes it, until it is told to let go.
    fn writing(real: &Real) -> std::sync::mpsc::Sender<()> {
        let inner = real.inner.clone();
        let (held, holding) = std::sync::mpsc::channel();
        let (release, released) = std::sync::mpsc::channel::<()>();
        std::thread::spawn(move || {
            let _servers = inner.servers();
            let _ = held.send(());
            let _ = released.recv();
        });
        holding.recv().unwrap();
        release
    }

    fn closing(real: &Arc<Real>) -> JoinHandle<()> {
        let real = real.clone();
        tokio::spawn(async move { real.close().await })
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn closing_waits_for_what_is_written_and_takes_no_more_work() {
        let temp = tempfile::tempdir().unwrap();
        let (paths, real) = launcher(&temp).await;
        let release = writing(&real);
        let closing = closing(&real);
        sleep(SHORT).await;
        assert!(!closing.is_finished(), "closed while the list was written");
        release.send(()).unwrap();
        timeout(LONG, closing).await.unwrap().unwrap();
        let added = real.add(invite(1, 2)).await;
        assert!(matches!(added, Err(Error::Closed)), "{added:?}");
        let removed = real.remove([1; 32]).await;
        assert!(matches!(removed, Err(Error::Closed)), "{removed:?}");
        assert!(!paths.state.join("servers.json").exists());
    }

    /// An answer can come right before it is read, and nothing else tells of it then.
    #[test]
    fn a_list_is_read_with_the_one_it_was_told_for() {
        let player = |name: &str| {
            Some(Player {
                name: name.into(),
                id: uuid::Uuid::from_u128(1),
            })
        };
        let (tell, told) = watch::channel(None);
        let mut lists = Lists {
            told,
            who: player("oli_friend"),
            told_for: player("oli_friend"),
        };
        tell.send_replace(Some(common::told(Vec::new())));
        assert!(lists.read().is_some());
        lists.who = player("oli_other");
        // Nothing new was told.
        assert!(lists.read().is_some());
        assert_eq!(lists.told_for, player("oli_friend"));
        tell.send_replace(Some(common::told(Vec::new())));
        assert!(lists.read().is_some());
        assert_eq!(lists.told_for, player("oli_other"));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_managers_as_they_were_kept_stay_known_whatever_comes() {
        let temp = tempfile::tempdir().unwrap();
        let (_, real) = launcher(&temp).await;
        assert!(real.kept().is_empty());
        real.add(invite(1, 2)).await.unwrap();
        real.close().await;
        let (_, real) = launcher(&temp).await;
        real.remove(invite(1, 2).host).await.unwrap();
        assert!(real.managers().borrow().is_empty());
        assert_eq!(real.kept().len(), 1);
    }

    /// A link from outside is no yes to have back what is just being taken out.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_manager_that_is_being_taken_out_is_not_known_any_more() {
        let temp = tempfile::tempdir().unwrap();
        let (paths, real) = launcher(&temp).await;
        let none = timeout(LONG, real.add_known(invite(1, 2))).await.unwrap();
        assert_eq!(none.unwrap(), None);
        assert!(real.managers().borrow().is_empty());
        real.add(invite(1, 2)).await.unwrap();
        let known = timeout(LONG, real.add_known(invite(1, 2))).await.unwrap();
        assert_eq!(known.unwrap(), Some(Added::Same));
        let release = writing(&real);
        let removing = {
            let real = real.clone();
            tokio::spawn(async move { real.remove(invite(1, 2).host).await })
        };
        sleep(SHORT).await;
        assert_eq!(real.managers().borrow().len(), 1);
        let taking = {
            let real = real.clone();
            tokio::spawn(async move { real.add_known(invite(1, 3)).await })
        };
        sleep(SHORT).await;
        assert!(!removing.is_finished() && !taking.is_finished());
        release.send(()).unwrap();
        timeout(LONG, removing).await.unwrap().unwrap().unwrap();
        let taken = timeout(LONG, taking).await.unwrap().unwrap();
        assert_eq!(taken.unwrap(), None);
        assert!(real.managers().borrow().is_empty());
        assert!(real.friends().of(&invite(1, 3).host).is_none(), "dialled");
        timeout(LONG, real.close()).await.unwrap();
        assert!(Servers::open(&paths).unwrap().all().is_empty());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn what_was_begun_before_closing_is_written_before_it_is_over() {
        let temp = tempfile::tempdir().unwrap();
        let (paths, real) = launcher(&temp).await;
        let release = writing(&real);
        let adding = {
            let real = real.clone();
            tokio::spawn(async move { real.add(invite(1, 2)).await })
        };
        sleep(SHORT).await;
        let closing = closing(&real);
        sleep(SHORT).await;
        assert!(!adding.is_finished() && !closing.is_finished());
        release.send(()).unwrap();
        timeout(LONG, closing).await.unwrap().unwrap();
        timeout(LONG, adding).await.unwrap().unwrap().unwrap();
        let kept = Servers::open(&paths).unwrap();
        assert_eq!(kept.all().len(), 1);
    }

    #[test]
    fn a_manager_is_connecting_until_its_first_list_has_come() {
        for linked in [Linked::Direct, Linked::Relayed] {
            assert_eq!(reach(linked, true, false), Reach::Connecting);
            assert_ne!(reach(linked, true, true), Reach::Connecting);
        }
    }

    #[test]
    fn a_manager_is_connecting_until_the_first_attempt_is_over() {
        assert_eq!(reach(Linked::Away, false, true), Reach::Connecting);
        assert_eq!(reach(Linked::Away, true, true), Reach::Away);
        for waited in [false, true] {
            assert_eq!(reach(Linked::Refused, waited, true), Reach::Refused);
            let who = Who::Launcher;
            assert_eq!(
                reach(Linked::Outdated { who }, waited, true),
                Reach::Outdated(who)
            );
            assert_eq!(
                reach(Linked::Direct, waited, true),
                Reach::There { relayed: false }
            );
            assert_eq!(
                reach(Linked::Relayed, waited, true),
                Reach::There { relayed: true }
            );
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_manager_is_left_though_its_watcher_does_not_end_in_time() {
        let servers = vec![common::card("lab", "모드 실험실", State::On)];
        let (door, host, key) = common::manager(servers).await;
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths::under(temp.path());
        paths.make().unwrap();
        let net = Net::Here { host: host.port() };
        let real = Arc::new(Real::open(&paths, net).await.unwrap());
        let link = Invite {
            host: key.id(),
            secret: *door.secret.lock().unwrap(),
        };
        real.add(link).await.unwrap();
        let mut list = real.managers();
        let there = list.wait_for(|list| matches!(list[0].reach, Reach::There { .. }));
        timeout(LONG, there).await.unwrap().unwrap();
        common::in_house(&host, 1).await;
        // The one who watches is held where it saves what is told anew.
        let release = writing(&real);
        let new = vec![common::card("lab", "새 이름", State::On)];
        door.told.send_replace(common::told(new));
        sleep(SHORT).await;
        let closing = closing(&real);
        common::in_house(&host, 0).await;
        assert!(!closing.is_finished(), "closed while the list was written");
        release.send(()).unwrap();
        timeout(LONG, closing).await.unwrap().unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_key_with_a_second_name_is_not_taken() {
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths::under(temp.path());
        paths.make().unwrap();
        let key = paths.state.join("key");
        std::fs::write(&key, [9; 32]).unwrap();
        std::fs::hard_link(&key, temp.path().join("elsewhere")).unwrap();
        let opened = Real::open(&paths, Net::Here { host: 1 }).await;
        assert!(matches!(
            opened.map(drop),
            Err(Error::Core(mcsm_core::Error::UnsafeFolder(_)))
        ));
        assert_eq!(std::fs::read(&key).unwrap(), [9; 32]);
    }
}
