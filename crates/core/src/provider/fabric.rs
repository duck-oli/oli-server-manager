//! Fabric, from its meta service. Its installer sets up the server, and one
//! loader runs any game version.

use std::collections::HashMap;

use async_trait::async_trait;
use serde::Deserialize;

use super::{
    Build, Channel, GameVersion, InstallPlan, LaunchDetect, Method, Provider, bad_answer, get_list,
    installer_file, is_argument, meta_game, meta_games, mojang_java, sidecar_sha256,
};
use crate::http::{Artifact, Fetch, Hash};
use crate::{Error, Result};

const META: &str = "https://meta.fabricmc.net/v2/versions";

#[derive(Deserialize)]
struct Loader {
    version: String,
    /// True for the one loader Fabric says to take, not for every finished one.
    stable: bool,
}

#[derive(Deserialize)]
struct Installer {
    url: String,
    stable: bool,
}

/// Every loader, in the publisher's order: newest first.
async fn loaders(f: &dyn Fetch) -> Result<Vec<Loader>> {
    let url = format!("{META}/loader");
    let mut loaders: Vec<Loader> = get_list(f, &url).await?;
    loaders.retain(|loader| is_argument(&loader.version));
    if loaders.is_empty() {
        return Err(bad_answer(&url, "no loaders"));
    }
    Ok(loaders)
}

/// The builds of every game version alike.
async fn loader_builds(f: &dyn Fetch) -> Result<Vec<Build>> {
    Ok(loaders(f)
        .await?
        .into_iter()
        .map(|loader| Build {
            channel: if loader.version.contains('-') {
                Channel::Test
            } else {
                Channel::Stable
            },
            id: loader.version,
            recommended: loader.stable,
        })
        .collect())
}

pub(super) struct Fabric;

#[async_trait]
impl Provider for Fabric {
    async fn versions(&self, f: &dyn Fetch) -> Result<Vec<GameVersion>> {
        meta_games(f, META).await
    }

    async fn builds(&self, f: &dyn Fetch, game: &str) -> Result<Vec<Build>> {
        meta_game(f, META, game).await?;
        loader_builds(f).await
    }

    async fn all_builds(&self, f: &dyn Fetch) -> Result<Option<HashMap<String, Vec<Build>>>> {
        let games = meta_games(f, META).await?;
        let builds = loader_builds(f).await?;
        Ok(Some(
            games.into_iter().map(|g| (g.id, builds.clone())).collect(),
        ))
    }

    async fn plan(&self, f: &dyn Fetch, game: &str, build: &str) -> Result<InstallPlan> {
        meta_game(f, META, game).await?;
        if !loaders(f).await?.iter().any(|l| l.version == build) {
            return Err(Error::UnknownBuild {
                game: game.to_string(),
                build: build.to_string(),
            });
        }
        let list = format!("{META}/installer");
        // The list is newest first: the first stable one that can be used, else
        // the first that can.
        let mut installers: Vec<(bool, String, String)> = get_list::<Installer>(f, &list)
            .await?
            .into_iter()
            .filter_map(|i| {
                let (url, file_name) = installer_file(&list, i.url).ok()?;
                Some((i.stable, url, file_name))
            })
            .collect();
        if installers.is_empty() {
            return Err(bad_answer(&list, "no usable installer"));
        }
        let chosen = installers.iter().position(|i| i.0).unwrap_or(0);
        let (_, url, file_name) = installers.swap_remove(chosen);
        let hash = Some(Hash::Sha256(sidecar_sha256(f, &url).await?));
        let args = [
            "server",
            "-dir",
            ".",
            "-mcversion",
            game,
            "-loader",
            build,
            "-downloadMinecraft",
        ];
        Ok(InstallPlan {
            java_major: mojang_java(f, game).await?,
            artifact: Artifact {
                url,
                file_name,
                hash,
                size: None,
            },
            method: Method::Installer {
                args: args.map(String::from).to_vec(),
                launch: LaunchDetect::Jar("fabric-server-launch.jar".to_string()),
            },
        })
    }
}
