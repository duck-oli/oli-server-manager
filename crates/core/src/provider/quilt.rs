//! Quilt, from its meta service. Its installer sets up the server, and one
//! loader runs any game version.

use std::cmp::Reverse;
use std::collections::HashMap;

use async_trait::async_trait;
use serde::Deserialize;

use super::{
    Build, Channel, GameVersion, InstallPlan, LaunchDetect, Method, Provider, bad_answer, checksum,
    get_list, installer_file, is_argument, meta_game, meta_games, mojang_java, version_key,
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

/// An installer whose address, file name and checksum can be used.
struct Usable {
    /// Finished ones first, then by version.
    rank: (bool, (Vec<u32>, bool, String, u32)),
    url: String,
    file_name: String,
    sha1: String,
    size: u64,
}

fn usable(list: &str, installer: Installer) -> Result<Usable> {
    let (url, file_name) = installer_file(list, installer.url)?;
    Ok(Usable {
        rank: (
            !installer.version.contains('-'),
            version_key(&installer.version),
        ),
        url,
        file_name,
        sha1: checksum(list, installer.hashes.sha1, 40)?,
        size: installer.file_size,
    })
}

/// Every loader version, newest first. The publisher's order cannot be trusted
/// for that.
async fn loaders(f: &dyn Fetch) -> Result<Vec<String>> {
    let url = format!("{META}/loader");
    let loaders: Vec<Loader> = get_list(f, &url).await?;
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

/// The builds of every game version alike.
async fn loader_builds(f: &dyn Fetch) -> Result<Vec<Build>> {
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

pub(super) struct Quilt;

#[async_trait]
impl Provider for Quilt {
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
        if !loaders(f).await?.iter().any(|version| version == build) {
            return Err(Error::UnknownBuild {
                game: game.to_string(),
                build: build.to_string(),
            });
        }
        let list = format!("{META}/installer");
        // The newest finished one that can be used, or the newest when none is
        // finished.
        let installer = get_list::<Installer>(f, &list)
            .await?
            .into_iter()
            .filter_map(|i| usable(&list, i).ok())
            .max_by(|a, b| a.rank.cmp(&b.rank))
            .ok_or_else(|| bad_answer(&list, "no usable installer"))?;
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
                url: installer.url,
                file_name: installer.file_name,
                hash: Some(Hash::Sha1(installer.sha1)),
                size: Some(installer.size),
            },
            method: Method::Installer {
                args: args.map(String::from).to_vec(),
                launch: LaunchDetect::Jar("quilt-server-launch.jar".to_string()),
            },
        })
    }
}
