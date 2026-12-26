//! Purpur, from its own API.

use async_trait::async_trait;
use serde::Deserialize;
use serde_json::Value;

use super::{
    Build, Channel, GameVersion, InstallPlan, Method, Provider, bad_answer, checksum, entries,
    get_json, is_url_segment, mojang_java, not_found,
};
use crate::http::{Artifact, Fetch, Hash};
use crate::{Error, Result};

const PROJECT: &str = "https://api.purpurmc.org/v2/purpur";
/// The `result` of a build that has a file.
const SUCCESS: &str = "SUCCESS";

#[derive(Deserialize)]
struct Project {
    /// Version ids, oldest first.
    versions: Vec<Value>,
}

/// A version asked for with `?detailed=true`: the plain list of build numbers
/// holds the failed builds too.
#[derive(Deserialize)]
struct Version {
    builds: Builds,
}

#[derive(Deserialize)]
struct Builds {
    /// `ListedBuild`s, oldest first.
    all: Vec<Value>,
}

#[derive(Deserialize)]
struct ListedBuild {
    build: String,
    result: String,
    metadata: Metadata,
}

#[derive(Deserialize)]
struct Metadata {
    #[serde(rename = "type")]
    kind: Option<String>,
}

#[derive(Deserialize)]
struct BuildAnswer {
    version: String,
    build: String,
    result: String,
    /// Null for a failed build.
    md5: Option<String>,
}

pub(super) struct Purpur;

#[async_trait]
impl Provider for Purpur {
    async fn versions(&self, f: &dyn Fetch) -> Result<Vec<GameVersion>> {
        let project: Project = get_json(f, PROJECT).await?;
        let versions: Vec<String> = entries(PROJECT, project.versions)?;
        if versions.is_empty() {
            return Err(bad_answer(PROJECT, "no versions"));
        }
        Ok(versions
            .into_iter()
            .rev()
            .map(|id| GameVersion {
                stable: !id.contains('-'),
                id,
            })
            .collect())
    }

    async fn builds(&self, f: &dyn Fetch, game: &str) -> Result<Vec<Build>> {
        let unknown = || Error::UnknownVersion(game.to_string());
        if !is_url_segment(game) {
            return Err(unknown());
        }
        let url = format!("{PROJECT}/{game}?detailed=true");
        let version: Version = get_json(f, &url)
            .await
            .map_err(|error| not_found(error, unknown))?;
        let builds: Vec<Build> = entries::<ListedBuild>(&url, version.builds.all)?
            .into_iter()
            .rev()
            .filter(|b| b.result == SUCCESS)
            .map(|b| Build {
                channel: if b.metadata.kind.as_deref() == Some("experimental") {
                    Channel::Test
                } else {
                    Channel::Stable
                },
                id: b.build,
                recommended: false,
            })
            .collect();
        if builds.is_empty() {
            return Err(Error::NoBuild(game.to_string()));
        }
        Ok(builds)
    }

    async fn plan(&self, f: &dyn Fetch, game: &str, build: &str) -> Result<InstallPlan> {
        let unknown = || Error::UnknownBuild {
            game: game.to_string(),
            build: build.to_string(),
        };
        if !is_url_segment(game) || !is_url_segment(build) {
            return Err(unknown());
        }
        let url = format!("{PROJECT}/{game}/{build}");
        let answer: BuildAnswer = get_json(f, &url)
            .await
            .map_err(|error| not_found(error, unknown))?;
        if answer.version != game || answer.build != build {
            return Err(bad_answer(&url, "another build's answer"));
        }
        if answer.result != SUCCESS {
            return Err(unknown());
        }
        let md5 = answer.md5.ok_or_else(|| bad_answer(&url, "no checksum"))?;
        let md5 = checksum(&url, md5, 32)?;
        Ok(InstallPlan {
            java_major: mojang_java(f, game).await?,
            artifact: Artifact {
                url: format!("{url}/download"),
                file_name: format!("purpur-{game}-{build}.jar"),
                hash: Some(Hash::Md5(md5)),
                size: None,
            },
            method: Method::RunJar,
        })
    }
}
