//! What the friend puts into the game of a server beside what the server has: mods,
//! resource packs and shaders of their own.
//!
//! All in the folders of the game that the app did not lay is the friend's (see
//! [`crate::fit`]). A file that is off is one whose name ends in `.disabled`, as in the
//! server manager. What cannot be read off the folder is noted in `state\mine`: that all
//! are off at once, which of them the app holds off though the friend has them on, where
//! a file came from, and what is still to be done.
//!
//! What the friend changes is noted first, for the very file it was asked for, and the
//! folder follows as soon as nothing works in it and no game runs from it ([`follow`]):
//! one rule for all of it. Whatever breaks off is gone on with the next time. Nothing
//! ever goes over a file that is there, and what is taken out goes to the Recycle Bin.

use std::{
    collections::{HashMap, HashSet},
    fs::Metadata,
    io::ErrorKind,
    path::{Path, PathBuf},
    sync::{
        Arc, LazyLock, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

use mcsm_core::{
    Error as CoreError,
    content::{
        Fit, Kind, Sha512, any_fits,
        facts::{Facts, facts_of},
        modrinth::Version,
        read_file, sha512_of,
    },
    friends::{calls_server_only, loaders_for},
    store::{read_up_to, write_atomic},
};
use mcsm_link::{Loader, LoaderKind, Pack, Place, ServerCard, is_file_name};
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;
use zip::ZipArchive;

use crate::{
    Result,
    count::{Does, count},
    fit::{self, Entry, Game, copy_new, failed, folder_of, is_link, key, listing, written},
    hands::lock,
    line::with,
    loaders::rename_new,
    shown::Base,
};

pub const PLACES: [Place; 3] = [Place::Mod, Place::ResourcePack, Place::Shader];
const OFF: &str = ".disabled";
/// The folder of the notes among the records, and in it that of what was taken out last.
const NOTES: &str = "mine";
const KEPT: &str = "kept";
const SCHEMA: u32 = 1;
const MAX_NOTES: u64 = 16 << 20;
/// How many names are tried for a file whose own is taken.
const OTHER_NAMES: u32 = 99;
/// How many files are remembered for what they say of themselves.
const MAX_FACTS: usize = 5000;

/// Held while the notes are read and written.
static WRITING: Mutex<()> = Mutex::new(());
/// The number of the last list that was made.
static LISTS: AtomicU64 = AtomicU64::new(0);

/// A file of the friend's own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mine {
    pub at: At,
    pub place: Place,
    /// As it is called while it is on.
    pub name: String,
    pub title: String,
    pub number: Option<String>,
    /// The project of Modrinth's it is of.
    pub project: Option<Project>,
    /// Whether the friend has it on, whatever all of them are.
    pub on: bool,
    pub bad: Option<Bad>,
    /// It may not work.
    pub doubt: Option<Doubt>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Project {
    pub id: String,
    pub slug: String,
    /// The number of its version.
    #[serde(default)]
    pub version: Option<String>,
}

/// One very file: what is asked for it is done to no other that has its name by then.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct At {
    place: Place,
    /// As it is called while it is on.
    name: String,
    /// It is called as one that is off.
    off: bool,
    stamp: Stamp,
}

impl At {
    /// A file as `--demo` and tests tell of it.
    pub fn new(place: Place, name: &str) -> At {
        At {
            place,
            name: name.into(),
            off: false,
            stamp: Stamp::default(),
        }
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// Whether both are of one file, which may have been turned on or off between them.
    pub(crate) fn is_same_file(&self, other: &At) -> bool {
        other.is_of(self.place, &self.name, self.stamp)
    }

    /// What tells it from another of its name.
    pub(crate) fn mark(&self) -> String {
        format!("{}.{}", self.stamp.size, self.stamp.written)
    }

    /// Whether that is the file, on or off.
    fn is_of(&self, place: Place, name: &str, stamp: Stamp) -> bool {
        self.place == place && self.stamp == stamp && key(&self.name) == key(name)
    }
}

/// Why a file cannot be used on this server. It is off while that is so.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Bad {
    /// The server has the same mod.
    Server,
    /// It is for this loader.
    Loader(&'static str),
    /// It is for a loader a friend need not know the name of.
    OtherLoader,
    /// Only a server uses it.
    ServerOnly,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Doubt {
    /// It is for this version of the game.
    Game(String),
    /// It does not say what it is.
    Untold,
}

impl Mine {
    /// What stands in the way of it, if anything.
    pub fn reason(&self) -> Option<String> {
        Some(match (&self.bad, &self.doubt) {
            (Some(Bad::Server), _) => "서버에 이미 있습니다".into(),
            (Some(Bad::Loader(name)), _) => format!("{name}용이라 쓸 수 없습니다"),
            (Some(Bad::OtherLoader), _) => "이 서버에 맞지 않아 쓸 수 없습니다".into(),
            (Some(Bad::ServerOnly), _) => "서버용이라 쓸 수 없습니다".into(),
            (None, Some(Doubt::Game(game))) => format!("{game}용이라 켜지지 않을 수 있습니다"),
            (None, Some(Doubt::Untold)) => "켜지지 않을 수 있습니다".into(),
            (None, None) => return None,
        })
    }
}

/// All that the friend has of their own for a server.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct List {
    /// Larger than that of any list that was made before.
    pub number: u64,
    /// By their titles.
    pub files: Vec<Mine>,
    /// Where all are off at once.
    pub all_off: Vec<Place>,
}

impl List {
    pub fn of(&self, place: Place) -> impl Iterator<Item = &Mine> {
        self.files.iter().filter(move |file| file.place == place)
    }

    pub fn is_all_off(&self, place: Place) -> bool {
        self.all_off.contains(&place)
    }

    /// Whether the game starts with a mod of the friend's.
    pub fn has_mods_on(&self) -> bool {
        let mut mods = self.of(Place::Mod);
        !self.is_all_off(Place::Mod) && mods.any(|one| one.on && one.bad.is_none())
    }

    /// The server as its game is made: for one without a loader the mods of the friend's
    /// run with Fabric.
    pub fn dress(&self, card: &ServerCard) -> ServerCard {
        let mut card = card.clone();
        if card.loader.is_none() && self.has_mods_on() {
            card.loader = Some(Loader {
                kind: LoaderKind::Fabric,
                version: None,
            });
        }
        card
    }
}

/// A file that is to be put in.
#[derive(Debug, Clone)]
pub struct New {
    pub file: PathBuf,
    pub name: String,
    /// The version of Modrinth's it is, with the title and the slug of its project.
    pub known: Option<(String, String, Version)>,
    /// It comes with another that needs it.
    pub along: bool,
}

/// What the friend wants to be done.
#[derive(Debug, Clone)]
pub enum Change {
    /// Nothing: what is still to be done is done if that can be now.
    Look,
    /// The same, once nobody else works in the folder.
    Follow,
    Turn(At, bool),
    All(Place, bool),
    Put(Place, Vec<New>),
    TakeOut(At),
    Back(Undo),
}

/// How a change is taken back.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Undo {
    /// What was put in goes, if it is still that file.
    added: Vec<At>,
    /// What was turned on goes off.
    turned: Vec<At>,
    /// What went comes back.
    gone: Vec<Gone>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Gone {
    at: At,
    title: String,
    on: bool,
    note: Option<Note>,
    /// The copy that is kept for it.
    kept: PathBuf,
}

/// By this a file is known again.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Stamp {
    size: u64,
    written: i64,
}

impl Stamp {
    fn of(meta: &Metadata) -> Stamp {
        Stamp {
            size: meta.len(),
            written: written(meta),
        }
    }
}

/// Why a file was not put in or taken out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Why {
    NotOne(Place),
    Damaged,
    /// It is there.
    There,
    /// Another file has its name by now.
    Changed,
    /// What needs it does not do with the version that is there.
    Clash,
    /// It comes with another, and cannot be used.
    Unfit,
    Room,
    Bin,
    Other,
}

/// What came of a change.
#[derive(Debug, Clone, Default)]
pub struct Done {
    pub list: List,
    /// Something is still to be done, once the game has ended.
    pub waits: bool,
    /// Something was turned, named or taken away by it.
    pub moved: bool,
    /// What was put in, and what came along with it, by their titles.
    pub put: Vec<Mine>,
    pub along: Vec<String>,
    pub out: Vec<String>,
    /// What went for what was put in.
    pub over: Vec<String>,
    /// The mods of the friend's that the game would load now.
    pub still_on: Vec<String>,
    pub refused: Vec<(String, Why)>,
    pub undo: Option<Undo>,
}

impl Done {
    /// What is told of it. Nothing where the list shows it all.
    pub fn said(&self) -> Option<String> {
        let mut said = Vec::new();
        let reasons = self.put.iter().filter_map(|one| {
            let reason = one.reason()?;
            Some(format!("{}: {reason}", one.title))
        });
        match (&self.put[..], &self.along[..]) {
            ([], _) => {}
            ([one], _) if one.reason().is_some() => {}
            ([one], []) if !self.over.is_empty() => said.push(format!(
                "{} 새 파일로 바꿨습니다",
                with(&one.title, "을", "를")
            )),
            ([one], []) => said.push(format!("{} 넣었습니다", with(&one.title, "을", "를"))),
            ([one], along) => said.push(format!(
                "{} 함께 필요한 {}도 넣었습니다",
                with(&one.title, "과", "와"),
                along.join(", ")
            )),
            (many, _) => said.push(format!("{}개를 넣었습니다", many.len())),
        }
        // What is not told by the line above.
        if !self.over.is_empty() && (self.put.len() > 1 || !self.along.is_empty()) {
            let over = self.over.join(", ");
            said.push(format!("{} 새 파일로 바꿨습니다", with(&over, "을", "를")));
        }
        said.extend(reasons);
        if let [one] = &self.out[..] {
            said.push(format!("{} 뺐습니다", with(one, "을", "를")));
        }
        said.extend(self.refused.iter().map(|(name, why)| match why {
            Why::NotOne(Place::Mod) => format!("{name}: 모드 파일이 아닙니다"),
            Why::NotOne(Place::ResourcePack) => format!("{name}: 리소스팩 파일이 아닙니다"),
            Why::NotOne(Place::Shader) => format!("{name}: 셰이더 파일이 아닙니다"),
            Why::Damaged => format!("{name}: 파일이 손상되었습니다"),
            Why::There => format!("{name}: 이미 있습니다"),
            Why::Changed => format!("{name}: 다른 파일이 있어 그대로 두었습니다"),
            Why::Clash => format!("{name}: 다른 버전이 있습니다"),
            Why::Unfit => format!("{name}: 이 서버에 맞는 것이 없습니다"),
            Why::Room => format!("{name}: 디스크 공간이 모자랍니다"),
            Why::Bin => format!("{name}: 휴지통으로 보내지 못했습니다"),
            Why::Other => format!("{name}: 넣지 못했습니다"),
        }));
        (!said.is_empty()).then(|| said.join(". "))
    }
}

// The notes.

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Note {
    place: Place,
    name: String,
    stamp: Stamp,
    title: String,
    number: Option<String>,
    project: Option<Project>,
    /// As Modrinth says it of the version.
    loaders: Vec<String>,
    games: Vec<String>,
    server_only: bool,
}

impl Note {
    fn is_of(&self, one: &Found) -> bool {
        self.place == one.place && self.stamp == one.stamp && key(&self.name) == key(&one.name)
    }
}

/// What is still to be, or was done, with one file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Wish {
    at: At,
    /// Whether the friend has it on. One that is off though is held off by the app.
    on: bool,
    /// The folder is so.
    done: bool,
}

/// A file that is to go.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Out {
    at: At,
    /// Only if all of these are there, which came for it.
    only_with: Vec<At>,
}

/// A copy in the folder under a name that nothing is loaded by, and what it becomes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Part {
    place: Place,
    name: String,
    /// `None` until all of it is there.
    to: Option<At>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
struct Notes {
    schema: u32,
    manager: String,
    server: String,
    files: Vec<Note>,
    all_off: Vec<Place>,
    /// Of what the friend or the app turned here, and of nothing else.
    wishes: Vec<Wish>,
    out: Vec<Out>,
    parts: Vec<Part>,
}

impl Notes {
    fn wish(&mut self, at: At, on: bool) {
        self.wishes.retain(|one| one.at != at);
        self.wishes.push(Wish {
            at,
            on,
            done: false,
        });
    }
}

fn file_of(game: &Game) -> PathBuf {
    let folder = game.state.join(NOTES);
    folder.join(format!("{}.json", game.name))
}

fn manager_of(game: &Game) -> String {
    game.manager
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// What cannot be read counts as nothing: then all is as the folder has it.
fn read_notes(game: &Game) -> Notes {
    let whose = manager_of(game);
    let bytes = read_up_to(&file_of(game), MAX_NOTES).ok();
    let read = bytes.and_then(|bytes| serde_json::from_slice::<Notes>(&bytes).ok());
    let is_its = |notes: &Notes| {
        notes.schema == SCHEMA && notes.manager == whose && notes.server == game.server
    };
    read.filter(is_its).unwrap_or_else(|| Notes {
        schema: SCHEMA,
        manager: manager_of(game),
        server: game.server.clone(),
        ..Notes::default()
    })
}

fn write_notes(game: &Game, notes: &Notes) -> Result<()> {
    count(Does::Writes, &file_of(game));
    let folder = game.state.join(NOTES);
    std::fs::create_dir_all(&folder).map_err(failed(&folder))?;
    let bytes = serde_json::to_vec(notes).map_err(|_| crate::Error::NotWritten)?;
    write_atomic(&file_of(game), &bytes)?;
    step();
    Ok(())
}

/// A resource pack of the friend's that is on.
pub(crate) struct PackOn {
    /// The name of its file.
    pub(crate) name: String,
    /// The project of Modrinth's it is of.
    pub(crate) project: Option<String>,
    /// Another for each other file under that name.
    pub(crate) which: String,
}

/// The resource packs that were put in here and are on. One that the friend laid there
/// themselves they switch on in the game.
pub(crate) fn packs_on(game: &Game) -> Result<Vec<PackOn>> {
    let notes = read_notes(game);
    let found = look_at(game, &fit::laid(game)?, &[Place::ResourcePack])?;
    let on = found.into_iter().filter(|one| one.is_on);
    let packs = on.filter_map(|one| {
        let note = notes.files.iter().find(|note| note.is_of(&one))?;
        Some(PackOn {
            project: note.project.as_ref().map(|project| project.id.clone()),
            which: format!("{}-{}", one.stamp.size, one.stamp.written),
            name: one.name,
        })
    });
    Ok(packs.collect())
}

/// Forgets what was noted of a game whose folder went.
pub(crate) fn forget(game: &Game) {
    let _one = lock(&WRITING);
    if let Err(error) = std::fs::remove_file(file_of(game))
        && error.kind() != ErrorKind::NotFound
    {
        tracing::warn!("the notes of a game stay: {:?}", error.kind());
    }
}

/// Removes the copies that were kept to take something back by. They are of no use after
/// the launcher has ended.
pub(crate) fn drop_kept(state: &Path) {
    let folder = state.join(NOTES).join(KEPT);
    let is_ours = std::fs::symlink_metadata(&folder).is_ok_and(|meta| !is_link(&meta));
    if is_ours && std::fs::remove_dir_all(&folder).is_err() {
        tracing::warn!("what was kept to be put back stays");
    }
}

/// The places of the files that are off by what was done here, as Windows compares names.
/// None of them says that the friend does without a mod of the server's.
pub(crate) fn off_here(game: &Game) -> HashSet<String> {
    let notes = read_notes(game);
    let files = notes.files.into_iter();
    let files = files.map(|note| (note.place, note.name, note.stamp));
    let wishes = notes.wishes.into_iter().map(|wish| wish.at);
    let wishes = wishes.map(|at| (at.place, at.name, at.stamp));
    files
        .chain(wishes)
        .map(|(place, name, stamp)| (format!("{}/{name}{OFF}", folder_of(place)), stamp))
        .filter(|(at, stamp)| {
            // Another file under that name is nothing of the app's.
            let meta = std::fs::symlink_metadata(game.folder.join(at));
            meta.is_ok_and(|meta| Stamp::of(&meta) == *stamp)
        })
        .map(|(at, _)| key(&at))
        .collect()
}

// The folder.

/// A file of the friend's in the folder of the game.
struct Found {
    place: Place,
    name: String,
    /// What it was called before the app turned it off, as the server has it.
    was: Option<String>,
    is_on: bool,
    path: PathBuf,
    stamp: Stamp,
}

impl Found {
    fn at(&self) -> At {
        At {
            place: self.place,
            name: self.name.clone(),
            off: !self.is_on,
            stamp: self.stamp,
        }
    }
}

/// The very file, also if it was turned on or off since.
fn find<'a>(found: &'a [Found], at: &At) -> Option<&'a Found> {
    let is_it = |one: &&Found| at.is_of(one.place, &one.name, one.stamp);
    let as_named = found.iter().filter(is_it).find(|one| one.is_on != at.off);
    as_named.or_else(|| found.iter().find(is_it))
}

/// Whether another file has the name of this one by now.
fn is_another(found: &[Found], at: &At) -> bool {
    let has_name = |one: &Found| {
        one.place == at.place && one.is_on != at.off && key(&one.name) == key(&at.name)
    };
    find(found, at).is_none() && found.iter().any(has_name)
}

/// What is noted of one of the files that were found.
fn wish_of<'a>(notes: &'a Notes, found: &[Found], one: &Found) -> Option<&'a Wish> {
    let mut wishes = notes.wishes.iter();
    wishes.find(|wish| find(found, &wish.at).is_some_and(|it| std::ptr::eq(it, one)))
}

/// `name` without the ending of a file that is off.
fn without_off(name: &str) -> Option<&str> {
    let at = name.len().checked_sub(OFF.len())?;
    let ends = name.get(at..)?.eq_ignore_ascii_case(OFF);
    ends.then(|| &name[..at])
}

pub(crate) fn is_named_as(place: Place, name: &str) -> bool {
    let ending = match place {
        Place::Mod => ".jar",
        Place::ResourcePack | Place::Shader => ".zip",
    };
    let at = name.len().checked_sub(ending.len());
    let end = at.filter(|at| *at > 0).and_then(|at| name.get(at..));
    end.is_some_and(|end| end.eq_ignore_ascii_case(ending))
}

fn look(game: &Game, laid: &fit::Laid) -> Result<Vec<Found>> {
    look_at(game, laid, &PLACES)
}

fn look_at(game: &Game, laid: &fit::Laid, places: &[Place]) -> Result<Vec<Found>> {
    let mut all = Vec::new();
    for &place in places {
        let folder = folder_of(place);
        let dir = game.folder.join(folder);
        let mut found = Vec::new();
        for entry in listing(&dir)?.into_values().filter(Entry::is_file) {
            let at = key(&format!("{folder}/{}", entry.name));
            if laid.ours.contains(&at) {
                continue;
            }
            let was = laid.turned_off.get(&at);
            let off = without_off(&entry.name);
            let name = off.unwrap_or(&entry.name).to_string();
            if was.is_none() && !is_named_as(place, &name) {
                continue;
            }
            let was = was.and_then(|was| was.rsplit('/').next());
            found.push(Found {
                place,
                was: was.map(str::to_string),
                is_on: off.is_none(),
                path: dir.join(&entry.name),
                stamp: Stamp::of(&entry.meta),
                name,
            });
        }
        // Of two of one name first the one that is on.
        found.sort_by_key(|one| !one.is_on);
        all.extend(found);
    }
    Ok(all)
}

type FactsOf = HashMap<PathBuf, (Stamp, Arc<Facts>)>;

fn facts(found: &Found) -> Arc<Facts> {
    match found.place {
        Place::Mod => read_once(&found.path, found.stamp),
        _ => Arc::default(),
    }
}

/// What the mod at `path` says of itself.
pub(crate) fn facts_at(path: &Path) -> Option<Arc<Facts>> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    Some(read_once(path, Stamp::of(&meta)))
}

/// What a mod says of itself. Read once as long as the file is the same.
fn read_once(path: &Path, stamp: Stamp) -> Arc<Facts> {
    static READ: LazyLock<Mutex<FactsOf>> = LazyLock::new(Mutex::default);
    if let Some((known, facts)) = lock(&READ).get(path)
        && *known == stamp
    {
        return facts.clone();
    }
    count(Does::Opens, path);
    let facts = match facts_of(path) {
        Ok(facts) => Arc::new(facts),
        // Something can hold it for now: it is asked again.
        Err(CoreError::Io { .. }) => return Arc::default(),
        Err(_) => Arc::default(),
    };
    let mut read = lock(&READ);
    if read.len() >= MAX_FACTS {
        read.clear();
    }
    read.insert(path.to_path_buf(), (stamp, facts.clone()));
    facts
}

fn for_loader(loader: &str) -> Bad {
    Bad::Loader(match loader {
        "fabric" => "Fabric",
        "quilt" => "Quilt",
        "forge" => "Forge",
        "neoforge" => "NeoForge",
        _ => return Bad::OtherLoader,
    })
}

/// What a file has to be made for.
pub(crate) fn fit_of(place: Place, (game, loader): &Base) -> Fit {
    let kind = loader.as_ref().map_or(LoaderKind::Fabric, |it| it.kind);
    Fit {
        kind: Kind::Mod,
        loaders: loaders_for(place, kind, game),
        game: game.clone(),
    }
}

/// Which file it is and whether it can be used. `base` is the game of the server, if that
/// is known now.
fn judge(
    found: &Found,
    wish: Option<&Wish>,
    notes: &Notes,
    laid: &fit::Laid,
    base: Option<&Base>,
) -> Mine {
    let facts = facts(found);
    let note = notes.files.iter().find(|note| note.is_of(found));
    let mut bad = None;
    let mut doubt = None;
    let is_servers = facts.id.as_ref().is_some_and(|id| laid.ids.contains(id));
    if found.was.is_some() || (found.place == Place::Mod && is_servers) {
        bad = Some(Bad::Server);
    } else if let Some(base) = base {
        let fit = fit_of(found.place, base);
        let told: Vec<&str> = match note.filter(|note| !note.loaders.is_empty()) {
            Some(note) => note.loaders.iter().map(String::as_str).collect(),
            None => facts.loaders.clone(),
        };
        let is_mod = found.place == Place::Mod;
        let only = note.is_some_and(|note| note.server_only)
            || is_mod && calls_server_only(&facts, &fit.loaders);
        let other_game = note.and_then(|note| {
            let games = &note.games;
            let lacks = !games.is_empty() && !games.contains(&fit.game);
            lacks.then(|| games.last().cloned()).flatten()
        });
        if is_mod && !any_fits(&told, &fit) {
            bad = Some(for_loader(told[0]));
        } else if only {
            bad = Some(Bad::ServerOnly);
        } else if let Some(game) = other_game {
            doubt = Some(Doubt::Game(game));
        } else if is_mod && told.is_empty() {
            doubt = Some(Doubt::Untold);
        }
    }
    let (place, name) = (found.place, &found.name);
    let title = note.map(|note| note.title.clone()).or(facts.name.clone());
    Mine {
        at: found.at(),
        place,
        name: name.clone(),
        title: title.unwrap_or_else(|| found.was.as_ref().unwrap_or(name).clone()),
        number: note
            .and_then(|note| note.number.clone())
            .or(facts.version.clone()),
        project: note.and_then(|note| note.project.clone()),
        on: match wish {
            Some(wish) if !wish.done => wish.on,
            // One that is on by now the friend turned on by hand.
            Some(wish) => found.is_on || wish.on,
            None => found.is_on || found.was.is_some(),
        },
        bad,
        doubt,
    }
}

fn listed(found: &[Found], laid: &fit::Laid, notes: &Notes, base: Option<&Base>) -> List {
    let goes = |one: &&Found| {
        let mut out = notes.out.iter();
        out.any(|out| find(found, &out.at).is_some_and(|it| std::ptr::eq(it, *one)))
    };
    let there = found.iter().filter(|one| !goes(one));
    let judged = there.map(|one| judge(one, wish_of(notes, found, one), notes, laid, base));
    let mut files: Vec<Mine> = judged.collect();
    files.sort_by_cached_key(|one| (key(&one.title), key(&one.name)));
    List {
        number: LISTS.fetch_add(1, Ordering::SeqCst) + 1,
        files,
        all_off: notes.all_off.clone(),
    }
}

/// A step of a change is done. Tests break off here.
fn step() {
    #[cfg(test)]
    tests::STEPS.with(|left| {
        let now = left.get();
        left.set(now.wrapping_sub(1));
        assert_ne!(now, 0, "broken off");
    });
    #[cfg(test)]
    tests::OTHERS.with_borrow(|others| {
        if let Some(others) = others {
            others();
        }
    });
}

/// Gives the copies that are whole their names, and removes the others. What did not get
/// its name is told.
fn name_parts(game: &Game, notes: &mut Notes) -> Vec<String> {
    let mut failed = Vec::new();
    for part in std::mem::take(&mut notes.parts) {
        let dir = game.folder.join(folder_of(part.place));
        let from = dir.join(&part.name);
        let named = part.to.as_ref().map(|at| {
            let off = if at.off { OFF } else { "" };
            rename_new(&from, &dir.join(format!("{}{off}", at.name)))
        });
        // One that is gone has its name since before the end in the middle.
        if let Some(Ok(())) = named {
            step();
            continue;
        }
        let _ = std::fs::remove_file(&from);
        failed.extend(part.to.map(|at| at.name));
    }
    failed
}

/// What was not done, by the names of the files.
type Told = Vec<(String, Why)>;

/// Has the folder follow what was noted. Only for who has the turn of the folder, while no
/// game runs from it. What was not done is told, and what is in the folder if nothing was
/// to be done.
fn follow(
    game: &Game,
    notes: &mut Notes,
    base: Option<&Base>,
    to_bin: &dyn Fn(&Path) -> Result<()>,
) -> Result<(Told, Option<Vec<Found>>)> {
    let laid = fit::laid(game)?;
    let mut told = Vec::new();
    name_parts(game, notes);
    for Out { at, only_with } in std::mem::take(&mut notes.out) {
        let found = look(game, &laid)?;
        let is_over = !only_with.is_empty();
        if only_with.iter().any(|one| find(&found, one).is_none()) {
            continue;
        }
        match find(&found, &at) {
            Some(one) if to_bin(&one.path).is_ok() => {
                step();
                notes.wishes.retain(|wish| wish.at != at);
            }
            Some(_) => {
                told.push((at.name.clone(), Why::Bin));
                // Two of one mod are not on.
                if is_over {
                    notes.wish(at, false);
                }
            }
            None if is_another(&found, &at) => told.push((at.name, Why::Changed)),
            None => {}
        }
    }

    // What each file is to be, all of it written down before the first is renamed.
    let found = look(game, &laid)?;
    let mut wishes = Vec::new();
    let mut steps = Vec::new();
    for one in &found {
        let wish = wish_of(notes, &found, one);
        let mine = judge(one, wish, notes, &laid, base);
        // What the server has too is turned by the fit of its files.
        if one.was.is_some() {
            wishes.extend(wish.cloned());
            continue;
        }
        // While nobody knows the game of the server, what is held off stays so.
        let unknown = base.is_none() && wish.is_some_and(|wish| wish.done && !one.is_on);
        let is_held = notes.all_off.contains(&one.place) || mine.bad.is_some() || unknown;
        let to_be = mine.on && !is_held;
        let done = to_be == one.is_on;
        if !done {
            steps.push((one, to_be, wishes.len()));
        }
        // One that was off before is none of the app's.
        if !done || (!one.is_on && wish.is_some()) {
            wishes.push(Wish {
                at: one.at(),
                on: mine.on,
                done,
            });
        }
    }
    let lost = notes.wishes.iter().filter(|wish| !wish.done);
    let lost = lost.filter(|wish| is_another(&found, &wish.at));
    told.extend(lost.map(|wish| (wish.at.name.clone(), Why::Changed)));
    notes.wishes = wishes;
    notes.files.retain(|note| {
        let mut found = found.iter();
        found.any(|one| note.is_of(one))
    });
    let moves = !steps.is_empty();
    if moves {
        write_notes(game, notes)?;
    }
    let mut over = HashSet::new();
    for (one, to_be, at) in steps {
        let folder = one.path.parent().unwrap_or(&game.folder);
        let to = match to_be {
            true => folder.join(&one.name),
            false => folder.join(format!("{}{OFF}", one.name)),
        };
        let wish = &mut notes.wishes[at];
        match rename_new(&one.path, &to) {
            Ok(()) => {
                step();
                (wish.at.off, wish.done) = (!to_be, true);
                if to_be {
                    over.insert(at);
                }
            }
            // The other of two that have one name is there.
            Err(error) if error.kind() == ErrorKind::AlreadyExists && wish.on == to_be => {
                told.push((one.name.clone(), Why::There));
                over.insert(at);
            }
            // Something holds it: it is tried the next time.
            Err(error) => tracing::info!("a file is not turned: {:?}", error.kind()),
        }
    }
    let mut at = 0..;
    notes
        .wishes
        .retain(|_| !at.next().is_some_and(|at| over.contains(&at)));
    Ok((told, (!moves).then_some(found)))
}

/// Whether the zip is what is loaded from the folder of `place`.
fn is_one(place: Place, file: &Path) -> bool {
    let opened = std::fs::File::open(file).ok();
    let Some(archive) = opened.and_then(|file| ZipArchive::new(file).ok()) else {
        return false;
    };
    let any = |is_it: &dyn Fn(&str) -> bool| {
        let mut names = archive.file_names();
        names.any(|name| name.is_ok_and(|name| is_it(&name)))
    };
    match place {
        Place::Mod => true,
        // A data pack has the same file, and nothing for a player to see.
        Place::ResourcePack => {
            any(&|name| name == "pack.mcmeta")
                && (any(&|name| name.starts_with("assets/"))
                    || !any(&|name| name.starts_with("data/")))
        }
        Place::Shader => any(&|name| name.starts_with("shaders/") || name.contains("/shaders/")),
    }
}

fn why(error: &crate::Error, place: Place) -> Why {
    match error {
        crate::Error::Core(CoreError::NotContent | CoreError::Link { .. }) => Why::NotOne(place),
        crate::Error::Core(CoreError::Io { source, .. })
            if source.kind() == ErrorKind::InvalidData =>
        {
            Why::Damaged
        }
        crate::Error::Core(CoreError::DiskFull { .. }) => Why::Room,
        _ => Why::Other,
    }
}

/// What a file says of itself, and its hash: whether it is one of `place`, and whole.
fn looked(place: Place, new: &New) -> Result<(Facts, Sha512), Why> {
    if !is_file_name(&new.name) || !is_named_as(place, &new.name) {
        return Err(Why::NotOne(place));
    }
    let read = read_file(&new.file, &new.name, &CancellationToken::new());
    let (facts, sha512) = read.map_err(|error| why(&error.into(), place))?;
    let of_mods = ["fabric", "quilt", "forge", "neoforge"];
    let known_mod = new.known.as_ref().is_some_and(|(.., version)| {
        let mut loaders = version.loaders.iter();
        loaders.any(|loader| of_mods.contains(&loader.as_str()))
    });
    let is_other = !facts.kinds.is_empty() && !facts.kinds.contains(&Kind::Mod) && !known_mod;
    if (place == Place::Mod && is_other) || !is_one(place, &new.file) {
        return Err(Why::NotOne(place));
    }
    Ok((facts, sha512))
}

/// Takes a copy of a file into `folder` and looks at that: whatever becomes of the file
/// itself, what is asked about and put in are the bytes that were looked at.
pub(crate) fn staged(place: Place, new: &New, folder: &Path) -> Result<(New, Sha512), Why> {
    if !is_file_name(&new.name) || !is_named_as(place, &new.name) {
        return Err(Why::NotOne(place));
    }
    let failed_at = |path: &Path, error| why(&failed(path)(error).into(), place);
    let meta = std::fs::symlink_metadata(&new.file);
    let meta = meta.map_err(|error| failed_at(&new.file, error))?;
    if is_link(&meta) || !meta.is_file() {
        return Err(Why::NotOne(place));
    }
    let to = folder.join(uuid::Uuid::new_v4().to_string());
    let copied = std::fs::File::open(&new.file).and_then(|mut from| {
        let mut made = std::fs::File::create_new(&to)?;
        std::io::copy(&mut from, &mut made)
    });
    copied.map_err(|error| failed_at(&to, error))?;
    let new = New {
        file: to,
        ..new.clone()
    };
    let (_, sha512) = looked(place, &new)?;
    Ok((new, sha512))
}

/// Copies a file into the folder under a name of no meaning. That is noted before, so
/// that nothing of it stays after an end in the middle.
fn copied(
    game: &Game,
    notes: &mut Notes,
    from: &Path,
    sha512: &Sha512,
    place: Place,
) -> Result<(PathBuf, Stamp)> {
    let dir = game.folder.join(folder_of(place));
    std::fs::create_dir_all(&dir).map_err(failed(&dir))?;
    let name = format!("{}.part", uuid::Uuid::new_v4());
    let part = dir.join(&name);
    let to = None;
    notes.parts.push(Part { place, name, to });
    let mut on_disk = read_notes(game);
    on_disk.parts.clone_from(&notes.parts);
    write_notes(game, &on_disk)?;
    step();
    copy_new(from, &part, sha512)?;
    step();
    let meta = std::fs::symlink_metadata(&part).map_err(failed(&part))?;
    Ok((part, Stamp::of(&meta)))
}

/// Whether the server's own file of a mod is of the version `facts` tells of.
fn is_the_servers(game: &Game, laid: &fit::Laid, facts: &Facts) -> Result<bool> {
    let folder = folder_of(Place::Mod);
    let dir = game.folder.join(folder);
    let there = listing(&dir)?;
    let mut ours = there
        .values()
        .filter(|one| one.is_file() && laid.ours.contains(&key(&format!("{folder}/{}", one.name))));
    Ok(ours.any(|one| {
        let its = facts_of(&dir.join(&one.name)).unwrap_or_default();
        its.id == facts.id && its.version == facts.version && its.version.is_some()
    }))
}

/// Readies one file to be put in beside all that is there, and notes it. Those that are
/// readied are in `coming`.
fn ready_one(
    game: &Game,
    notes: &mut Notes,
    undo: &mut Undo,
    (base, pack): (Option<&Base>, Option<&Pack>),
    place: Place,
    new: &New,
    coming: &mut Vec<Found>,
) -> Result<(), Why> {
    let failed_as = |error: crate::Error| why(&error, place);
    let (facts, sha512) = looked(place, new)?;
    // Only what is said of these very bytes.
    let known = new.known.as_ref().filter(|(.., version)| {
        let mut files = version.files.iter();
        files.any(|file| file.sha512 == sha512)
    });
    let version = known.map(|(.., version)| version);

    let laid = fit::laid(game).map_err(failed_as)?;
    let found = look(game, &laid).map_err(failed_as)?;
    let size = std::fs::metadata(&new.file).map_or(0, |meta| meta.len());
    let project = version.map(|version| version.project.as_str());
    let note_of = |one: &Found| notes.files.iter().find(|note| note.is_of(one));
    let is_same = |one: &Found| {
        let same_id = place == Place::Mod && facts.id.is_some() && facts.id == self::facts(one).id;
        let its = note_of(one).and_then(|note| Some(note.project.as_ref()?.id.as_str()));
        same_id || (project.is_some() && project == its)
    };
    let is_it = |one: &Found| {
        one.stamp.size == size && sha512_of(&one.path).is_ok_and(|there| there == sha512)
    };
    // Of what comes with it.
    if coming.iter().any(|one| is_it(one) || is_same(one)) {
        return Err(Why::There);
    }
    // What needs it was chosen for this version and for no other.
    let by_server = facts.id.as_ref().is_some_and(|id| laid.ids.contains(id));
    if new.along && place == Place::Mod && by_server {
        return Err(match is_the_servers(game, &laid, &facts) {
            Ok(true) => Why::There,
            _ => Why::Clash,
        });
    }
    let mut same = Vec::new();
    for one in found.iter().filter(|one| one.place == place) {
        let mut out = notes.out.iter();
        if out.any(|out| find(&found, &out.at).is_some_and(|it| std::ptr::eq(it, one))) {
            continue;
        }
        let mine = judge(one, wish_of(notes, &found, one), notes, &laid, base);
        if is_it(one) {
            if new.along && mine.bad.is_some() {
                return Err(Why::Unfit);
            }
            // Something needs it, so it is on.
            if new.along && !mine.on {
                undo.turned.push(mine.at.clone());
                notes.wish(mine.at, true);
            }
            return Err(Why::There);
        }
        if !is_same(one) || !mine.on {
            continue;
        }
        if !new.along {
            same.push((one, mine));
        } else if mine.bad.is_none() {
            // It takes the place of nothing.
            let its = note_of(one).and_then(|note| note.project.as_ref()?.version.as_ref());
            let is_version = match (its, version) {
                (Some(its), Some(version)) => *its == version.id,
                _ => facts.version.is_some() && facts.version == self::facts(one).version,
            };
            return Err(match is_version && mine.doubt.is_none() {
                true => Why::There,
                false => Why::Clash,
            });
        }
    }
    let is_used = same.iter().any(|(_, mine)| mine.bad.is_none());
    // Nobody knows whether this one can while the game of the server is not known.
    if is_used && base.is_none() {
        return Err(Why::There);
    }

    let there = listing(&game.folder.join(folder_of(place))).map_err(failed_as)?;
    // Neither a name of the server's, whether its file is laid or not, nor one that is
    // there, on or off.
    let mut taken: HashSet<String> = there.into_keys().collect();
    let of_server = pack.iter().flat_map(|pack| &pack.files);
    let of_server = of_server.filter(|file| file.place == place);
    taken.extend(of_server.map(|file| key(&file.name)));
    taken.extend(coming.iter().map(|one| key(&one.name)));
    let is_free = |name: &String| {
        !taken.contains(&key(name)) && !taken.contains(&key(&format!("{name}{OFF}")))
    };
    let (stem, ending) = new.name.rsplit_once('.').ok_or(Why::Other)?;
    let others = (2..=OTHER_NAMES).map(|number| format!("{stem} ({number}).{ending}"));
    let mut names = std::iter::once(new.name.clone()).chain(others);
    let name = names.find(is_free).ok_or(Why::Other)?;

    let (path, stamp) = copied(game, notes, &new.file, &sha512, place).map_err(failed_as)?;
    let title = known.map(|(title, ..)| title.clone());
    let of_servers = ["server_only", "dedicated_server_only"];
    let environment = version.and_then(|version| version.environment.as_deref());
    notes.files.push(Note {
        place,
        name: name.clone(),
        stamp,
        title: title.or(facts.name).unwrap_or_else(|| name.clone()),
        number: version
            .map(|version| version.number.clone())
            .or(facts.version),
        project: known.map(|(_, slug, version)| Project {
            id: version.project.clone(),
            slug: slug.clone(),
            version: Some(version.id.clone()),
        }),
        loaders: version.map_or_else(Vec::new, |version| version.loaders.clone()),
        games: version.map_or_else(Vec::new, |version| version.games.clone()),
        server_only: environment.is_some_and(|it| of_servers.contains(&it)),
    });
    let one = Found {
        place,
        name,
        was: None,
        is_on: true,
        path,
        stamp,
    };
    let mine = judge(&one, None, notes, &laid, base);
    if new.along && mine.bad.is_some() {
        return Err(Why::Unfit);
    }
    if mine.bad.is_none() && !matches!(mine.doubt, Some(Doubt::Game(_))) {
        for (old, its) in same {
            let gone = keep(game, notes, old, its).map_err(|_| Why::Other)?;
            notes.out.push(Out {
                at: gone.at.clone(),
                only_with: vec![one.at()],
            });
            undo.gone.push(gone);
        }
    } else if is_used {
        // The one that works stays on.
        notes.wish(one.at(), false);
    }
    if let Some(part) = notes.parts.last_mut() {
        part.to = Some(one.at());
    }
    undo.added.push(one.at());
    coming.push(one);
    Ok(())
}

/// Keeps a copy of a file that is to go, to put it back by.
fn keep(game: &Game, notes: &Notes, one: &Found, mine: Mine) -> Result<Gone> {
    let folder = game.state.join(NOTES).join(KEPT);
    std::fs::create_dir_all(&folder).map_err(failed(&folder))?;
    let kept = folder.join(uuid::Uuid::new_v4().to_string());
    if std::fs::hard_link(&one.path, &kept).is_err() {
        let sha512 = sha512_of(&one.path).map_err(failed(&one.path))?;
        copy_new(&one.path, &kept, &sha512)?;
    }
    Ok(Gone {
        at: one.at(),
        title: mine.title,
        on: mine.on,
        note: notes.files.iter().find(|note| note.is_of(one)).cloned(),
        kept,
    })
}

/// Removes the copies that nothing can be put back by any more.
fn drop_others(game: &Game, undo: &Undo) {
    let folder = game.state.join(NOTES).join(KEPT);
    for entry in std::fs::read_dir(&folder).into_iter().flatten().flatten() {
        let path = entry.path();
        if !undo.gone.iter().any(|gone| gone.kept == path) {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// Readies what went to come back, under its name if that is free.
fn ready_back(game: &Game, notes: &mut Notes, gone: &Gone) -> Result<At> {
    let Gone { at, on, .. } = gone;
    let there = listing(&game.folder.join(folder_of(at.place)))?;
    let taken = |name: &str| there.contains_key(&key(name));
    if taken(&at.name) || taken(&format!("{}{OFF}", at.name)) {
        let name = at.name.clone();
        return Err(CoreError::Exists { name }.into());
    }
    let sha512 = sha512_of(&gone.kept).map_err(failed(&gone.kept))?;
    let (_, stamp) = copied(game, notes, &gone.kept, &sha512, at.place)?;
    let back = At {
        off: !on,
        stamp,
        ..at.clone()
    };
    if let Some(part) = notes.parts.last_mut() {
        part.to = Some(back.clone());
    }
    if !on {
        notes.wish(back.clone(), false);
    }
    let note = gone.note.clone();
    notes.files.extend(note.map(|note| Note { stamp, ..note }));
    Ok(back)
}

/// Notes that all of it is taken back, and tells what is to come back for that, or why
/// not.
fn ready_undo(game: &Game, notes: &mut Notes, back: &Undo) -> Result<Vec<At>, (String, Why)> {
    let other = |name: &str| (name.to_string(), Why::Other);
    let look = || look(game, &fit::laid(game)?);
    let (mut only_with, mut restored) = (Vec::new(), Vec::new());
    for gone in &back.gone {
        // Of what is there still, as a game had it, only the going is taken back.
        let waited = notes.out.len();
        notes.out.retain(|out| out.at != gone.at);
        if notes.out.len() < waited {
            only_with.push(gone.at.clone());
            continue;
        }
        let at = ready_back(game, notes, gone).map_err(|_| other(&gone.at.name))?;
        only_with.push(at.clone());
        restored.push(at);
    }
    let found = look().map_err(|_| other(""))?;
    for at in &back.added {
        match find(&found, at) {
            Some(one) => notes.out.push(Out {
                at: one.at(),
                only_with: only_with.clone(),
            }),
            None if is_another(&found, at) => return Err((at.name.clone(), Why::Changed)),
            None => {}
        }
    }
    for at in &back.turned {
        if let Some(one) = find(&found, at) {
            notes.wish(one.at(), false);
        }
    }
    Ok(restored)
}

/// Who works in the folder of a game.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Turn {
    /// Somebody else.
    Others,
    /// Who changes it, but a game runs from it.
    Runs,
    /// Who changes it, and nobody else.
    Ours,
}

/// Does what is asked for and has the folder follow, if the turn is `Ours`. Waits for the
/// disk.
pub fn change(
    game: &Game,
    base: Option<&Base>,
    pack: Option<&Pack>,
    change: Change,
    turn: Turn,
    to_bin: &dyn Fn(&Path) -> Result<()>,
) -> Result<Done> {
    let can_follow = turn == Turn::Ours;
    let has_turn = turn != Turn::Others;
    let _one = lock(&WRITING);
    fit::is_its_own(game)?;
    let mut notes = read_notes(game);
    // What broke off is gone on with before anything else is begun.
    if has_turn && !notes.parts.is_empty() {
        name_parts(game, &mut notes);
        write_notes(game, &notes)?;
    }
    let before = notes.clone();
    let mut done = Done::default();
    let mut undo = Undo::default();
    let mut coming = Vec::new();
    let mut along = Vec::new();
    let mut restored = Vec::new();
    let mut is_group = false;
    let replaces = matches!(change, Change::Put(..) | Change::TakeOut(_));
    let look_now = || look(game, &fit::laid(game)?);
    match change {
        Change::Look | Change::Follow => {}
        Change::Turn(at, on) => {
            let found = look_now()?;
            match find(&found, &at) {
                Some(one) => notes.wish(one.at(), on),
                None => done.refused.push((at.name, Why::Changed)),
            }
        }
        Change::All(place, on) => {
            notes.all_off.retain(|one| *one != place);
            if !on {
                notes.all_off.push(place);
            }
        }
        Change::Put(place, files) => {
            // What needs one another goes in as a whole or not at all.
            is_group = files.iter().any(|new| new.along);
            for new in files {
                let (kept_notes, kept_undo) = (notes.clone(), undo.clone());
                let of = (base, pack);
                match ready_one(game, &mut notes, &mut undo, of, place, &new, &mut coming) {
                    Ok(()) => along.push(new.along),
                    // What another needs and is there is no news.
                    Err(Why::There) if new.along => {}
                    Err(why) => {
                        done.refused.push((new.name, why));
                        if is_group {
                            // The copies are removed below.
                            notes = Notes {
                                parts: notes.parts,
                                ..before.clone()
                            };
                            for part in &mut notes.parts {
                                part.to = None;
                            }
                            undo = Undo::default();
                            coming.clear();
                            break;
                        }
                        notes = Notes {
                            parts: notes.parts,
                            ..kept_notes
                        };
                        undo = kept_undo;
                    }
                }
            }
        }
        Change::TakeOut(at) => {
            let found = look_now()?;
            match find(&found, &at) {
                Some(one) => {
                    let wish = wish_of(&notes, &found, one);
                    let mine = judge(one, wish, &notes, &fit::laid(game)?, None);
                    let gone = keep(game, &notes, one, mine)?;
                    done.out.push(gone.title.clone());
                    notes.out.retain(|out| out.at != gone.at);
                    notes.out.push(Out {
                        at: gone.at.clone(),
                        only_with: Vec::new(),
                    });
                    undo.gone.push(gone);
                }
                None if is_another(&found, &at) => done.refused.push((at.name, Why::Changed)),
                None => {}
            }
        }
        Change::Back(back) => match ready_undo(game, &mut notes, &back) {
            Ok(all) => restored = all,
            Err(refused) => {
                done.refused.push(refused);
                notes = Notes {
                    parts: notes.parts,
                    ..before.clone()
                };
                for part in &mut notes.parts {
                    part.to = None;
                }
            }
        },
    }
    // Before anything of it is done, so that it goes on after an end in the middle.
    if notes != before {
        write_notes(game, &notes)?;
    }
    let noted = notes.clone();
    // Whoever has the turn may be at one of them.
    let unnamed = match has_turn {
        true => name_parts(game, &mut notes),
        false => Vec::new(),
    };
    let mut coming: Vec<(Found, bool)> = coming.into_iter().zip(along).collect();
    if !unnamed.is_empty() {
        coming.retain(|(one, _)| !unnamed.contains(&one.name));
        // Not a part of it either.
        let mut not = std::mem::take(&mut restored);
        if !not.is_empty() {
            // The file of now stays.
            notes = before.clone();
        }
        if is_group {
            not.extend(coming.drain(..).map(|(one, _)| one.at()));
            undo = Undo::default();
        }
        for at in not {
            if let Some(one) = find(&look_now()?, &at) {
                let _ = std::fs::remove_file(&one.path);
            }
        }
        undo.added.retain(|at| !unnamed.contains(&at.name));
        done.refused
            .extend(unnamed.into_iter().map(|name| (name, Why::Other)));
    }
    let mut found = None;
    if can_follow {
        let has_more = !notes.parts.is_empty() || !notes.out.is_empty();
        let (told, as_found) = follow(game, &mut notes, base, to_bin)?;
        done.moved = has_more || as_found.is_none();
        found = as_found;
        let stays = |gone: &Gone| {
            let mut told = told.iter();
            told.any(|(name, why)| *why == Why::Bin && *name == gone.at.name)
        };
        undo.gone.retain(|gone| !stays(gone));
        done.refused.extend(told);
    }
    if notes != noted {
        write_notes(game, &notes)?;
    }
    done.waits = !can_follow || !notes.out.is_empty() || notes.wishes.iter().any(|one| !one.done);
    let laid = fit::laid(game)?;
    // One look is enough where nothing was moved since.
    let found = match found {
        Some(found) => found,
        None => look(game, &laid)?,
    };
    done.list = listed(&found, &laid, &notes, base);
    for (one, along) in &coming {
        let mut files = done.list.files.iter();
        let one = files.find(|mine| mine.at.is_of(one.place, &one.name, one.stamp));
        match one.cloned() {
            Some(one) if *along => done.along.push(one.title),
            Some(one) => done.put.push(one),
            None => {}
        }
    }
    if undo.gone.is_empty() {
        done.out.clear();
    }
    if !coming.is_empty() {
        done.over = undo.gone.iter().map(|gone| gone.title.clone()).collect();
    }
    let on = found.iter();
    let on = on.filter(|one| one.place == Place::Mod && one.is_on);
    done.still_on = on.map(|one| one.name.clone()).collect();
    if replaces && undo != Undo::default() {
        drop_others(game, &undo);
        done.undo = Some(undo);
    }
    Ok(done)
}

#[cfg(test)]
mod tests {
    use std::{
        cell::{Cell, RefCell},
        io::Write as _,
        panic::{AssertUnwindSafe, catch_unwind},
    };

    use async_trait::async_trait;
    use mcsm_core::http::Artifact;
    use tokio::io::AsyncRead;

    use super::*;
    use crate::{
        fit::{OnBytes, Outside},
        paths::Paths,
    };

    thread_local! {
        /// How many steps are done before it breaks off.
        pub(super) static STEPS: Cell<usize> = const { Cell::new(usize::MAX) };
        /// What is done by others at each step.
        pub(super) static OTHERS: RefCell<Option<Box<dyn Fn()>>> = const { RefCell::new(None) };
    }

    struct Nobody;

    #[async_trait]
    impl Outside for Nobody {
        async fn sent_by_manager(
            &self,
            _: [u8; 64],
            _: u64,
        ) -> mcsm_core::Result<Box<dyn AsyncRead + Send + Unpin>> {
            Err(CoreError::Offline)
        }

        async fn download(
            &self,
            _: &Artifact,
            _: &Path,
            _: OnBytes<'_>,
            _: &CancellationToken,
        ) -> mcsm_core::Result<()> {
            Err(CoreError::Offline)
        }

        fn runs(&self, _: &Path) -> bool {
            false
        }

        fn free(&self, _: &Path) -> Option<u64> {
            None
        }
    }

    struct World {
        temp: tempfile::TempDir,
        game: Game,
        turn: Cell<Turn>,
    }

    fn world() -> World {
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths::under(temp.path());
        paths.make().unwrap();
        std::fs::create_dir(temp.path().join("bin")).unwrap();
        let game = Game::of(&paths, &[1; 32], "lab", Arc::new(Nobody)).unwrap();
        World {
            temp,
            game,
            turn: Cell::new(Turn::Ours),
        }
    }

    impl World {
        fn change(&self, asked: Change) -> Done {
            let base: Base = ("1.21.1".into(), None);
            let bin = self.temp.path().join("bin");
            let to_bin = |file: &Path| {
                let to = bin.join(file.file_name().unwrap());
                Ok(std::fs::rename(file, &to).map_err(failed(&to))?)
            };
            change(
                &self.game,
                Some(&base),
                None,
                asked,
                self.turn.get(),
                &to_bin,
            )
            .unwrap()
        }

        /// Whether it came to its end within so many steps.
        fn breaks(&self, asked: Change, steps: usize) -> Option<Done> {
            STEPS.set(steps);
            let done = catch_unwind(AssertUnwindSafe(|| self.change(asked)));
            STEPS.set(usize::MAX);
            done.ok()
        }

        fn put(&self, name: &str, id: &str, number: &str) -> Change {
            let file = self.temp.path().join(name);
            let mut zip = zip::ZipWriter::new(std::fs::File::create(&file).unwrap());
            let options = zip::write::SimpleFileOptions::default();
            zip.start_file("fabric.mod.json", options).unwrap();
            let says = format!(r#"{{"schemaVersion":1,"id":"{id}","version":"{number}"}}"#);
            zip.write_all(says.as_bytes()).unwrap();
            zip.finish().unwrap();
            let new = New {
                file,
                name: name.into(),
                known: None,
                along: false,
            };
            Change::Put(Place::Mod, vec![new])
        }

        fn names(&self) -> Vec<String> {
            let found = std::fs::read_dir(self.game.folder.join("mods")).unwrap();
            let names = found.map(|one| one.unwrap().file_name().into_string().unwrap());
            let mut names: Vec<_> = names.collect();
            names.sort();
            names
        }
    }

    /// Runs `check` with a world for each step it can break off at, until it does not.
    fn at_each_step(mut check: impl FnMut(&World, usize) -> bool) {
        for steps in 0..100 {
            if check(&world(), steps) {
                assert!(steps > 2, "it has steps");
                return;
            }
        }
        panic!("it never comes to its end");
    }

    #[test]
    fn whenever_it_breaks_off_each_file_is_known_to_have_been_on_or_off() {
        at_each_step(|world, steps| {
            for name in ["a", "b", "c"] {
                world.change(world.put(&format!("{name}.jar"), name, "1"));
            }
            let b = world.change(Change::Look).list.files[1].at.clone();
            world.change(Change::Turn(b, false));
            let done = world.breaks(Change::All(Place::Mod, false), steps);
            world.change(Change::Look);
            let off = ["a.jar.disabled", "b.jar.disabled", "c.jar.disabled"];
            assert_eq!(world.names(), off, "{steps}");
            world.breaks(Change::All(Place::Mod, true), steps);
            world.change(Change::All(Place::Mod, true));
            assert_eq!(world.names(), ["a.jar", "b.jar.disabled", "c.jar"]);
            done.is_some()
        });
    }

    #[test]
    fn whenever_putting_in_or_back_breaks_off_there_is_one_of_the_two() {
        at_each_step(|world, steps| {
            world.change(world.put("old.jar", "map", "1"));
            let done = world.breaks(world.put("new.jar", "map", "2"), steps);
            world.change(Change::Look);
            let names = world.names();
            let is_new = names == ["new.jar"];
            assert!(is_new || names == ["old.jar"], "{steps}: {names:?}");
            let in_bin = world.temp.path().join("bin/old.jar").exists();
            assert_eq!(in_bin, is_new, "{steps}");
            done.is_some()
        });
        at_each_step(|world, steps| {
            world.change(world.put("old.jar", "map", "1"));
            let done = world.change(world.put("new.jar", "map", "2"));
            let done = world.breaks(Change::Back(done.undo.unwrap()), steps);
            world.change(Change::Look);
            let names = world.names();
            assert!(
                names == ["new.jar"] || names == ["old.jar"],
                "{steps}: {names:?}"
            );
            done.is_some()
        });
    }

    /// The copy goes with the next change: by then the file itself has to be in the bin.
    #[test]
    fn what_can_no_longer_be_taken_back_is_in_the_bin() {
        for turn in [Turn::Ours, Turn::Runs] {
            let world = world();
            for name in ["a", "b"] {
                world.change(world.put(&format!("{name}.jar"), name, "1"));
            }
            let mods = world.game.folder.join("mods");
            let whole = std::fs::read(mods.join("a.jar")).unwrap();
            let copies = || {
                let folder = world.game.state.join(NOTES).join(KEPT);
                std::fs::read_dir(folder).unwrap().count()
            };
            // While a game runs nothing goes until it has ended.
            world.turn.set(turn);
            for name in ["a", "b"] {
                let files = world.change(Change::Look).list.files;
                let one = files.iter().find(|one| one.name == format!("{name}.jar"));
                world.change(Change::TakeOut(one.unwrap().at.clone()));
                assert_eq!(copies(), 1, "only the last can be taken back");
            }
            world.turn.set(Turn::Ours);
            world.change(Change::Follow);
            let bin = world.temp.path().join("bin");
            assert_eq!(std::fs::read(bin.join("a.jar")).unwrap(), whole);
            assert!(bin.join("b.jar").exists());
            assert!(world.names().is_empty());
        }
    }

    #[test]
    fn who_has_no_turn_names_and_clears_nothing_that_lies_ready() {
        let mut parts = 0;
        at_each_step(|world, steps| {
            world.change(world.put("old.jar", "map", "1"));
            let done = world.breaks(world.put("new.jar", "map", "2"), steps);
            let before = world.names();
            parts += usize::from(before.iter().any(|name| name.ends_with(".part")));
            world.turn.set(Turn::Others);
            for asked in [Change::Look, Change::All(Place::Mod, false)] {
                world.change(asked);
                assert_eq!(world.names(), before, "{steps}");
            }
            done.is_some()
        });
        assert!(parts > 0, "something lay ready");
    }

    #[test]
    fn the_file_of_now_stays_if_the_old_one_does_not_get_its_name() {
        let world = world();
        world.change(world.put("old.jar", "map", "1"));
        // Two went for it.
        let mods = world.game.folder.join("mods");
        std::fs::copy(mods.join("old.jar"), mods.join("also.jar")).unwrap();
        let done = world.change(world.put("new.jar", "map", "2"));
        assert_eq!(world.names(), ["new.jar"]);
        // As it is about to be named, another file has its name.
        OTHERS.set(Some(Box::new(move || {
            let entries = std::fs::read_dir(&mods).unwrap().flatten();
            let names = entries.map(|one| one.file_name().into_string().unwrap());
            if names.filter(|name| name.ends_with(".part")).count() == 2 {
                for name in ["old.jar", "old.jar.disabled"] {
                    std::fs::write(mods.join(name), "another").unwrap();
                }
            }
        })));
        let done = world.change(Change::Back(done.undo.unwrap()));
        OTHERS.set(None);
        assert_eq!(done.refused.len(), 1, "{:?}", done.refused);
        assert!(world.names().contains(&"new.jar".to_string()));
        assert!(!world.temp.path().join("bin/new.jar").exists());
        let is_also = |name: &String| name.starts_with("also");
        assert!(!world.names().iter().any(is_also), "all or nothing");
    }

    #[test]
    fn what_was_off_before_the_launcher_came_is_none_of_its_own() {
        let world = world();
        let Change::Put(_, files) = world.put("a.jar", "a", "1") else {
            unreachable!()
        };
        let mods = world.game.folder.join("mods");
        std::fs::create_dir_all(&mods).unwrap();
        std::fs::copy(&files[0].file, mods.join("a.jar.disabled")).unwrap();
        let done = world.change(Change::Look);
        assert_eq!(done.list.files.len(), 1);
        assert!(!done.list.files[0].on);
        for on in [false, true] {
            world.change(Change::All(Place::Mod, on));
        }
        assert!(off_here(&world.game).is_empty());
        assert_eq!(world.names(), ["a.jar.disabled"]);

        // What was turned off here is, until another file has its name.
        world.change(world.put("b.jar", "b", "1"));
        let b = world.change(Change::Look).list.files[1].at.clone();
        world.change(Change::Turn(b, false));
        assert_eq!(off_here(&world.game).len(), 1);
        std::fs::write(mods.join("b.jar.disabled"), "another").unwrap();
        assert!(off_here(&world.game).is_empty());
    }
}
