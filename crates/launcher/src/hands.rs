//! What [`crate::work::Work`] is done with: the account, the managers, the fitting of
//! the files and the start of the game, each behind one call. [`Real`] is the parts of
//! the launcher themselves; tests put others in their place.

use std::{
    any::Any,
    collections::HashMap,
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, SystemTime},
};

use async_trait::async_trait;
use mcsm_core::{
    content::{
        Chosen, Fit, Sha512, There, choose_for_player,
        icons::Icons,
        modrinth::{Modrinth, Page as Results, Query, Version},
        sha512_of, within,
    },
    files::{HeldFolder, own_bin},
    http::{Artifact, Hash, Http},
    install::Progress,
    ping::ping,
    run::split_args,
    store::{read_up_to, write_atomic},
    web_files::{Listed, downloads_folder, listed},
};
use mcsm_link::{Carried, Friend, MAX_FRAME, NetError, Pack, Place, ServerCard};
use tokio::{
    net::TcpStream,
    sync::{mpsc::UnboundedSender, watch},
    task::JoinSet,
    time::{Instant, timeout_at},
};
use tokio_util::sync::CancellationToken;
use url::Url;
use windows_sys::Win32::{
    System::Com::{
        COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize,
    },
    UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL},
};

use crate::{
    Error, Result,
    account::{Account, Out, Player, Session},
    backend::Friends,
    desk::{Mark, Moved, OnDisk},
    fit::{self, Game, Plan},
    game::{Offer, Ready},
    loaders::LoaderVersion,
    logs::{self, Listen, Ran, Why},
    net,
    own::{self, Change, Done, New},
    paths::{APP_ID, Paths},
    play::{Play, Sizes, Wish},
    shown::{Base, Id, Own},
    start::{Ended, Running},
};

pub use crate::net::Tells;

/// How long the address of a server has to answer before the other way is taken.
const ANSWERS: Duration = Duration::from_secs(4);
/// And the manager to say whether what connects there comes to the server.
const COMES: Duration = Duration::from_millis(2500);
/// How many addresses of one name are tried.
const MOST_ADDRESSES: usize = 4;
/// The folder of the lists as they came last, among what is kept.
const LISTS: &str = "lists";

/// The game of a server, with what the friend set for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Site {
    pub id: Id,
    pub own: Own,
    /// The folders of the games of all other servers.
    pub others: Vec<PathBuf>,
}

/// The way from the game to its server.
pub struct Way {
    pub address: SocketAddr,
    /// What has to be kept as long as the game is to reach the server, where it goes
    /// through the launcher.
    pub door: Option<Box<dyn Any + Send + Sync>>,
    /// Another program holds a port of a mod: its name, if Windows tells it.
    pub taken: Option<Option<String>>,
}

/// A game that is ready to be started. What is in it only the hands know that made it.
pub struct Set(pub Box<dyn Any + Send + Sync>);

/// How it is with a game that was started.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Look {
    pub window: bool,
    /// Whether it got into the server, where it said something of that since the last
    /// look.
    pub shut_out: Option<bool>,
    pub ended: Option<Ended>,
}

/// A game that was started. It goes on when this is let go.
#[async_trait]
pub trait Runs: Send {
    /// How it is now. Its window is looked for only if `window` asks for it.
    async fn look(&mut self, window: bool) -> Look;
    /// Comes back once there is something new to look at: it has ended, or said more.
    async fn changed(&mut self);
    /// The file with what this game prints, and no other. `None` if there is none.
    fn output(&self) -> Option<PathBuf>;
}

/// A project of Modrinth's as it was found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Wanted {
    pub project: String,
    pub slug: String,
    pub title: String,
}

/// What a project of Modrinth's comes to for the game of a server.
pub enum Got {
    /// The files, in a folder that goes with this.
    Files(Vec<New>, Box<dyn Any + Send>),
    /// It has nothing that fits, or something it needs has not.
    Nothing,
    /// It does not go together with this project.
    Clash(String),
}

#[async_trait]
pub trait Hands: Send + Sync + 'static {
    fn player(&self) -> Option<Player>;
    /// Opens the page in the browser itself.
    async fn sign_in(&self, cancel: &CancellationToken) -> Result<Player, Out>;
    async fn session(&self) -> Result<Session, Out>;
    async fn sign_out(&self) -> Result<(), Out>;

    /// The folder of the game, whether it is there or not.
    fn folder(&self, site: &Site) -> PathBuf;
    async fn was_fitted(&self, site: &Site) -> bool;
    /// The list of a server from its manager.
    async fn pack(&self, id: &Id) -> Result<Pack, NetError>;
    /// Keeps a list that was taken. Waits for the disk.
    fn keep_pack(&self, id: &Id, pack: &Pack);
    /// The list as it was kept last.
    async fn kept_pack(&self, id: &Id) -> Option<Pack>;
    /// Stopped by `cancel` only while it waits for the turn of the folder.
    async fn plan(&self, site: &Site, pack: &Pack, cancel: &CancellationToken) -> Result<Plan>;
    async fn fit(
        &self,
        site: &Site,
        pack: &Pack,
        plan: Plan,
        job: &fit::Job,
    ) -> Result<fit::Fitted>;
    async fn take(&self, site: &Site, pack: &Pack, from: &Path) -> Result<bool>;
    /// Whether the file has this hash.
    async fn is_it(&self, file: &Path, sha512: [u8; 64]) -> bool;
    /// What the game takes beside the files of the server.
    async fn sizes(
        &self,
        site: &Site,
        server: &ServerCard,
        pack: &Pack,
        cancel: &CancellationToken,
    ) -> Result<Sizes>;
    async fn loader(
        &self,
        server: &ServerCard,
        tx: UnboundedSender<Progress>,
        cancel: &CancellationToken,
    ) -> Result<Option<LoaderVersion>>;
    /// Makes the game ready.
    async fn ready(
        &self,
        site: &Site,
        server: &ServerCard,
        pack: &Pack,
        loader: Option<LoaderVersion>,
        tx: UnboundedSender<Progress>,
        cancel: &CancellationToken,
    ) -> Result<Set>;
    /// The address of the server if it answers, else a door on this PC. With `by_link`
    /// always the door. `None` where the manager says that it tells friends of another way by
    /// now than `server`.
    async fn way(
        &self,
        id: &Id,
        server: &ServerCard,
        by_link: bool,
    ) -> Result<Option<Way>, NetError>;
    /// Sets the settings of a game that is about to be started, for who has the turn of
    /// its folder: see [`fit::before_start`].
    async fn before_start(&self, _: &Site, _: &ServerCard, _: &Pack, _: &fit::Turn) {}
    /// Takes from the store what nothing uses, see [`fit::tidy`].
    async fn tidy(&self, _: fit::Had, _: Box<dyn Fn() -> bool + Send>) {}
    /// Takes what was changed in a game that has ended.
    async fn game_ended(&self) {}
    /// Starts the game, and has it go to this address, if `offer` still says so right
    /// before it runs: [`Error::NoOffer`] otherwise.
    async fn go(
        &self,
        set: Set,
        to: SocketAddr,
        session: &Session,
        offer: Offer,
    ) -> Result<Box<dyn Runs>>;
    /// The game that was started before the launcher was, and the folder it runs in.
    fn running(&self) -> Option<(PathBuf, Box<dyn Runs>)>;

    /// Does something with what the friend has of their own for a server, whose game is
    /// `base` if that is known, and tells what they have then. Stopped by `cancel` only
    /// while it waits for the turn of the folder.
    async fn mine(
        &self,
        site: &Site,
        base: Option<Base>,
        pack: Option<Arc<Pack>>,
        change: Change,
        cancel: &CancellationToken,
    ) -> Result<Done>;
    /// Fetches a project of Modrinth's for the game `base`, and what it needs beside
    /// `have`.
    async fn fetch(
        &self,
        base: &Base,
        place: Place,
        project: &Wanted,
        have: &HashMap<String, There>,
    ) -> Result<Got>;
    async fn search(&self, query: &Query) -> mcsm_core::Result<Results>;
    /// A picture of what was found.
    async fn picture(&self, url: &str) -> mcsm_core::Result<Vec<u8>>;
    /// The folder of downloads.
    fn downloads(&self) -> Option<PathBuf>;
    /// What it has, see [`listed`]. `None` if it cannot be read. Waits for the disk.
    fn walk(&self, folder: &Path) -> Option<Listed> {
        listed(folder).ok()
    }

    /// What of a game that ended is shown to the friend.
    async fn log(&self, ran: Ran) -> String;
    /// The part of it that is passed on.
    async fn log_to_send(&self, ran: Ran) -> String;
    /// Why a game failed, where it says so itself.
    async fn why_it_failed(&self, ran: Ran) -> Option<Why>;
    /// What can still be written where the files are fetched to. `None` if Windows
    /// does not say.
    async fn free(&self) -> Option<u64>;
    /// Sends the folder of the game to the Recycle Bin and forgets what was in it, unless
    /// it is another's or a game runs from it.
    /// Only the folder with this mark, and only if it is in the Recycle Bin then. Right
    /// before it goes is asked whether the server is still `listed`.
    async fn to_bin(&self, site: &Site, mark: Mark, listed: InList) -> Result<()>;
    /// What is at the path of a folder.
    async fn there(&self, folder: &Path) -> OnDisk;
    /// Whether a folder can be opened there.
    async fn is_there(&self, folder: &Path) -> bool;
    /// Whether the folder is one a game can be put into: an empty one that can be
    /// written to. `Done` if it is.
    async fn can_hold(&self, folder: &Path) -> Moved;
    /// Whether there is anything in it.
    async fn holds_something(&self, folder: &Path) -> bool;
    /// Whether this PC is on no net at all.
    async fn offline(&self) -> bool;
    /// Another number each time this PC's net has become another. One that is never
    /// told of it is as good as one that is not there.
    fn net_changes(&self) -> watch::Receiver<u64> {
        watch::channel(0).1
    }
    /// Another number each time this PC is awake again.
    fn wakes(&self) -> watch::Receiver<u64> {
        watch::channel(0).1
    }
    /// What Windows tells of from here on through the two above. What it does not is to
    /// be looked for.
    async fn tells(&self) -> Tells {
        Tells::default()
    }
    /// A number that is another where the addresses of this PC are others.
    fn addresses(&self) -> u64 {
        0
    }
    /// The time as the clock tells it, and for how long this PC has been awake. Where
    /// the first has gone on further than the second, the PC has slept.
    fn clocks(&self) -> (Duration, Duration) {
        (Duration::ZERO, Duration::ZERO)
    }
    fn browse(&self, address: &str);
    /// Opens a page of the settings of Windows.
    fn open_windows(&self, page: Page);
    fn open_folder(&self, folder: &Path);
    /// Opens this folder and none above it. `false` where it is not there.
    async fn open_exactly(&self, folder: &Path) -> bool;
    /// The one folder of the launcher, where the game files are. Empty if there is
    /// none to show.
    fn place(&self) -> PathBuf {
        PathBuf::new()
    }
}

/// Whether a server is still in the list. Asked on a thread that may wait.
pub type InList = Box<dyn Fn() -> bool + Send>;

/// A page of the settings of Windows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Page {
    Updates,
    Storage,
}

/// The parts of the launcher.
pub struct Real {
    pub account: Arc<Account>,
    pub friends: Friends,
    pub play: Arc<Play>,
    pub http: Arc<Http>,
    pub modrinth: Arc<Modrinth>,
    pub icons: Arc<Icons>,
    pub paths: Paths,
    /// The `.minecraft` of the official launcher, which is only read.
    pub minecraft: Option<PathBuf>,
    /// The language of Windows.
    pub language: Option<String>,
}

/// Where the official launcher has its game, in the folder of the settings of all programs.
pub fn minecraft_in(settings: Option<PathBuf>) -> Option<PathBuf> {
    // Also while it is not there: the official launcher can come later.
    let theirs = settings.map(|it| it.join(".minecraft"));
    theirs.filter(|folder| folder.is_absolute())
}

/// Work that reads and writes the disk.
async fn blocking<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    tokio::task::spawn_blocking(work).await.ok()
}

impl Real {
    pub fn new(account: Arc<Account>, friends: Friends, paths: &Paths) -> Result<Real> {
        // All that is fetched is asked for by the launcher's own name and version.
        let version = env!("CARGO_PKG_VERSION");
        let http = Arc::new(Http::named(&paths.core(), APP_ID, version)?);
        own::drop_kept(&paths.state);
        Ok(Real {
            account,
            friends,
            play: Arc::new(Play::new(paths, http.clone())?),
            modrinth: Arc::new(Modrinth::new(http.clone())),
            icons: Arc::default(),
            http,
            paths: paths.clone(),
            minecraft: minecraft_in(std::env::var_os("APPDATA").map(PathBuf::from)),
            language: crate::win::language(),
        })
    }

    fn game(&self, site: &Site) -> Result<Game> {
        let (friends, host) = (self.friends.clone(), site.id.host);
        let play = self.play.clone();
        let outside = fit::Real {
            friend: Arc::new(move || friends.of(&host)),
            http: self.http.clone(),
            runs: Arc::new(move |folder| {
                play.running()
                    .is_some_and(|game| same(game.folder(), folder))
            }),
        };
        let mut game = Game::of(&self.paths, &host, &site.id.server, Arc::new(outside))?;
        if let Some(folder) = &site.own.folder {
            game.folder.clone_from(folder);
        }
        game.off.clone_from(&site.own.off);
        game.minecraft.clone_from(&self.minecraft);
        game.language.clone_from(&self.language);
        game.others.clone_from(&site.others);
        // As the manager said it last.
        let friend = self.friends.of(&host);
        let told = friend.and_then(|friend| friend.servers().borrow().clone());
        let cards = told.into_iter().flat_map(|told| told.servers);
        let card = cards.into_iter().find(|card| card.id == site.id.server);
        game.base = card.map(|card| (card.game, card.loader));
        Ok(game)
    }

    /// The game, unless its folder ends in one that is not its own, wherever a link leads.
    async fn own_game(&self, site: &Site) -> Result<Game> {
        let game = self.game(site)?;
        let looked = blocking(move || fit::is_its_own(&game).map(|()| game));
        looked.await.unwrap_or(Err(Error::FolderTaken))
    }

    /// Which versions of Modrinth's the files are, by their hashes. Those of which it
    /// says nothing are left as they are.
    async fn recognise(&self, mut files: Vec<(New, Sha512)>) -> Vec<New> {
        let asked: Vec<Sha512> = files.iter().map(|(_, sha512)| *sha512).collect();
        let mut versions = HashMap::new();
        if !asked.is_empty() {
            let found = within(self.modrinth.by_hashes(&asked)).await;
            versions = found.unwrap_or_default();
        }
        let ids: Vec<String> = versions.values().map(|one| one.project.clone()).collect();
        let mut projects = Vec::new();
        if !ids.is_empty() {
            let found = within(self.modrinth.projects(&ids)).await;
            projects = found.unwrap_or_default();
        }
        for (new, sha512) in &mut files {
            let Some(version) = versions.get(sha512) else {
                continue;
            };
            let project = projects.iter().find(|one| one.id == version.project);
            new.known = project.map(|project| {
                let (title, slug) = (project.title.clone(), project.slug.clone());
                (title, slug, version.clone())
            });
        }
        files.into_iter().map(|(new, _)| new).collect()
    }

    async fn download(&self, version: &Version, to: &Path) -> Result<()> {
        let file = version.main_file().ok_or(mcsm_core::Error::NotContent)?;
        let artifact = Artifact {
            url: file.url.clone(),
            file_name: file.name.clone(),
            hash: Some(Hash::Sha512(file.sha512.hex())),
            size: Some(file.size),
        };
        // It ends with who waits for it.
        let (on, cancel) = (|_, _| {}, CancellationToken::new());
        Ok(self.http.download(&artifact, to, &on, &cancel).await?)
    }

    /// Where the list of a server is kept. Its name has only the start of the number of
    /// the manager, so what is there says itself whose it is, see [`whose`].
    fn kept(&self, id: &Id) -> Option<PathBuf> {
        let site = Site {
            id: id.clone(),
            own: Own::default(),
            others: Vec::new(),
        };
        let name = self.game(&site).ok()?.name;
        Some(self.paths.state.join(LISTS).join(format!("{name}.json")))
    }
}

/// The first line of a list that is kept: the manager, by all of its number, and its
/// server.
fn whose(id: &Id) -> String {
    let host: String = id.host.iter().map(|byte| format!("{byte:02x}")).collect();
    format!("{host} {}\n", id.server)
}

/// The second line of a list that is kept: the version of the launcher that has read it.
const VERSION: &str = env!("CARGO_PKG_VERSION");

/// What is below the first line of a list that is kept: the version, which is not there
/// where a launcher of before 1.1.0 wrote it, and the list.
pub(crate) fn kept_list(below: &[u8]) -> (Option<&str>, &[u8]) {
    let end = below.iter().position(|byte| *byte == b'\n');
    match end.filter(|_| !below.starts_with(b"{")) {
        Some(end) => (std::str::from_utf8(&below[..end]).ok(), &below[end + 1..]),
        None => (None, below),
    }
}

/// Whether one of two folders is the other or in it, however they are written. Waits for
/// the disk.
pub fn overlap(one: &Path, other: &Path) -> bool {
    is_in(one, other) || is_in(other, one)
}

/// Whether a folder is the other or in it.
pub(crate) fn is_in(one: &Path, other: &Path) -> bool {
    let (one, other) = (names(one), names(other));
    !other.is_empty() && one.starts_with(&other)
}

/// The names that lead to a folder, by which it is told however it is written. Waits for
/// the disk.
fn names(path: &Path) -> Vec<String> {
    // Of one that is not there yet that counts which it comes into.
    let whole = path.ancestors().find_map(|there| {
        let rest = path.strip_prefix(there).ok()?;
        Some(there.canonicalize().ok()?.join(rest))
    });
    let whole = whole.unwrap_or_else(|| path.to_path_buf());
    let names = whole.components().map(|name| name.as_os_str());
    let names = names.map(|name| mcsm_link::folded_name(&name.to_string_lossy()));
    names.collect()
}

/// Two folders of this PC, as Windows compares names.
pub fn same(one: &Path, other: &Path) -> bool {
    let folded = |path: &Path| mcsm_link::folded_name(&path.to_string_lossy());
    folded(one) == folded(other)
}

fn wish<'a>(
    server: &'a ServerCard,
    pack: &'a Pack,
    folder: &'a Path,
    own: &Own,
    jvm: Option<&'a [String]>,
) -> Wish<'a> {
    Wish {
        server,
        pack,
        game_dir: folder,
        // The one it goes to is told at its start.
        address: ([127, 0, 0, 1], 25565).into(),
        memory_mb: own.memory_mb,
        jvm,
    }
}

/// The options the friend typed, word by word.
fn options(own: &Own) -> Option<Vec<String>> {
    // What cannot be split is not taken when it is typed.
    own.jvm.as_deref().and_then(|text| split_args(text).ok())
}

/// Sends it to the Recycle Bin. It only ever goes there: what the bin does not take
/// stays.
fn to_bin(what: &Path) -> Result<()> {
    match what.try_exists() {
        Ok(false) => Ok(()),
        _ => recycle(what),
    }
}

fn recycle(what: &Path) -> Result<()> {
    trash::delete(what).map_err(|_| no_bin())
}

fn no_bin() -> Error {
    let name = String::new();
    mcsm_core::Error::NoRecycleBin { name }.into()
}

fn look_at(folder: &Path) -> OnDisk {
    match HeldFolder::open(folder) {
        Ok(Some(held)) => OnDisk::Folder(held.id()),
        Ok(None) => OnDisk::Nothing,
        Err(_) => OnDisk::Unread,
    }
}

/// Has `recycle` take the folder of a game to the bin that `bin_of` names, see [`only`].
async fn send(
    game: &Game,
    mark: Mark,
    listed: InList,
    bin_of: impl Fn(&Path) -> std::io::Result<PathBuf> + Send + 'static,
    recycle: impl FnOnce(&Path) -> Result<()> + Send + 'static,
) -> Result<()> {
    let to_bin = move |folder: &Path| {
        only(folder, mark, bin_of, |folder| {
            // Nothing waits between this and Windows: its owner may have hidden the server
            // during all that came before.
            match listed() {
                true => recycle(folder),
                false => Err(Error::FolderTaken),
            }
        })
    };
    fit::take_away(game, to_bin).await
}

/// Has `to_bin` take the folder away if it is the one with this `mark` still: another can
/// have come to its path since the friend was asked. What Windows takes is what it finds at
/// the path, so the folder is held meanwhile and asked afterwards whether it is in the bin
/// that `bin_of` names for where it lay.
fn only(
    folder: &Path,
    mark: Mark,
    bin_of: impl Fn(&Path) -> std::io::Result<PathBuf>,
    to_bin: impl FnOnce(&Path) -> Result<()>,
) -> Result<()> {
    let held = match HeldFolder::open(folder) {
        Ok(Some(held)) if held.id() == mark => held,
        _ => return Err(Error::OtherFolder),
    };
    let bin = held.place().and_then(|place| bin_of(&place));
    let bin = bin.map_err(|_| no_bin())?;
    to_bin(folder)?;
    match held.place().is_ok_and(|place| is_inside(&place, &bin)) {
        true => Ok(()),
        false => Err(no_bin()),
    }
}

/// Whether a place that Windows told lies in this folder, which is asked for its own place
/// in the same way.
fn is_inside(place: &Path, folder: &Path) -> bool {
    let Ok(Some(folder)) = HeldFolder::open(folder) else {
        return false;
    };
    let folder = folder.place();
    folder.is_ok_and(|folder| place != folder && place.starts_with(folder))
}

/// A game that was started, as [`Runs`] looks at it.
pub struct Started {
    running: Running,
    /// Away while it reads, and where nothing is taken down.
    listen: Option<Listen>,
    /// It showed a window once.
    window: bool,
}

impl Started {
    pub fn new(running: Running) -> Started {
        Started {
            listen: running.output().map(Listen::to),
            running,
            window: false,
        }
    }
}

#[async_trait]
impl Runs for Started {
    async fn changed(&mut self) {
        self.running.changed().await;
    }

    fn output(&self) -> Option<PathBuf> {
        self.running.output()
    }

    async fn look(&mut self, window: bool) -> Look {
        let ended = match self.running.code() {
            Some(_) => Some(self.running.ended().await),
            None => None,
        };
        // Once it was seen there is nothing to look for.
        if window && !self.window {
            self.window = self.running.has_window();
        }
        let mut shut_out = None;
        // What it printed last is read with its end, told of or not.
        if (self.running.take_printed() || ended.is_some())
            && let Some(mut listen) = self.listen.take()
            && let Some((said, listen)) = blocking(move || (listen.shut_out(), listen)).await
        {
            (shut_out, self.listen) = (said, Some(listen));
        }
        Look {
            window: self.window,
            shut_out,
            ended,
        }
    }
}

#[async_trait]
impl Hands for Real {
    fn player(&self) -> Option<Player> {
        self.account.player()
    }

    async fn sign_in(&self, cancel: &CancellationToken) -> Result<Player, Out> {
        let open = |url: &Url| shell("open", url.as_str());
        self.account.sign_in(open, cancel).await
    }

    async fn session(&self) -> Result<Session, Out> {
        self.account.session().await
    }

    async fn sign_out(&self) -> Result<(), Out> {
        self.account.sign_out().await
    }

    fn folder(&self, site: &Site) -> PathBuf {
        self.game(site).map(|game| game.folder).unwrap_or_default()
    }

    async fn was_fitted(&self, site: &Site) -> bool {
        let Ok(game) = self.game(site) else {
            return false;
        };
        blocking(move || fit::was_fitted(&game)).await == Some(true)
    }

    async fn pack(&self, id: &Id) -> Result<Pack, NetError> {
        let friend = self.friends.of(&id.host).ok_or(NetError::Away)?;
        friend.pack(&id.server).await
    }

    fn keep_pack(&self, id: &Id, pack: &Pack) {
        let keep = || {
            let frame = pack.frame().ok()?;
            let file = self.kept(id)?;
            std::fs::create_dir_all(file.parent()?).ok()?;
            let mut bytes = format!("{}{VERSION}\n", whose(id)).into_bytes();
            // Without the four bytes that say how long it is.
            bytes.extend_from_slice(frame.get(4..)?);
            if read_up_to(&file, bytes.len() as u64).is_ok_and(|kept| kept == bytes) {
                return Some(());
            }
            write_atomic(&file, &bytes).ok()
        };
        if keep().is_none() {
            tracing::warn!("a list is not kept");
        }
    }

    async fn kept_pack(&self, id: &Id) -> Option<Pack> {
        let file = self.kept(id)?;
        let whose = whose(id);
        let read = move || {
            let most = (MAX_FRAME + whose.len() + VERSION.len() + 1) as u64;
            let bytes = read_up_to(&file, most).ok()?;
            let (read_by, list) = kept_list(bytes.strip_prefix(whose.as_bytes())?);
            let list = Pack::read(list).ok()?;
            // Another version may have passed over what this one knows. No list of a
            // server has this number, so that it is asked for anew.
            Some(match read_by == Some(VERSION) {
                true => list,
                false => Pack { list: 0, ..list },
            })
        };
        blocking(read).await?
    }

    async fn plan(&self, site: &Site, pack: &Pack, cancel: &CancellationToken) -> Result<Plan> {
        fit::plan(&self.own_game(site).await?, pack, cancel).await
    }

    async fn fit(
        &self,
        site: &Site,
        pack: &Pack,
        plan: Plan,
        job: &fit::Job,
    ) -> Result<fit::Fitted> {
        fit::fit(&self.own_game(site).await?, pack, plan, job).await
    }

    async fn take(&self, site: &Site, pack: &Pack, from: &Path) -> Result<bool> {
        fit::take(&self.game(site)?, pack, from).await
    }

    async fn is_it(&self, file: &Path, sha512: [u8; 64]) -> bool {
        let file = file.to_path_buf();
        let is_it = move || sha512_of(&file).is_ok_and(|found| found == Sha512(sha512));
        blocking(is_it).await == Some(true)
    }

    async fn sizes(
        &self,
        site: &Site,
        server: &ServerCard,
        pack: &Pack,
        cancel: &CancellationToken,
    ) -> Result<Sizes> {
        let (folder, jvm) = (self.folder(site), options(&site.own));
        let wish = wish(server, pack, &folder, &site.own, jvm.as_deref());
        self.play.need(&wish, cancel).await
    }

    async fn loader(
        &self,
        server: &ServerCard,
        tx: UnboundedSender<Progress>,
        cancel: &CancellationToken,
    ) -> Result<Option<LoaderVersion>> {
        self.play.loader(server, tx, cancel).await
    }

    async fn ready(
        &self,
        site: &Site,
        server: &ServerCard,
        pack: &Pack,
        loader: Option<LoaderVersion>,
        tx: UnboundedSender<Progress>,
        cancel: &CancellationToken,
    ) -> Result<Set> {
        let (folder, jvm) = (self.own_game(site).await?.folder, options(&site.own));
        let wish = wish(server, pack, &folder, &site.own, jvm.as_deref());
        let ready = self.play.game(&wish, loader, tx, cancel).await?;
        Ok(Set(Box::new(ready)))
    }

    async fn way(
        &self,
        id: &Id,
        server: &ServerCard,
        by_link: bool,
    ) -> Result<Option<Way>, NetError> {
        let friend = self.friends.of(&id.host);
        let over_the_link = async {
            let friend = friend.as_ref().ok_or(NetError::Away)?;
            friend.carry(&id.server).await
        };
        let sees = friend.as_ref().filter(|friend| {
            friend
                .servers()
                .borrow()
                .as_ref()
                .is_some_and(|told| told.sees)
        });
        // The one without the other waiting for it: the link is ready where the forward is
        // of no use.
        let forward = forward_of(server, sees.is_some()).filter(|_| !by_link);
        let (forward, carried) = match forward {
            Some(address) => {
                let asks = sees.map(|friend| (&**friend, server));
                tokio::join!(answering(address, asks), over_the_link)
            }
            None => (Err(NoWay::Because("there is none")), over_the_link.await),
        };
        match forward {
            Ok(address) => {
                return Ok(Some(Way {
                    address,
                    door: None,
                    taken: None,
                }));
            }
            Err(NoWay::Another) => {
                tracing::info!("friends are told of another way by now");
                return Ok(None);
            }
            Err(NoWay::Because(why)) => {
                tracing::info!(why, "the game goes over the link and not to a forward")
            }
        }
        // The link may be back by now.
        let carried: Carried = match carried {
            Ok(carried) => carried,
            Err(_) => {
                let friend = self.friends.of(&id.host).ok_or(NetError::Away)?;
                friend.carry(&id.server).await?
            }
        };
        Ok(Some(Way {
            address: ([127, 0, 0, 1], carried.port()).into(),
            taken: carried.taken().first().map(|taken| taken.by.clone()),
            door: Some(Box::new(Mutex::new(carried))),
        }))
    }

    async fn before_start(&self, site: &Site, server: &ServerCard, pack: &Pack, turn: &fit::Turn) {
        // Without the game of the server nothing is to be set, and it is told at its start.
        let Ok(game) = self.own_game(site).await else {
            return;
        };
        let loader = server.loader.as_ref().map(|loader| loader.kind);
        fit::before_start(&game, turn, pack, &server.game, loader).await;
    }

    async fn tidy(&self, had: fit::Had, busy: Box<dyn Fn() -> bool + Send>) {
        let play = self.play.clone();
        // Also a game that the work does not know of yet.
        let busy = move || busy() || play.running().is_some();
        fit::tidy(&self.paths, had, busy, SystemTime::now()).await;
    }

    async fn game_ended(&self) {
        let play = self.play.clone();
        let runs = move |folder: &Path| {
            play.running()
                .is_some_and(|game| same(game.folder(), folder))
        };
        fit::after_games(&self.paths.state, runs).await;
    }

    async fn go(
        &self,
        set: Set,
        to: SocketAddr,
        session: &Session,
        offer: Offer,
    ) -> Result<Box<dyn Runs>> {
        let mut ready = set.0.downcast::<Ready>().map_err(|_| Error::NoVersion)?;
        ready.join(to);
        ready.only_if(offer);
        let running = self.play.go(&ready, session).await?;
        Ok(Box::new(Started::new(running)))
    }

    fn running(&self) -> Option<(PathBuf, Box<dyn Runs>)> {
        let running = self.play.running()?;
        let folder = running.folder().to_path_buf();
        Some((folder, Box::new(Started::new(running))))
    }

    async fn mine(
        &self,
        site: &Site,
        base: Option<Base>,
        pack: Option<Arc<Pack>>,
        change: Change,
        cancel: &CancellationToken,
    ) -> Result<Done> {
        let game = self.own_game(site).await?;
        let mut refused = Vec::new();
        // The copies are there until they are put in.
        let mut _folder = None;
        let change = match change {
            // What was fetched is a copy already, and known.
            Change::Put(place, files) if files.iter().any(|new| new.known.is_none()) => {
                let mut into = tempfile::Builder::new();
                let folder = into.prefix("own-").tempdir_in(&self.paths.tmp);
                let folder = folder.map_err(fit::failed(&self.paths.tmp))?;
                let to = folder.path().to_path_buf();
                _folder = Some(folder);
                let looked = blocking(move || {
                    let looked = files.into_iter().map(|new| {
                        let name = new.name.clone();
                        own::staged(place, &new, &to).map_err(|why| (name, why))
                    });
                    looked.collect::<Vec<_>>()
                });
                let mut good = Vec::new();
                for one in looked.await.ok_or(Error::Closed)? {
                    match one {
                        Ok(one) => good.push(one),
                        Err(why) => refused.push(why),
                    }
                }
                Change::Put(place, self.recognise(good).await)
            }
            change => change,
        };
        let turn = match change {
            // These come once nobody else works in the folder.
            Change::Follow | Change::Put(..) | Change::Back(_) => {
                let turn = cancel.run_until_cancelled(fit::turn(&game.folder)).await;
                Some(turn.ok_or(mcsm_core::Error::Cancelled)?)
            }
            // What else the friend does is not to wait for files that are being fetched.
            _ => fit::turn_now(&game.folder),
        };
        let done = blocking(move || {
            let has = match turn {
                None => own::Turn::Others,
                Some(_) if game.outside.runs(&game.folder) => own::Turn::Runs,
                Some(_) => own::Turn::Ours,
            };
            let (base, pack) = (base.as_ref(), pack.as_deref());
            let done = own::change(&game, base, pack, change, has, &to_bin);
            drop(turn);
            done
        });
        let mut done = done.await.unwrap_or(Err(Error::Closed))?;
        done.refused.splice(0..0, refused);
        Ok(done)
    }

    async fn fetch(
        &self,
        base: &Base,
        place: Place,
        project: &Wanted,
        have: &HashMap<String, There>,
    ) -> Result<Got> {
        let fit: Fit = own::fit_of(place, base);
        let Wanted {
            project,
            slug,
            title,
        } = project;
        let chosen = choose_for_player(&self.modrinth, &fit, place, (project, title), have).await?;
        let versions = match chosen {
            Chosen::These(versions) => versions,
            Chosen::Nothing => return Ok(Got::Nothing),
            Chosen::Clash(project) => return Ok(Got::Clash(project)),
        };
        let mut into = tempfile::Builder::new();
        let folder = into.prefix("own-").tempdir_in(&self.paths.tmp);
        let folder = folder.map_err(fit::failed(&self.paths.tmp))?;
        let mut files = Vec::new();
        for (at, (title, version)) in versions.into_iter().enumerate() {
            let name = version.main_file().map(|file| file.name.clone());
            let name = name.ok_or(mcsm_core::Error::NotContent)?;
            // Two of them can have one name.
            let file = folder.path().join(at.to_string());
            self.download(&version, &file).await?;
            let slug = if at == 0 { slug } else { &version.project };
            files.push(New {
                file,
                name,
                known: Some((title, slug.clone(), version)),
                along: at > 0,
            });
        }
        Ok(Got::Files(files, Box::new(folder)))
    }

    async fn search(&self, query: &Query) -> mcsm_core::Result<Results> {
        self.modrinth.search(query).await
    }

    async fn picture(&self, url: &str) -> mcsm_core::Result<Vec<u8>> {
        let folder = self.paths.cache.join("icons");
        let folder = move || Some(folder.clone());
        self.icons
            .icon(&self.modrinth, &self.http, folder, url)
            .await
    }

    fn downloads(&self) -> Option<PathBuf> {
        downloads_folder()
    }

    async fn log(&self, ran: Ran) -> String {
        blocking(move || logs::read(&ran)).await.unwrap_or_default()
    }

    async fn log_to_send(&self, ran: Ran) -> String {
        let read = blocking(move || logs::to_send(&ran)).await;
        read.unwrap_or_default()
    }

    async fn why_it_failed(&self, ran: Ran) -> Option<Why> {
        blocking(move || logs::why(&ran)).await.flatten()
    }

    async fn free(&self) -> Option<u64> {
        // Where the game files, Java and the cache go, which need not be the drive of
        // what the launcher keeps. One that is not made yet is asked by what it is in.
        let place = self.paths.place.clone();
        let there = place.ancestors().find(|folder| folder.exists());
        let folder = there.unwrap_or(&place).to_path_buf();
        blocking(move || mcsm_core::metrics::drive_free(&folder))
            .await
            .flatten()
    }

    async fn to_bin(&self, site: &Site, mark: Mark, listed: InList) -> Result<()> {
        let game = self.own_game(site).await?;
        send(&game, mark, listed, own_bin, recycle).await
    }

    async fn there(&self, folder: &Path) -> OnDisk {
        let folder = folder.to_path_buf();
        let looked = blocking(move || look_at(&folder)).await;
        looked.unwrap_or(OnDisk::Unread)
    }

    async fn is_there(&self, folder: &Path) -> bool {
        let folder = folder.to_path_buf();
        blocking(move || folder.is_dir()).await == Some(true)
    }

    async fn can_hold(&self, folder: &Path) -> Moved {
        let (folder, minecraft) = (folder.to_path_buf(), self.minecraft.clone());
        let (root, games) = (self.paths.root.clone(), self.paths.games.clone());
        let place = self.paths.place.clone();
        let can = move || {
            // A whole drive is no folder that could be sent to the Recycle Bin.
            let is_one = folder.is_absolute()
                && folder.parent().is_some()
                && std::fs::symlink_metadata(&folder).is_ok_and(|meta| meta.is_dir());
            if !is_one {
                return Moved::No;
            }
            if minecraft.is_some_and(|theirs| is_in(&folder, &theirs)) {
                return Moved::Closed;
            }
            // In the launcher's own folder only what is under `games` is for games:
            // its removal takes the rest.
            let (at, games) = (names(&folder), names(&games));
            let own = at.starts_with(&names(&root)) || at.starts_with(&names(&place));
            if own && !(at.starts_with(&games) && at.len() > games.len()) {
                return Moved::No;
            }
            match std::fs::read_dir(&folder).map(|mut found| found.next().is_none()) {
                Ok(false) => Moved::No,
                Ok(true) if tempfile::tempfile_in(&folder).is_ok() => Moved::Done,
                _ => Moved::Closed,
            }
        };
        blocking(can).await.unwrap_or(Moved::No)
    }

    async fn holds_something(&self, folder: &Path) -> bool {
        let folder = folder.to_path_buf();
        let holds = move || std::fs::read_dir(&folder).is_ok_and(|mut it| it.next().is_some());
        blocking(holds).await == Some(true)
    }

    async fn offline(&self) -> bool {
        net::offline().await
    }

    fn net_changes(&self) -> watch::Receiver<u64> {
        net::changes()
    }

    fn wakes(&self) -> watch::Receiver<u64> {
        net::wakes()
    }

    async fn tells(&self) -> Tells {
        net::tells().await
    }

    fn addresses(&self) -> u64 {
        net::addresses()
    }

    fn clocks(&self) -> (Duration, Duration) {
        net::clocks()
    }

    fn browse(&self, address: &str) {
        // Of the pages that are opened some come from a manager, which were looked
        // through when they came. Whatever they are, only a page is opened.
        if address.starts_with("https://") {
            shell("open", address);
        }
    }

    fn place(&self) -> PathBuf {
        self.paths.place.clone()
    }

    fn open_windows(&self, page: Page) {
        shell(
            "open",
            match page {
                Page::Updates => "ms-settings:windowsupdate",
                Page::Storage => "ms-settings:storagesense",
            },
        );
    }

    fn open_folder(&self, folder: &Path) {
        explore(folder, Path::is_dir, |folder| open("explore", folder));
    }

    async fn open_exactly(&self, folder: &Path) -> bool {
        let is_there = self.is_there(folder).await;
        if is_there {
            shell("explore", &as_folder(folder));
        }
        is_there
    }
}

/// Has Windows show a folder with `open`, or the nearest one above it that `is_there`:
/// one that is not made yet is looked for in the one it comes into. All of it on a
/// thread of its own: a drive that is gone can take long to say so, and whoever asks
/// is the window.
fn explore(
    folder: &Path,
    is_there: impl Fn(&Path) -> bool + Send + 'static,
    open: impl FnOnce(&str) + Send + 'static,
) {
    let folder = folder.to_path_buf();
    std::thread::spawn(move || {
        if let Some(folder) = folder.ancestors().find(|folder| is_there(folder)) {
            open(&as_folder(folder));
        }
    });
}

/// With a stroke at its end, without which Windows takes a program of the same name for
/// what is meant.
fn as_folder(folder: &Path) -> String {
    format!("{}\\", folder.display())
}

/// The address that the game is tried at before the link. One that only the manager has
/// found is not for a server with more ports: those would not go along.
fn forward_of(server: &ServerCard, sees: bool) -> Option<&str> {
    let by_itself = server.forward.as_deref();
    let by_itself = by_itself.filter(|_| sees && server.ports.len() <= 1);
    server.address.as_deref().or(by_itself)
}

/// What keeps the game from an address.
#[derive(Debug)]
enum NoWay {
    /// Friends are told of another way by now.
    Another,
    Because(&'static str),
}

/// Where a server is that answers at its address, or why it is not gone to. All that the
/// name leads to are asked at once, and the first of them in its order that answers is the
/// one. `asks` is whom to ask whether what connects there comes to the server of that card:
/// who says so proves nothing, but where it is denied the game does not go there.
async fn answering(
    address: &str,
    asks: Option<(&Friend, &ServerCard)>,
) -> Result<SocketAddr, NoWay> {
    let whole = match address.rsplit_once(':') {
        Some((host, port)) if !host.is_empty() && port.parse::<u16>().is_ok() => {
            address.to_string()
        }
        _ => format!("{address}:25565"),
    };
    let end = Instant::now() + ANSWERS;
    let answer = async {
        let found = tokio::net::lookup_host(whole).await;
        let mut all = Vec::new();
        for at in found.map_err(|_| NoWay::Because("its name leads nowhere"))? {
            if !all.contains(&at) {
                all.push(at);
            }
        }
        all.truncate(MOST_ADDRESSES);
        let first = first_that_answers(&all).await;
        first.ok_or(NoWay::Because("nobody answers there"))
    };
    let answer = timeout_at(end, answer).await;
    let at = answer.unwrap_or(Err(NoWay::Because("nobody answers there in time")))?;
    let Some((friend, card)) = asks else {
        return Ok(at);
    };
    let comes = comes_in(at, friend, card);
    match timeout_at(end.min(Instant::now() + COMES), comes).await {
        Ok(Ok(None)) => Err(NoWay::Another),
        Ok(Ok(Some(false))) => Err(NoWay::Because(
            "what connects there does not come to the server",
        )),
        // So it was, or nobody can say.
        _ => Ok(at),
    }
}

/// The first of these that answers as a server does. Each has the time that `ping` gives it,
/// and one counts once all before it are out. None of them is asked any more when this
/// returns: a connection that came late could be taken for the game's.
async fn first_that_answers(all: &[SocketAddr]) -> Option<SocketAddr> {
    let mut asked = JoinSet::new();
    for (place, at) in all.iter().copied().enumerate() {
        asked.spawn(async move { (place, ping(at).await.is_ok()) });
    }
    let mut answers = vec![None; all.len()];
    let first = loop {
        // Out of those that are not out.
        let first = answers.iter().position(|answer| *answer != Some(false));
        match first {
            Some(first) if answers[first].is_none() => {}
            first => break first,
        }
        let Some(answer) = asked.join_next().await else {
            break None;
        };
        if let Ok((place, answer)) = answer {
            answers[place] = Some(answer);
        }
    };
    asked.shutdown().await;
    first.map(|first| all[first])
}

/// Whether the manager sees what connects there, see [`Friend::sees`].
async fn comes_in(
    at: SocketAddr,
    friend: &Friend,
    card: &ServerCard,
) -> Result<Option<bool>, NetError> {
    let Some(looks) = friend.sees(card).await? else {
        return Ok(None);
    };
    // Kept until the manager has looked.
    let _there = TcpStream::connect(at)
        .await
        .map_err(|_| NetError::NotThere)?;
    looks.came().await
}

/// Has Windows open something, on a thread of its own as that can take a while.
fn shell(verb: &'static str, what: &str) {
    let what = what.to_string();
    std::thread::spawn(move || open(verb, &what));
}

/// Has Windows open something, and waits for that.
fn open(verb: &str, what: &str) {
    let wide = |text: &str| -> Vec<u16> { text.encode_utf16().chain([0]).collect() };
    let (verb, what) = (wide(verb), wide(what));
    let none: *const u16 = std::ptr::null();
    let how = (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32;
    // SAFETY: both strings end in a zero and outlive the call. What opens a page
    // may want COM, which is begun and ended on this thread alone.
    unsafe {
        let begun = CoInitializeEx(none.cast(), how) >= 0;
        ShellExecuteW(
            std::ptr::null_mut(),
            verb.as_ptr(),
            what.as_ptr(),
            none,
            none,
            SW_SHOWNORMAL,
        );
        if begun {
            CoUninitialize();
        }
    }
}

/// Takes the lock of something no one could have left half done.
pub(crate) fn lock<T>(what: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    what.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::channel;
    use std::thread::current;

    use super::*;
    use crate::fit::Outside;

    const BIN: &str = r"$Recycle.Bin\S-1-5-21-1";

    /// The bin that is beside the folder of a game.
    fn beside(game: &Path) -> std::io::Result<PathBuf> {
        Ok(game.with_file_name(BIN))
    }

    /// A game with a file in it, and a bin beside it that `takes` what it is given.
    fn with_bin(test: impl Fn(&Path, &dyn Fn(&Path) -> Result<()>)) {
        let dir = tempfile::tempdir().unwrap();
        let (game, bin) = (dir.path().join("game"), dir.path().join(BIN));
        std::fs::create_dir(&game).unwrap();
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(game.join("a"), "of the game").unwrap();
        test(&game, &|what: &Path| {
            std::fs::rename(what, bin.join("$R1")).unwrap();
            Ok(())
        });
    }

    fn mark_of(folder: &Path) -> Mark {
        match look_at(folder) {
            OnDisk::Folder(mark) => mark,
            other => panic!("{other:?}"),
        }
    }

    fn never(what: &Path) -> Result<()> {
        panic!("{} went", what.display())
    }

    #[test]
    fn a_folder_that_came_to_the_path_of_another_does_not_go_to_the_bin() {
        with_bin(|game, to_bin| {
            let mark = mark_of(game);
            std::fs::rename(game, game.with_file_name("elsewhere")).unwrap();
            assert_eq!(look_at(game), OnDisk::Nothing);
            assert!(matches!(
                only(game, mark, beside, never),
                Err(Error::OtherFolder)
            ));
            std::fs::create_dir(game).unwrap();
            assert!(matches!(
                only(game, mark, beside, never),
                Err(Error::OtherFolder)
            ));
            // What is in it comes and goes. It is held open, and goes all the same.
            let mark = mark_of(game);
            std::fs::write(game.join("b"), "").unwrap();
            assert!(only(game, mark, beside, to_bin).is_ok());
            assert!(!game.exists());
        });
    }

    #[test]
    fn what_is_no_folder_has_no_mark_and_does_not_go_to_the_bin() {
        with_bin(|game, _| {
            let mark = mark_of(game);
            let real = game.with_file_name("real");
            std::fs::rename(game, &real).unwrap();
            std::fs::write(game, "a file").unwrap();
            assert_eq!(look_at(game), OnDisk::Nothing);
            assert!(matches!(
                only(game, mark, beside, never),
                Err(Error::OtherFolder)
            ));
            std::fs::remove_file(game).unwrap();
            // A junction to the very folder is not that folder.
            let made = std::process::Command::new("cmd")
                .args(["/c", "mklink", "/J"])
                .args([game, &real])
                .output()
                .unwrap();
            assert!(made.status.success());
            assert!(game.join("a").exists());
            assert_eq!(look_at(game), OnDisk::Nothing);
            assert!(matches!(
                only(game, mark, beside, never),
                Err(Error::OtherFolder)
            ));
        });
    }

    #[test]
    fn a_folder_that_cannot_be_looked_at_does_not_go_to_the_bin() {
        // No path of Windows can have this in it.
        let bad = Path::new(r"C:\a<b");
        assert_eq!(look_at(bad), OnDisk::Unread);
        assert!(matches!(
            only(bad, (0, 0, 0), beside, never),
            Err(Error::OtherFolder)
        ));
    }

    /// Something came to the path between the look and the bin, or the bin took nothing.
    #[test]
    fn it_is_told_as_failed_where_the_folder_is_not_in_the_bin_afterwards() {
        with_bin(|game, to_bin| {
            let aside = game.with_file_name("aside");
            let gone = only(game, mark_of(game), beside, |what| {
                std::fs::rename(what, &aside).unwrap();
                std::fs::create_dir(what).unwrap();
                to_bin(what)
            });
            assert!(gone.is_err());
            assert!(aside.join("a").exists());
        });
        with_bin(|game, _| {
            assert!(only(game, mark_of(game), beside, |_| Ok(())).is_err());
            assert!(game.join("a").exists());
        });
        // Folders that are only named like it, one of another user, and the bin itself.
        for other in [
            r"games\$Recycle.Bin\S-1-5-21-1\$R1",
            r"$Recycle.Bin\S-1-5-21-12\$R1",
            r"$Recycle.Bin\$R1",
        ] {
            with_bin(|game, _| {
                let to = game.with_file_name(other);
                std::fs::create_dir_all(to.parent().unwrap()).unwrap();
                let gone = only(game, mark_of(game), beside, |what| {
                    std::fs::rename(what, &to).unwrap();
                    Ok(())
                });
                assert!(gone.is_err(), "{other}");
            });
        }
        // Nothing goes where it cannot be told which bin that is.
        with_bin(|game, _| {
            let unknown = |_: &Path| Err(std::io::ErrorKind::NotFound.into());
            assert!(only(game, mark_of(game), unknown, never).is_err());
        });
    }

    #[test]
    fn the_bin_is_that_of_the_user_at_the_root_of_the_volume() {
        let dir = tempfile::tempdir().unwrap();
        let place = HeldFolder::open(dir.path()).unwrap().unwrap();
        let bin = own_bin(&place.place().unwrap()).unwrap();
        let name = bin.file_name().unwrap().to_string_lossy();
        assert!(name.starts_with("S-1-"), "{}", bin.display());
        let above = bin.parent().unwrap();
        assert!(above.ends_with("$Recycle.Bin"));
        assert!(above.parent().unwrap().parent().is_none());
    }

    /// Hides the server when it is asked for the `at`th time whether a game runs.
    struct Hides {
        at: usize,
        asked: std::sync::atomic::AtomicUsize,
        listed: Arc<std::sync::atomic::AtomicBool>,
    }

    #[async_trait]
    impl Outside for Hides {
        async fn sent_by_manager(
            &self,
            _: [u8; 64],
            _: u64,
        ) -> mcsm_core::Result<Box<dyn tokio::io::AsyncRead + Send + Unpin>> {
            Err(mcsm_core::Error::Offline)
        }

        async fn download(
            &self,
            _: &mcsm_core::http::Artifact,
            _: &Path,
            _: fit::OnBytes<'_>,
            _: &CancellationToken,
        ) -> mcsm_core::Result<()> {
            Err(mcsm_core::Error::Offline)
        }

        fn runs(&self, _: &Path) -> bool {
            use std::sync::atomic::Ordering::SeqCst;
            if self.asked.fetch_add(1, SeqCst) == self.at {
                self.listed.store(false, SeqCst);
            }
            false
        }

        fn free(&self, _: &Path) -> Option<u64> {
            None
        }
    }

    /// Its owner hides it while the folder waits for its turn, while it is looked whose it
    /// is, and during the last work before the bin: each time it stays.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_server_that_is_hidden_on_the_way_to_the_bin_keeps_its_folder() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
        for hidden in ["in its turn", "first look", "last work", "never"] {
            let dir = tempfile::tempdir().unwrap();
            let paths = crate::paths::Paths::under(dir.path());
            paths.make().unwrap();
            let listed = Arc::new(AtomicBool::new(true));
            let at = match hidden {
                "first look" => 0,
                "last work" => 1,
                _ => usize::MAX,
            };
            let hides = Arc::new(Hides {
                at,
                asked: AtomicUsize::new(0),
                listed: listed.clone(),
            });
            let game = Game::of(&paths, &[1; 32], "lab", hides.clone()).unwrap();
            std::fs::create_dir_all(&game.folder).unwrap();
            let pack = Pack {
                list: 1,
                memory_mb: 2048,
                jvm: Vec::new(),
                modpack: None,
                files: Vec::new(),
                left_out: 0,
                left_out_needed: false,
                needed_out: 0,
                unread_out: 0,
            };
            // It was played, so there is something to be done before it goes.
            std::fs::write(game.folder.join("options.txt"), "version:3955\n").unwrap();
            let turn = fit::turn(&game.folder).await;
            fit::before_start(&game, &turn, &pack, "1.21.1", None).await;
            hides.asked.store(0, SeqCst);
            let bin = dir.path().join(BIN);
            std::fs::create_dir_all(&bin).unwrap();
            let (into, told) = (bin.clone(), listed.clone());
            let gone = tokio::spawn({
                let (game, mark) = (game.clone(), mark_of(&game.folder));
                async move {
                    let bin_of = move |_: &Path| Ok(bin.clone());
                    let recycle = move |what: &Path| {
                        std::fs::rename(what, into.join("$R1")).unwrap();
                        Ok(())
                    };
                    let listed = Box::new(move || told.load(SeqCst));
                    send(&game, mark, listed, bin_of, recycle).await
                }
            });
            tokio::time::sleep(Duration::from_millis(100)).await;
            assert!(!gone.is_finished(), "{hidden}");
            if hidden == "in its turn" {
                listed.store(false, SeqCst);
            }
            drop(turn);
            let gone = gone.await.unwrap();
            assert!(hides.asked.load(SeqCst) > 1, "{hidden}");
            let stays = hidden != "never";
            assert_eq!(gone.is_err(), stays, "{hidden}: {gone:?}");
            assert_eq!(game.folder.exists(), stays, "{hidden}");
        }
    }

    /// That Windows takes a folder which is held open meanwhile, and into the bin that is
    /// asked afterwards. What it put there is taken out again, and nothing else.
    #[tokio::test]
    #[ignore = "puts a folder into the real Recycle Bin of this PC"]
    async fn windows_takes_the_folder_of_a_game_to_the_bin_that_is_looked_into() {
        let dir = tempfile::tempdir().unwrap();
        let paths = crate::paths::Paths::under(dir.path());
        paths.make().unwrap();
        let listed = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let hides = Arc::new(Hides {
            at: usize::MAX,
            asked: std::sync::atomic::AtomicUsize::new(0),
            listed,
        });
        let game = Game::of(&paths, &[1; 32], "lab", hides).unwrap();
        std::fs::create_dir_all(game.folder.join("mods")).unwrap();
        std::fs::write(game.folder.join("mods").join("a.jar"), "of the game").unwrap();
        let mark = mark_of(&game.folder);
        let gone = send(&game, mark, Box::new(|| true), own_bin, recycle).await;
        let is_there = game.folder.exists();
        let (name, parent) = (game.folder.file_name().unwrap(), game.folder.parent());
        let all = trash::os_limited::list().unwrap();
        let ours: Vec<_> = all
            .into_iter()
            .filter(|item| item.name == name && Some(&*item.original_parent) == parent)
            .collect();
        println!(
            "{gone:?}, still there: {is_there}, in the bin: {}",
            ours.len()
        );
        let found = ours.len();
        if found == 1 {
            trash::os_limited::purge_all(ours).unwrap();
        }
        gone.unwrap();
        assert!(!is_there);
        assert_eq!(found, 1);
    }

    /// A drive that is gone can take long to say so, and the window stands still until
    /// then: a click asks the disk nothing on its own thread.
    #[test]
    fn a_folder_is_looked_for_and_opened_off_the_thread_that_asks() {
        let (tell, told) = channel();
        let asked = tell.clone();
        let is_there = move |folder: &Path| {
            asked
                .send((current().id(), folder.display().to_string()))
                .unwrap();
            folder == Path::new(r"X:\games")
        };
        let open = move |folder: &str| tell.send((current().id(), folder.to_string())).unwrap();
        explore(Path::new(r"X:\games\lab\mods"), is_there, open);
        let said: Vec<_> = told.iter().collect();
        let folders: Vec<&str> = said.iter().map(|(_, folder)| &**folder).collect();
        let all = [
            r"X:\games\lab\mods",
            r"X:\games\lab",
            r"X:\games",
            r"X:\games\",
        ];
        assert_eq!(folders, all);
        assert!(said.iter().all(|(thread, _)| *thread != current().id()));
    }
}
