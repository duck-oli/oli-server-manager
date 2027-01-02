//! Managers and hands that only remember what was asked of them, and can be made to
//! wait or to fail at any point.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

use async_trait::async_trait;
use mcsm_core::{
    content::{
        There,
        modrinth::{Page, Query},
    },
    install::{Progress, Step as Stage},
    layout::LayoutStore,
};
use mcsm_launcher::{
    Error, Result,
    account::{Out, Player, Session, Token},
    backend::{Added, Backend, Manager, Reach, Server},
    choices::Choices,
    desk::{Desk as _, Mark, Moved, OnDisk, Seen},
    fit::{self, Ask, Lacks, Plan},
    game::Offer,
    hands::{self, Got, Hands, InList, Look, Runs, Set, Site, Tells, Wanted, Way},
    line::{Line, line},
    loaders::LoaderVersion,
    logs::{Ran, Why as Reason},
    own::{At, Change, Done, List, Mine, New, Undo, Why},
    paths::Paths,
    play::Sizes,
    shown::{Base, Id, Shown},
    start::Ended,
    work::Work,
};
use mcsm_link::{Invite, Kind, LoaderKind, NetError, Pack, Place, Secret, ServerCard, State};
use tokio::{
    sync::{mpsc::UnboundedSender, watch},
    time::timeout,
};
use tokio_util::sync::CancellationToken;

pub const MB: u64 = 1 << 20;
const LONG: Duration = Duration::from_secs(3600);

pub fn id(server: &str) -> Id {
    Id {
        host: [1; 32],
        server: server.into(),
    }
}

pub fn invite(host: u8, secret: u8) -> Invite {
    Invite {
        host: [host; 32],
        secret: Secret::new([secret; 32]),
    }
}

pub fn player(name: &str) -> Player {
    Player {
        name: name.into(),
        id: "00000000-0000-0000-0000-000000000001".parse().unwrap(),
    }
}

pub fn token() -> Token {
    serde_json::from_str("\"SECRET-0123\"").unwrap()
}

pub fn server(id: &str, name: &str, state: State) -> Server {
    Server {
        id: id.into(),
        name: name.into(),
        kind: Kind::Fabric,
        game: "26.4.1".into(),
        color: None,
        card: Some(ServerCard {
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
            max: 20,
        }),
    }
}

pub fn manager(host: u8, servers: Vec<Server>) -> Manager {
    Manager {
        host: [host; 32],
        reach: Reach::There { relayed: false },
        servers,
        told_for: Some(player("oli_friend")),
        unsaved: false,
    }
}

pub fn pack() -> Pack {
    Pack {
        list: 1,
        memory_mb: 4096,
        jvm: Vec::new(),
        modpack: None,
        files: Vec::new(),
        left_out: 0,
        left_out_needed: false,
        needed_out: 0,
        unread_out: 0,
    }
}

pub fn plan(ask: Ask, bytes: u64, from_host: Vec<[u8; 64]>) -> Plan {
    Plan {
        fetch: Vec::new(),
        bytes,
        gone: Vec::new(),
        by_hand: Vec::new(),
        ask,
        from_host,
        lacking: Lacks::Nothing,
        more: false,
        settled: false,
    }
}

pub struct Managers {
    pub list: watch::Sender<Vec<Manager>>,
    pub added: Mutex<Added>,
    /// How long a link takes to be added, and a manager to be removed.
    pub slow: Mutex<Duration>,
    /// What is done as the managers are told who plays.
    pub on_me: Mutex<Option<Box<dyn Fn() + Send>>>,
    pub calls: Mutex<Vec<String>>,
    /// Which managers were to be looked for at once, `None` for all of them.
    pub hurried: Mutex<Vec<Option<u8>>>,
    /// The managers as they were kept, where the list is another by now.
    pub kept: Mutex<Vec<Manager>>,
}

#[async_trait]
impl Backend for Managers {
    fn managers(&self) -> watch::Receiver<Vec<Manager>> {
        self.list.subscribe()
    }

    fn kept(&self) -> Vec<Manager> {
        self.kept.lock().unwrap().clone()
    }

    fn list_set_aside(&self) -> bool {
        false
    }

    async fn add(&self, _: Invite) -> Result<Added> {
        let slow = *self.slow.lock().unwrap();
        tokio::time::sleep(slow).await;
        Ok(*self.added.lock().unwrap())
    }

    async fn add_known(&self, invite: Invite) -> Result<Option<Added>> {
        let slow = *self.slow.lock().unwrap();
        tokio::time::sleep(slow).await;
        let is_there = |list: &Vec<Manager>| list.iter().any(|one| one.host == invite.host);
        match is_there(&self.list.borrow()) {
            true => {}
            false => return Ok(None),
        }
        self.add(invite).await.map(Some)
    }

    async fn remove(&self, host: [u8; 32]) -> Result<()> {
        self.note(format!("remove {}", host[0]));
        let slow = *self.slow.lock().unwrap();
        tokio::time::sleep(slow).await;
        self.list
            .send_modify(|list| list.retain(|one| one.host != host));
        Ok(())
    }

    async fn again(&self, host: [u8; 32]) {
        self.note(format!("again {}", host[0]));
    }

    fn hurry(&self, host: Option<[u8; 32]>) {
        let host = host.map(|host| host[0]);
        self.hurried.lock().unwrap().push(host);
    }

    fn tell_me(&self, player: Option<Player>) {
        let name = player.map_or("nobody".to_string(), |player| player.name);
        self.note(format!("me {name}"));
        if let Some(on_me) = &*self.on_me.lock().unwrap() {
            on_me();
        }
    }

    async fn close(&self) {}
}

impl Managers {
    fn note(&self, what: String) {
        self.calls.lock().unwrap().push(what);
    }

    /// What was asked since this was called last.
    pub fn took(&self) -> Vec<String> {
        std::mem::take(&mut *self.calls.lock().unwrap())
    }

    /// The same of what was to be looked for at once.
    pub fn took_hurried(&self) -> Vec<Option<u8>> {
        std::mem::take(&mut *self.hurried.lock().unwrap())
    }

    pub fn change(&self, server: &str, change: impl FnOnce(&mut Server)) {
        self.list.send_modify(|list| {
            let mut all = list.iter_mut().flat_map(|one| &mut one.servers);
            change(all.find(|one| one.id == server).unwrap());
        });
    }
}

type Refusal = Box<dyn Fn() -> Error + Send>;

#[derive(Default)]
pub struct Told {
    pub calls: Vec<String>,
    pub player: Option<Player>,
    /// What comes of the next signings in, and of the next sessions.
    pub signs: VecDeque<Result<Player, Out>>,
    pub sessions: VecDeque<Out>,
    pub packs: VecDeque<NetError>,
    /// Where the lists come from, if not from here.
    pub manager: Option<Arc<mcsm_link::Friend>>,
    /// The number of the lists that come, where it is not that of [`pack`].
    pub list: Option<u64>,
    /// A fit goes on however it is stopped.
    pub deaf: bool,
    /// By the id of the server.
    pub plans: HashMap<String, Plan>,
    pub refusals: HashMap<&'static str, Refusal>,
    pub fitted: Vec<String>,
    pub taken: Option<Option<String>>,
    pub right: Vec<PathBuf>,
    pub offline: bool,
    /// Tells that the net is another.
    pub net: watch::Sender<u64>,
    /// How often another folder came to a path, and the paths where there is none.
    pub others: HashMap<PathBuf, u64>,
    pub gone: HashSet<PathBuf>,
    /// What happens elsewhere right after a folder went to the bin.
    pub after_bin: Option<Box<dyn FnOnce() + Send>>,
    /// No folder can be looked at.
    pub unseen: bool,
    /// What the clock tells, and for how long the PC was awake.
    pub clocks: (Duration, Duration),
    /// How often that was asked.
    pub clocks_asked: usize,
    /// Tells that the PC is awake again.
    pub wakes: watch::Sender<u64>,
    /// What Windows tells of.
    pub tells: Tells,
    /// Another number where the PC has other addresses.
    pub addresses: u64,
    pub kept: Option<Pack>,
    /// The server whose game runs before the launcher does.
    pub earlier: Option<String>,
    /// The lists that were kept, by their numbers.
    pub keeps: Vec<(String, u64)>,
    /// The modpack is none that is read.
    pub unread: bool,
    /// What a fit goes without.
    pub lost: Vec<fit::Lost>,
    /// A fit finds all as it is to be.
    pub same: bool,
    /// Something of the friend's was turned as the folder followed.
    pub moved: bool,
    /// How often the folder followed.
    pub followed: usize,
    /// Where the games were sent to.
    pub went: Vec<SocketAddr>,
    /// The plans that were fitted.
    pub fits: Vec<Plan>,
    /// What the friend has of their own, for every server.
    pub mine: List,
    /// The mod that something holds, so that it cannot be turned off.
    pub held: Option<String>,
    /// Why the next change is not taken back.
    pub unback: Option<Why>,
    /// What they change waits for the end of a game.
    pub waits: bool,
    /// The loaders the games were made ready with.
    pub loaders: Vec<Option<LoaderKind>>,
    /// The folder of what was fetched, while it is there.
    pub folder: std::sync::Weak<()>,
    /// What was done around the games: their settings, and their starts.
    pub around: Vec<String>,
    /// What the store was tidied with, and whether that was to wait then.
    pub tidied: Vec<(fit::Had, bool)>,
    /// How often a game was looked at, and for its window among that.
    pub looks: (u32, u32),
    /// How often the folder of downloads was walked through.
    pub walks: u32,
    /// What gives up each look at what the friend has of their own, as it was asked.
    pub looked: Vec<CancellationToken>,
    /// Why the games that fail do so.
    pub why: Option<Reason>,
    /// The room there is, where Windows says it.
    pub free: Option<u64>,
    /// What happens while the launcher asks where the game of a server is.
    pub meanwhile: Option<Box<dyn FnOnce() + Send>>,
    /// Whether each way was to be the link, and what happens while one is chosen.
    pub by_link: Vec<bool>,
    pub on_way: Option<Box<dyn Fn() + Send>>,
    /// The manager says each time that it tells of another way by now.
    pub another: bool,
}

/// A mod of the friend's.
pub fn my_mod(name: &str) -> Mine {
    Mine {
        at: At::new(Place::Mod, name),
        place: Place::Mod,
        name: name.into(),
        title: name.into(),
        number: None,
        project: None,
        on: true,
        bad: None,
        doubt: None,
    }
}

pub struct Fake {
    pub told: Arc<Mutex<Told>>,
    /// The points that wait until they are let on.
    held: watch::Sender<Vec<&'static str>>,
    pub game: watch::Sender<Look>,
    pub earlier: Mutex<Option<PathBuf>>,
    folders: PathBuf,
    /// The folder of downloads.
    pub downloads: PathBuf,
    /// The door that is open.
    pub door: Arc<()>,
    /// Held by each request for a list that is under way.
    pub asking: Arc<()>,
}

impl Fake {
    pub fn told<T>(&self, tell: impl FnOnce(&mut Told) -> T) -> T {
        tell(&mut self.told.lock().unwrap())
    }

    pub fn hold(&self, point: &'static str) {
        self.held.send_modify(|held| held.push(point));
    }

    pub fn let_on(&self) {
        self.held.send_modify(Vec::clear);
    }

    pub fn calls(&self) -> Vec<String> {
        self.told(|told| told.calls.clone())
    }

    pub fn took(&self) -> Vec<String> {
        self.told(|told| std::mem::take(&mut told.calls))
    }

    async fn pass(&self, point: &'static str, of: &str) -> Result<()> {
        self.told(|told| told.calls.push(format!("{point} {of}").trim().to_string()));
        self.wait(point).await;
        match self.told(|told| told.refusals.get(point).map(|refuse| refuse())) {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }
}

impl Fake {
    /// The number of a folder is how often another came to its path.
    fn there_is(&self, folder: &Path) -> OnDisk {
        self.told(|told| match told.others.get(folder) {
            _ if told.gone.contains(folder) => OnDisk::Nothing,
            _ if told.unseen => OnDisk::Unread,
            number => OnDisk::Folder((1, number.copied().unwrap_or(0), 0)),
        })
    }

    /// Waits where a test holds this point, and is no call.
    async fn wait(&self, point: &'static str) {
        let mut held = self.held.subscribe();
        let _ = held.wait_for(|held| !held.contains(&point)).await;
    }
}

/// The game of a test, which is as the test says.
struct Game(watch::Receiver<Look>, Arc<Mutex<Told>>, PathBuf);

#[async_trait]
impl Runs for Game {
    async fn look(&mut self, window: bool) -> Look {
        let mut told = self.1.lock().unwrap();
        told.looks.0 += 1;
        told.looks.1 += u32::from(window);
        self.0.borrow_and_update().clone()
    }

    async fn changed(&mut self) {
        let _ = self.0.changed().await;
    }

    fn output(&self) -> Option<PathBuf> {
        Some(self.2.clone())
    }
}

#[async_trait]
impl Hands for Fake {
    fn player(&self) -> Option<Player> {
        self.told(|told| told.player.clone())
    }

    async fn sign_in(&self, cancel: &CancellationToken) -> Result<Player, Out> {
        let _ = cancel.run_until_cancelled(self.pass("sign_in", "")).await;
        if cancel.is_cancelled() {
            return Err(Out::NotSignedIn);
        }
        self.told(|told| told.signs.pop_front())
            .unwrap_or_else(|| Ok(player("oli_friend")))
    }

    async fn session(&self) -> Result<Session, Out> {
        let _ = self.pass("session", "").await;
        match self.told(|told| told.sessions.pop_front()) {
            Some(out) => Err(out),
            None => Ok(Session {
                player: player("oli_friend"),
                token: token(),
                unsaved: false,
            }),
        }
    }

    async fn sign_out(&self) -> Result<(), Out> {
        let _ = self.pass("sign_out", "").await;
        Ok(())
    }

    fn folder(&self, site: &Site) -> PathBuf {
        if let Some(meanwhile) = self.told(|told| told.meanwhile.take()) {
            meanwhile();
        }
        let own = self.folders.join(&site.id.server);
        site.own.folder.clone().unwrap_or(own)
    }

    async fn was_fitted(&self, site: &Site) -> bool {
        self.told(|told| told.fitted.contains(&site.id.server))
    }

    async fn pack(&self, id: &Id) -> Result<Pack, NetError> {
        let _asking = self.asking.clone();
        let _ = self.pass("pack", &id.server).await;
        if let Some(manager) = self.told(|told| told.manager.clone()) {
            return manager.pack(&id.server).await;
        }
        match self.told(|told| (told.packs.pop_front(), told.list)) {
            (Some(error), _) => Err(error),
            (None, list) => Ok(Pack {
                list: list.unwrap_or(pack().list),
                ..pack()
            }),
        }
    }

    fn keep_pack(&self, id: &Id, pack: &Pack) {
        self.told(|told| told.keeps.push((id.server.clone(), pack.list)));
    }

    async fn kept_pack(&self, _: &Id) -> Option<Pack> {
        self.told(|told| told.kept.clone())
    }

    async fn plan(&self, site: &Site, _: &Pack, cancel: &CancellationToken) -> Result<Plan> {
        // Held here as at the turn of the folder, where it can still be stopped.
        let cancel = match self.told(|told| told.deaf) {
            true => CancellationToken::new(),
            false => cancel.clone(),
        };
        let passed = self.pass("plan", &site.id.server);
        let passed = cancel.run_until_cancelled(passed).await;
        passed.unwrap_or(Err(mcsm_core::Error::Cancelled.into()))?;
        let plan = self.told(|told| told.plans.get(&site.id.server).cloned());
        Ok(plan.unwrap_or_else(|| self::plan(Ask::Nothing, 0, Vec::new())))
    }

    async fn fit(&self, site: &Site, _: &Pack, plan: Plan, job: &fit::Job) -> Result<fit::Fitted> {
        self.told(|told| told.fits.push(plan.clone()));
        if plan.bytes > 0 {
            (job.on)(plan.bytes / 2, plan.bytes);
            // As when a file is begun anew.
            (job.on)(plan.bytes / 4, plan.bytes);
        }
        let passed = self.pass("fit", &site.id.server);
        let cancel = match self.told(|told| told.deaf) {
            true => CancellationToken::new(),
            false => job.cancel.clone(),
        };
        match cancel.run_until_cancelled(passed).await {
            None => return Err(mcsm_core::Error::Cancelled.into()),
            Some(passed) => passed?,
        }
        // From here on nothing is to be asked.
        self.told(|told| {
            let by_hand = told.plans.remove(&site.id.server);
            drop(by_hand);
            told.fitted.push(site.id.server.clone());
        });
        Ok(fit::Fitted {
            pack_unread: self.told(|told| told.unread),
            changed: !self.told(|told| told.same),
            gone: self.told(|told| told.lost.clone()),
        })
    }

    async fn take(&self, site: &Site, _: &Pack, from: &Path) -> Result<bool> {
        self.pass("take", &site.id.server).await?;
        let right = self.told(|told| told.right.iter().any(|one| one == from));
        if right {
            self.told(|told| {
                let plan = told.plans.get_mut(&site.id.server).unwrap();
                plan.by_hand.remove(0);
            });
        }
        Ok(right)
    }

    async fn is_it(&self, file: &Path, _: [u8; 64]) -> bool {
        let _ = self.pass("is_it", "").await;
        self.told(|told| told.right.iter().any(|one| one == file))
    }

    async fn sizes(
        &self,
        site: &Site,
        _: &ServerCard,
        _: &Pack,
        _: &CancellationToken,
    ) -> Result<Sizes> {
        self.pass("sizes", &site.id.server).await?;
        Ok(Sizes {
            loader: 8 * MB,
            game: 400 * MB,
            java: 20 * MB,
        })
    }

    async fn loader(
        &self,
        server: &ServerCard,
        _: UnboundedSender<Progress>,
        cancel: &CancellationToken,
    ) -> Result<Option<LoaderVersion>> {
        let passed = self.pass("loader", &server.id);
        let passed = cancel.run_until_cancelled(passed).await;
        passed.unwrap_or(Err(mcsm_core::Error::Cancelled.into()))?;
        Ok(None)
    }

    async fn ready(
        &self,
        site: &Site,
        card: &ServerCard,
        _: &Pack,
        _: Option<LoaderVersion>,
        tx: UnboundedSender<Progress>,
        cancel: &CancellationToken,
    ) -> Result<Set> {
        let loader = card.loader.as_ref().map(|loader| loader.kind);
        self.told(|told| told.loaders.push(loader));
        let _ = tx.send(Progress::Step(Stage::Download));
        let bytes = |done| Progress::Bytes {
            done,
            total: Some(400 * MB),
        };
        let _ = tx.send(bytes(200 * MB));
        let passed = self.pass("ready", &site.id.server);
        let passed = cancel.run_until_cancelled(passed).await;
        passed.unwrap_or(Err(mcsm_core::Error::Cancelled.into()))?;
        let _ = tx.send(Progress::Step(Stage::Finish));
        Ok(Set(Box::new(site.id.server.clone())))
    }

    async fn way(&self, id: &Id, _: &ServerCard, by_link: bool) -> Result<Option<Way>, NetError> {
        let passed = self.pass("way", &id.server).await;
        self.told(|told| {
            told.by_link.push(by_link);
            if let Some(on_way) = &told.on_way {
                on_way();
            }
        });
        // Until the launcher has heard of it.
        tokio::time::sleep(Duration::from_millis(10)).await;
        passed.map_err(|_| NetError::Away)?;
        if !by_link && self.told(|told| told.another) {
            return Ok(None);
        }
        Ok(Some(Way {
            address: "127.0.0.1:5123".parse().unwrap(),
            door: Some(Box::new(self.door.clone())),
            taken: self.told(|told| told.taken.clone()),
        }))
    }

    async fn before_start(&self, site: &Site, server: &ServerCard, _: &Pack, _: &fit::Turn) {
        let said = format!("before {} {}", site.id.server, server.id);
        self.told(|told| told.around.push(said));
        self.wait("before").await;
    }

    async fn tidy(&self, had: fit::Had, busy: Box<dyn Fn() -> bool + Send>) {
        let busy = busy();
        self.told(|told| told.tidied.push((had, busy)));
    }

    async fn game_ended(&self) {
        self.told(|told| told.around.push("ended".to_string()));
    }

    async fn go(
        &self,
        set: Set,
        to: SocketAddr,
        session: &Session,
        offer: Offer,
    ) -> Result<Box<dyn Runs>> {
        self.told(|told| told.around.push("go".to_string()));
        self.told(|told| told.went.push(to));
        self.pass("go", &session.player.name).await?;
        // It was written down by now, and is held back.
        if !offer() {
            return Err(Error::NoOffer);
        }
        let of = PathBuf::from(*set.0.downcast::<String>().unwrap());
        let game = self.game.subscribe();
        Ok(Box::new(Game(game, self.told.clone(), of)))
    }

    fn running(&self) -> Option<(PathBuf, Box<dyn Runs>)> {
        let folder = self.earlier.lock().unwrap().clone()?;
        let game = Game(self.game.subscribe(), self.told.clone(), folder.clone());
        Some((folder, Box::new(game)))
    }

    async fn mine(
        &self,
        _: &Site,
        _: Option<Base>,
        _: Option<Arc<Pack>>,
        change: Change,
        cancel: &CancellationToken,
    ) -> Result<Done> {
        if matches!(change, Change::Look) {
            self.told(|told| told.looked.push(cancel.clone()));
        }
        // What is only looked at is no call.
        let call = match &change {
            Change::Look | Change::Follow => None,
            Change::Turn(at, on) => Some(format!("turn {} {on}", at.name())),
            Change::All(_, on) => Some(format!("all {on}")),
            Change::Put(_, files) => {
                let names = files.iter().map(|new| new.name.clone());
                Some(format!("put {}", names.collect::<Vec<_>>().join(" ")))
            }
            Change::TakeOut(at) => Some(format!("out {}", at.name())),
            Change::Back(_) => Some("back".into()),
        };
        if let Some(call) = call {
            self.pass("mine", &call).await?;
        }
        Ok(self.told(|told| {
            told.followed += usize::from(matches!(change, Change::Follow));
            let mut done = Done {
                waits: told.waits,
                moved: told.moved,
                ..Done::default()
            };
            let mine = &mut told.mine;
            match change {
                Change::Look | Change::Follow => {}
                Change::Back(_) => {
                    let refused = told.unback.take();
                    done.refused
                        .extend(refused.map(|why| ("a.jar".into(), why)));
                }
                Change::Turn(at, on) => {
                    let mut files = mine.files.iter_mut();
                    files.find(|one| one.at == at).unwrap().on = on;
                }
                Change::All(place, on) => {
                    mine.all_off = if on { Vec::new() } else { vec![place] };
                }
                Change::Put(_, files) => {
                    done.put = files.iter().map(|new| my_mod(&new.name)).collect();
                    mine.files.extend(done.put.clone());
                    done.undo = Some(Undo::default());
                }
                Change::TakeOut(at) => {
                    mine.files.retain(|one| one.at != at);
                    done.out = vec![at.name().into()];
                    done.undo = Some(Undo::default());
                }
            }
            if !mine.all_off.is_empty() {
                done.still_on.extend(told.held.clone());
            }
            mine.number += 1;
            done.list = mine.clone();
            done
        }))
    }

    async fn fetch(
        &self,
        _: &Base,
        _: Place,
        wanted: &Wanted,
        have: &HashMap<String, There>,
    ) -> Result<Got> {
        self.pass("fetch", &wanted.project).await?;
        let file = |name: &str| New {
            file: name.into(),
            name: format!("{name}.jar"),
            known: None,
            along: false,
        };
        Ok(match wanted.project.as_str() {
            "nothing" => Got::Nothing,
            "clash" => Got::Clash(have.keys().next().cloned().unwrap_or_default()),
            name => {
                let folder = Arc::new(());
                self.told(|told| told.folder = Arc::downgrade(&folder));
                Got::Files(vec![file(name)], Box::new(folder))
            }
        })
    }

    async fn search(&self, _: &Query) -> mcsm_core::Result<Page> {
        Err(mcsm_core::Error::Offline)
    }

    async fn picture(&self, _: &str) -> mcsm_core::Result<Vec<u8>> {
        Err(mcsm_core::Error::Offline)
    }

    fn downloads(&self) -> Option<PathBuf> {
        Some(self.downloads.clone())
    }

    fn walk(&self, folder: &Path) -> Option<mcsm_core::web_files::Listed> {
        self.told(|told| told.walks += 1);
        mcsm_core::web_files::listed(folder).ok()
    }

    async fn log(&self, ran: Ran) -> String {
        let of = ran.output.unwrap().display().to_string();
        let report = ran.report.map(|it| it.display().to_string());
        let (player, knows) = (ran.player, ran.token.is_some());
        format!("{of} {report:?} {knows} {player:?} {:?}", ran.addresses)
    }

    async fn log_to_send(&self, ran: Ran) -> String {
        format!("to send: {}", self.log(ran).await)
    }

    async fn why_it_failed(&self, _: Ran) -> Option<Reason> {
        self.told(|told| told.why)
    }

    async fn free(&self) -> Option<u64> {
        self.told(|told| told.free)
    }

    async fn to_bin(&self, site: &Site, mark: Mark, listed: InList) -> Result<()> {
        // Whose it is is looked at, it waits for its turn, and there is work before it goes.
        for point in ["whose", "turn", "before the bin"] {
            self.wait(point).await;
        }
        let now = self.there_is(&self.folder(site));
        if now != OnDisk::Folder(mark) {
            return Err(Error::OtherFolder);
        }
        match listed() {
            true => self.pass("to_bin", &site.id.server).await?,
            false => return Err(Error::FolderTaken),
        }
        if let Some(after) = self.told(|told| told.after_bin.take()) {
            after();
        }
        Ok(())
    }

    async fn there(&self, folder: &Path) -> OnDisk {
        self.there_is(folder)
    }

    async fn is_there(&self, folder: &Path) -> bool {
        let is_there = !self.told(|told| told.gone.contains(folder));
        if !is_there {
            self.wait("not there").await;
        }
        is_there
    }

    async fn open_exactly(&self, folder: &Path) -> bool {
        self.open_folder(folder);
        !self.told(|told| told.gone.contains(folder))
    }

    async fn can_hold(&self, folder: &Path) -> Moved {
        self.wait("can_hold").await;
        match folder.file_name().and_then(|name| name.to_str()) {
            Some("full") => Moved::No,
            Some("closed") => Moved::Closed,
            _ => Moved::Done,
        }
    }

    async fn holds_something(&self, folder: &Path) -> bool {
        folder.ends_with("lab")
    }

    async fn offline(&self) -> bool {
        self.told(|told| told.offline)
    }

    fn net_changes(&self) -> watch::Receiver<u64> {
        self.told(|told| told.net.subscribe())
    }

    fn wakes(&self) -> watch::Receiver<u64> {
        self.told(|told| told.wakes.subscribe())
    }

    async fn tells(&self) -> Tells {
        self.told(|told| told.tells)
    }

    fn addresses(&self) -> u64 {
        self.told(|told| told.addresses)
    }

    fn clocks(&self) -> (Duration, Duration) {
        self.told(|told| {
            told.clocks_asked += 1;
            told.clocks
        })
    }

    fn browse(&self, address: &str) {
        self.told(|told| told.calls.push(format!("browse {address}")));
    }

    fn open_windows(&self, page: hands::Page) {
        self.told(|told| told.calls.push(format!("windows {page:?}")));
    }

    fn open_folder(&self, folder: &Path) {
        let name = folder.file_name().unwrap().to_string_lossy().into_owned();
        self.told(|told| told.calls.push(format!("open {name}")));
    }
}

/// Hands that put the games under these paths.
pub fn hands(paths: &Paths, mut told: Told) -> Arc<Fake> {
    let earlier = told.earlier.take().map(|name| paths.games.join(name));
    let downloads = paths.games.with_file_name("downloads");
    std::fs::create_dir_all(&downloads).unwrap();
    Arc::new(Fake {
        told: Arc::new(Mutex::new(told)),
        held: watch::Sender::default(),
        game: watch::Sender::new(Look {
            window: false,
            shut_out: None,
            ended: None,
        }),
        earlier: Mutex::new(earlier),
        folders: paths.games.clone(),
        downloads,
        door: Arc::default(),
        asking: Arc::default(),
    })
}

/// A launcher over all that.
pub struct World {
    pub work: Arc<Work>,
    pub fake: Arc<Fake>,
    pub managers: Arc<Managers>,
    pub paths: Paths,
    _temp: tempfile::TempDir,
}

pub fn two() -> Vec<Manager> {
    vec![manager(
        1,
        vec![
            server("lab", "모드 실험실", State::On),
            server("oak", "참나무 마을", State::On),
        ],
    )]
}

/// With two servers that are on and were played on before, and someone signed in.
pub async fn world() -> World {
    world_with(two(), |told| {
        told.fitted = vec!["lab".into(), "oak".into()];
    })
    .await
}

pub async fn world_with(list: Vec<Manager>, tell: impl FnOnce(&mut Told)) -> World {
    world_after(list, tell, |_| {}).await
}

pub async fn world_after(
    list: Vec<Manager>,
    tell: impl FnOnce(&mut Told),
    choose: impl FnOnce(&mut Choices),
) -> World {
    let temp = tempfile::tempdir().unwrap();
    let paths = Paths::under(temp.path());
    paths.make().unwrap();
    let mut told = Told {
        player: Some(player("oli_friend")),
        ..Told::default()
    };
    tell(&mut told);
    let fake = hands(&paths, told);
    let managers = Arc::new(Managers {
        list: watch::Sender::new(list),
        added: Mutex::new(Added::New),
        slow: Mutex::default(),
        on_me: Mutex::default(),
        calls: Mutex::default(),
        hurried: Mutex::default(),
        kept: Mutex::default(),
    });
    let mut choices = Choices::open(&paths).unwrap();
    let order = LayoutStore::open(&paths.core());
    choose(&mut choices);
    let work = Work::open(
        managers.clone(),
        fake.clone(),
        None,
        choices,
        order,
        16 * 1024,
    );
    let world = World {
        work: Arc::new(work),
        fake,
        managers,
        paths,
        _temp: temp,
    };
    world.rest().await;
    world
}

impl World {
    pub fn now(&self) -> Shown {
        self.work.shown().borrow().clone()
    }

    pub fn line(&self, server: &str) -> Line {
        line(&self.now(), &id(server))
    }

    pub fn text(&self, server: &str) -> String {
        self.line(server).text
    }

    /// Presses the big button as it is.
    pub fn press(&self, server: &str) {
        self.press_as(server, &self.now());
    }

    /// The same by who saw what was shown then.
    pub fn press_as(&self, server: &str, seen: &Shown) {
        let id = id(server);
        let agreed = seen.consent(&id);
        self.work.press(&id, line(seen, &id).big, agreed.as_ref());
    }

    /// Waits until what is shown is as asked.
    pub async fn until(&self, asked: impl Fn(&Shown) -> bool) -> Shown {
        let mut shown = self.work.shown();
        let found = timeout(LONG, shown.wait_for(asked)).await;
        found.expect("it does not come").unwrap().clone()
    }

    /// Waits until this was asked of the hands.
    pub async fn called(&self, what: &str) {
        let asked = async {
            while !self.fake.calls().iter().any(|call| call == what) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        let asked = timeout(Duration::from_secs(60), asked).await;
        asked.unwrap_or_else(|_| panic!("{what} is not asked for: {:?}", self.fake.calls()));
    }

    /// Lets all that can go on do so, for less than a second.
    pub async fn rest(&self) {
        for _ in 0..40 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    pub fn game(&self, change: impl FnOnce(&mut Look)) {
        self.fake.game.send_modify(change);
    }

    /// Plays on a server until its game is there.
    pub async fn plays(&self, server: &str) {
        self.press(server);
        self.called("go oli_friend").await;
        self.game(|look| look.window = true);
        self.until(|shown| shown.plays(&id(server))).await;
    }

    pub async fn ends(&self, ended: Ended) {
        self.game(|look| look.ended = Some(ended));
        self.until(|shown| shown.playing.is_none()).await;
        self.game(|look| (look.window, look.ended) = (false, None));
        self.rest().await;
    }

    /// The folder of the game as it is shown, for the question about it.
    pub async fn folder(&self, server: &str) -> Option<Seen> {
        Some(self.work.see_folder(&id(server)).await)
    }

    pub fn notices(&self) -> Vec<String> {
        let notices = self.now().notices.into_iter();
        notices.map(|notice| notice.text).collect()
    }
}
