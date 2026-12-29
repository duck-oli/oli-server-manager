//! What putting a project of Modrinth's in for friends takes: its version for
//! a friend's game, and of what that needs what neither the server nor friends
//! have.

use std::collections::{HashSet, VecDeque};

use mcsm_link::{LoaderKind, Place};

use super::{AddedFrom, Friends};
use crate::Result;
use crate::content::choose::best;
use crate::content::modrinth::{How, Version};
use crate::content::{Contents, Fit, Kind};

/// How many projects are taken in by one choosing.
const MOST: usize = 100;

/// What Modrinth calls the loaders of a file of `place`, for a friend's game on
/// the game `game` with the loader `kind`.
pub fn loaders_for(place: Place, kind: LoaderKind, game: &str) -> Vec<&'static str> {
    match place {
        // Resource packs are of the game itself.
        Place::ResourcePack => vec!["minecraft"],
        Place::Shader => vec!["iris", "optifine", "canvas", "vanilla"],
        Place::Mod => match kind {
            LoaderKind::Fabric => vec!["fabric"],
            LoaderKind::Quilt => vec!["quilt", "fabric"],
            LoaderKind::Forge => vec!["forge"],
            // The first NeoForge ran the mods of Forge as they were.
            LoaderKind::NeoForge if game == "1.20.1" => vec!["neoforge", "forge"],
            LoaderKind::NeoForge => vec!["neoforge"],
        },
    }
}

impl Contents {
    /// The version of `project` that fits a friend's game of the server, and
    /// what it needs that is not there already, each with its title. The first
    /// is the one asked for. Nothing where it, or something it needs, has no
    /// version that fits.
    pub async fn choose_for_friends(
        &self,
        id: &str,
        place: Place,
        project: &str,
        title: &str,
    ) -> Result<Vec<(String, Version)>> {
        let game = self
            .store()
            .with_server(id, |server| Ok(server.config.game.clone()))?;
        // A server without mods: friends who are given one take Fabric.
        let loader = self.friends_loader(id)?;
        let kind = loader.map_or(LoaderKind::Fabric, |loader| loader.kind);
        let fit = Fit {
            kind: Kind::Mod,
            loaders: loaders_for(place, kind, &game),
            game,
        };
        let mut have: HashSet<String> = HashSet::new();
        if place == Place::Mod {
            // A server without mods has none of them.
            have = self.projects(id, Kind::Mod).await.unwrap_or_default();
            let own = Friends::at(self.state()).own(id)?;
            have.extend(own.into_iter().filter_map(|added| match added.from {
                AddedFrom::Modrinth { project, .. } => Some(project),
                _ => None,
            }));
        }
        have.insert(project.to_string());

        let mut chosen: Vec<(String, Version)> = Vec::new();
        let mut wanted = VecDeque::from([(project.to_string(), None::<String>)]);
        while let Some((project, version)) = wanted.pop_front() {
            if chosen.len() >= MOST {
                break;
            }
            let versions = self.versions_for(&project, &fit).await?;
            let named = version.and_then(|id| versions.iter().find(|one| one.id == id));
            let Some(found) = named.or_else(|| best(&versions, false)).cloned() else {
                return Ok(Vec::new());
            };
            let needs = found.needs.iter().filter(|need| need.how == How::Required);
            for need in needs.filter(|_| place == Place::Mod) {
                if let Some(project) = need.project.clone()
                    && have.insert(project.clone())
                {
                    wanted.push_back((project, need.version.clone()));
                }
            }
            chosen.push((found.project.clone(), found));
        }

        // The first is called as the user saw it; what comes along, as Modrinth
        // calls it.
        let along: Vec<String> = chosen.iter().skip(1).map(|(id, _)| id.clone()).collect();
        let listed = match along.is_empty() {
            true => Vec::new(),
            false => self.projects_named(&along).await?,
        };
        for (ix, (name, _)) in chosen.iter_mut().enumerate() {
            if ix == 0 {
                *name = title.to_string();
            } else if let Some(listed) = listed.iter().find(|one| one.id == *name) {
                name.clone_from(&listed.title);
            }
        }
        Ok(chosen)
    }
}
