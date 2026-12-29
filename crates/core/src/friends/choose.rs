//! What putting something in for friends takes: of a project of Modrinth's,
//! its version for a friend's game, and of what that needs what neither the
//! server nor friends have; of a file of the host's own, whether it is told not
//! to be for that game.

use std::collections::HashMap;
use std::path::PathBuf;

use mcsm_link::{LoaderKind, Place, Source};
use tokio_util::sync::CancellationToken;

use super::{Added, Friends, check_name, replaced_by};
use crate::Result;
use crate::content::facts::Facts;
use crate::content::modrinth::Version;
use crate::content::{
    Chosen, Contents, Fit, Kind, There, choose_for_player, kind_of_loader, made_for, read_file,
    within,
};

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
        let (game, kind) = self.friends_game(id)?;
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

/// Whether a file is told not to be one for `place` in a friend's game on the
/// game `game` with the loader `kind`: of another kind, or made for another
/// loader or version of the game, by the rules by which a file of the server's
/// is told that it may not run. One that says nothing of itself is not.
pub fn not_for_friends(
    place: Place,
    kind: LoaderKind,
    game: &str,
    facts: &Facts,
    known: Option<&Version>,
) -> bool {
    let fit = Fit {
        kind: Kind::Mod,
        loaders: loaders_for(place, kind, game),
        game: game.to_string(),
    };
    match place {
        Place::Mod => {
            let loaders = known.map_or(&[][..], |known| &known.loaders);
            let added = loaders.iter().filter_map(|loader| kind_of_loader(loader));
            // The game reads no data pack from a jar.
            let is: Vec<Kind> = facts.kinds.iter().copied().chain(added).collect();
            let other = is.contains(&Kind::Plugin) && !is.contains(&Kind::Mod);
            other || !made_for(&fit, facts, known)
        }
        // Nothing in a resource pack or a shader says that it is one, so what
        // says that it is something else is not.
        Place::ResourcePack | Place::Shader => match known {
            Some(_) => !made_for(&fit, facts, known),
            None => !facts.kinds.is_empty(),
        },
    }
}

/// What a file is that is to go in for friends, where that is asked about first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AskFirst {
    /// As it stands in the list once it is in.
    pub title: String,
    /// It is told not to be for them: see [`not_for_friends`].
    pub unfit: bool,
    /// What is for friends only and gives way to it.
    pub replaces: Vec<Added>,
}

impl Contents {
    /// What is to be asked about the file before it goes in for friends, if
    /// anything is. Nothing is asked about a file that cannot be put in, which
    /// the putting says why of. That Modrinth cannot be asked only means that it
    /// is not known to be one of Modrinth's.
    pub async fn asks_for_friends(
        &self,
        id: &str,
        place: Place,
        file: PathBuf,
    ) -> Result<Option<AskFirst>> {
        let name = file.file_name().and_then(|name| name.to_str());
        let Some(name) = name.filter(|name| check_name(place, name).is_ok()) else {
            return Ok(None);
        };
        let name = name.to_string();
        let (game, kind) = self.friends_game(id)?;
        let called = name.clone();
        let read = self.blocking(move |_| read_file(&file, &called, &CancellationToken::new()));
        let Ok((facts, sha512)) = read.await else {
            return Ok(None);
        };
        let found = within(self.modrinth().by_hashes(&[sha512])).await;
        let known = found.ok().and_then(|mut found| found.remove(&sha512));
        if let Some(known) = &known {
            super::found().insert(sha512, known.project.clone());
        }
        let unfit = not_for_friends(place, kind, &game, &facts, known.as_ref());
        let mut chosen = Friends::at(self.state()).chosen(id)?;
        // By what the putting goes by, also where only an earlier look told it.
        let project = super::found().get(&sha512).cloned();
        if let Some(project) = project {
            chosen.projects.insert(sha512.hex(), project);
        }
        let replaces = replaced_by(chosen, place, &name, sha512, &facts);
        let title = facts.name.filter(|_| place == Place::Mod).unwrap_or(name);
        let asks = unfit || !replaces.is_empty();
        Ok(asks.then_some(AskFirst {
            title,
            unfit,
            replaces,
        }))
    }

    /// The version of the game friends of the server play, and their loader.
    fn friends_game(&self, id: &str) -> Result<(String, LoaderKind)> {
        let game = self
            .store()
            .with_server(id, |server| Ok(server.config.game.clone()))?;
        // A server without mods: friends who are given one take Fabric.
        let loader = self.friends_loader(id)?;
        let kind = loader.map_or(LoaderKind::Fabric, |loader| loader.kind);
        Ok((game, kind))
    }
}
