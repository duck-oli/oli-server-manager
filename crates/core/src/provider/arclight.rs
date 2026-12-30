//! Arclight, from the releases of its GitHub repository. One release holds a
//! jar per mod loader, and the jar's name says which is which.

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};

use async_trait::async_trait;
use serde::Deserialize;

use super::{
    Build, Channel, GameVersion, InstallPlan, Listed, Method, Provider, bad_answer, checksum,
    entries, file_name, get_json, https, mojang_java,
};
use crate::http::{Artifact, Fetch, Hash};
use crate::model::ArclightLoader;
use crate::{Error, Result};

/// The first page of releases; `&page=2` and on follow while a page is full.
const RELEASES: &str = "https://api.github.com/repos/IzzelAliz/Arclight/releases?per_page=100";
/// As many releases as GitHub gives in one page, and as `RELEASES` asks for.
const PER_PAGE: usize = 100;
/// Where reading stops, however many releases there are.
const MAX_PAGES: u32 = 10;

#[derive(Deserialize)]
struct Release {
    draft: bool,
    prerelease: bool,
    assets: Listed<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    name: String,
    size: u64,
    /// `sha256:<hex>`. GitHub has none for files uploaded before mid-2025.
    digest: Option<String>,
    browser_download_url: String,
}

/// An asset that is a server.
struct Jar {
    loader: ArclightLoader,
    game: String,
    build: String,
    test: bool,
    asset: Asset,
}

/// Reads `arclight-<loader>-<game>-<build>.jar`. Other assets give `None`.
fn parse_name(name: &str) -> Option<(ArclightLoader, &str, &str)> {
    let rest = name.strip_prefix("arclight-")?.strip_suffix(".jar")?;
    let (loader, rest) = rest.split_once('-')?;
    let loader = match loader {
        "forge" => ArclightLoader::Forge,
        "neoforge" => ArclightLoader::NeoForge,
        "fabric" => ArclightLoader::Fabric,
        _ => return None,
    };
    let (game, build) = rest.split_once('-')?;
    let numbers = game.chars().all(|c| c.is_ascii_digit() || c == '.');
    (!game.is_empty() && numbers && !build.is_empty()).then_some((loader, game, build))
}

/// The numbers of a game version, to sort by.
fn numbers(game: &str) -> Vec<u32> {
    game.split('.').map(|n| n.parse().unwrap_or(0)).collect()
}

/// Every release, newest first.
async fn releases(f: &dyn Fetch) -> Result<Vec<Release>> {
    // A page is full by what GitHub sent, broken entries included.
    let mut releases: Listed<Release> = get_json(f, RELEASES).await?;
    let mut full = releases.count == PER_PAGE;
    for page in 2..=MAX_PAGES {
        if !full {
            break;
        }
        let next: Listed<Release> = get_json(f, &format!("{RELEASES}&page={page}")).await?;
        full = next.count == PER_PAGE;
        releases.count += next.count;
        releases.fitting.extend(next.fitting);
    }
    entries(RELEASES, releases)
}

fn build_of(jar: Jar) -> Build {
    Build {
        id: jar.build,
        channel: if jar.test {
            Channel::Test
        } else {
            Channel::Stable
        },
        recommended: false,
    }
}

pub(super) struct Arclight {
    pub(super) loader: Option<ArclightLoader>,
}

impl Arclight {
    /// The loader's jars, newest release first.
    async fn jars(&self, f: &dyn Fetch) -> Result<Vec<Jar>> {
        let loader = self.loader.ok_or(Error::MissingLoader)?;
        let mut jars: Vec<Jar> = releases(f)
            .await?
            .into_iter()
            .filter(|release| !release.draft)
            .flat_map(|release| {
                let prerelease = release.prerelease;
                let assets = release.assets.fitting;
                assets.into_iter().filter_map(move |asset| {
                    let (loader, game, build) = parse_name(&asset.name)?;
                    Some(Jar {
                        loader,
                        game: game.to_string(),
                        build: build.to_string(),
                        test: prerelease || build.contains("SNAPSHOT"),
                        asset,
                    })
                })
            })
            .collect();
        // A release published while the pages are read pushes the others along,
        // so one file can arrive on two pages.
        let mut listed = HashSet::new();
        jars.retain(|jar| {
            jar.loader == loader && listed.insert((jar.game.clone(), jar.build.clone()))
        });
        if jars.is_empty() {
            return Err(bad_answer(RELEASES, "no server for this mod loader"));
        }
        Ok(jars)
    }

    /// The loader's jars for one game version, newest first and never empty.
    async fn jars_for(&self, f: &dyn Fetch, game: &str) -> Result<Vec<Jar>> {
        let mut jars = self.jars(f).await?;
        jars.retain(|jar| jar.game == game);
        if jars.is_empty() {
            return Err(Error::UnknownVersion(game.to_string()));
        }
        Ok(jars)
    }
}

#[async_trait]
impl Provider for Arclight {
    async fn versions(&self, f: &dyn Fetch) -> Result<Vec<GameVersion>> {
        let mut games: Vec<String> = self.jars(f).await?.into_iter().map(|j| j.game).collect();
        games.sort_by_cached_key(|game| (Reverse(numbers(game)), game.clone()));
        games.dedup();
        Ok(games
            .into_iter()
            .map(|id| GameVersion { id, stable: true })
            .collect())
    }

    async fn builds(&self, f: &dyn Fetch, game: &str) -> Result<Vec<Build>> {
        Ok(self
            .jars_for(f, game)
            .await?
            .into_iter()
            .map(build_of)
            .collect())
    }

    async fn all_builds(&self, f: &dyn Fetch) -> Result<Option<HashMap<String, Vec<Build>>>> {
        let mut all: HashMap<String, Vec<Build>> = HashMap::new();
        for jar in self.jars(f).await? {
            all.entry(jar.game.clone()).or_default().push(build_of(jar));
        }
        Ok(Some(all))
    }

    async fn plan(&self, f: &dyn Fetch, game: &str, build: &str) -> Result<InstallPlan> {
        let asset = self
            .jars_for(f, game)
            .await?
            .into_iter()
            .find(|jar| jar.build == build)
            .ok_or_else(|| Error::UnknownBuild {
                game: game.to_string(),
                build: build.to_string(),
            })?
            .asset;
        let hash = match asset.digest {
            None => None,
            Some(digest) => {
                let hex = digest
                    .strip_prefix("sha256:")
                    .ok_or_else(|| bad_answer(RELEASES, "a digest that is not SHA-256"))?;
                Some(Hash::Sha256(checksum(RELEASES, hex.to_string(), 64)?))
            }
        };
        Ok(InstallPlan {
            java_major: mojang_java(f, game).await?,
            artifact: Artifact {
                url: https(RELEASES, asset.browser_download_url)?,
                file_name: file_name(RELEASES, asset.name)?,
                hash,
                size: Some(asset.size),
            },
            method: Method::RunJar,
        })
    }
}
