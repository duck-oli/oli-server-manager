//! What putting a project of Modrinth's in for friends takes: its version for
//! a friend's game, and of what that needs what neither the server nor friends
//! have.

use std::collections::HashMap;

use mcsm_link::{LoaderKind, Place, Source};

use super::Friends;
use crate::Result;
use crate::content::modrinth::Version;
use crate::content::{Chosen, Contents, Fit, Kind, There, choose_for_player};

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
    /// is the one asked for. Nothing where not all of it can be had, or where it
    /// does not go together with what the server has.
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
        let mut have: HashMap<String, There> = HashMap::new();
        if place == Place::Mod {
            // What only waits for the next start is there by then, in the version that
            // was chosen for the server.
            let of = id.to_string();
            let comes = self.blocking(move |contents| contents.coming(&of, Kind::Mod));
            have.extend(
                comes
                    .await
                    .into_iter()
                    .map(|project| (project, There::default())),
            );
            // What friends get now, so none that is off.
            let sent = self.for_friends(id).await?;
            let own = Friends::at(self.state()).own(id)?;
            let is_own = |sha512: &[u8; 64]| own.iter().any(|one| one.sha512.0 == *sha512);
            for file in sent.files.iter().filter(|file| file.place == Place::Mod) {
                if let Source::Modrinth {
                    project, version, ..
                } = &file.from
                {
                    let there = There {
                        version: Some(version.clone()),
                        // One of the server's stays as it is.
                        gives_way: is_own(&file.sha512),
                    };
                    have.insert(project.clone(), there);
                }
            }
        }
        let modrinth = self.modrinth();
        let asked = (project, title);
        Ok(
            match choose_for_player(modrinth, &fit, place, asked, &have).await? {
                Chosen::These(versions) => versions,
                Chosen::Nothing | Chosen::Clash(_) => Vec::new(),
            },
        )
    }
}
