//! What putting a project of Modrinth's into the game of one player takes: its version
//! for that game, and of what it needs what the player does not have.

use std::collections::{HashMap, VecDeque};

use mcsm_link::Place;

use super::choose::best;
use super::list::within;
use super::modrinth::{How, Modrinth, Version};
use super::{Fit, any_fits};
use crate::Result;

/// How many projects are taken in by one choosing.
const MOST: usize = 100;
/// And how many needs are gone through, whatever Modrinth answers.
const STEPS: usize = 1000;

/// What came of choosing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Chosen {
    /// The versions, each with the title of its project. The first is the one that was
    /// asked for.
    These(Vec<(String, Version)>),
    /// It, or something it needs, has no version that fits.
    Nothing,
    /// It does not go together with this project, which is there.
    Clash(String),
}

/// Whether the version runs in the game of a player.
fn takes(version: &Version, fit: &Fit) -> bool {
    let of_servers = ["server_only", "dedicated_server_only"];
    version.games.contains(&fit.game)
        && !version.loaders.is_empty()
        && any_fits(&version.loaders, fit)
        && !version
            .environment
            .as_deref()
            .is_some_and(|it| of_servers.contains(&it))
        && version.main_file().is_some()
}

/// What is there already of a project.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct There {
    /// The number of its version, if that is known. One that is not does for
    /// whatever needs it.
    pub version: Option<String>,
    /// Another version may take its place.
    pub gives_way: bool,
}

/// The versions that needs name, each asked for once.
struct Named<'a> {
    modrinth: &'a Modrinth,
    asked: HashMap<String, Option<Version>>,
}

impl Named<'_> {
    async fn get(&mut self, id: &str) -> Result<Option<Version>> {
        if !self.asked.contains_key(id) {
            let ids = [id.to_string()];
            let found = within(self.modrinth.by_ids(&ids)).await?;
            let found = found.into_iter().find(|one| one.id == id);
            self.asked.insert(id.to_string(), found);
        }
        Ok(self.asked[id].clone())
    }

    /// The version `id`, if it can be had for the game and is newer than the one of
    /// the number `there`: then that one does not do for what needs it.
    async fn newer(&mut self, id: &str, there: &str, fit: &Fit) -> Result<Option<Version>> {
        if id == there {
            return Ok(None);
        }
        let named = self.get(id).await?.filter(|one| takes(one, fit));
        let (Some(named), Some(there)) = (named, self.get(there).await?) else {
            return Ok(None);
        };
        Ok((named.project == there.project && named.published > there.published).then_some(named))
    }
}

/// Chooses the best version of `project`, and what it needs that is not among `have`,
/// the projects that are there and used. All of it can be had, or it is not
/// [`Chosen::These`].
pub async fn choose_for_player(
    modrinth: &Modrinth,
    fit: &Fit,
    place: Place,
    (project, title): (&str, &str),
    have: &HashMap<String, There>,
) -> Result<Chosen> {
    let mut named = Named {
        modrinth,
        asked: HashMap::new(),
    };
    let mut listed: HashMap<String, Vec<Version>> = HashMap::new();
    // The newer versions that something named, instead of those that were chosen first.
    let mut newest: HashMap<String, Version> = HashMap::new();
    let mut chosen: Vec<Version> = Vec::new();
    // Why it cannot be, as far as nothing takes the place of what needs that.
    let mut fails = None;
    // Each with the number of the version that is asked for.
    let first = (project.to_string(), None::<String>);
    let mut wanted = VecDeque::from([first.clone()]);
    let mut steps = 0;
    while let Some((project, version)) = wanted.pop_front() {
        steps += 1;
        if steps > STEPS {
            return Ok(Chosen::Nothing);
        }
        let there = have.get(&project).filter(|_| !chosen.is_empty());
        let mut newer = None;
        if let Some(before) = chosen.iter().find(|one| one.project == project) {
            if let Some(id) = &version
                && let Some(newer) = named.newer(id, &before.id, fit).await?
            {
                // All over again with that one: what only the older one needed is not
                // needed any more.
                newest.insert(project, newer);
                chosen.clear();
                fails = None;
                wanted = VecDeque::from([first.clone()]);
            }
            continue;
        } else if let Some(there) = there {
            if let (Some(id), Some(now)) = (&version, &there.version) {
                newer = named.newer(id, now, fit).await?;
            }
            match &newer {
                None => continue,
                Some(_) if !there.gives_way => {
                    fails.get_or_insert(Chosen::Clash(project));
                    continue;
                }
                Some(_) => {}
            }
        }
        let found = match newer {
            Some(newer) => newer,
            None => {
                if !listed.contains_key(&project) {
                    let mut versions = within(modrinth.versions(&project, fit)).await?;
                    versions.retain(|one| takes(one, fit));
                    listed.insert(project.clone(), versions);
                }
                let versions = &listed[&project];
                let named = version.and_then(|id| versions.iter().find(|one| one.id == id));
                let Some(found) = named.or_else(|| best(versions, false)).cloned() else {
                    fails.get_or_insert(Chosen::Nothing);
                    continue;
                };
                found
            }
        };
        // It can be asked for by its short name.
        let found = newest.get(&found.project).cloned().unwrap_or(found);
        if chosen.iter().any(|one| one.project == found.project) {
            continue;
        }
        // Only mods need one another here: what a shader or a pack needs is of another
        // kind than its folder takes.
        for need in found.needs.iter().filter(|_| place == Place::Mod) {
            let project = match (&need.project, &need.version, need.how) {
                (Some(project), ..) => project.clone(),
                (None, Some(id), How::Required) => match named.get(id).await? {
                    Some(version) => version.project,
                    None => {
                        fails.get_or_insert(Chosen::Nothing);
                        continue;
                    }
                },
                (None, None, How::Required) => {
                    fails.get_or_insert(Chosen::Nothing);
                    continue;
                }
                _ => continue,
            };
            match need.how {
                How::Required => wanted.push_back((project, need.version.clone())),
                // One of a certain version may be another than the one that is there.
                How::Incompatible if need.version.is_none() && have.contains_key(&project) => {
                    fails.get_or_insert(Chosen::Clash(project));
                }
                _ => {}
            }
        }
        if chosen.len() == MOST {
            return Ok(Chosen::Nothing);
        }
        chosen.push(found);
    }
    if let Some(fails) = fails {
        return Ok(fails);
    }
    // The first is called as it was seen; what comes along, as Modrinth calls it.
    let along: Vec<String> = chosen
        .iter()
        .skip(1)
        .map(|one| one.project.clone())
        .collect();
    let listed = match along.is_empty() {
        true => Vec::new(),
        false => within(modrinth.projects(&along)).await?,
    };
    let titled = chosen.into_iter().enumerate().map(|(at, version)| {
        let of_it = listed.iter().find(|one| one.id == version.project);
        let name = match (at, of_it) {
            (0, _) => title.to_string(),
            (_, None) => {
                let file = version.main_file();
                file.map_or_else(String::new, |file| file.name.clone())
            }
            (_, Some(listed)) => listed.title.clone(),
        };
        (name, version)
    });
    Ok(Chosen::These(titled.collect()))
}
