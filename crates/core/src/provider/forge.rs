//! Forge, from the version list of its Maven repository and the promotions that
//! name the recommended builds.

use std::cmp::Reverse;
use std::collections::HashMap;

use async_trait::async_trait;
use serde::Deserialize;
use serde_json::Value;

use super::{
    Build, Channel, GameVersion, InstallPlan, Provider, bad_answer, dotted, fitting, get_json,
    is_url_segment, maven_installer,
};
use crate::http::Fetch;
use crate::{Error, Result};

/// Every version by game version, such as `"26.4.1": ["26.4.1-68.0.2"]`.
const METADATA: &str =
    "https://files.minecraftforge.net/net/minecraftforge/forge/maven-metadata.json";
const PROMOTIONS: &str =
    "https://files.minecraftforge.net/net/minecraftforge/forge/promotions_slim.json";
const MAVEN: &str = "https://maven.minecraftforge.net/net/minecraftforge/forge";
/// Older servers are installed in another way.
const FIRST_GAME: [u32; 3] = [1, 7, 10];

#[derive(Deserialize)]
struct Promotions {
    /// Build numbers by names such as `"26.1.2-recommended"`.
    promos: HashMap<String, Value>,
}

/// The build numbers that have the shape of one.
async fn promotions(f: &dyn Fetch) -> Result<HashMap<String, String>> {
    let Promotions { promos } = get_json(f, PROMOTIONS).await?;
    let listed = promos.len();
    let promos: HashMap<String, String> = promos
        .into_iter()
        .filter_map(|(name, build)| match build {
            Value::String(build) => Some((name, build)),
            _ => None,
        })
        .collect();
    if listed > 0 && promos.is_empty() {
        return Err(bad_answer(PROMOTIONS, "no usable entries"));
    }
    Ok(promos)
}

struct ForgeBuild {
    /// The build number, such as `10.13.4.1614`.
    id: String,
    numbers: Vec<u32>,
    /// What the addresses use, such as `1.7.10-10.13.4.1614-1.7.10`.
    version: String,
}

struct Game {
    id: String,
    numbers: Vec<u32>,
    /// Newest first.
    builds: Vec<ForgeBuild>,
}

/// Reads `<game>-<build>`, with or without something after the build.
fn parse(game: &str, version: String) -> Option<ForgeBuild> {
    let rest = version.strip_prefix(game)?.strip_prefix('-')?;
    let id = rest.split('-').next()?.to_string();
    let numbers = dotted(&id)?;
    is_url_segment(&version).then_some(ForgeBuild {
        id,
        numbers,
        version,
    })
}

/// The game versions Forge can be installed for, and those without a build no
/// rule covers, newest first.
async fn games(f: &dyn Fetch) -> Result<Vec<Game>> {
    let metadata: HashMap<String, Value> = get_json(f, METADATA).await?;
    let mut games: Vec<Game> = metadata
        .into_iter()
        .filter_map(|(id, versions)| {
            let numbers = dotted(&id).filter(|n| n[..] >= FIRST_GAME[..])?;
            let Value::Array(versions) = versions else {
                return None;
            };
            let mut builds: Vec<ForgeBuild> = fitting::<String>(versions)
                .into_iter()
                .filter_map(|version| parse(&id, version))
                .collect();
            builds.sort_by(|a, b| b.numbers.cmp(&a.numbers));
            builds.dedup_by(|a, b| a.id == b.id);
            Some(Game {
                id,
                numbers,
                builds,
            })
        })
        .collect();
    if games.iter().all(|game| game.builds.is_empty()) {
        return Err(bad_answer(METADATA, "no versions"));
    }
    games.sort_by_cached_key(|game| (Reverse(game.numbers.clone()), game.id.clone()));
    Ok(games)
}

/// The builds of a game version, newest first and never empty.
async fn builds_of(f: &dyn Fetch, game: &str) -> Result<Vec<ForgeBuild>> {
    let builds = games(f)
        .await?
        .into_iter()
        .find(|g| g.id == game)
        .ok_or_else(|| Error::UnknownVersion(game.to_string()))?
        .builds;
    if builds.is_empty() {
        return Err(Error::NoBuild(game.to_string()));
    }
    Ok(builds)
}

/// The builds of one game version, with the one Forge recommends marked.
fn listed(game: &str, builds: Vec<ForgeBuild>, promotions: &HashMap<String, String>) -> Vec<Build> {
    let recommended = promotions.get(&format!("{game}-recommended"));
    builds
        .into_iter()
        .map(|b| Build {
            recommended: recommended == Some(&b.id),
            id: b.id,
            channel: Channel::Stable,
        })
        .collect()
}

pub(super) struct Forge;

#[async_trait]
impl Provider for Forge {
    async fn versions(&self, f: &dyn Fetch) -> Result<Vec<GameVersion>> {
        Ok(games(f)
            .await?
            .into_iter()
            .filter(|game| !game.builds.is_empty())
            .map(|game| GameVersion {
                id: game.id,
                stable: true,
            })
            .collect())
    }

    async fn builds(&self, f: &dyn Fetch, game: &str) -> Result<Vec<Build>> {
        let builds = builds_of(f, game).await?;
        Ok(listed(game, builds, &promotions(f).await?))
    }

    async fn all_builds(&self, f: &dyn Fetch) -> Result<Option<HashMap<String, Vec<Build>>>> {
        let games = games(f).await?;
        let promotions = promotions(f).await?;
        Ok(Some(
            games
                .into_iter()
                .filter(|game| !game.builds.is_empty())
                .map(|game| {
                    let builds = listed(&game.id, game.builds, &promotions);
                    (game.id, builds)
                })
                .collect(),
        ))
    }

    async fn plan(&self, f: &dyn Fetch, game: &str, build: &str) -> Result<InstallPlan> {
        let version = builds_of(f, game)
            .await?
            .into_iter()
            .find(|b| b.id == build)
            .ok_or_else(|| Error::UnknownBuild {
                game: game.to_string(),
                build: build.to_string(),
            })?
            .version;
        maven_installer(f, MAVEN, "forge", &version, game).await
    }
}
