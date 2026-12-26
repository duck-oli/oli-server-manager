//! Quilt, from its meta service. Its installer sets up the server, and one
//! loader runs any game version.

use std::cmp::Reverse;

use async_trait::async_trait;
use serde::Deserialize;

use super::{
    Build, Channel, GameVersion, InstallPlan, LaunchDetect, Method, Provider, bad_answer, checksum,
    file_name, get_json, https, is_argument, meta_game, meta_games, mojang_java, version_key,
};
use crate::http::{Artifact, Fetch, Hash};
use crate::{Error, Result};

const META: &str = "https://meta.quiltmc.org/v3/versions";

#[derive(Deserialize)]
struct Loader {
    version: String,
}

#[derive(Deserialize)]
struct Installer {
    version: String,
    url: String,
    file_size: u64,
    hashes: Hashes,
}

#[derive(Deserialize)]
struct Hashes {
    sha1: String,
}

/// Every loader version, newest first. The publisher's order cannot be trusted
/// for that.
async fn loaders(f: &dyn Fetch) -> Result<Vec<String>> {
    let url = format!("{META}/loader");
    let loaders: Vec<Loader> = get_json(f, &url).await?;
    let mut versions: Vec<String> = loaders
        .into_iter()
        .map(|loader| loader.version)
        .filter(|version| is_argument(version))
        .collect();
    if versions.is_empty() {
        return Err(bad_answer(&url, "no loaders"));
    }
    versions.sort_by_cached_key(|version| Reverse(version_key(version)));
    Ok(versions)
}

pub(super) struct Quilt;

#[async_trait]
impl Provider for Quilt {
    async fn versions(&self, f: &dyn Fetch) -> Result<Vec<GameVersion>> {
        meta_games(f, META).await
    }

    async fn builds(&self, f: &dyn Fetch, game: &str) -> Result<Vec<Build>> {
        meta_game(f, META, game).await?;
        Ok(loaders(f)
            .await?
            .into_iter()
            .map(|id| Build {
                channel: if id.contains('-') {
                    Channel::Test
                } else {
                    Channel::Stable
                },
                id,
                recommended: false,
            })
            .collect())
    }

    async fn plan(&self, f: &dyn Fetch, game: &str, build: &str) -> Result<InstallPlan> {
        meta_game(f, META, game).await?;
        if !loaders(f).await?.iter().any(|version| version == build) {
            return Err(Error::UnknownBuild {
                game: game.to_string(),
                build: build.to_string(),
            });
        }
        let list = format!("{META}/installer");
        let installers: Vec<Installer> = get_json(f, &list).await?;
        // The newest finished one, or the newest when none is finished.
        let installer = installers
            .into_iter()
            .max_by_key(|i| (!i.version.contains('-'), version_key(&i.version)))
            .ok_or_else(|| bad_answer(&list, "no installers"))?;
        let url = https(&list, installer.url)?;
        let name = url.rsplit('/').next().unwrap_or_default().to_string();
        let args = [
            "install",
            "server",
            game,
            build,
            "--install-dir=.",
            "--download-server",
        ];
        Ok(InstallPlan {
            java_major: mojang_java(f, game).await?,
            artifact: Artifact {
                file_name: file_name(&list, name)?,
                hash: Some(Hash::Sha1(checksum(&list, installer.hashes.sha1, 40)?)),
                size: Some(installer.file_size),
                url,
            },
            method: Method::Installer {
                args: args.map(String::from).to_vec(),
                launch: LaunchDetect::Jar("quilt-server-launch.jar".to_string()),
            },
        })
    }
}
