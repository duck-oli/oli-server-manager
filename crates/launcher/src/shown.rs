//! What the screens show, all of it: the servers, and for each what is known of its
//! files and what went wrong. [`crate::work::Work`] writes it, the screens read it,
//! and [`crate::line`] tells from it what stands in the way.

use std::{collections::HashMap, path::PathBuf, sync::Arc, time::Duration};

use mcsm_core::{content::There, layout::Layout};
use mcsm_link::{Loader, Pack, Place, Source, State};
use serde::{Deserialize, Serialize};

use crate::{
    account::{Out, Player},
    backend::{Manager, Server},
    fit::{Ask, Plan},
    own::List,
};

/// A server among all there are: ids of two managers can be the same.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Id {
    pub host: [u8; 32],
    pub server: String,
}

impl Id {
    /// What tells a server from all others, as one word: in the id of a part of the
    /// window, and in the order that is kept.
    pub fn key(&self) -> String {
        format!("{}-{}", host_word(&self.host), self.server)
    }

    pub fn from_key(key: &str) -> Option<Id> {
        let (host, server) = key.split_once('-')?;
        Some(Id {
            host: host_of_word(host)?,
            server: server.to_string(),
        })
    }
}

pub(crate) fn host_word(host: &[u8; 32]) -> String {
    host.iter().map(|byte| format!("{byte:02x}")).collect()
}

pub(crate) fn host_of_word(word: &str) -> Option<[u8; 32]> {
    let digits = word.as_bytes();
    if digits.len() != 64 || !digits.iter().all(u8::is_ascii_hexdigit) {
        return None;
    }
    let mut host = [0; 32];
    for (at, byte) in host.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&word[at * 2..at * 2 + 2], 16).ok()?;
    }
    Some(host)
}

/// What the friend set for a server in place of what its manager recommends.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Own {
    pub memory_mb: Option<u32>,
    /// As it was typed.
    pub jvm: Option<String>,
    /// What the game may be without and the friend turned off.
    pub off: Vec<(Place, String)>,
    /// In place of the folder of the launcher's own.
    pub folder: Option<PathBuf>,
    /// The friend took the server out of the list.
    pub hidden: bool,
}

impl Own {
    pub fn is_off(&self, place: Place, name: &str) -> bool {
        self.off.iter().any(|(at, off)| *at == place && off == name)
    }
}

/// How it stands with the account.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Login {
    In,
    /// The page is open in the browser.
    Asking,
    /// Whether the account is still let in is being asked.
    Checking,
    /// `None` where nobody has tried.
    Out(Option<Out>),
}

/// How it stands with a newer launcher.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Update {
    /// The launcher cannot update itself.
    #[default]
    Never,
    /// Nobody has looked yet, or it could not be told.
    Unknown,
    Looking,
    /// The friend asked for a look, which did not work.
    NotFound,
    /// This one is the newest that is known.
    Newest,
    New(String),
    /// With nothing in all while its size is not known.
    Fetching(String, Bytes),
    /// It is there, and takes this one's place once nothing holds it.
    Fetched(String),
    Failed(String),
    Done(String),
}

/// How far a download is.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Bytes {
    pub done: u64,
    /// 0 while it is not known.
    pub total: u64,
    pub left: Option<Duration>,
}

/// What is done now, for one server at a time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Doing {
    pub id: Id,
    pub step: Step,
    /// Whether the game is started at the end of it.
    pub plays: bool,
    /// The game was started, and goes through the launcher to the server.
    pub by_door: bool,
    /// The game was started long ago for that, and is not seen yet.
    pub slow: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Checking,
    Fetching(Bytes),
    /// The loader is made, and the game laid out.
    Preparing,
    /// The game is being started: from here on it is not stopped any more.
    Starting,
}

/// The game that runs.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Playing {
    /// `None` if it is of no server that is known.
    pub id: Option<Id>,
    /// It goes through the launcher to the server, and ends with it.
    pub by_door: bool,
    /// The game says that it did not get in.
    pub shut_out: bool,
    /// Another program holds a port of a mod: its name, if Windows tells it.
    pub taken: Option<Option<String>>,
}

/// What is known of the files of a server.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Files {
    #[default]
    Unknown,
    Known(Known),
    /// They could not be looked at.
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Known {
    /// Shared, as all that is as long as a list: each word of progress copies what is
    /// shown.
    pub plan: Arc<Plan>,
    /// What the game itself, its loader and its Java still take. `None` until it is
    /// known.
    pub game_bytes: Option<u64>,
}

/// What the friend agrees to by [받고 플레이]: what was shown of it when it was pressed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Consent {
    pub id: Id,
    /// The link of the manager, see [`Shown::links`].
    pub link: u64,
    /// The number of the list.
    pub list: u64,
    /// The hashes of the files of the owner's own.
    pub from_host: Vec<[u8; 64]>,
    /// What the friend turned off.
    pub off: Vec<(Place, String)>,
    /// The files of the game itself are in the size that was shown: not while a game
    /// runs, when they cannot be had.
    pub game: bool,
}

impl Consent {
    /// Whether what is asked for `now` was agreed to by this. That a server is new holds
    /// for the list that was shown. Of the game itself no more comes than was agreed to,
    /// which the work sees to.
    pub fn covers(&self, now: &Consent, is_new: bool) -> bool {
        (&self.id, self.link, &self.off) == (&now.id, now.link, &now.off)
            && (!is_new || self.list == now.list)
            && now.from_host.iter().all(|one| self.from_host.contains(one))
    }
}

/// The version of a game and its loader.
pub type Base = (String, Option<Loader>);

/// What went wrong the last time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Failed {
    /// The files did not come to their end.
    Broken(Bytes),
    /// How much room is lacking.
    Disk(Option<u64>),
    /// Modrinth has the file of this name no more, which the list of this number has.
    Gone(String, u64),
    /// Something is not what it should be. It can be tried again.
    Files,
    /// The game itself, its loader or its Java could not be made ready. It is nothing of
    /// the server's.
    Game,
    /// Another program holds a file, such as a virus scanner.
    Blocked,
    LoaderTooOld,
    /// This file is in the way.
    Differs(PathBuf),
    Folder,
    /// The name of the Windows user is in the folder of the launcher, and Java cannot be
    /// told it.
    UserName,
    /// The folder of the game is in that of another server or of the official launcher.
    FolderTaken,
    TooLong,
    GameOpen,
    Away,
    /// The server was not reached, though its manager is there.
    Way,
    Crash,
    /// The game ended so, as its picture could not be drawn.
    Graphics,
    /// The game ended so, as there was too little memory.
    Memory,
    ShutOut,
}

/// What a friend has to download from a page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hand {
    pub sha512: [u8; 64],
    pub stage: Stage,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Stage {
    /// The page was opened.
    Waiting,
    /// This file is the one.
    Came(PathBuf),
    /// Nothing came, or something else.
    Missing,
    /// The file that the friend picked is another.
    Wrong,
    /// This file is the one, and could not be written to where it is kept.
    NotStored(PathBuf),
}

impl Stage {
    /// The right file, where there is one.
    pub fn file(&self) -> Option<&PathBuf> {
        match self {
            Stage::Came(file) | Stage::NotStored(file) => Some(file),
            Stage::Waiting | Stage::Missing | Stage::Wrong => None,
        }
    }
}

/// What is known of a server beyond what its manager says.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Of {
    pub own: Own,
    /// Its files were fitted once.
    pub fitted: bool,
    /// Its list, as it came last.
    pub pack: Option<Arc<Pack>>,
    pub files: Files,
    pub failed: Option<Failed>,
    pub left_out: Option<LeftOut>,
    pub hand: Option<Hand>,
    /// Where its game is.
    pub folder: PathBuf,
    /// Whether it was there when it was looked for last. `None` where it was not yet.
    pub there: Option<bool>,
    /// What the friend put in.
    pub mine: Arc<List>,
    /// The project of Modrinth's that is being put in.
    pub adding: Option<String>,
    /// What a game takes beside the files of the server, and which one that is.
    pub sized: Option<(Base, u64)>,
    /// How many times another folder is being looked at for its game just now.
    pub moves: usize,
}

/// What the game goes without, as Modrinth has it no more. Told until the next press, and
/// not again for the same files of the same list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeftOut {
    /// The names of the files, one at least.
    pub files: Vec<String>,
    pub list: u64,
    pub told: bool,
}

/// Something that is told once.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notice {
    /// Larger than that of the one before.
    pub number: u64,
    /// Empty where only the window comes to the front, whose page tells the rest.
    pub text: String,
    /// The window comes to the front with it.
    pub front: bool,
    /// The server or home that is opened with it.
    pub open: Option<Goto>,
    /// What it tells of can be taken back once, by this number.
    pub back: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Goto {
    Home,
    Server(Id),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Shown {
    /// Without the servers the friend took out.
    pub managers: Vec<Manager>,
    /// The order of the servers and their folders, by [`Id::key`], as it is kept: also
    /// with those that are not shown now, and without those that are new.
    pub order: Layout,
    /// A number for the link of each manager that was put in since the start.
    pub links: HashMap<[u8; 32], u64>,
    /// The list that was kept could not be read.
    pub set_aside: bool,
    /// A window lies over the page. Only the app itself knows.
    pub covered: bool,
    /// Something is typed that is not kept yet. Only the app itself knows.
    pub typed: bool,
    /// This PC is on no net.
    pub offline: bool,
    pub player: Option<Player>,
    pub login: Login,
    /// The page that helps was opened, and signing in anew comes next.
    pub helped: bool,
    pub update: Update,
    pub doing: Option<Doing>,
    pub playing: Option<Playing>,
    /// How much is still written that must not be cut off, by work that may be over by
    /// what else is shown.
    pub writes: u32,
    pub of: HashMap<Id, Of>,
    /// The server that was played on last.
    pub last: Option<Id>,
    /// What was fetched and is not looked at yet.
    pub fetched: Vec<Id>,
    /// The last few.
    pub notices: Vec<Notice>,
    /// The folders of these servers were others than the friend was asked about: they are
    /// asked anew. Each number is larger than all before.
    pub asks_anew: Vec<(u64, Id)>,
    /// The memory of this PC.
    pub memory_mb: u32,
    /// The notice that the launcher stays was given once.
    pub told_tray: bool,
    /// The one folder of the launcher, where the game files are.
    pub place: PathBuf,
}

impl Default for Shown {
    fn default() -> Shown {
        Shown {
            managers: Vec::new(),
            order: Layout::default(),
            links: HashMap::new(),
            set_aside: false,
            covered: false,
            typed: false,
            offline: false,
            player: None,
            login: Login::Out(None),
            helped: false,
            update: Update::Never,
            doing: None,
            playing: None,
            writes: 0,
            of: HashMap::new(),
            last: None,
            fetched: Vec::new(),
            notices: Vec::new(),
            asks_anew: Vec::new(),
            memory_mb: 0,
            told_tray: false,
            place: PathBuf::new(),
        }
    }
}

impl Shown {
    /// All servers in their order, each with its manager.
    pub fn servers(&self) -> impl Iterator<Item = (Id, &Manager, &Server)> {
        self.managers.iter().flat_map(|manager| {
            let host = manager.host;
            manager.servers.iter().map(move |server| {
                let server_id = server.id.clone();
                let id = Id {
                    host,
                    server: server_id,
                };
                (id, manager, server)
            })
        })
    }

    /// The order as it is shown, with all servers of the list and no other.
    pub fn layout(&self) -> Layout {
        let listed: Vec<String> = self.servers().map(|(id, ..)| id.key()).collect();
        let mut layout = self.order.clone();
        layout.fit(&listed);
        layout
    }

    pub fn find(&self, id: &Id) -> Option<(&Manager, &Server)> {
        let manager = self.managers.iter().find(|one| one.host == id.host)?;
        let server = manager.servers.iter().find(|one| one.id == id.server)?;
        Some((manager, server))
    }

    pub fn name(&self, id: &Id) -> &str {
        self.find(id).map_or("", |(_, server)| &server.name)
    }

    pub fn state(&self, id: &Id) -> Option<State> {
        let (_, server) = self.find(id)?;
        server.card.as_ref().map(|card| card.state)
    }

    pub fn link(&self, id: &Id) -> u64 {
        self.links.get(&id.host).copied().unwrap_or(0)
    }

    /// What a press of [받고 플레이] agrees to now.
    pub fn consent(&self, id: &Id) -> Option<Consent> {
        let of = self.of.get(id)?;
        let Files::Known(known) = &of.files else {
            return None;
        };
        Some(Consent {
            id: id.clone(),
            link: self.link(id),
            list: of.pack.as_ref()?.list,
            from_host: known.plan.from_host.clone(),
            off: of.own.off.clone(),
            game: self.playing.is_none(),
        })
    }

    /// The server to which a game goes through the launcher, also before its window is
    /// there: its way is cut when the launcher ends.
    pub fn carried(&self) -> Option<&Id> {
        let doing = self.doing.as_ref().filter(|doing| doing.by_door);
        let playing = self.playing.as_ref().filter(|playing| playing.by_door);
        let playing = playing.and_then(|playing| playing.id.as_ref());
        playing.or(doing.map(|doing| &doing.id))
    }

    pub fn plays(&self, id: &Id) -> bool {
        let playing = self.playing.as_ref();
        playing.is_some_and(|one| one.id.as_ref() == Some(id))
    }

    pub fn does(&self, id: &Id) -> bool {
        self.doing.as_ref().is_some_and(|one| one.id == *id)
    }
}

impl Of {
    /// The projects that the game surely starts with, for what needs them. Another version takes
    /// the place of none of them.
    pub fn used(&self, place: Place) -> HashMap<String, There> {
        let there = |version: Option<&String>| There {
            version: version.cloned(),
            gives_way: false,
        };
        let files = self.pack.iter().flat_map(|pack| &pack.files);
        let files = files.filter(|file| file.place == place && !self.own.is_off(place, &file.name));
        let of_server = files.filter_map(|file| match &file.from {
            Source::Modrinth {
                project, version, ..
            } => Some((project.clone(), there(Some(version)))),
            _ => None,
        });
        let mine = self
            .mine
            .of(place)
            .filter(|one| one.on && one.bad.is_none() && one.doubt.is_none())
            .filter(|_| !self.mine.is_all_off(place));
        let mine = mine.filter_map(|one| {
            let project = one.project.as_ref()?;
            Some((project.id.clone(), there(project.version.as_ref())))
        });
        // The server's goes before.
        mine.chain(of_server).collect()
    }

    /// The projects of Modrinth's that the server or the friend has here, with their
    /// titles.
    pub fn projects(&self, place: Place) -> HashMap<String, String> {
        let files = self.pack.iter().flat_map(|pack| &pack.files);
        let of_server =
            files
                .filter(|file| file.place == place)
                .filter_map(|file| match &file.from {
                    Source::Modrinth { project, .. } => Some((project.clone(), file.title.clone())),
                    _ => None,
                });
        let mine = self.mine.of(place);
        let mine =
            mine.filter_map(|one| Some((one.project.as_ref()?.id.clone(), one.title.clone())));
        of_server.chain(mine).collect()
    }
}

impl Known {
    /// Whether the friend is asked first.
    pub fn asks(&self) -> bool {
        self.plan.ask != Ask::Nothing
    }
}
