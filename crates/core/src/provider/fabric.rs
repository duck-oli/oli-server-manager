//! Fabric, from its meta service. Its installer sets up the server, and one
//! loader runs any game version.

use async_trait::async_trait;
use serde::Deserialize;

use super::{
    Build, Channel, GameVersion, InstallPlan, LaunchDetect, Method, Provider, bad_answer,
    file_name, get_json, https, is_argument, meta_game, meta_games, mojang_java, sidecar_sha256,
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
    let mut loaders: Vec<Loader> = get_json(f, &url).await?;
    loaders.retain(|loader| is_argument(&loader.version));
    if loaders.is_empty() {
        return Err(bad_answer(&url, "no loaders"));
    }
    Ok(loaders)
}

pub(super) struct Fabric;

#[async_trait]
impl Provider for Fabric {
    async fn versions(&self, f: &dyn Fetch) -> Result<Vec<GameVersion>> {
        meta_games(f, META).await
    }

    async fn builds(&self, f: &dyn Fetch, game: &str) -> Result<Vec<Build>> {
        meta_game(f, META, game).await?;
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

    async fn plan(&self, f: &dyn Fetch, game: &str, build: &str) -> Result<InstallPlan> {
        meta_game(f, META, game).await?;
        if !loaders(f).await?.iter().any(|l| l.version == build) {
            return Err(Error::UnknownBuild {
                game: game.to_string(),
                build: build.to_string(),
            });
        }
        let list = format!("{META}/installer");
        // The list is newest first.
        let installers: Vec<Installer> = get_json(f, &list).await?;
        let installer = installers
            .iter()
            .find(|i| i.stable)
            .or_else(|| installers.first())
            .ok_or_else(|| bad_answer(&list, "no installers"))?;
        let url = https(&list, installer.url.clone())?;
        let name = url.rsplit('/').next().unwrap_or_default().to_string();
        let file_name = file_name(&list, name)?;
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
