//! Paper, from PaperMC's Fill API.

use std::cmp::Reverse;
use std::collections::HashMap;

use async_trait::async_trait;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use super::{
    Build, Channel, GameVersion, InstallPlan, Listed, Method, Provider, bad_answer, checksum,
    dotted, entries, file_name, fitting, get_json, get_list, https, is_url_segment, not_found,
};
use crate::http::{Artifact, Fetch, Hash};
use crate::{Error, Result};

const PROJECT: &str = "https://fill.papermc.io/v3/projects/paper";
const GRAPHQL: &str = "https://fill.papermc.io/graphql";
/// The newest builds of every version, in one request of about 42 KB.
const ALL_BUILDS: &str = "{project(key:\"paper\"){versions(last:100){nodes{key java{version{minimum}} builds(last:20){nodes{number channel}}}}}}";

#[derive(Deserialize)]
struct Project {
    /// Version ids by family, such as `"26.4": [...]`, newest first within a
    /// family. The order of the families themselves means nothing.
    versions: HashMap<String, Value>,
}

/// Every version id, newest family first. A family whose name is not a version
/// number cannot be placed and is skipped, as any other broken entry is.
fn newest_first(project: Project) -> Vec<String> {
    let mut families: Vec<(Vec<u32>, Vec<String>)> = project
        .versions
        .into_iter()
        .filter_map(|(family, ids)| {
            let ids = match ids {
                Value::Array(ids) => fitting::<String>(ids),
                _ => Vec::new(),
            };
            Some((dotted(&family)?, ids))
        })
        .collect();
    families.sort_by(|a, b| b.0.cmp(&a.0));
    families.into_iter().flat_map(|(_, ids)| ids).collect()
}

#[derive(Deserialize)]
struct VersionAnswer {
    version: Version,
}

#[derive(Deserialize)]
struct Version {
    java: Java,
}

#[derive(Deserialize)]
struct Java {
    version: JavaRange,
}

#[derive(Deserialize)]
struct JavaRange {
    minimum: u32,
}

#[derive(Deserialize)]
struct PaperBuild {
    id: u32,
    channel: PaperChannel,
    downloads: Downloads,
}

#[derive(Clone, Copy, PartialEq, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
enum PaperChannel {
    Alpha,
    Beta,
    Stable,
    Recommended,
}

#[derive(Deserialize)]
struct Downloads {
    #[serde(rename = "server:default")]
    server: Download,
}

#[derive(Deserialize)]
struct Download {
    name: String,
    size: u64,
    url: String,
    checksums: Checksums,
}

#[derive(Deserialize)]
struct Checksums {
    sha256: String,
}

#[derive(Deserialize)]
struct Graph {
    data: GraphData,
}

#[derive(Deserialize)]
struct GraphData {
    project: GraphProject,
}

#[derive(Deserialize)]
struct GraphProject {
    versions: Nodes<GraphVersion>,
}

#[derive(Deserialize)]
#[serde(bound = "T: DeserializeOwned")]
struct Nodes<T> {
    nodes: Listed<T>,
}

#[derive(Deserialize)]
struct GraphVersion {
    key: String,
    builds: Nodes<GraphBuild>,
}

#[derive(Deserialize)]
struct GraphBuild {
    number: u32,
    channel: PaperChannel,
}

fn build_of(number: u32, channel: PaperChannel) -> Build {
    Build {
        id: number.to_string(),
        channel: match channel {
            PaperChannel::Alpha | PaperChannel::Beta => Channel::Test,
            PaperChannel::Stable | PaperChannel::Recommended => Channel::Stable,
        },
        recommended: channel == PaperChannel::Recommended,
    }
}

/// The builds of a version, newest first, and where they were read from.
async fn builds_of(f: &dyn Fetch, game: &str) -> Result<(String, Vec<PaperBuild>)> {
    let unknown = || Error::UnknownVersion(game.to_string());
    if !is_url_segment(game) {
        return Err(unknown());
    }
    let url = format!("{PROJECT}/versions/{game}/builds");
    let mut builds: Vec<PaperBuild> = get_list(f, &url)
        .await
        .map_err(|error| not_found(error, unknown))?;
    if builds.is_empty() {
        return Err(Error::NoBuild(game.to_string()));
    }
    builds.sort_by_key(|b| Reverse(b.id));
    Ok((url, builds))
}

pub(super) struct Paper;

#[async_trait]
impl Provider for Paper {
    async fn versions(&self, f: &dyn Fetch) -> Result<Vec<GameVersion>> {
        let ids = newest_first(get_json(f, PROJECT).await?);
        if ids.is_empty() {
            return Err(bad_answer(PROJECT, "no versions"));
        }
        Ok(ids
            .into_iter()
            .map(|id| GameVersion {
                // `-rc` and `-pre` versions.
                stable: !id.contains('-'),
                id,
            })
            .collect())
    }

    async fn builds(&self, f: &dyn Fetch, game: &str) -> Result<Vec<Build>> {
        let (_, builds) = builds_of(f, game).await?;
        Ok(builds
            .into_iter()
            .map(|b| build_of(b.id, b.channel))
            .collect())
    }

    async fn all_builds(&self, f: &dyn Fetch) -> Result<Option<HashMap<String, Vec<Build>>>> {
        let body = serde_json::json!({ "query": ALL_BUILDS });
        let answer = f.post_json(GRAPHQL, &body).await?;
        let graph: Graph =
            serde_json::from_slice(&answer).map_err(|error| bad_answer(GRAPHQL, error))?;
        let versions = entries(GRAPHQL, graph.data.project.versions.nodes)?;
        let mut all = HashMap::new();
        for version in versions {
            let listed = version.builds.nodes.count;
            let mut builds = version.builds.nodes.fitting;
            // Rows of which none fits say nothing, which is not the same as
            // there being no builds.
            if builds.is_empty() && listed > 0 {
                continue;
            }
            builds.sort_by_key(|b| Reverse(b.number));
            let builds = builds.into_iter().map(|b| build_of(b.number, b.channel));
            all.insert(version.key, builds.collect());
        }
        Ok(Some(all))
    }

    fn all_builds_newest_only(&self) -> bool {
        true
    }

    async fn plan(&self, f: &dyn Fetch, game: &str, build: &str) -> Result<InstallPlan> {
        let (url, builds) = builds_of(f, game).await?;
        let server = builds
            .into_iter()
            .find(|b| b.id.to_string() == build)
            .ok_or_else(|| Error::UnknownBuild {
                game: game.to_string(),
                build: build.to_string(),
            })?
            .downloads
            .server;
        let version: VersionAnswer = get_json(f, &format!("{PROJECT}/versions/{game}")).await?;
        Ok(InstallPlan {
            java_major: version.version.java.version.minimum,
            artifact: Artifact {
                url: https(&url, server.url)?,
                file_name: file_name(&url, server.name)?,
                hash: Some(Hash::Sha256(checksum(&url, server.checksums.sha256, 64)?)),
                size: Some(server.size),
            },
            method: Method::RunJar,
        })
    }
}
