//! Which versions are put into a server, and what they need.
//!
//! What Modrinth answers can name anything: a need can lead back to where it
//! came from, or go on without end.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use futures_util::StreamExt;
use tokio::time::Instant;

use super::change::{key, later};
use super::list::{Look, NEWEST_FOR, fit_of, known, takes, within};
use super::modrinth::{Channel, How, Need, Project, Version};
use super::{Contents, Fit, Held, Item, ItemId, Kind, Known, Wait, Waiting, lock};
use crate::model::Server;
use crate::provider::bad_answer;
use crate::{Error, Result};

/// How long choosing may take as a whole, however many questions it takes.
const CHOOSING: Duration = Duration::from_secs(60);
/// How far a need of a need of a need is followed.
const DEPTH: usize = 20;
/// How many projects are taken in by one choosing.
const MOST: usize = 100;
/// How many projects are asked about at once.
const AT_ONCE: usize = 4;
const KINDS: [Kind; 3] = [Kind::Mod, Kind::Plugin, Kind::DataPack];

/// What was chosen, to be looked at and put in with one change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choice {
    pub puts: Vec<Put>,
    /// What is there and off, and is turned on because it is needed. One that a
    /// put takes the place of is among them if something else needs it.
    pub on: Vec<ItemId>,
    /// The titles of what comes along because something of `puts` needs it.
    pub along: Vec<String>,
    pub clashes: Vec<Clash>,
    /// What is needed and has nothing that fits the server. One whose title is
    /// not known is an empty one: it can only be counted.
    pub missing: Vec<String>,
}

/// One version of Modrinth's that is put in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Put {
    pub kind: Kind,
    pub version: Version,
    pub title: String,
    pub slug: String,
    pub icon: Option<String>,
    /// Whether its project makes terrain. `None` where Modrinth does not say.
    pub terrain: Option<bool>,
    /// What it takes the place of.
    pub over: Option<ItemId>,
}

/// Two that do not go together, by their titles.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Clash {
    pub new: String,
    pub has: String,
}

/// What a version is chosen for.
enum Which<'a> {
    Project(&'a str),
    /// The very file whose place it takes.
    File(&'a ItemId),
}

/// The newest release, a beta if there is none, and an alpha if there is neither.
/// With `betas`, a beta counts as much as a release. Of two of one second the
/// release is taken before the beta, and that before the alpha.
pub fn best(versions: &[Version], betas: bool) -> Option<&Version> {
    let newest = |taken: &dyn Fn(Channel) -> bool| {
        let of = versions.iter().filter(|version| taken(version.channel));
        of.max_by_key(|version| {
            let rank = match version.channel {
                Channel::Release => 2,
                Channel::Beta => 1,
                Channel::Alpha => 0,
            };
            (version.published, rank)
        })
    };
    newest(&|channel| channel == Channel::Release || betas && channel == Channel::Beta)
        .or_else(|| newest(&|channel| channel == Channel::Beta))
        .or_else(|| newest(&|_| true))
}

/// The projects of what waits to be put in, and as which kind.
type Comes = HashSet<(String, Kind)>;

/// One that is in the server already.
struct Here {
    item: Item,
    kind: Kind,
    /// Where its file is now, as Windows compares it.
    place: String,
    /// What is noted of the file.
    known: Option<Known>,
}

/// The kinds whose files can do for what is needed of `kind`.
fn stand_ins(kind: Kind) -> &'static [Kind] {
    match kind {
        Kind::Mod | Kind::Plugin => &[Kind::DataPack],
        Kind::DataPack => &[Kind::Mod, Kind::Plugin],
    }
}

/// Whether a file of the kind `of` does for one of the kind `needer` that
/// needs its project. One of the same kind does. One that stands in does only
/// for a project that has nothing of the needer's kind, which `has_own` says:
/// by Modrinth where it is chosen, by what the server has and awaits at a
/// start.
pub(super) fn serves(needer: Kind, of: Kind, has_own: bool) -> bool {
    of == needer || (!has_own && stand_ins(needer).contains(&of))
}

/// Whether a put takes the place of the one at `at`.
fn replaced(puts: &[Put], at: &ItemId) -> bool {
    puts.iter().any(|put| put.over.as_ref() == Some(at))
}

/// The place in `here` of the one of one of these kinds that is of the project:
/// one that is on, else one that a put takes the place of, else one that is off.
fn of_project(here: &[Here], puts: &[Put], project: &str, kinds: &[Kind]) -> Option<usize> {
    let of = here.iter().enumerate().filter(|(_, here)| {
        let known = here.known.as_ref();
        kinds.contains(&here.kind)
            && known.and_then(|known| known.project.as_deref()) == Some(project)
    });
    of.min_by_key(|(_, here)| (!here.item.on, !replaced(puts, &here.item.at)))
        .map(|(at, _)| at)
}

/// Whether what is put in runs: it takes no place, or that of one that is on or
/// is turned on.
fn runs(put: &Put, here: &[Here], on: &[usize]) -> bool {
    let Some(over) = &put.over else { return true };
    let mut replaced = here.iter().enumerate();
    replaced.any(|(at, here)| here.item.at == *over && (here.item.on || on.contains(&at)))
}

/// What is gone through for what it needs.
enum Node {
    /// One that is put in, by its place among the puts.
    Put(usize),
    /// The same once more: what was to stay off is turned on.
    Woken(usize),
    /// One that is there and is turned on, by its place in `here`.
    On(usize),
}

/// Turns on the one at `at`, if it is off: `on` gets it, and `next` what it needs
/// in turn.
fn wake(at: usize, here: &[Here], puts: &[Put], on: &mut Vec<usize>, next: &mut Vec<Node>) {
    if here[at].item.on || on.contains(&at) {
        return;
    }
    on.push(at);
    let replacing = puts
        .iter()
        .position(|put| put.over.as_ref() == Some(&here[at].item.at));
    next.push(replacing.map_or(Node::On(at), Node::Woken));
}

/// Something that is needed and not there.
struct Want {
    project: String,
    version: Option<String>,
    /// The kind of what needs it.
    kind: Kind,
    /// Something that needs it runs.
    runs: bool,
}

/// What was found for a [`Want`].
enum Got {
    Version(Kind, Box<Version>),
    /// It is there as another kind than that of what needs it, at this place.
    There(usize),
    Nothing,
}

impl Contents {
    /// What putting in the project takes: the best version of it, or the one
    /// named, and what that needs. `version` also changes the version of one that
    /// is there already; without it nothing is chosen for such a one.
    pub async fn choose(
        &self,
        id: &str,
        kind: Kind,
        project: &str,
        version: Option<&str>,
    ) -> Result<Choice> {
        self.choose_for(id, kind, Which::Project(project), version)
            .await
    }

    /// What putting another version in the place of this very file takes, on
    /// or off, and what that version needs. Nothing if it is that version
    /// already. [`Error::Changed`] if the file is gone or waits for something,
    /// if another file of its project does, or if Modrinth does not know it.
    pub async fn choose_over(
        &self,
        id: &str,
        kind: Kind,
        item: &ItemId,
        version: &str,
    ) -> Result<Choice> {
        self.choose_for(id, kind, Which::File(item), Some(version))
            .await
    }

    async fn choose_for(
        &self,
        id: &str,
        kind: Kind,
        which: Which<'_>,
        version: Option<&str>,
    ) -> Result<Choice> {
        in_time(async {
            let held = self.held(id);
            let _turn = held.asking.lock().await;
            // A file Modrinth told nothing usable of is one it does not know.
            let (look, _) = self.recognise_in_turn(id, &held).await?;
            let (look, here) = self.here(id, &held, look).await;
            // A folder that was passed by for being a link is refused here.
            if !look.found.iter().any(|(found, _)| *found == kind) {
                self.list(id, kind).await?;
            }

            let (project, named) = match which {
                Which::Project(project) => (project.to_string(), None),
                Which::File(item) => {
                    let at = here.iter().position(|here| {
                        here.kind == kind && here.item.at == *item && here.item.waiting.is_none()
                    });
                    let project = at.and_then(|at| here[at].known.as_ref()?.project.clone());
                    // Of two files of one project not both are put in: what
                    // waits of the other one would be renewed in this one's
                    // place.
                    let free = |project: &String| {
                        !here.iter().any(|other| {
                            let of = other.known.as_ref();
                            other.kind == kind
                                && other.item.at != *item
                                && of.and_then(|known| known.project.as_ref()) == Some(project)
                                && !matches!(other.item.waiting, None | Some(Waiting::Out))
                        })
                    };
                    let Some(project) = project.filter(free) else {
                        let path = item.as_str();
                        let name = path.rsplit('/').next().unwrap_or(path).to_string();
                        return Err(Error::Changed { name });
                    };
                    (project, at)
                }
            };

            let asked = [project.clone()];
            let listed = within(self.modrinth.projects(&asked)).await?;
            let listed = listed
                .into_iter()
                .find(|listed| listed.id == project || listed.slug == project)
                .ok_or(Error::HttpStatus(404))?;
            let there = named.or_else(|| of_project(&here, &[], &listed.id, &[kind]));
            let there = there.map(|at| &here[at]);
            let same = |there: &Here| {
                let noted = there
                    .known
                    .as_ref()
                    .and_then(|known| known.version.as_deref());
                version.is_none_or(|version| noted == Some(version))
            };
            if there.is_some_and(same) {
                return Ok(Choice::nothing(Vec::new()));
            }

            let mut fitting = match fit_of(&look.server, kind) {
                Some(fit) => {
                    let mut versions = within(self.modrinth.versions(&listed.id, &fit)).await?;
                    versions.retain(|found| found.project == listed.id && takes(found, &fit));
                    versions
                }
                None => Vec::new(),
            };
            let chosen = match version {
                Some(version) => fitting.iter().position(|found| found.id == version),
                None => {
                    let best = best(&fitting, false).map(|best| best.id.clone());
                    best.and_then(|best| fitting.iter().position(|found| found.id == best))
                }
            };
            let Some(chosen) = chosen else {
                return Ok(Choice::nothing(vec![listed.title]));
            };
            let over = there.map(|there| there.item.at.clone());
            let put = Put::of(kind, fitting.swap_remove(chosen), listed, over);
            let (here, coming) = self.as_it_will_be(id, here);
            self.with_needs(&look.server, &here, &coming, vec![put], 1)
                .await
        })
        .await
    }

    /// What updating these takes: the newer version the list tells of each, and
    /// what has come to be needed. One with no newer version is passed over.
    pub async fn choose_updates(&self, id: &str, items: &[ItemId]) -> Result<Choice> {
        in_time(async {
            let held = self.held(id);
            let _turn = held.asking.lock().await;
            let (look, _) = self.recognise_in_turn(id, &held).await?;
            // An answer about the newest that was fresh when this began will do.
            let asking = Instant::now();
            let mut unusable = None;
            for (kind, entries) in &look.found {
                let wanted = entries
                    .iter()
                    .any(|entry| items.iter().any(|item| item.as_str() == entry.at));
                if let Some(fit) = fit_of(&look.server, *kind).filter(|_| wanted) {
                    self.ask_newest(id, &held, *kind, &fit, entries, &mut unusable)
                        .await?;
                }
            }
            let (look, here) = self.here(id, &held, look).await;

            let asked: HashSet<&ItemId> = items.iter().collect();
            let mut picked: Vec<&Here> = here
                .iter()
                .filter(|here| asked.contains(&here.item.at))
                .collect();
            picked.sort_by_key(|here| !here.item.on);
            // Of two files of one project one is updated, not both to the same.
            let mut projects = HashSet::new();
            let mut updates = Vec::new();
            {
                let memory = lock(&held.memory);
                // Not answered about is not the same as up to date.
                let unanswered = |path: &str| bad_answer(path, "not answered about");
                for here in picked {
                    let Some(known) = &here.known else { continue };
                    if known.version.is_none() {
                        if memory.waits(&Wait::Version(known.sha512)) {
                            return Err(unanswered("version_files"));
                        }
                        // Modrinth does not know it: it is one's own.
                        continue;
                    }
                    let Some(fit) = fit_of(&look.server, here.kind) else {
                        continue;
                    };
                    let offer = memory.newer.get(&(here.kind, known.sha512));
                    let offer = offer.filter(|offer| {
                        offer.fit == fit && asking.duration_since(offer.at) < NEWEST_FOR
                    });
                    let waits = memory.waits(&Wait::Newest(here.kind, known.sha512));
                    let Some(offer) = offer.filter(|_| !waits) else {
                        let error = unusable.take();
                        return Err(error.unwrap_or_else(|| unanswered("version_files/update")));
                    };
                    if let Some(version) = offer.version.as_ref()
                        && here.item.newer.is_some()
                        && projects.insert((version.project.clone(), here.kind))
                    {
                        updates.push((here, version.clone()));
                    }
                }
            }
            if updates.is_empty() {
                return Ok(Choice::nothing(Vec::new()));
            }

            let ids: Vec<String> = updates.iter().map(|(_, v)| v.project.clone()).collect();
            let listed = self.projects_of(&ids).await?;
            let puts = updates
                .into_iter()
                .map(|(here, version)| {
                    let over = Some(here.item.at.clone());
                    if let Some(listed) = listed.get(&version.project) {
                        return Put::of(here.kind, version, listed.clone(), over);
                    }
                    // One Modrinth lists no more keeps what was noted of it.
                    let before = Project {
                        id: version.project.clone(),
                        slug: version.project.clone(),
                        title: here.item.name.clone(),
                        icon: here.item.icon.clone(),
                        categories: Vec::new(),
                    };
                    let noted = here.known.as_ref();
                    let terrain = noted
                        .filter(|known| known.terrain || known.terrain_told)
                        .map(|known| known.terrain);
                    Put {
                        terrain,
                        ..Put::of(here.kind, version, before, over)
                    }
                })
                .collect();
            let (here, coming) = self.as_it_will_be(id, here);
            self.with_needs(&look.server, &here, &coming, puts, 0).await
        })
        .await
    }

    /// The versions of one that is from Modrinth that can be put into the server,
    /// the newest first. None for one that is not from there.
    pub async fn versions(&self, id: &str, item: &ItemId) -> Result<Vec<Version>> {
        for kind in KINDS {
            let items = match self.list(id, kind).await {
                Err(Error::Link { .. }) => continue,
                items => items?,
            };
            let Some(found) = items.into_iter().find(|found| found.at == *item) else {
                continue;
            };
            let super::From::Modrinth { project, .. } = found.from else {
                break;
            };
            let of = id.to_string();
            let server = self
                .blocking(move |contents| {
                    contents.store.with_server(&of, |server| Ok(server.clone()))
                })
                .await?;
            let Some(fit) = fit_of(&server, kind) else {
                break;
            };
            let mut versions = within(self.modrinth.versions(&project, &fit)).await?;
            versions.retain(|version| version.project == project && takes(version, &fit));
            return Ok(versions);
        }
        Ok(Vec::new())
    }

    /// What is in the server, of every kind it takes.
    async fn here(&self, id: &str, held: &Arc<Held>, look: Look) -> (Look, Vec<Here>) {
        let (id, held) = (id.to_string(), held.clone());
        self.blocking(move |contents| {
            let mut here = Vec::new();
            for (kind, entries) in &look.found {
                let items = contents.items(&id, &held, &look.server, *kind, entries);
                let mut memory = lock(&held.memory);
                let record = contents.record(&id, &mut memory);
                here.extend(items.into_iter().map(|item| {
                    let of = entries.iter().find(|entry| entry.at == item.at.as_str());
                    let known = of.and_then(|entry| known(record, entry)).cloned();
                    let place = of.map_or_else(String::new, |entry| key(&entry.path));
                    Here {
                        item,
                        kind: *kind,
                        place,
                        known,
                    }
                }));
            }
            (look, here)
        })
        .await
    }

    /// What is there as it will be once all that waits is done, and the
    /// projects of what comes where nothing is. What is to be taken out is
    /// taken for off: needed, it is turned on, which keeps it.
    fn as_it_will_be(&self, id: &str, mut here: Vec<Here>) -> (Vec<Here>, Comes) {
        let mut comes = Comes::new();
        let steps = self.waiting_steps(id);
        for step in later::coming_of(&steps) {
            let was = step.was.as_ref();
            let there = was.and_then(|was| here.iter_mut().find(|here| here.place == *was));
            match there {
                Some(there) => {
                    there.item.on = step.on == Some(true);
                    if let Some(other) = step.other {
                        there.known = other;
                    }
                }
                None => {
                    let known = step.other.flatten().filter(|_| step.on == Some(true));
                    if let Some(project) = known.and_then(|known| known.project) {
                        comes.insert((project, step.kind));
                    }
                }
            }
        }
        (here, comes)
    }

    /// The projects of these ids that Modrinth lists, by id.
    async fn projects_of(&self, ids: &[String]) -> Result<HashMap<String, Project>> {
        let listed = within(self.modrinth.projects(ids)).await?;
        Ok(listed
            .into_iter()
            .map(|listed| (listed.id.clone(), listed))
            .collect())
    }

    /// `puts`, with all they need and what does not go together with them.
    /// `taken` counts those of `puts` that are projects taken in.
    async fn with_needs(
        &self,
        server: &Server,
        here: &[Here],
        comes: &Comes,
        mut puts: Vec<Put>,
        mut taken: usize,
    ) -> Result<Choice> {
        let chosen = puts.len();
        let mut missing = Vec::new();
        // What is off and turned on, by its place in `here`.
        let mut on = Vec::new();
        // By project and kind, so that a circle ends: what was looked for, and
        // where it is if it is there as another kind.
        let mut found: HashMap<(String, Kind), Option<usize>> = puts
            .iter()
            .map(|put| ((put.version.project.clone(), put.kind), None))
            .collect();
        // Level by level: what the last level brought in may need more.
        let mut level: Vec<Node> = (0..chosen).map(Node::Put).collect();
        for depth in 1.. {
            let mut wanted: Vec<Want> = Vec::new();
            let mut places = HashMap::new();
            let mut next = Vec::new();
            for node in level {
                let (needs, kind, running) = match node {
                    Node::Put(at) | Node::Woken(at) => {
                        let put = &puts[at];
                        (&put.version.needs[..], put.kind, runs(put, here, &on))
                    }
                    Node::On(at) => {
                        let known = here[at].known.as_ref();
                        let needs = known.map_or(&[][..], |known| &known.needs);
                        (needs, here[at].kind, true)
                    }
                };
                for need in needs.iter().filter(|need| need.how == How::Required) {
                    let Some(project) = &need.project else {
                        // Counted when it was gone through the first time.
                        if !matches!(node, Node::Woken(_)) {
                            missing.push(String::new());
                        }
                        continue;
                    };
                    let there = match of_project(here, &puts, project, &[kind]) {
                        Some(at) => Some(at),
                        // It is on its way already.
                        None if comes.contains(&(project.clone(), kind)) => continue,
                        None => {
                            let key = (project.clone(), kind);
                            if let Some(&place) = places.get(&key) {
                                let want: &mut Want = &mut wanted[place];
                                want.runs |= running;
                                continue;
                            }
                            let Some(&there) = found.get(&key) else {
                                places.insert(key.clone(), wanted.len());
                                found.insert(key, None);
                                wanted.push(Want {
                                    project: project.clone(),
                                    version: need.version.clone(),
                                    kind,
                                    runs: running,
                                });
                                continue;
                            };
                            there
                        }
                    };
                    if let Some(at) = there.filter(|_| running) {
                        wake(at, here, &puts, &mut on, &mut next);
                    }
                }
            }
            if wanted.is_empty() && next.is_empty() {
                break;
            }

            let room = match depth <= DEPTH {
                true => MOST.saturating_sub(taken),
                false => 0,
            };
            let beyond = wanted.split_off(wanted.len().min(room));
            taken += wanted.len();
            // Of what is left out only so many are asked for their names.
            let named = wanted.iter().chain(beyond.iter().take(MOST));
            let ids: HashSet<String> = named.map(|want| want.project.clone()).collect();
            let listed = self
                .projects_of(&ids.into_iter().collect::<Vec<_>>())
                .await?;
            let title = |want: &Want| {
                let listed = listed.get(&want.project);
                listed.map_or_else(String::new, |listed| listed.title.clone())
            };
            missing.extend(beyond.iter().map(title));

            // As they are answered, so that the first error ends the asking.
            let puts_now = &puts;
            let mut asking = futures_util::stream::iter(wanted.into_iter().enumerate())
                .map(|(place, want)| {
                    let is_listed = listed.contains_key(&want.project);
                    async move {
                        let got = match is_listed {
                            true => self.find(server, here, puts_now, &want).await,
                            false => Ok(Got::Nothing),
                        };
                        (place, want, got)
                    }
                })
                .buffer_unordered(AT_ONCE);
            let mut answered = Vec::new();
            while let Some((place, want, got)) = asking.next().await {
                answered.push((place, want, got?));
            }
            drop(asking);
            answered.sort_by_key(|(place, ..)| *place);

            // What comes in as the kind that was wanted, known before what only
            // stands in is looked at.
            let coming: HashSet<(String, Kind)> = answered
                .iter()
                .filter_map(|(_, want, got)| match got {
                    Got::Version(kind, _) if *kind == want.kind => {
                        Some((want.project.clone(), *kind))
                    }
                    _ => None,
                })
                .collect();
            // A need ends in `puts`, in `on`, met by what runs already, or in
            // `missing`. A mod, a plugin and a data pack of one project are files
            // for different folders: each is put in once if it is needed. One that
            // only stands in is not, where another that can stand in is put in.
            // Where that one is off, it is found there, and woken.
            for (_, want, got) in answered {
                let stood_in = |puts: &[Put]| {
                    stand_ins(want.kind).iter().any(|&kind| {
                        let project = &want.project;
                        coming.contains(&(project.clone(), kind))
                            || puts
                                .iter()
                                .any(|put| put.kind == kind && put.version.project == *project)
                    })
                };
                match got {
                    Got::Version(kind, version) => {
                        if kind != want.kind && stood_in(&puts) {
                            continue;
                        }
                        found.entry((want.project.clone(), kind)).or_default();
                        let in_already = puts
                            .iter()
                            .any(|put| put.kind == kind && put.version.project == want.project);
                        if let Some(listed) = listed.get(&want.project)
                            && !in_already
                        {
                            next.push(Node::Put(puts.len()));
                            puts.push(Put::of(kind, *version, listed.clone(), None));
                        }
                    }
                    Got::There(at) => {
                        // What is put in goes before what is only there and off.
                        let only_there = !here[at].item.on && !replaced(&puts, &here[at].item.at);
                        if only_there && stood_in(&puts) {
                            continue;
                        }
                        found.insert((want.project.clone(), want.kind), Some(at));
                        found.insert((want.project, here[at].kind), Some(at));
                        if want.runs {
                            wake(at, here, &puts, &mut on, &mut next);
                        }
                    }
                    Got::Nothing => missing.push(title(&want)),
                }
            }
            level = next;
        }

        let along = puts[chosen..]
            .iter()
            .map(|put| put.title.clone())
            .chain(on.iter().map(|&at| here[at].item.name.clone()))
            .collect();
        let clashes = clashes(&puts, here, &on);
        Ok(Choice {
            on: on.iter().map(|&at| here[at].item.at.clone()).collect(),
            puts,
            along,
            clashes,
            missing,
        })
    }

    /// The version that comes in for a need, of the kind of what needs it. A mod
    /// or a plugin and a data pack stand in for one another, but only for a
    /// project that has nothing of the first kind for any game. The version the
    /// need names is taken if it is one of those that fit.
    async fn find(&self, server: &Server, here: &[Here], puts: &[Put], want: &Want) -> Result<Got> {
        let Some(fit) = fit_of(server, want.kind) else {
            return Ok(Got::Nothing);
        };
        if let Some(version) = self.fitting(want, &fit).await? {
            return Ok(Got::Version(want.kind, Box::new(version)));
        }
        let of_any_game = self.modrinth.versions_of_any_game(&want.project, &fit);
        let made_so = within(of_any_game).await?.iter().any(|version| {
            let mut loaders = version.loaders.iter();
            version.project == want.project
                && loaders.any(|loader| fit.loaders.contains(&loader.as_str()))
                && version.environment.as_deref() != Some("client_only")
        });
        let others = stand_ins(want.kind).iter().copied();
        let others: Vec<Kind> = others
            .filter(|&of| serves(want.kind, of, made_so))
            .collect();
        // What is there as any of them counts before any of them is asked for.
        if let Some(at) = of_project(here, puts, &want.project, &others) {
            return Ok(Got::There(at));
        }
        for kind in others {
            let Some(fit) = fit_of(server, kind) else {
                continue;
            };
            if let Some(version) = self.fitting(want, &fit).await? {
                return Ok(Got::Version(kind, Box::new(version)));
            }
        }
        Ok(Got::Nothing)
    }

    /// The version of what is wanted that fits: the one named, or else the best.
    async fn fitting(&self, want: &Want, fit: &Fit) -> Result<Option<Version>> {
        let mut versions = within(self.modrinth.versions(&want.project, fit)).await?;
        versions.retain(|version| version.project == want.project && takes(version, fit));
        let named = versions
            .iter()
            .find(|version| Some(&version.id) == want.version.as_ref());
        Ok(named.or_else(|| best(&versions, false)).cloned())
    }
}

impl Choice {
    /// Nothing to put in.
    fn nothing(missing: Vec<String>) -> Choice {
        Choice {
            puts: Vec::new(),
            on: Vec::new(),
            along: Vec::new(),
            clashes: Vec::new(),
            missing,
        }
    }
}

impl Put {
    fn of(kind: Kind, version: Version, project: Project, over: Option<ItemId>) -> Put {
        let terrain = Some(project.makes_terrain());
        Put {
            kind,
            version,
            title: project.title,
            slug: project.slug,
            icon: project.icon,
            terrain,
            over,
        }
    }
}

/// One side of what may not go together.
struct Party<'a> {
    title: &'a str,
    project: &'a str,
    version: &'a str,
    needs: &'a [Need],
    new: bool,
}

/// The pairs of which either says that it does not go with the other, and of
/// which at least one is new: put in, or turned on.
fn clashes(puts: &[Put], here: &[Here], on: &[usize]) -> Vec<Clash> {
    let replaced: HashSet<&ItemId> = puts.iter().filter_map(|put| put.over.as_ref()).collect();
    // What stays off under a new version is in nobody's way.
    let new = puts
        .iter()
        .filter(|put| runs(put, here, on))
        .map(|put| Party {
            title: &put.title,
            project: &put.version.project,
            version: &put.version.id,
            needs: &put.version.needs,
            new: true,
        });
    let there = here
        .iter()
        .enumerate()
        .filter(|(at, here)| (here.item.on || on.contains(at)) && !replaced.contains(&here.item.at))
        .filter_map(|(at, here)| {
            let known = here.known.as_ref()?;
            Some(Party {
                title: &here.item.name,
                project: known.project.as_deref()?,
                version: known.version.as_deref()?,
                needs: &known.needs,
                new: on.contains(&at),
            })
        });
    let parties: Vec<Party> = new.chain(there).collect();
    let mut by_project: HashMap<&str, Vec<usize>> = HashMap::new();
    let mut by_version: HashMap<&str, Vec<usize>> = HashMap::new();
    for (at, party) in parties.iter().enumerate() {
        by_project.entry(party.project).or_default().push(at);
        by_version.entry(party.version).or_default().push(at);
    }

    let mut told = HashSet::new();
    let mut clashes = Vec::new();
    for party in &parties {
        for need in party.needs {
            if need.how != How::Incompatible {
                continue;
            }
            // A need names a project, a version of one, or only the version.
            let meant = match (&need.project, &need.version) {
                (Some(project), _) => by_project.get(project.as_str()),
                (None, Some(version)) => by_version.get(version.as_str()),
                (None, None) => None,
            };
            for &with in meant.into_iter().flatten() {
                let other = &parties[with];
                let version = need.version.as_deref();
                // Nor does a project clash with itself, as whatever kinds it is there.
                if other.project == party.project
                    || version.is_some_and(|version| version != other.version)
                    || !(party.new || other.new)
                    || !told.insert((party.title.min(other.title), party.title.max(other.title)))
                {
                    continue;
                }
                let (new, has) = match party.new {
                    true => (party, other),
                    false => (other, party),
                };
                clashes.push(Clash {
                    new: new.title.to_string(),
                    has: has.title.to_string(),
                });
            }
        }
    }
    clashes
}

/// Choosing that is not waited for without end. What is not done by then is
/// dropped: there is no half of a choice.
async fn in_time(choosing: impl Future<Output = Result<Choice>>) -> Result<Choice> {
    let chosen = tokio::time::timeout(CHOOSING, choosing).await;
    chosen.unwrap_or(Err(Error::Offline))
}
