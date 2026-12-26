//! Spigot, which publishes no server: BuildTools builds one on this PC, given the
//! game version. That version is therefore the one build of a version.

use std::cmp::Reverse;
use std::collections::HashMap;

use async_trait::async_trait;
use serde::Deserialize;

use super::{
    Build, Channel, GameVersion, InstallPlan, Method, Provider, bad_answer, checksum, dotted,
    get_json, not_found, version_key,
};
use crate::http::{Artifact, Fetch};
use crate::{Error, Result};

/// A directory listing with a `<name>.json` for every revision.
const VERSIONS: &str = "https://hub.spigotmc.org/versions/";
/// Published without a checksum.
const BUILD_TOOLS: &str = "https://hub.spigotmc.org/jenkins/job/BuildTools/lastSuccessfulBuild/artifact/target/BuildTools.jar";
/// A class file of Java `n` has the version `n + 44`.
const CLASS_VERSION_OFFSET: u32 = 44;
/// The Java of versions whose file names none.
const OLD_JAVA: u32 = 8;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct VersionFile {
    /// The number of the Jenkins build, mostly. Read only to tell a version
    /// file from something else.
    name: String,
    /// Old versions have none.
    hashes: Option<Hashes>,
    /// The oldest and newest class file versions that can build it. Old
    /// versions have none.
    java_versions: Option<Vec<u32>>,
}

#[derive(Deserialize)]
struct Hashes {
    #[serde(rename = "Spigot")]
    spigot: String,
}

/// What a version file says, once all of it has been checked.
struct Version {
    java_major: u32,
    sha256: Option<String>,
}

/// Whether a file of the listing is named after a game version, such as
/// `1.14-pre5`, and not after a build, such as `4680` or `latest`.
fn is_game(name: &str) -> bool {
    let (release, suffix) = match name.split_once('-') {
        Some((release, suffix)) => (release, Some(suffix)),
        None => (name, None),
    };
    let candidate = |suffix: &str| {
        let number = suffix
            .strip_prefix("pre")
            .or_else(|| suffix.strip_prefix("rc"))
            .map(|rest| rest.strip_prefix('-').unwrap_or(rest));
        number.is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
    };
    dotted(release).is_some_and(|numbers| numbers.len() >= 2) && suffix.is_none_or(candidate)
}

/// Every game version, newest first and never empty.
async fn games(f: &dyn Fetch) -> Result<Vec<String>> {
    let body = f.get(VERSIONS).await?;
    let listing = String::from_utf8(body).map_err(|error| bad_answer(VERSIONS, error))?;
    let mut games: Vec<String> = listing
        .split("href=\"")
        .skip(1)
        .filter_map(|link| link.split_once('"')?.0.strip_suffix(".json"))
        .filter(|name| is_game(name))
        .map(String::from)
        .collect();
    if games.is_empty() {
        return Err(bad_answer(VERSIONS, "no versions"));
    }
    games.sort_by_cached_key(|game| (Reverse(version_key(game)), game.clone()));
    games.dedup();
    Ok(games)
}

/// The file of a listed game version. Only a listed one is read, so `game` is
/// safe in the address and as BuildTools' revision. All of it is checked here, so
/// that no build is offered which cannot be planned.
async fn version_file(f: &dyn Fetch, game: &str) -> Result<Version> {
    let unknown = || Error::UnknownVersion(game.to_string());
    if !games(f).await?.iter().any(|listed| listed == game) {
        return Err(unknown());
    }
    let url = format!("{VERSIONS}{game}.json");
    let file: VersionFile = get_json(f, &url)
        .await
        .map_err(|error| not_found(error, unknown))?;
    if file.name.is_empty() {
        return Err(bad_answer(&url, "no build name"));
    }
    let sha256 = file
        .hashes
        .map(|hashes| checksum(&url, hashes.spigot, 64))
        .transpose()?;
    Ok(Version {
        java_major: java_of(&url, file.java_versions)?,
        sha256,
    })
}

/// The lowest Java that can build and run the version.
fn java_of(url: &str, versions: Option<Vec<u32>>) -> Result<u32> {
    let Some(versions) = versions else {
        return Ok(OLD_JAVA);
    };
    versions
        .iter()
        .min()
        .and_then(|lowest| lowest.checked_sub(CLASS_VERSION_OFFSET))
        .filter(|&java| java > 0)
        .ok_or_else(|| bad_answer(url, format!("unusable class versions {versions:?}")))
}

fn build_of(game: &str) -> Build {
    Build {
        id: game.to_string(),
        channel: if game.contains('-') {
            Channel::Test
        } else {
            Channel::Stable
        },
        recommended: false,
    }
}

pub(super) struct Spigot;

#[async_trait]
impl Provider for Spigot {
    async fn versions(&self, f: &dyn Fetch) -> Result<Vec<GameVersion>> {
        Ok(games(f)
            .await?
            .into_iter()
            .map(|id| GameVersion {
                stable: !id.contains('-'),
                id,
            })
            .collect())
    }

    /// Reads the version's file, so that no build is offered which cannot be
    /// planned.
    async fn builds(&self, f: &dyn Fetch, game: &str) -> Result<Vec<Build>> {
        version_file(f, game).await?;
        Ok(vec![build_of(game)])
    }

    /// Only the index: a version's file is read by `builds` and `plan`.
    async fn all_builds(&self, f: &dyn Fetch) -> Result<Option<HashMap<String, Vec<Build>>>> {
        let games = games(f).await?;
        Ok(Some(
            games
                .into_iter()
                .map(|game| {
                    let builds = vec![build_of(&game)];
                    (game, builds)
                })
                .collect(),
        ))
    }

    async fn plan(&self, f: &dyn Fetch, game: &str, build: &str) -> Result<InstallPlan> {
        let version = version_file(f, game).await?;
        if build != game {
            return Err(Error::UnknownBuild {
                game: game.to_string(),
                build: build.to_string(),
            });
        }
        Ok(InstallPlan {
            java_major: version.java_major,
            artifact: Artifact {
                url: BUILD_TOOLS.to_string(),
                file_name: "BuildTools.jar".to_string(),
                hash: None,
                size: None,
            },
            method: Method::BuildTools {
                rev: game.to_string(),
                sha256: version.sha256,
            },
        })
    }
}
