//! What the friend puts into the game of a server beside what the server has: mods,
//! resource packs and shaders of their own.
//!
//! All in the folders of the game that the app did not lay is the friend's (see
//! [`crate::fit`]). A file that is off is one whose name ends in `.disabled`, as in the
//! server manager. What cannot be read off the folder is noted in `state\mine`: that all
//! are off at once, which of them the app holds off though the friend has them on, where
//! a file came from, and what is still to be done.
//!
//! What the friend changes is noted first, and the folder follows as soon as nothing
//! works in it and no game runs from it ([`apply`]): one rule for all of it. Nothing ever
//! goes over a file that is there, and what is taken out goes to the Recycle Bin.

use std::{
    collections::{HashMap, HashSet},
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
        Fit, Kind, any_fits,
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
}

/// Why a file cannot be used on this server. It is off while that is so.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Bad {
    /// The server has the same mod.
    Server,
    /// It is for this loader.
    Loader(&'static str),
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
    Turn(Place, String, bool),
    All(Place, bool),
    Put(Place, Vec<New>),
    TakeOut(Place, String),
    Back(Undo),
}

/// How a change is taken back.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Undo {
    /// What was put in goes, if it is still that file.
    added: Vec<(Place, String, Stamp)>,
    /// What went comes back.
    gone: Vec<Gone>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Gone {
    place: Place,
    name: String,
    on: bool,
    note: Option<Note>,
    /// The copy that is kept for it.
    kept: PathBuf,
}

/// By this a file is known again.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
struct Stamp {
    size: u64,
    written: i64,
}

impl Stamp {
    fn of(entry: &Entry) -> Stamp {
        Stamp {
            size: entry.meta.len(),
            written: written(&entry.meta),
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
    /// What was put in, and what came along with it, by their titles.
    pub put: Vec<Mine>,
    pub along: Vec<String>,
    pub out: Vec<String>,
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
            ([one], []) => said.push(format!("{} 넣었습니다", with(&one.title, "을", "를"))),
            ([one], along) => said.push(format!(
                "{} 함께 필요한 {}도 넣었습니다",
                with(&one.title, "과", "와"),
                along.join(", ")
            )),
            (many, _) => said.push(format!("{}개를 넣었습니다", many.len())),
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

type At = (Place, String);

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
struct Notes {
    schema: u32,
    manager: String,
    server: String,
    files: Vec<Note>,
    all_off: Vec<Place>,
    /// What the app turned off and the friend has on.
    held: Vec<At>,
    /// What the friend turned off here.
    off: Vec<At>,
    /// What is still to be turned on or off, and to be taken out.
    turn: Vec<(Place, String, bool)>,
    out: Vec<At>,
}

fn is_at(one: &At, place: Place, name: &str) -> bool {
    one.0 == place && key(&one.1) == key(name)
}

fn has(list: &[At], place: Place, name: &str) -> bool {
    list.iter().any(|one| is_at(one, place, name))
}

fn drop_from(list: &mut Vec<At>, place: Place, name: &str) {
    list.retain(|one| !is_at(one, place, name));
}

fn note_in(list: &mut Vec<At>, place: Place, name: &str) {
    if !has(list, place, name) {
        list.push((place, name.to_string()));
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
    let folder = game.state.join(NOTES);
    std::fs::create_dir_all(&folder).map_err(failed(&folder))?;
    let bytes = serde_json::to_vec(notes).map_err(|_| crate::Error::NotWritten)?;
    Ok(write_atomic(&file_of(game), &bytes)?)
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
    let files = notes.files.into_iter().map(|note| (note.place, note.name));
    let all = files.chain(notes.held).chain(notes.off);
    all.map(|(place, name)| key(&format!("{}/{name}{OFF}", folder_of(place))))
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
    let mut all = Vec::new();
    for place in PLACES {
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
                stamp: Stamp::of(&entry),
                name,
            });
        }
        // One that is there twice is the one that is on.
        found.sort_by_key(|one| !one.is_on);
        let mut names = HashSet::new();
        found.retain(|one| names.insert(key(&one.name)));
        all.extend(found);
    }
    Ok(all)
}

type FactsOf = HashMap<PathBuf, (Stamp, Arc<Facts>)>;

/// What a mod says of itself. Read once as long as the file is the same.
fn facts(found: &Found) -> Arc<Facts> {
    static READ: LazyLock<Mutex<FactsOf>> = LazyLock::new(Mutex::default);
    if found.place != Place::Mod {
        return Arc::default();
    }
    if let Some((stamp, facts)) = lock(&READ).get(&found.path)
        && *stamp == found.stamp
    {
        return facts.clone();
    }
    let facts = Arc::new(facts_of(&found.path).unwrap_or_default());
    let mut read = lock(&READ);
    if read.len() >= MAX_FACTS {
        read.clear();
    }
    read.insert(found.path.clone(), (found.stamp, facts.clone()));
    facts
}

fn loader_name(loader: &str) -> &'static str {
    match loader {
        "fabric" => "Fabric",
        "quilt" => "Quilt",
        "forge" => "Forge",
        "neoforge" => "NeoForge",
        _ => "다른 로더",
    }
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
fn judge(found: &Found, notes: &Notes, laid: &fit::Laid, base: Option<&Base>) -> Mine {
    let facts = facts(found);
    let note = notes.files.iter().find(|note| {
        note.place == found.place
            && note.stamp == found.stamp
            && key(&note.name) == key(&found.name)
    });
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
            bad = Some(Bad::Loader(loader_name(told[0])));
        } else if only {
            bad = Some(Bad::ServerOnly);
        } else if let Some(game) = other_game {
            doubt = Some(Doubt::Game(game));
        } else if is_mod && told.is_empty() {
            doubt = Some(Doubt::Untold);
        }
    }
    let (place, name) = (found.place, &found.name);
    let turned = notes.turn.iter().rev();
    let turned = turned
        .clone()
        .find(|one| one.0 == place && key(&one.1) == key(name));
    let title = note.map(|note| note.title.clone()).or(facts.name.clone());
    Mine {
        place,
        name: name.clone(),
        title: title.unwrap_or_else(|| found.was.as_ref().unwrap_or(name).clone()),
        number: note
            .and_then(|note| note.number.clone())
            .or(facts.version.clone()),
        project: note.and_then(|note| note.project.clone()),
        on: turned.map_or(
            found.is_on || found.was.is_some() || has(&notes.held, place, name),
            |one| one.2,
        ),
        bad,
        doubt,
    }
}

fn listed(game: &Game, notes: &Notes, base: Option<&Base>) -> Result<List> {
    let laid = fit::laid(game)?;
    let found = look(game, &laid)?;
    let there = found
        .iter()
        .filter(|one| !has(&notes.out, one.place, &one.name));
    let mut files: Vec<Mine> = there.map(|one| judge(one, notes, &laid, base)).collect();
    files.sort_by_cached_key(|one| (key(&one.title), key(&one.name)));
    Ok(List {
        number: LISTS.fetch_add(1, Ordering::SeqCst) + 1,
        files,
        all_off: notes.all_off.clone(),
    })
}

/// Has the folder follow what was noted. Only for who has the turn of the folder, while no
/// game runs from it. What did not go is told.
fn follow(
    game: &Game,
    notes: &mut Notes,
    base: Option<&Base>,
    to_bin: &dyn Fn(&Path) -> Result<()>,
) -> Result<Vec<String>> {
    let laid = fit::laid(game)?;
    let mut stay = Vec::new();
    for (place, name) in std::mem::take(&mut notes.out) {
        let found = look(game, &laid)?;
        let one = found
            .iter()
            .find(|one| is_at(&(place, name.clone()), one.place, &one.name));
        if let Some(one) = one
            && to_bin(&one.path).is_err()
        {
            stay.push(name);
            continue;
        }
        drop_from(&mut notes.held, place, &name);
        drop_from(&mut notes.off, place, &name);
        let is_it = |note: &Note| note.place == place && key(&note.name) == key(&name);
        notes.files.retain(|note| !is_it(note));
    }
    let found = look(game, &laid)?;
    let mut waits = Vec::new();
    for one in &found {
        let (place, name) = (one.place, &one.name);
        let mine = judge(one, notes, &laid, base);
        // What the server has too is turned by the fit of its files.
        if one.was.is_some() {
            continue;
        }
        // While nobody knows the game of the server, what is held off stays so.
        let unknown = base.is_none() && has(&notes.held, place, name);
        let is_held = notes.all_off.contains(&place) || mine.bad.is_some() || unknown;
        let to_be = mine.on && !is_held;
        if to_be != one.is_on {
            let folder = one.path.parent().unwrap_or(&game.folder);
            let to = match to_be {
                true => folder.join(name),
                false => folder.join(format!("{name}{OFF}")),
            };
            // Something holds it, or the other name is taken: it is tried the next time.
            if let Err(error) = rename_new(&one.path, &to) {
                tracing::info!("a file is not turned: {:?}", error.kind());
                waits.push((place, name.clone(), mine.on));
                continue;
            }
        }
        drop_from(&mut notes.held, place, name);
        drop_from(&mut notes.off, place, name);
        match mine.on {
            true if is_held => note_in(&mut notes.held, place, name),
            true => {}
            false => note_in(&mut notes.off, place, name),
        }
    }
    notes.turn = waits;
    let is_there = |place: Place, name: &str| {
        let mut found = found.iter();
        found.any(|one| one.place == place && key(&one.name) == key(name))
    };
    notes.held.retain(|(place, name)| is_there(*place, name));
    notes.off.retain(|(place, name)| is_there(*place, name));
    notes.files.retain(|note| is_there(note.place, &note.name));
    Ok(stay)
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

/// Puts one file into the folder, beside all that is there. Tells its name there, and what
/// of the friend's it takes the place of.
fn put_one(
    game: &Game,
    notes: &mut Notes,
    pack: Option<&Pack>,
    place: Place,
    new: &New,
) -> Result<(String, Vec<String>), Why> {
    let is_one_of = is_file_name(&new.name) && is_named_as(place, &new.name);
    if !is_one_of {
        return Err(Why::NotOne(place));
    }
    let failed_as = |error: crate::Error| why(&error, place);
    let read = read_file(&new.file, &new.name, &CancellationToken::new());
    let (facts, sha512) = read.map_err(|error| failed_as(error.into()))?;
    let version = new.known.as_ref().map(|(.., version)| version);
    let of_mods = ["fabric", "quilt", "forge", "neoforge"];
    let known_mod = version.is_some_and(|version| {
        let mut loaders = version.loaders.iter();
        loaders.any(|loader| of_mods.contains(&loader.as_str()))
    });
    let is_other = !facts.kinds.is_empty() && !facts.kinds.contains(&Kind::Mod) && !known_mod;
    if (place == Place::Mod && is_other) || !is_one(place, &new.file) {
        return Err(Why::NotOne(place));
    }

    let laid = fit::laid(game).map_err(failed_as)?;
    let found = look(game, &laid).map_err(failed_as)?;
    let size = std::fs::metadata(&new.file).map_or(0, |meta| meta.len());
    let project = version.map(|version| version.project.as_str());
    let mut over = Vec::new();
    for one in found.iter().filter(|one| one.place == place) {
        if has(&notes.out, place, &one.name) {
            continue;
        }
        let is_it = || sha512_of(&one.path).is_ok_and(|there| there == sha512);
        if one.stamp.size == size && is_it() {
            return Err(Why::There);
        }
        let its = self::facts(one);
        let same_mod = place == Place::Mod && facts.id.is_some() && facts.id == its.id;
        let note = notes.files.iter().find(|note| {
            note.place == place && note.stamp == one.stamp && key(&note.name) == key(&one.name)
        });
        let its_project = note.and_then(|note| Some(note.project.as_ref()?.id.as_str()));
        if same_mod || (project.is_some() && project == its_project) {
            over.push(one.name.clone());
        }
    }

    let dir = game.folder.join(folder_of(place));
    std::fs::create_dir_all(&dir).map_err(|error| failed_as(failed(&dir)(error).into()))?;
    let there = listing(&dir).map_err(failed_as)?;
    // Neither a name of the server's, whether its file is laid or not, nor one that is
    // there, on or off.
    let mut taken: HashSet<String> = there.into_keys().collect();
    let of_server = pack.iter().flat_map(|pack| &pack.files);
    taken.extend(
        of_server
            .filter(|file| file.place == place)
            .map(|file| key(&file.name)),
    );
    let is_free = |name: &String| {
        !taken.contains(&key(name)) && !taken.contains(&key(&format!("{name}{OFF}")))
    };
    let (stem, ending) = new.name.rsplit_once('.').ok_or(Why::Other)?;
    let others = (2..=OTHER_NAMES).map(|number| format!("{stem} ({number}).{ending}"));
    let mut names = std::iter::once(new.name.clone()).chain(others);
    let name = names.find(is_free).ok_or(Why::Other)?;
    // Under a name that nothing is loaded by until all of it is there.
    let beside = dir.join(format!("{}.part", uuid::Uuid::new_v4()));
    let to = dir.join(&name);
    copy_new(&new.file, &beside, &sha512).map_err(failed_as)?;
    if let Err(error) = rename_new(&beside, &to) {
        let _ = std::fs::remove_file(&beside);
        return Err(failed_as(failed(&to)(error).into()));
    }
    let meta = std::fs::symlink_metadata(&to).map_err(|_| Why::Other)?;
    let title = new.known.as_ref().map(|(title, ..)| title.clone());
    let of_servers = ["server_only", "dedicated_server_only"];
    let environment = version.and_then(|version| version.environment.as_deref());
    notes.files.push(Note {
        place,
        name: name.clone(),
        stamp: Stamp {
            size: meta.len(),
            written: written(&meta),
        },
        title: title.or(facts.name).unwrap_or_else(|| name.clone()),
        number: version
            .map(|version| version.number.clone())
            .or(facts.version),
        project: new.known.as_ref().map(|(_, slug, version)| Project {
            id: version.project.clone(),
            slug: slug.clone(),
        }),
        loaders: version.map_or_else(Vec::new, |version| version.loaders.clone()),
        games: version.map_or_else(Vec::new, |version| version.games.clone()),
        server_only: environment.is_some_and(|it| of_servers.contains(&it)),
    });
    Ok((name, over))
}

/// Notes that a file is to go, and keeps a copy to put it back by.
fn take_one(game: &Game, notes: &mut Notes, place: Place, name: &str) -> Result<Option<Gone>> {
    let laid = fit::laid(game)?;
    let found = look(game, &laid)?;
    let one = found
        .iter()
        .find(|one| is_at(&(place, name.to_string()), one.place, &one.name));
    let Some(one) = one.filter(|one| !has(&notes.out, place, &one.name)) else {
        return Ok(None);
    };
    let folder = game.state.join(NOTES).join(KEPT);
    std::fs::create_dir_all(&folder).map_err(failed(&folder))?;
    let kept = folder.join(uuid::Uuid::new_v4().to_string());
    if std::fs::hard_link(&one.path, &kept).is_err() {
        let sha512 = sha512_of(&one.path).map_err(failed(&one.path))?;
        copy_new(&one.path, &kept, &sha512)?;
    }
    let mine = judge(one, notes, &laid, None);
    let mut files = notes.files.iter();
    let note = files.find(|note| note.place == place && key(&note.name) == key(name));
    let gone = Gone {
        place,
        name: one.name.clone(),
        on: mine.on,
        note: note.cloned(),
        kept,
    };
    note_in(&mut notes.out, place, &one.name);
    Ok(Some(gone))
}

/// Puts back what was taken out, under its name if that is free.
fn put_back(game: &Game, notes: &mut Notes, gone: &Gone) -> Result<()> {
    let Gone {
        place, name, on, ..
    } = gone;
    let dir = game.folder.join(folder_of(*place));
    if has(&notes.out, *place, name) {
        drop_from(&mut notes.out, *place, name);
        return Ok(());
    }
    std::fs::create_dir_all(&dir).map_err(failed(&dir))?;
    let there = listing(&dir)?;
    let taken = |name: &str| there.contains_key(&key(name));
    if taken(name) || taken(&format!("{name}{OFF}")) {
        return Err(CoreError::Exists { name: name.clone() }.into());
    }
    // It comes back off, and is turned on by what is noted.
    let to = dir.join(format!("{name}{OFF}"));
    let sha512 = sha512_of(&gone.kept).map_err(failed(&gone.kept))?;
    copy_new(&gone.kept, &to, &sha512)?;
    notes.turn.push((*place, name.clone(), *on));
    notes.files.extend(gone.note.clone());
    Ok(())
}

/// Does what is asked for and has the folder follow, if `can_follow`: by who has the turn
/// of the folder, while no game runs from it. Waits for the disk.
pub fn change(
    game: &Game,
    base: Option<&Base>,
    pack: Option<&Pack>,
    change: Change,
    can_follow: bool,
    to_bin: &dyn Fn(&Path) -> Result<()>,
) -> Result<Done> {
    let _one = lock(&WRITING);
    let before = read_notes(game);
    let mut notes = before.clone();
    let mut done = Done::default();
    let mut undo = Undo::default();
    let mut put: Vec<(Place, String, bool)> = Vec::new();
    match change {
        Change::Look | Change::Follow => {}
        Change::Turn(place, name, on) => {
            let is_it = |one: &(Place, String, bool)| one.0 == place && key(&one.1) == key(&name);
            notes.turn.retain(|one| !is_it(one));
            notes.turn.push((place, name, on));
        }
        Change::All(place, on) => {
            notes.all_off.retain(|one| *one != place);
            if !on {
                notes.all_off.push(place);
            }
        }
        Change::Put(place, files) => {
            drop_kept(&game.state);
            for new in files {
                let (name, over) = match put_one(game, &mut notes, pack, place, &new) {
                    Ok(done) => done,
                    // What another needs and is there is no news.
                    Err(Why::There) if new.along => continue,
                    Err(why) => {
                        done.refused.push((new.name, why));
                        continue;
                    }
                };
                for name in over {
                    match take_one(game, &mut notes, place, &name) {
                        Ok(gone) => undo.gone.extend(gone),
                        Err(_) => done.refused.push((name, Why::Bin)),
                    }
                }
                let stamp = notes.files.last().map(|note| note.stamp);
                undo.added
                    .extend(stamp.map(|stamp| (place, name.clone(), stamp)));
                put.push((place, name, new.along));
            }
        }
        Change::TakeOut(place, name) => {
            drop_kept(&game.state);
            if let Some(gone) = take_one(game, &mut notes, place, &name)? {
                undo.gone.push(gone);
            }
        }
        Change::Back(back) => {
            let found = look(game, &fit::laid(game)?)?;
            for (place, name, stamp) in &back.added {
                let mut found = found.iter();
                let is_it = |one: &Found| {
                    one.place == *place && key(&one.name) == key(name) && one.stamp == *stamp
                };
                if found.any(is_it) {
                    note_in(&mut notes.out, *place, name);
                }
            }
            // What was put in goes first: the other may have had its name.
            if can_follow && !back.added.is_empty() {
                let stay = follow(game, &mut notes, base, to_bin)?;
                done.refused
                    .extend(stay.into_iter().map(|name| (name, Why::Bin)));
            }
            for gone in &back.gone {
                if put_back(game, &mut notes, gone).is_err() {
                    done.refused.push((gone.name.clone(), Why::Other));
                }
            }
        }
    }
    let titles = listed_titles(game, &before, &undo);
    // Before anything of it is done, so that it goes on after an end in the middle.
    if notes != before {
        write_notes(game, &notes)?;
    }
    if can_follow {
        let noted = notes.clone();
        let stay = follow(game, &mut notes, base, to_bin)?;
        undo.gone
            .retain(|gone| !stay.iter().any(|name| key(name) == key(&gone.name)));
        done.refused
            .extend(stay.into_iter().map(|name| (name, Why::Bin)));
        if notes != noted {
            write_notes(game, &notes)?;
        }
    }
    done.waits = !notes.turn.is_empty() || !notes.out.is_empty() || !can_follow;
    done.list = listed(game, &notes, base)?;
    for (place, name, along) in put {
        let mut files = done.list.files.iter();
        let one = files.find(|one| one.place == place && one.name == name);
        match one.cloned() {
            Some(one) if along => done.along.push(one.title),
            Some(one) => done.put.push(one),
            None => {}
        }
    }
    if done.put.is_empty() {
        let gone = undo.gone.iter();
        let title = |gone: &Gone| titles.get(&gone.name).cloned().unwrap_or(gone.name.clone());
        done.out = gone.map(title).collect();
    }
    done.undo = (undo != Undo::default()).then_some(undo);
    Ok(done)
}

/// What the files that go were called.
fn listed_titles(game: &Game, notes: &Notes, undo: &Undo) -> HashMap<String, String> {
    let gone = |name: &str| undo.gone.iter().any(|gone| gone.name == name);
    if undo.gone.is_empty() {
        return HashMap::new();
    }
    let files = listed(game, notes, None).map(|list| list.files);
    let files = files.unwrap_or_default().into_iter();
    files
        .filter(|one| gone(&one.name))
        .map(|one| (one.name, one.title))
        .collect()
}
