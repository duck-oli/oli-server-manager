//! NeoForge, from its Maven repository. A version's numbers say which game
//! version it is for.

use std::cmp::Reverse;
use std::collections::HashMap;

use async_trait::async_trait;
use serde::Deserialize;
use serde_json::Value;

use super::{
    Build, Channel, GameVersion, InstallPlan, Provider, bad_answer, dotted, entries, get_json,
    is_url_segment, maven_installer, version_key,
};
use crate::http::Fetch;
use crate::{Error, Result};

const LIST: &str = "https://maven.neoforged.net/api/maven/versions/releases/net/neoforged/neoforge";
const MAVEN: &str = "https://maven.neoforged.net/releases/net/neoforged/neoforge";

#[derive(Deserialize)]
struct List {
    versions: Vec<Value>,
}

/// The game version a NeoForge version is for: `26.4.1.5-beta` is for 26.4.1,
/// and `21.1.268`, from before the game counted by year, for 1.21.1. `None` for
/// what follows neither rule, such as snapshot and April Fools builds.
pub fn neoforge_game(version: &str) -> Option<String> {
    let numbers = dotted(version.strip_suffix("-beta").unwrap_or(version))?;
    match numbers[..] {
        [year @ (26..), drop, 0, _] => Some(format!("{year}.{drop}")),
        [year @ (26..), drop, patch, _] => Some(format!("{year}.{drop}.{patch}")),
        [minor @ ..26, 0, _] => Some(format!("1.{minor}")),
        [minor @ ..26, patch, _] => Some(format!("1.{minor}.{patch}")),
        _ => None,
    }
}

struct Release {
    game: String,
    version: String,
}

/// Every version that can be installed, newest first and never empty.
async fn releases(f: &dyn Fetch) -> Result<Vec<Release>> {
    let list: List = get_json(f, LIST).await?;
    let mut releases: Vec<Release> = entries::<String>(LIST, list.versions)?
        .into_iter()
        .filter(|version| is_url_segment(version))
        .filter_map(|version| {
            let game = neoforge_game(&version)?;
            Some(Release { game, version })
        })
        .collect();
    if releases.is_empty() {
        return Err(bad_answer(LIST, "no versions"));
    }
    releases.sort_by_cached_key(|r| Reverse(version_key(&r.version)));
    Ok(releases)
}

/// The versions for a game version, newest first and never empty.
async fn releases_for(f: &dyn Fetch, game: &str) -> Result<Vec<Release>> {
    let mut releases = releases(f).await?;
    releases.retain(|r| r.game == game);
    if releases.is_empty() {
        return Err(Error::UnknownVersion(game.to_string()));
    }
    Ok(releases)
}

fn build_of(release: Release) -> Build {
    Build {
        channel: if release.version.ends_with("-beta") {
            Channel::Test
        } else {
            Channel::Stable
        },
        id: release.version,
        recommended: false,
    }
}

pub(super) struct NeoForge;

#[async_trait]
impl Provider for NeoForge {
    async fn versions(&self, f: &dyn Fetch) -> Result<Vec<GameVersion>> {
        let mut games: Vec<String> = releases(f).await?.into_iter().map(|r| r.game).collect();
        games.dedup();
        Ok(games
            .into_iter()
            .map(|id| GameVersion { id, stable: true })
            .collect())
    }

    async fn builds(&self, f: &dyn Fetch, game: &str) -> Result<Vec<Build>> {
        Ok(releases_for(f, game)
            .await?
            .into_iter()
            .map(build_of)
            .collect())
    }

    async fn all_builds(&self, f: &dyn Fetch) -> Result<Option<HashMap<String, Vec<Build>>>> {
        let mut all: HashMap<String, Vec<Build>> = HashMap::new();
        for release in releases(f).await? {
            all.entry(release.game.clone())
                .or_default()
                .push(build_of(release));
        }
        Ok(Some(all))
    }

    async fn plan(&self, f: &dyn Fetch, game: &str, build: &str) -> Result<InstallPlan> {
        let version = releases_for(f, game)
            .await?
            .into_iter()
            .find(|r| r.version == build)
            .ok_or_else(|| Error::UnknownBuild {
                game: game.to_string(),
                build: build.to_string(),
            })?
            .version;
        maven_installer(f, MAVEN, "neoforge", &version, game).await
    }
}
