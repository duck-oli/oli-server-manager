//! The one place that knows how far each server is, and that does what the screens ask:
//! from [플레이] to the running game, one thing at a time.
//!
//! What it does for a server is one task with a number and a way to stop it. All that
//! comes of it is written under the server it was begun for, whichever the friend looks
//! at by then, and nothing once it was stopped. From the moment the game is started
//! nothing stops it any more: the launcher ends no game.

use std::{
    any::Any,
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};

use async_trait::async_trait;
use mcsm_core::install::{Progress, Step as Stage};
use mcsm_link::{Invite, NetError, Pack, Place, ServerCard, State as Runs};
use tokio::{
    runtime::Handle,
    sync::{
        mpsc::{UnboundedReceiver, unbounded_channel},
        watch,
    },
    task::JoinHandle,
    time::{Instant, sleep, timeout},
};
use tokio_util::sync::CancellationToken;

use crate::{
    Error, Result,
    account::{Out, Player, Token},
    backend::{Added, Backend, Manager, Reach},
    choices::Choices,
    desk::{Desk, Moved},
    fit::{self, Ask, Plan},
    hands::{self, Hands, Look, Site, lock, same},
    line::{Act, Big, NOT_KEPT, first_by_hand, line, to},
    play::Sizes,
    shown::{
        Bytes, Doing, Failed, Files, Goto, Hand, Id, Known, Login, Notice, Of, Own, Playing, Shown,
        Stage as HandStage, Step, Update,
    },
    start::Ended,
};

/// How often a manager is asked for a list that it cannot give just now, and how long
/// is waited in between.
const TRIES: u32 = 10;
const AGAIN: Duration = Duration::from_secs(2);
/// How often the size of a game is asked for again.
const SIZE_AGAIN: Duration = Duration::from_secs(10);
/// How often a game is looked at.
const LOOK: Duration = Duration::from_millis(500);
/// A game that shows no window that is seen counts as there after this.
const NO_WINDOW: Duration = Duration::from_secs(180);
/// How often is looked whether this PC is on a net, while a manager is away.
const NET: Duration = Duration::from_secs(5);
/// How often is looked for a file that is downloaded by hand, how long until it is told
/// that nothing came, and how long it is looked for at all.
const CAME: Duration = Duration::from_secs(1);
const NOTHING_CAME: u32 = 60;
const LOOKED_FOR: u32 = 30 * 60;
/// How long a manager all of whose servers were taken out is kept, as that can be taken
/// back.
const TAKEN_BACK: Duration = Duration::from_secs(10);
/// Progress is shown no more often than this.
const TOLD: Duration = Duration::from_millis(100);
/// How long a download has to run before is told how long it takes.
const RATE: Duration = Duration::from_secs(3);
/// How long what is stopped at the end is waited for.
const END: Duration = Duration::from_secs(2);
const NOTICES: usize = 8;

const PROFILE: &str = "https://www.minecraft.net/msaprofile";
const XBOX: &str = "https://www.xbox.com/";

/// What gets a newer launcher.
pub trait Updates: Send + Sync + 'static {
    fn state(&self) -> watch::Receiver<Update>;
    fn look(&self);
    fn fetch(&self);
}

pub struct Work(Arc<Inner>);

struct Inner {
    handle: Handle,
    backend: Arc<dyn Backend>,
    hands: Arc<dyn Hands>,
    updates: Option<Arc<dyn Updates>>,
    shown: watch::Sender<Shown>,
    choices: Mutex<Choices>,
    /// Held while they are written, so that the newest go last.
    saving: Mutex<()>,
    state: Mutex<State>,
    /// Ends all that goes on by itself.
    stop: CancellationToken,
}

#[derive(Default)]
struct State {
    /// The last number that was given to anything.
    number: u64,
    job: Option<Job>,
    /// The task of the last work, which the next one waits for.
    task: Option<JoinHandle<()>>,
    /// The signing in under way.
    signing: Option<(u64, CancellationToken)>,
    /// What goes on once the friend has signed in.
    then: Option<Then>,
    /// The number of the newest look at the files of each server.
    looks: HashMap<Id, u64>,
    /// The server whose page is open.
    open: Option<Id>,
    /// What the lists were when they were looked at.
    lists: HashMap<Id, Option<u64>>,
    /// The number of the newest wait for a file by hand.
    waits: HashMap<Id, u64>,
    /// The managers of new links, whose servers are told of once they are known.
    awaited: HashSet<[u8; 32]>,
    /// The managers that are being forgotten.
    leaving: HashSet<[u8; 32]>,
    last_game: Option<LastGame>,
}

struct Job {
    number: u64,
    id: Id,
    cancel: CancellationToken,
    /// The game is being started, or there.
    starts: bool,
}

/// The game that ended last.
struct LastGame {
    id: Id,
    report: Option<PathBuf>,
    /// To take it out of what the game wrote.
    token: Option<Token>,
}

/// What is to be done for a server.
#[derive(Clone)]
struct Then {
    id: Id,
    plays: bool,
    /// What the friend has agreed to, by [받고 플레이].
    agreed: Option<Plan>,
}

/// Why work came to its end without a game.
enum Stop {
    Cancelled,
    /// The friend has to say or do something first, which the line tells.
    Ask,
    Out(Out),
    Failed(Failed),
}

enum Done {
    Fetched,
    Started,
}

impl Work {
    /// Within a tokio runtime, which all of it then runs on.
    pub fn open(
        backend: Arc<dyn Backend>,
        hands: Arc<dyn Hands>,
        updates: Option<Arc<dyn Updates>>,
        choices: Choices,
        memory_mb: u32,
    ) -> Work {
        let player = hands.player();
        backend.tell_me(player.clone());
        let shown = Shown {
            set_aside: backend.list_set_aside(),
            login: match player {
                Some(_) => Login::In,
                None => Login::Out(None),
            },
            player,
            last: choices.last().cloned(),
            told_tray: choices.told_tray(),
            memory_mb,
            ..Shown::default()
        };
        let inner = Arc::new(Inner {
            handle: Handle::current(),
            backend,
            hands,
            updates,
            shown: watch::Sender::new(shown),
            choices: Mutex::new(choices),
            saving: Mutex::default(),
            state: Mutex::default(),
            stop: CancellationToken::new(),
        });
        let mut list = inner.backend.managers();
        let now = list.borrow_and_update().clone();
        inner.merge(&now);
        inner.forget_the_taken_out(&now);
        inner.find_running();
        inner.goes_on(|inner| async move {
            while list.changed().await.is_ok() {
                let now = list.borrow_and_update().clone();
                inner.merge(&now);
            }
        });
        inner.goes_on(|inner| async move {
            loop {
                inner.look_at_the_net().await;
                sleep(NET).await;
            }
        });
        if let Some(updates) = inner.updates.clone() {
            inner.goes_on(|inner| async move { inner.watch_updates(&*updates).await });
        }
        Work(inner)
    }

    /// Stops what can be stopped, and keeps what was chosen. A game goes on.
    pub async fn close(&self) {
        self.0.stop.cancel();
        let task = {
            let mut state = lock(&self.0.state);
            if let Some(job) = state.job.take() {
                job.cancel.cancel();
            }
            if let Some((_, cancel)) = state.signing.take() {
                cancel.cancel();
            }
            state.task.take()
        };
        if let Some(task) = task {
            let _ = timeout(END, task).await;
        }
        let inner = self.0.clone();
        let _ = tokio::task::spawn_blocking(move || inner.save_now()).await;
    }
}

impl Inner {
    fn change(&self, change: impl FnOnce(&mut Shown)) {
        self.shown.send_if_modified(|shown| {
            let before = shown.clone();
            change(shown);
            *shown != before
        });
    }

    fn now(&self) -> Shown {
        self.shown.borrow().clone()
    }

    fn tell(&self, text: impl Into<String>) {
        let text = text.into();
        self.change(|shown| notice(shown, text, false, None));
    }

    /// A task that ends with the launcher.
    fn goes_on<F: Future<Output = ()> + Send + 'static>(
        self: &Arc<Self>,
        work: impl FnOnce(Arc<Inner>) -> F,
    ) {
        let work = work(self.clone());
        let stop = self.stop.clone();
        self.handle.spawn(async move {
            stop.run_until_cancelled(work).await;
        });
    }

    fn site(&self, id: &Id) -> Site {
        Site {
            id: id.clone(),
            own: lock(&self.choices).of(id),
        }
    }

    // What the friend chose.

    fn save(self: &Arc<Self>) {
        let inner = self.clone();
        self.handle.spawn_blocking(move || inner.save_now());
    }

    fn save_now(&self) {
        let _one = lock(&self.saving);
        let choices = lock(&self.choices).clone();
        if choices.save().is_err() {
            tracing::warn!("what the friend chose is not kept");
            self.tell(NOT_KEPT);
        }
    }

    /// Changes what is set for a server.
    fn set(self: &Arc<Self>, id: &Id, set: impl FnOnce(&mut Own)) {
        let own = {
            let mut choices = lock(&self.choices);
            let mut own = choices.of(id);
            set(&mut own);
            choices.set(id, own.clone());
            own
        };
        let folder = self.hands.folder(&Site {
            id: id.clone(),
            own: own.clone(),
        });
        self.change(|shown| {
            if let Some(of) = shown.of.get_mut(id) {
                of.own = own;
                of.folder = folder;
            }
        });
        self.save();
    }

    // The managers.

    /// Takes in how it stands with the managers now.
    fn merge(self: &Arc<Self>, managers: &[Manager]) {
        let owns: HashMap<Id, Own> = {
            let choices = lock(&self.choices);
            let all = managers.iter().flat_map(ids);
            all.map(|id| (id.clone(), choices.of(&id))).collect()
        };
        let mut new = Vec::new();
        self.change(|shown| {
            shown.managers = managers.to_vec();
            for manager in &mut shown.managers {
                let host = manager.host;
                manager.servers.retain(|server| {
                    let id = Id {
                        host,
                        server: server.id.clone(),
                    };
                    !owns.get(&id).is_some_and(|own| own.hidden)
                });
            }
            for (id, own) in owns {
                if !shown.of.contains_key(&id) {
                    let folder = self.hands.folder(&Site {
                        id: id.clone(),
                        own: own.clone(),
                    });
                    let of = Of {
                        own,
                        folder,
                        ..Of::default()
                    };
                    shown.of.insert(id.clone(), of);
                    new.push(id);
                }
            }
        });
        for id in new {
            self.goes_on(|inner| async move { inner.remember(&id).await });
        }
        self.welcome();
        self.follow_the_list();
        if managers.iter().any(|one| one.reach == Reach::Away) {
            self.goes_on(|inner| async move { inner.look_at_the_net().await });
        }
    }

    /// What is known of a server from the last time.
    async fn remember(&self, id: &Id) {
        let site = self.site(id);
        let fitted = self.hands.was_fitted(&site).await;
        let pack = self.hands.kept_pack(id).await;
        self.change(|shown| {
            if let Some(of) = shown.of.get_mut(id) {
                of.fitted |= fitted;
                if of.pack.is_none() {
                    of.pack = pack.map(Arc::new);
                }
            }
        });
    }

    /// Tells of the servers of a new link once their manager has.
    fn welcome(&self) {
        let shown = self.now();
        let there: Vec<&Manager> = {
            let mut state = lock(&self.state);
            let managers = shown.managers.iter();
            let there = managers.filter(|one| matches!(one.reach, Reach::There { .. }));
            there
                .filter(|one| state.awaited.remove(&one.host))
                .collect()
        };
        for manager in there {
            let ids: Vec<Id> = ids(manager).collect();
            self.tell_of_new(&ids);
        }
    }

    fn tell_of_new(&self, ids: &[Id]) {
        let open = match ids {
            [] => return,
            [one] => Goto::Server(one.clone()),
            _ => Goto::Home,
        };
        let text = format!("서버 {}개를 추가했습니다", ids.len());
        self.change(|shown| notice(shown, text, false, Some(open)));
    }

    /// Looks at the files of the server on the screen again when its list is another,
    /// or its manager is there again.
    fn follow_the_list(self: &Arc<Self>) {
        let open = {
            let mut state = lock(&self.state);
            let Some(open) = state.open.clone() else {
                return;
            };
            let shown = self.shown.borrow();
            let card = shown
                .find(&open)
                .and_then(|(_, server)| server.card.as_ref());
            let list = card.map(|card| card.list);
            if state.lists.insert(open.clone(), list) == Some(list) || list.is_none() {
                return;
            }
            open
        };
        self.look_at(&open);
    }

    async fn look_at_the_net(&self) {
        let away = |shown: &Shown| shown.managers.iter().any(|one| one.reach == Reach::Away);
        let offline = away(&self.now()) && self.hands.offline().await;
        self.change(|shown| shown.offline = offline);
    }

    async fn watch_updates(&self, updates: &dyn Updates) {
        let mut state = updates.state();
        loop {
            let now = state.borrow_and_update().clone();
            self.change(|shown| {
                let is_new = matches!(now, Update::Done(_)) && shown.update != now;
                shown.update = now;
                if is_new {
                    notice(shown, "업데이트했습니다".into(), false, None);
                }
            });
            if state.changed().await.is_err() {
                return;
            }
        }
    }

    // The files.

    /// Looks at what is to do for a server, for the line.
    fn look_at(self: &Arc<Self>, id: &Id) {
        let number = {
            let mut state = lock(&self.state);
            state.number += 1;
            let number = state.number;
            state.looks.insert(id.clone(), number);
            number
        };
        let id = id.clone();
        self.goes_on(|inner| async move { inner.look_through(&id, number).await });
    }

    /// Writes what a look has found, unless there was another since, or the server is
    /// worked for.
    fn found(&self, id: &Id, number: u64, found: impl FnOnce(&mut Of)) -> bool {
        let state = lock(&self.state);
        let works = state.job.as_ref().is_some_and(|job| job.id == *id);
        if works || state.looks.get(id) != Some(&number) {
            return false;
        }
        self.change(|shown| {
            if let Some(of) = shown.of.get_mut(id) {
                found(of);
            }
        });
        true
    }

    async fn look_through(&self, id: &Id, number: u64) {
        let Some(card) = self.card(id) else {
            return;
        };
        let known = self
            .shown
            .borrow()
            .of
            .get(id)
            .and_then(|of| of.pack.clone());
        let pack = match known.filter(|pack| pack.list == card.list) {
            Some(pack) => pack,
            None => match self.pack_of(id).await {
                Ok(pack) => pack,
                Err(NetError::Away | NetError::NoNet) => return,
                Err(_) => {
                    self.found(id, number, |of| of.files = Files::Failed);
                    return;
                }
            },
        };
        let site = self.site(id);
        let plan = self.hands.plan(&site, &pack).await;
        let Ok(plan) = plan else {
            self.found(id, number, |of| {
                of.pack = Some(pack);
                of.files = Files::Failed;
            });
            return;
        };
        let asks_size = plan.ask == Ask::First;
        let mut size = None;
        let found = self.found(id, number, |of| {
            if let (Files::Known(before), Some(had)) = (&of.files, &of.pack)
                && had.list == pack.list
            {
                size = before.game_bytes;
            }
            of.pack = Some(pack.clone());
            of.files = Files::Known(Known {
                plan,
                game_bytes: size,
            });
        });
        if !found || !asks_size || size.is_some() {
            return;
        }
        let cancel = self.stop.child_token();
        // Whoever goes on to another look ends this one.
        loop {
            let sizes = self.hands.sizes(&site, &card, &pack, &cancel).await;
            let is_there = sizes.is_ok();
            let found = self.found(id, number, |of| {
                if let (Files::Known(known), Ok(sizes)) = (&mut of.files, sizes) {
                    known.game_bytes = Some(sizes.all());
                }
            });
            if is_there || !found {
                return;
            }
            sleep(SIZE_AGAIN).await;
        }
    }

    fn card(&self, id: &Id) -> Option<ServerCard> {
        let shown = self.shown.borrow();
        shown.find(id)?.1.card.clone()
    }

    /// The list of a server. A manager may not have it for a moment.
    async fn pack_of(&self, id: &Id) -> Result<Arc<Pack>, NetError> {
        let mut tries = 1;
        loop {
            match self.hands.pack(id).await {
                Err(NetError::NotThere) if tries < TRIES => {
                    tries += 1;
                    sleep(AGAIN).await;
                }
                pack => return pack.map(Arc::new),
            }
        }
    }

    // The work.

    /// Begins to work for a server, unless something is done already.
    fn begin(self: &Arc<Self>, then: Then) {
        let mut state = lock(&self.state);
        if state.job.is_some() {
            return;
        }
        state.number += 1;
        let number = state.number;
        let cancel = self.stop.child_token();
        state.job = Some(Job {
            number,
            id: then.id.clone(),
            cancel: cancel.clone(),
            starts: false,
        });
        state.then = None;
        self.change(|shown| {
            shown.doing = Some(Doing {
                id: then.id.clone(),
                step: Step::Checking,
                plays: then.plays,
            });
            if let Some(of) = shown.of.get_mut(&then.id) {
                of.failed = None;
            }
        });
        let before = state.task.take();
        let inner = self.clone();
        state.task = Some(self.handle.spawn(async move {
            // What was stopped may still be on its way to its end.
            if let Some(before) = before {
                let _ = before.await;
            }
            let ended = inner.work(&then, number, &cancel).await;
            inner.end(then, number, ended);
        }));
    }

    /// Writes how far the work of this number is. `false` if it was stopped.
    fn step(&self, number: u64, step: Step) -> bool {
        let state = lock(&self.state);
        if state.job.as_ref().is_none_or(|job| job.number != number) {
            return false;
        }
        self.change(|shown| {
            if let Some(doing) = &mut shown.doing {
                doing.step = step;
            }
        });
        true
    }

    async fn work(
        self: &Arc<Self>,
        then: &Then,
        number: u64,
        cancel: &CancellationToken,
    ) -> Result<Done, Stop> {
        let Then { id, plays, agreed } = then;
        let site = self.site(id);
        if *plays {
            // Now, and not only after minutes of fetching.
            let session = or_stop(cancel, self.hands.session()).await?;
            session.map_err(Stop::Out)?;
        }
        let pack = or_stop(cancel, self.pack_of(id)).await?;
        let pack = pack.map_err(|error| Stop::Failed(not_had(&error)))?;
        let plan = or_stop(cancel, self.hands.plan(&site, &pack)).await?;
        let plan = plan.map_err(|error| why(&error, Bytes::default()))?;
        let new = |sha512| {
            let agreed = agreed.as_ref();
            agreed.is_none_or(|agreed| !agreed.from_host.contains(sha512))
        };
        let asks = plan.ask == Ask::First && agreed.is_none() || plan.from_host.iter().any(new);
        let by_hand = first_by_hand(&plan).is_some();
        self.change(|shown| {
            if let Some(of) = shown.of.get_mut(id) {
                let game_bytes = match &of.files {
                    Files::Known(known) => known.game_bytes,
                    _ => None,
                };
                of.pack = Some(pack.clone());
                of.files = Files::Known(Known {
                    plan: plan.clone(),
                    game_bytes,
                });
            }
        });
        if asks || by_hand {
            return Err(Stop::Ask);
        }

        let card = self.card(id).ok_or(Stop::Failed(Failed::Away))?;
        // The files of the game are not to be had while one runs.
        let with_game = self.shown.borrow().playing.is_none();
        let sizes = match with_game {
            true => {
                let sizes = self.hands.sizes(&site, &card, &pack, cancel);
                let sizes = or_stop(cancel, sizes).await?;
                sizes.map_err(|error| why(&error, Bytes::default()))?
            }
            false => Sizes::default(),
        };
        let meter = Arc::new(Meter::new(plan.bytes, sizes));
        let fetches = meter.bytes().total > 0;
        self.step(number, meter.step(*plays));
        self.fit(&site, &pack, plan, number, cancel, &meter).await?;
        self.change(|shown| {
            if let Some(of) = shown.of.get_mut(id) {
                of.fitted = true;
                of.hand = None;
                if let Files::Known(known) = &mut of.files {
                    known.plan.ask = Ask::Nothing;
                    known.plan.fetch.clear();
                    known.plan.from_host.clear();
                    known.plan.bytes = 0;
                }
            }
        });
        if !with_game {
            self.fetched(id, fetches);
            return Ok(Done::Fetched);
        }

        // It took its time: the server may be off by now, or elsewhere.
        let card = self.card(id).ok_or(Stop::Failed(Failed::Away))?;
        let plays = *plays && card.state == Runs::On;
        let mut way = None;
        if plays {
            let found = or_stop(cancel, self.hands.way(id, &card)).await?;
            way = Some(found.map_err(|error| Stop::Failed(not_had(&error)))?);
        }
        let wrong = |error: Error| why(&error, meter.bytes());
        let (tx, rx) = unbounded_channel();
        let loader = self.hands.loader(&card, tx, cancel);
        let loader = self.hearing(number, &meter, LOADER, rx, loader).await;
        let loader = loader.map_err(wrong)?;
        meter.over(LOADER);
        let (tx, rx) = unbounded_channel();
        let address = way.as_ref().map(|way| way.address);
        let set = self
            .hands
            .ready(&site, &card, &pack, loader, address, tx, cancel);
        let set = self.hearing(number, &meter, GAME, rx, set).await;
        let set = set.map_err(wrong)?;
        self.fetched(id, fetches);
        let Some(way) = way else {
            return Ok(Done::Fetched);
        };

        self.step(number, Step::Preparing);
        // From here until the game runs nobody changes what it reads.
        let folder = self.hands.folder(&site);
        let turn = or_stop(cancel, fit::turn(&folder)).await?;
        let session = or_stop(cancel, self.hands.session()).await?;
        let session = session.map_err(Stop::Out)?;
        if !self.starts(number) {
            return Err(Stop::Cancelled);
        }
        let game = self.hands.go(set, &session).await;
        let game = game.map_err(|error| why(&error, Bytes::default()))?;
        drop(turn);
        lock(&self.choices).played(id);
        self.save();
        self.change(|shown| shown.last = Some(id.clone()));
        let playing = Playing {
            id: Some(id.clone()),
            by_door: way.door.is_some(),
            shut_out: false,
            taken: way.taken,
        };
        self.follow(game, playing, way.door, Some(number), Some(session.token));
        Ok(Done::Started)
    }

    async fn fit(
        &self,
        site: &Site,
        pack: &Pack,
        plan: Plan,
        number: u64,
        cancel: &CancellationToken,
        meter: &Arc<Meter>,
    ) -> Result<(), Stop> {
        let told = meter.clone();
        let on = move |done, total| {
            told.grow(FILES, total);
            told.put(FILES, done);
        };
        let job = fit::Job {
            on: Arc::new(on),
            cancel: cancel.clone(),
        };
        // It ends by itself when it is stopped, and is waited for until then.
        let (_tx, unsaid) = unbounded_channel();
        let fitted = self.hands.fit(site, pack, plan, &job);
        let fitted = self.hearing(number, meter, FILES, unsaid, fitted).await;
        fitted.map_err(|error| why(&error, meter.bytes()))?;
        meter.over(FILES);
        Ok(())
    }

    /// Shows what `work` says of itself meanwhile.
    async fn hearing<T>(
        &self,
        number: u64,
        meter: &Meter,
        part: usize,
        mut said: UnboundedReceiver<Progress>,
        work: impl Future<Output = T>,
    ) -> T {
        tokio::pin!(work);
        let mut now = part;
        let mut hear = |said| match said {
            Progress::Step(Stage::Java) if part == GAME => {
                meter.over(GAME);
                now = JAVA;
            }
            Progress::Step(Stage::Setup | Stage::Finish) => {
                meter.is_new();
                self.step(number, Step::Preparing);
            }
            Progress::Bytes { done, .. } => meter.put(now, done),
            _ => {}
        };
        loop {
            tokio::select! {
                biased;
                Some(said) = said.recv() => hear(said),
                done = &mut work => {
                    // What it said last.
                    while let Ok(said) = said.try_recv() {
                        hear(said);
                    }
                    return done;
                }
                () = sleep(TOLD) => if meter.is_new() {
                    self.step(number, Step::Fetching(meter.bytes()));
                },
            }
        }
    }

    /// From here on the work is not stopped any more. `false` if it was.
    fn starts(&self, number: u64) -> bool {
        let mut state = lock(&self.state);
        let Some(job) = state.job.as_mut().filter(|job| job.number == number) else {
            return false;
        };
        if job.cancel.is_cancelled() {
            return false;
        }
        job.starts = true;
        self.change(|shown| {
            if let Some(doing) = &mut shown.doing {
                doing.step = Step::Starting;
            }
        });
        true
    }

    /// Notes for the downloads that all of a server is there.
    fn fetched(&self, id: &Id, fetches: bool) {
        if fetches {
            self.change(|shown| {
                shown.fetched.retain(|one| one != id);
                shown.fetched.push(id.clone());
            });
        }
    }

    /// The work is over, or has become a game.
    fn end(self: &Arc<Self>, then: Then, number: u64, ended: Result<Done, Stop>) {
        let id = then.id.clone();
        {
            let mut state = lock(&self.state);
            if state.job.as_ref().is_none_or(|job| job.number != number) {
                return;
            }
            if let Ok(Done::Started) = ended {
                // Until its window is there.
                return;
            }
            state.job = None;
            if let Err(Stop::Out(_)) = ended {
                state.then = Some(then);
            }
            self.change(|shown| {
                shown.doing = None;
                match ended {
                    Err(Stop::Out(out)) => {
                        shown.login = Login::Out(Some(out));
                        shown.helped = false;
                    }
                    Err(Stop::Failed(failed)) => {
                        if let Some(of) = shown.of.get_mut(&id) {
                            of.failed = Some(failed);
                        }
                    }
                    _ => {}
                }
            });
        }
        self.look_at(&id);
    }

    fn stop_work(self: &Arc<Self>) {
        let id = {
            let mut state = lock(&self.state);
            // A game that is there is not ended by the launcher.
            let Some(job) = state.job.take_if(|job| !job.starts) else {
                return;
            };
            job.cancel.cancel();
            self.change(|shown| {
                let doing = shown.doing.take();
                let starts = doing.is_some_and(|doing| {
                    doing.plays && matches!(doing.step, Step::Checking | Step::Preparing)
                });
                if starts {
                    notice(shown, "게임 켜기를 취소했습니다".into(), false, None);
                }
            });
            job.id
        };
        self.look_at(&id);
    }

    // The game.

    /// A game that was started before the launcher was.
    fn find_running(self: &Arc<Self>) {
        let Some((folder, game)) = self.hands.running() else {
            return;
        };
        let id = {
            let shown = self.shown.borrow();
            let mut all = shown.of.iter();
            all.find(|(_, of)| same(&of.folder, &folder))
                .map(|(id, _)| id.clone())
        };
        let playing = Playing {
            id,
            ..Playing::default()
        };
        self.change(|shown| shown.playing = Some(playing.clone()));
        self.follow(game, playing, None, None, None);
    }

    /// Watches a game to its end, and keeps its door open until then. `number` is that
    /// of the work that has started it, which is over once the game is seen.
    fn follow(
        self: &Arc<Self>,
        mut game: Box<dyn hands::Runs>,
        playing: Playing,
        door: Option<Box<dyn Any + Send + Sync>>,
        number: Option<u64>,
        token: Option<Token>,
    ) {
        self.goes_on(|inner| async move {
            let mut number = number;
            let began = Instant::now();
            loop {
                let Look {
                    window,
                    shut_out,
                    ended,
                } = game.look().await;
                if (window || ended.is_some() || began.elapsed() >= NO_WINDOW)
                    && let Some(number) = number.take()
                {
                    inner.is_there(number, &playing);
                }
                if let Some(shut_out) = shut_out {
                    inner.change(|shown| {
                        if let Some(playing) = &mut shown.playing {
                            playing.shut_out = shut_out;
                        }
                    });
                }
                if let Some(ended) = ended {
                    drop(door);
                    inner.game_over(playing.id, ended, token);
                    return;
                }
                sleep(LOOK).await;
            }
        });
    }

    fn is_there(&self, number: u64, playing: &Playing) {
        let mut state = lock(&self.state);
        state.job.take_if(|job| job.number == number);
        self.change(|shown| {
            shown.doing = None;
            shown.playing = Some(playing.clone());
        });
    }

    fn game_over(self: &Arc<Self>, id: Option<Id>, ended: Ended, token: Option<Token>) {
        self.change(|shown| {
            let playing = shown.playing.take();
            let shut_out = playing.is_some_and(|playing| playing.shut_out);
            if let Some(of) = id.as_ref().and_then(|id| shown.of.get_mut(id)) {
                of.failed = match ended {
                    Ended::Failed { .. } => Some(Failed::Crash),
                    Ended::Fine if shut_out => Some(Failed::ShutOut),
                    Ended::Fine => None,
                };
            }
        });
        let Some(id) = id else {
            return;
        };
        let report = match ended {
            Ended::Failed { report } => report,
            Ended::Fine => None,
        };
        lock(&self.state).last_game = Some(LastGame {
            id: id.clone(),
            report,
            token,
        });
        self.look_at(&id);
    }

    // The account.

    fn begin_sign_in(self: &Arc<Self>) {
        let (number, cancel) = {
            let mut state = lock(&self.state);
            state.number += 1;
            let number = state.number;
            let cancel = self.stop.child_token();
            if let Some((_, before)) = state.signing.replace((number, cancel.clone())) {
                before.cancel();
            }
            (number, cancel)
        };
        self.change(|shown| {
            shown.login = Login::Asking;
            shown.helped = false;
        });
        let inner = self.clone();
        self.handle.spawn(async move {
            let signed = inner.hands.sign_in(&cancel).await;
            inner.signed(number, signed);
        });
    }

    fn signed(self: &Arc<Self>, number: u64, signed: Result<Player, Out>) {
        let then = {
            let mut state = lock(&self.state);
            // Only the newest is heard.
            if state.signing.as_ref().is_none_or(|(one, _)| *one != number) {
                return;
            }
            state.signing = None;
            match signed {
                Ok(_) => state.then.take(),
                Err(_) => None,
            }
        };
        match signed {
            Err(out) => self.change(|shown| shown.login = Login::Out(Some(out))),
            Ok(player) => {
                self.backend.tell_me(Some(player.clone()));
                self.change(|shown| {
                    let text = format!("{} 로그인했습니다", to(&player.name));
                    notice(shown, text, true, None);
                    shown.player = Some(player);
                    shown.login = Login::In;
                });
                if let Some(then) = then {
                    self.begin(then);
                }
            }
        }
    }

    /// Asks once more whether the account is let in, where it could not be told.
    fn ask_the_account(self: &Arc<Self>) {
        let then = lock(&self.state).then.take();
        self.change(|shown| shown.login = Login::In);
        if let Some(then) = then {
            return self.begin(then);
        }
        self.goes_on(|inner| async move {
            if let Err(out) = inner.hands.session().await {
                inner.change(|shown| shown.login = Login::Out(Some(out)));
            }
        });
    }

    // Files that are downloaded by hand.

    fn open_page(self: &Arc<Self>, id: &Id) {
        let web = match self.shown.borrow().of.get(id).map(|of| &of.files) {
            Some(Files::Known(known)) => first_by_hand(&known.plan).cloned(),
            _ => None,
        };
        let Some(web) = web else {
            return;
        };
        let number = {
            let mut state = lock(&self.state);
            state.number += 1;
            let number = state.number;
            state.waits.insert(id.clone(), number);
            number
        };
        self.hand(id, number, web.sha512, HandStage::Waiting);
        let id = id.clone();
        self.goes_on(|inner| async move {
            // Begun before the page is opened: what is there already is not new.
            let hands = inner.hands.clone();
            let coming = tokio::task::spawn_blocking(move || hands.coming()).await;
            inner.hands.browse(&web.page);
            let Ok(Some(mut coming)) = coming else {
                inner.hand(&id, number, web.sha512, HandStage::Missing);
                return;
            };
            let mut others = HashSet::new();
            for look in 1..=LOOKED_FOR {
                sleep(CAME).await;
                let looked = tokio::task::spawn_blocking(move || (coming(), coming)).await;
                let Ok((came, again)) = looked else {
                    return;
                };
                coming = again;
                let mut wrong = look == NOTHING_CAME;
                for file in came {
                    if others.contains(&file.path) {
                        continue;
                    }
                    if file.size == web.size && inner.hands.is_it(&file.path, web.sha512).await {
                        let came = HandStage::Came(file.path);
                        inner.hand(&id, number, web.sha512, came);
                        return;
                    }
                    wrong |= others.insert(file.path);
                }
                let goes_on = match wrong {
                    true => inner.hand(&id, number, web.sha512, HandStage::Missing),
                    false => lock(&inner.state).waits.get(&id) == Some(&number),
                };
                if !goes_on {
                    return;
                }
            }
        });
    }

    /// Writes how far a file by hand is, if it is still waited for by this number.
    fn hand(&self, id: &Id, number: u64, sha512: [u8; 64], stage: HandStage) -> bool {
        let state = lock(&self.state);
        if state.waits.get(id) != Some(&number) {
            return false;
        }
        self.change(|shown| {
            if let Some(of) = shown.of.get_mut(id) {
                of.hand = Some(Hand { sha512, stage });
            }
        });
        true
    }

    fn put_in(self: &Arc<Self>, id: &Id, file: Option<PathBuf>) {
        let (pack, came, sha512) = {
            let shown = self.shown.borrow();
            let Some(of) = shown.of.get(id) else {
                return;
            };
            let came = match of.hand.as_ref().map(|hand| &hand.stage) {
                Some(HandStage::Came(file)) => Some(file.clone()),
                _ => None,
            };
            let web = match &of.files {
                Files::Known(known) => first_by_hand(&known.plan).map(|web| web.sha512),
                _ => None,
            };
            (of.pack.clone(), came, web)
        };
        let (Some(pack), Some(file), Some(sha512)) = (pack, file.or(came), sha512) else {
            return;
        };
        let number = {
            let mut state = lock(&self.state);
            state.number += 1;
            let number = state.number;
            state.waits.insert(id.clone(), number);
            number
        };
        let id = id.clone();
        self.goes_on(|inner| async move {
            let site = inner.site(&id);
            match inner.hands.take(&site, &pack, &file).await {
                Ok(true) => {
                    inner.change(|shown| {
                        if let Some(of) = shown.of.get_mut(&id) {
                            of.hand = None;
                        }
                    });
                    inner.look_at(&id);
                }
                _ => {
                    inner.hand(&id, number, sha512, HandStage::Missing);
                }
            }
        });
    }

    // Taking servers out.

    /// Whether the server is worked for or played on.
    fn is_busy(&self, id: &Id) -> bool {
        let shown = self.shown.borrow();
        shown.does(id) || shown.plays(id)
    }

    fn hide(self: &Arc<Self>, id: &Id, hidden: bool) {
        self.set(id, |own| own.hidden = hidden);
        let managers = self.backend.managers().borrow().clone();
        self.merge(&managers);
        if hidden {
            self.goes_on(|inner| async move {
                sleep(TAKEN_BACK).await;
                let managers = inner.backend.managers().borrow().clone();
                inner.forget_the_taken_out(&managers);
            });
        }
    }

    /// Forgets the managers of which every server was taken out.
    fn forget_the_taken_out(self: &Arc<Self>, managers: &[Manager]) {
        for manager in managers {
            let all_hidden = {
                let choices = lock(&self.choices);
                let mut ids = ids(manager).peekable();
                ids.peek().is_some() && ids.all(|id| choices.of(&id).hidden)
            };
            if !all_hidden {
                continue;
            }
            let host = manager.host;
            if !lock(&self.state).leaving.insert(host) {
                continue;
            }
            self.goes_on(|inner| async move {
                if inner.backend.remove(host).await.is_ok() {
                    // The next link of theirs shows them all.
                    lock(&inner.choices).show_all(&host);
                    inner.save();
                    inner.change(|shown| shown.of.retain(|id, _| id.host != host));
                }
                lock(&inner.state).leaving.remove(&host);
            });
        }
    }

    async fn add(self: &Arc<Self>, invite: Invite) -> Result<()> {
        let host = invite.host;
        // Before it is added: it can answer at once.
        let was_awaited = !lock(&self.state).awaited.insert(host);
        let added = self.backend.add(invite).await;
        if !matches!(added, Ok(Added::New)) && !was_awaited {
            lock(&self.state).awaited.remove(&host);
        }
        let added = added?;
        let before: HashSet<Id> = self.now().servers().map(|(id, ..)| id).collect();
        lock(&self.choices).show_all(&host);
        self.save();
        let managers = self.backend.managers().borrow().clone();
        self.change(|shown| {
            for (id, of) in &mut shown.of {
                if id.host == host {
                    of.own.hidden = false;
                }
            }
        });
        self.merge(&managers);
        if added == Added::New {
            // It is told of once its servers are known.
            return Ok(());
        }
        let back: Vec<Id> = self
            .now()
            .servers()
            .map(|(id, ..)| id)
            .filter(|id| id.host == host && !before.contains(id))
            .collect();
        match added {
            Added::Changed => self.tell("초대 링크를 바꿨습니다"),
            _ if back.is_empty() => self.tell("이미 있는 서버입니다"),
            _ => self.tell_of_new(&back),
        }
        Ok(())
    }
}

#[async_trait]
impl Desk for Work {
    fn shown(&self) -> watch::Receiver<Shown> {
        self.0.shown.subscribe()
    }

    fn look(&self, id: &Id) {
        {
            let mut state = lock(&self.0.state);
            state.open = Some(id.clone());
            state.lists.remove(id);
        }
        self.0.follow_the_list();
    }

    fn press(&self, id: &Id, big: Big) {
        let shown = self.0.now();
        if !big.can_be_pressed() || line(&shown, id).big != big {
            return;
        }
        let agreed = match shown.of.get(id).map(|of| &of.files) {
            Some(Files::Known(known)) => Some(known.plan.clone()),
            _ => None,
        };
        match big {
            Big::SignIn => {
                let mut state = lock(&self.0.state);
                state.then.take_if(|then| then.id != *id);
                drop(state);
                self.0.begin_sign_in();
            }
            Big::Get { early } => self.0.begin(Then {
                id: id.clone(),
                plays: !early,
                agreed,
            }),
            _ => self.0.begin(Then {
                id: id.clone(),
                plays: true,
                agreed: None,
            }),
        }
    }

    fn act(&self, id: &Id, act: &Act) {
        let inner = &self.0;
        match act {
            Act::Update => self.update(),
            Act::Cancel => self.cancel(),
            Act::StopSignIn => self.stop_sign_in(),
            Act::OpenBrowser | Act::OtherAccount => inner.begin_sign_in(),
            Act::OpenProfile | Act::OpenXbox => {
                inner.hands.browse(match act {
                    Act::OpenXbox => XBOX,
                    _ => PROFILE,
                });
                inner.change(|shown| shown.helped = true);
            }
            Act::AskAgain => inner.backend.tell_me(inner.now().player),
            Act::OpenPage => inner.open_page(id),
            Act::PutIn => inner.put_in(id, None),
            Act::OpenFolder => self.open_folder(id),
            Act::Again => self.again(id),
            // The window sees to these.
            Act::CannotUpdate
            | Act::AddLink
            | Act::CopyName
            | Act::PickFile
            | Act::OpenServer(_)
            | Act::CopyLog
            | Act::ShowLog => {}
        }
    }

    fn cancel(&self) {
        self.0.stop_work();
    }

    fn put_in(&self, id: &Id, file: Option<PathBuf>) {
        self.0.put_in(id, file);
    }

    fn turn(&self, id: &Id, place: Place, name: &str, on: bool) {
        self.0.set(id, |own| {
            own.off.retain(|(at, off)| *at != place || off != name);
            if !on {
                own.off.push((place, name.to_string()));
            }
        });
        self.0.look_at(id);
        if self.0.now().plays(id) {
            self.0.tell("다음 플레이부터 적용됩니다");
        }
    }

    fn set_memory(&self, id: &Id, mb: Option<u32>) {
        self.0.set(id, |own| own.memory_mb = mb);
    }

    fn set_jvm(&self, id: &Id, options: Option<String>) {
        self.0.set(id, |own| own.jvm = options);
    }

    async fn set_folder(&self, id: &Id, folder: PathBuf) -> Moved {
        let (inner, id) = (self.0.clone(), id.clone());
        let set = self.0.handle.spawn(async move {
            if inner.is_busy(&id) || !inner.hands.can_hold(&folder).await {
                return Moved::No;
            }
            let before = inner.hands.folder(&inner.site(&id));
            let left = inner.hands.holds_something(&before).await;
            // It may have been begun to work for it meanwhile.
            if inner.is_busy(&id) {
                return Moved::No;
            }
            inner.set(&id, |own| own.folder = Some(folder));
            inner.look_at(&id);
            match left {
                true => Moved::LeftSome,
                false => Moved::Done,
            }
        });
        set.await.unwrap_or(Moved::No)
    }

    fn open_folder(&self, id: &Id) {
        let folder = self.0.hands.folder(&self.0.site(id));
        self.0.hands.open_folder(&folder);
    }

    fn take_out(&self, id: &Id, bin: bool) {
        if self.0.is_busy(id) {
            return;
        }
        if !bin {
            return self.0.hide(id, true);
        }
        let id = id.clone();
        self.0.goes_on(|inner| async move {
            let gone = inner.hands.to_bin(&inner.site(&id)).await;
            if gone.is_err() {
                inner.tell("게임 폴더를 휴지통으로 보내지 못했습니다");
                return;
            }
            // The next time it is a folder of the launcher's own again.
            inner.set(&id, |own| *own = Own::default());
            inner.change(|shown| {
                if let Some(of) = shown.of.get_mut(&id) {
                    of.fitted = false;
                    of.files = Files::Unknown;
                    of.failed = None;
                }
            });
            inner.hide(&id, true);
            inner.tell("게임 폴더를 휴지통으로 보냈습니다");
        });
    }

    fn put_back(&self, id: &Id) {
        self.0.hide(id, false);
    }

    async fn add(&self, invite: Invite) -> Result<()> {
        let inner = self.0.clone();
        let done = self
            .0
            .handle
            .spawn(async move { inner.add(invite).await })
            .await;
        done.map_err(|_| Error::NotWritten)?
    }

    async fn log(&self, id: &Id) -> String {
        let (report, token) = {
            let state = lock(&self.0.state);
            match state.last_game.as_ref().filter(|game| game.id == *id) {
                Some(game) => (game.report.clone(), game.token.clone()),
                None => (None, None),
            }
        };
        let (hands, site) = (self.0.hands.clone(), self.0.site(id));
        let read = async move { hands.log(&site, report, token).await };
        self.0.handle.spawn(read).await.unwrap_or_default()
    }

    fn sign_in(&self) {
        self.0.begin_sign_in();
    }

    fn stop_sign_in(&self) {
        let mut state = lock(&self.0.state);
        let Some((_, cancel)) = state.signing.take() else {
            return;
        };
        cancel.cancel();
        state.then = None;
        self.0.change(|shown| shown.login = Login::Out(None));
    }

    fn sign_out(&self) {
        let shown = self.0.now();
        if shown.playing.is_some() || shown.doing.is_some() {
            return;
        }
        // Not ended with the launcher: what it began is to be ended.
        let inner = self.0.clone();
        self.0.handle.spawn(async move {
            if inner.hands.sign_out().await.is_err() {
                inner.tell("로그아웃하지 못했습니다");
                return;
            }
            inner.backend.tell_me(None);
            inner.change(|shown| {
                shown.player = None;
                shown.login = Login::Out(None);
            });
        });
    }

    fn look_for_update(&self) {
        if let Some(updates) = &self.0.updates {
            updates.look();
        }
    }

    fn update(&self) {
        if let Some(updates) = &self.0.updates {
            updates.fetch();
        }
    }

    fn saw_fetched(&self) {
        self.0.change(|shown| shown.fetched.clear());
    }

    fn told_tray(&self) {
        lock(&self.0.choices).tell_tray();
        self.0.change(|shown| shown.told_tray = true);
        self.0.save();
    }
}

impl Work {
    /// Tries what the line says did not work.
    fn again(&self, id: &Id) {
        let inner = &self.0;
        let shown = inner.now();
        let Some((manager, _)) = shown.find(id) else {
            return;
        };
        if matches!(manager.reach, Reach::Away | Reach::Outdated(_)) {
            let host = id.host;
            // The door of a game that runs would be shut for good. It is looked for the
            // manager by itself, too.
            let playing = shown.playing.as_ref();
            let carried = playing.is_some_and(|playing| {
                playing.by_door && playing.id.as_ref().is_some_and(|id| id.host == host)
            });
            if !carried {
                inner.goes_on(|inner| async move { inner.backend.again(host).await });
            }
            return;
        }
        if shown.login == Login::Out(Some(Out::NoNet)) {
            return inner.ask_the_account();
        }
        if shown.playing.is_some() {
            return;
        }
        match shown.of.get(id).and_then(|of| of.failed.as_ref()) {
            Some(Failed::ShutOut) => inner.begin(Then {
                id: id.clone(),
                plays: true,
                agreed: None,
            }),
            _ => {
                inner.change(|shown| {
                    if let Some(of) = shown.of.get_mut(id) {
                        of.failed = None;
                        of.files = Files::Unknown;
                    }
                });
                inner.look_at(id);
            }
        }
    }
}

fn ids(manager: &Manager) -> impl Iterator<Item = Id> {
    let host = manager.host;
    manager.servers.iter().map(move |server| Id {
        host,
        server: server.id.clone(),
    })
}

fn notice(shown: &mut Shown, text: String, front: bool, open: Option<Goto>) {
    let number = shown.notices.last().map_or(1, |last| last.number + 1);
    shown.notices.push(Notice {
        number,
        text,
        front,
        open,
    });
    if shown.notices.len() > NOTICES {
        shown.notices.remove(0);
    }
}

async fn or_stop<T>(cancel: &CancellationToken, work: impl Future<Output = T>) -> Result<T, Stop> {
    let done = cancel.run_until_cancelled(work).await;
    done.ok_or(Stop::Cancelled)
}

/// Why a list or a way to the server was not had.
fn not_had(error: &NetError) -> Failed {
    match error {
        NetError::Away | NetError::NoNet => Failed::Away,
        _ => Failed::Files,
    }
}

/// What the friend is told of an error. `bytes` is how far the download was.
fn why(error: &Error, bytes: Bytes) -> Stop {
    use mcsm_core::Error as Core;
    Stop::Failed(match error {
        Error::Closed | Error::Core(Core::Cancelled) => return Stop::Cancelled,
        // It is looked at once more, and the line then tells.
        Error::ByHand | Error::Core(Core::Changed { .. }) => return Stop::Ask,
        Error::Core(Core::DiskFull { need }) => Failed::Disk(*need),
        Error::Core(
            Core::Offline | Core::HttpStatus(_) | Core::TooManyRequests | Core::Request(_),
        ) => Failed::Broken(bytes),
        Error::GameOpen | Error::Core(Core::AlreadyRunning(_)) => Failed::GameOpen,
        Error::LoaderTooOld => Failed::LoaderTooOld,
        Error::LoaderDiffers(name) => Failed::Differs(name.clone()),
        Error::BadFolder => Failed::Folder,
        Error::TooLong => Failed::TooLong,
        _ => Failed::Files,
    })
}

/// The parts of a download, in their order.
const FILES: usize = 0;
const LOADER: usize = 1;
const GAME: usize = 2;
const JAVA: usize = 3;

/// How far a download is that comes in parts, as one.
struct Meter(Mutex<Parts>);

struct Parts {
    all: [u64; 4],
    done: [u64; 4],
    began: Instant,
    /// More is there than was told.
    is_new: bool,
}

impl Meter {
    fn new(files: u64, sizes: Sizes) -> Meter {
        Meter(Mutex::new(Parts {
            all: [files, sizes.loader, sizes.game, sizes.java],
            done: [0; 4],
            began: Instant::now(),
            is_new: false,
        }))
    }

    fn step(&self, plays: bool) -> Step {
        match (self.bytes(), plays) {
            (Bytes { total: 0, .. }, true) => Step::Preparing,
            (Bytes { total: 0, .. }, false) => Step::Checking,
            (bytes, _) => Step::Fetching(bytes),
        }
    }

    /// More came to light that is to be fetched.
    fn grow(&self, part: usize, all: u64) {
        let mut parts = lock(&self.0);
        parts.all[part] = parts.all[part].max(all);
    }

    /// So much of a part is there; never less than before.
    fn put(&self, part: usize, done: u64) {
        let mut parts = lock(&self.0);
        let done = done.min(parts.all[part]);
        if done > parts.done[part] {
            parts.done[part] = done;
            parts.is_new = true;
        }
    }

    /// Whether more is there than when this was asked last.
    fn is_new(&self) -> bool {
        std::mem::take(&mut lock(&self.0).is_new)
    }

    fn over(&self, part: usize) {
        let mut parts = lock(&self.0);
        parts.done[part] = parts.all[part];
    }

    fn bytes(&self) -> Bytes {
        let parts = lock(&self.0);
        let (done, total) = (parts.done.iter().sum::<u64>(), parts.all.iter().sum());
        let time = parts.began.elapsed();
        let left = (time >= RATE && done > 0).then(|| {
            let rest = (total - done) as f64 / done as f64;
            // However slow it is, it is told in less than a hundred hours.
            Duration::from_secs_f64((time.as_secs_f64() * rest).min(359_999.))
        });
        Bytes { done, total, left }
    }
}
