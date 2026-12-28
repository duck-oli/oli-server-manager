//! Which versions are put into a server, and what they need.
//!
//! What Modrinth answers can name anything: a need can lead back to where it
//! came from, or go on without end.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use futures_util::StreamExt;

use super::list::{Look, fit_of, known, put_off, takes, within};
use super::modrinth::{Channel, How, Need, Project, Version};
use super::{Contents, Held, Item, ItemId, Kind, Known, lock};
use crate::model::Server;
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
    /// What it takes the place of.
    pub over: Option<ItemId>,
}

/// Two that do not go together, by their titles.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Clash {
    pub new: String,
    pub has: String,
}

/// The newest release, a beta if there is none, and an alpha if there is neither.
/// With `betas`, a beta counts as much as a release.
pub fn best(versions: &[Version], betas: bool) -> Option<&Version> {
    let newest = |taken: &dyn Fn(Channel) -> bool| {
        let of = versions.iter().filter(|version| taken(version.channel));
        of.max_by_key(|version| version.published)
    };
    newest(&|channel| channel == Channel::Release || betas && channel == Channel::Beta)
        .or_else(|| newest(&|channel| channel == Channel::Beta))
        .or_else(|| newest(&|_| true))
}

/// One that is in the server already.
struct Here {
    item: Item,
    kind: Kind,
    /// What is noted of it, if Modrinth knows which version it is.
    known: Option<Known>,
}

/// The one of this kind that is of the project, one that is on before one that
/// is off.
fn of_project<'a>(here: &'a [Here], project: &str, kind: Kind) -> Option<&'a Here> {
    let of = here.iter().filter(|here| {
        let known = here.known.as_ref();
        here.kind == kind && known.and_then(|known| known.project.as_deref()) == Some(project)
    });
    of.min_by_key(|here| !here.item.on)
}

/// Something that is needed and not there.
struct Want {
    project: String,
    version: Option<String>,
    /// The kind of what needs it.
    kind: Kind,
}

/// What was found for a [`Want`].
enum Got {
    Version(Kind, Box<Version>),
    /// It is there as another kind than that of what needs it.
    There,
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

            let asked = [project.to_string()];
            let listed = within(self.modrinth.projects(&asked)).await?;
            let listed = listed
                .into_iter()
                .find(|listed| listed.id == project || listed.slug == project)
                .ok_or(Error::HttpStatus(404))?;
            let there = of_project(&here, &listed.id, kind);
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
            self.with_needs(&look.server, &here, vec![put], 1).await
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
            let mut unusable = None;
            for (kind, entries) in &look.found {
                let wanted = entries
                    .iter()
                    .any(|entry| items.iter().any(|item| item.as_str() == entry.at));
                if let Some(fit) = fit_of(&look.server, *kind).filter(|_| wanted) {
                    let asked = self.ask_newest(id, &held, &fit, entries).await;
                    put_off(asked, &mut unusable)?;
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
                for here in picked {
                    let Some(known) = &here.known else { continue };
                    let fit = fit_of(&look.server, here.kind);
                    let offer = memory.newer.get(&known.sha512);
                    let offer = offer.filter(|offer| Some(&offer.fit) == fit.as_ref());
                    // Not answered about: that is not the same as up to date.
                    if offer.is_none()
                        && let Some(error) = unusable.take()
                    {
                        return Err(error);
                    }
                    let newer = offer.and_then(|offer| offer.version.as_ref());
                    if let Some(version) = newer.filter(|_| here.item.newer.is_some())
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
                    // One Modrinth lists no more keeps the name it had.
                    let listed = listed.get(&version.project).cloned();
                    let listed = listed.unwrap_or_else(|| Project {
                        id: version.project.clone(),
                        slug: version.project.clone(),
                        title: here.item.name.clone(),
                        icon: here.item.icon.clone(),
                        categories: Vec::new(),
                    });
                    Put::of(here.kind, version, listed, Some(here.item.at.clone()))
                })
                .collect();
            self.with_needs(&look.server, &here, puts, 0).await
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
                    let known = of
                        .and_then(|entry| known(record, entry))
                        .filter(|known| known.version.is_some())
                        .cloned();
                    Here {
                        item,
                        kind: *kind,
                        known,
                    }
                }));
            }
            (look, here)
        })
        .await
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
        mut puts: Vec<Put>,
        mut taken: usize,
    ) -> Result<Choice> {
        let chosen = puts.len();
        let mut missing = Vec::new();
        // By project and the kind of what needs it, so that a circle ends.
        let mut seen: HashSet<(String, Kind)> = puts
            .iter()
            .map(|put| (put.version.project.clone(), put.kind))
            .collect();
        // Level by level: what the last level brought in may need more.
        let mut level = 0;
        for depth in 1.. {
            let mut wanted = Vec::new();
            for put in &puts[level..] {
                let needs = put.version.needs.iter();
                for need in needs.filter(|need| need.how == How::Required) {
                    let Some(project) = &need.project else {
                        missing.push(String::new());
                        continue;
                    };
                    if of_project(here, project, put.kind).is_none()
                        && seen.insert((project.clone(), put.kind))
                    {
                        wanted.push(Want {
                            project: project.clone(),
                            version: need.version.clone(),
                            kind: put.kind,
                        });
                    }
                }
            }
            if wanted.is_empty() {
                break;
            }
            level = puts.len();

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

            let got: Vec<(Want, Result<Got>)> = futures_util::stream::iter(wanted)
                .map(|want| {
                    let is_listed = listed.contains_key(&want.project);
                    async move {
                        let got = match is_listed {
                            true => self.find(server, here, &want).await,
                            false => Ok(Got::Nothing),
                        };
                        (want, got)
                    }
                })
                .buffered(AT_ONCE)
                .collect()
                .await;
            for (want, got) in got {
                match got? {
                    Got::Version(kind, version) => {
                        let in_already = puts
                            .iter()
                            .any(|put| put.kind == kind && put.version.project == want.project);
                        if let Some(listed) = listed.get(&want.project)
                            && !in_already
                        {
                            puts.push(Put::of(kind, *version, listed.clone(), None));
                        }
                    }
                    Got::There => {}
                    Got::Nothing => missing.push(title(&want)),
                }
            }
        }

        let along = puts[chosen..].iter().map(|put| put.title.clone()).collect();
        let clashes = clashes(&puts, here);
        Ok(Choice {
            puts,
            along,
            clashes,
            missing,
        })
    }

    /// The version that comes in for a need: of the kind of what needs it, or,
    /// with none of that kind, of another one the server takes. The version the
    /// need names is taken if it is one of those.
    async fn find(&self, server: &Server, here: &[Here], want: &Want) -> Result<Got> {
        let others = KINDS.into_iter().filter(|kind| *kind != want.kind);
        for kind in std::iter::once(want.kind).chain(others) {
            if kind != want.kind && of_project(here, &want.project, kind).is_some() {
                return Ok(Got::There);
            }
            let Some(fit) = fit_of(server, kind) else {
                continue;
            };
            let mut versions = within(self.modrinth.versions(&want.project, &fit)).await?;
            versions.retain(|version| version.project == want.project && takes(version, &fit));
            let named = versions
                .iter()
                .find(|version| Some(&version.id) == want.version.as_ref());
            if let Some(version) = named.or_else(|| best(&versions, false)) {
                return Ok(Got::Version(kind, Box::new(version.clone())));
            }
        }
        Ok(Got::Nothing)
    }
}

impl Choice {
    /// Nothing to put in.
    fn nothing(missing: Vec<String>) -> Choice {
        Choice {
            puts: Vec::new(),
            along: Vec::new(),
            clashes: Vec::new(),
            missing,
        }
    }
}

impl Put {
    fn of(kind: Kind, version: Version, project: Project, over: Option<ItemId>) -> Put {
        Put {
            kind,
            version,
            title: project.title,
            slug: project.slug,
            icon: project.icon,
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
/// which at least one is new.
fn clashes(puts: &[Put], here: &[Here]) -> Vec<Clash> {
    let replaced: HashSet<&ItemId> = puts.iter().filter_map(|put| put.over.as_ref()).collect();
    // What is off, and what stays off under a new version, is in nobody's way.
    let off: HashSet<&ItemId> = here
        .iter()
        .filter(|here| !here.item.on)
        .map(|here| &here.item.at)
        .collect();
    let new = puts
        .iter()
        .filter(|put| !put.over.as_ref().is_some_and(|over| off.contains(over)))
        .map(|put| Party {
            title: &put.title,
            project: &put.version.project,
            version: &put.version.id,
            needs: &put.version.needs,
            new: true,
        });
    let stays = here
        .iter()
        .filter(|here| here.item.on && !replaced.contains(&here.item.at))
        .filter_map(|here| {
            let known = here.known.as_ref()?;
            Some(Party {
                title: &here.item.name,
                project: known.project.as_deref()?,
                version: known.version.as_deref()?,
                needs: &known.needs,
                new: false,
            })
        });
    let parties: Vec<Party> = new.chain(stays).collect();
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
