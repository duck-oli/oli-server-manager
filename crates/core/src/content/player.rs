//! What putting a project of Modrinth's into the game of one player takes: its version
//! for that game, and of what it needs what the player does not have.

use std::collections::{HashSet, VecDeque};

use super::choose::best;
use super::list::within;
use super::modrinth::{How, Modrinth, Version};
use super::{Fit, any_fits};
use crate::Result;

/// How many projects are taken in by one choosing.
const MOST: usize = 100;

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

/// Chooses the best version of `project`, and what it needs that is not among `have`,
/// the projects that are there.
pub async fn choose_for_player(
    modrinth: &Modrinth,
    fit: &Fit,
    project: &str,
    title: &str,
    have: &HashSet<String>,
) -> Result<Chosen> {
    let mut seen = have.clone();
    seen.insert(project.to_string());
    let mut chosen: Vec<Version> = Vec::new();
    let mut wanted = VecDeque::from([(project.to_string(), None::<String>)]);
    while let Some((project, version)) = wanted.pop_front() {
        if chosen.len() == MOST {
            return Ok(Chosen::Nothing);
        }
        let mut versions = within(modrinth.versions(&project, fit)).await?;
        versions.retain(|one| takes(one, fit));
        let named = version.and_then(|id| versions.iter().find(|one| one.id == id));
        let Some(found) = named.or_else(|| best(&versions, false)).cloned() else {
            return Ok(Chosen::Nothing);
        };
        for need in &found.needs {
            let Some(project) = &need.project else {
                continue;
            };
            match need.how {
                How::Required if seen.insert(project.clone()) => {
                    wanted.push_back((project.clone(), need.version.clone()));
                }
                // One of a certain version may be another than the one that is there.
                How::Incompatible if need.version.is_none() && have.contains(project) => {
                    return Ok(Chosen::Clash(project.clone()));
                }
                _ => {}
            }
        }
        chosen.push(found);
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
