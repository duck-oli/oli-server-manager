//! Paper, from PaperMC's Fill API.

use std::cmp::Reverse;
use std::fmt;

use async_trait::async_trait;
use serde::Deserialize;
use serde::de::{Deserializer, MapAccess, Visitor};

use super::{
    Build, Channel, GameVersion, InstallPlan, Method, Provider, bad_answer, checksum, file_name,
    get_json, https, is_url_segment, not_found,
};
use crate::http::{Artifact, Fetch, Hash};
use crate::{Error, Result};

const PROJECT: &str = "https://fill.papermc.io/v3/projects/paper";

#[derive(Deserialize)]
struct Project {
    versions: Families,
}

/// Version ids by family, such as `"26.4": [...]`. Families and the ids in them
/// come newest first, and that order is all there is to sort by.
struct Families(Vec<String>);

impl<'de> Deserialize<'de> for Families {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Families, D::Error> {
        struct InOrder;

        impl<'de> Visitor<'de> for InOrder {
            type Value = Families;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("versions by family")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Families, A::Error> {
                let mut ids = Vec::new();
                while let Some((_, family)) = map.next_entry::<String, Vec<String>>()? {
                    ids.extend(family);
                }
                Ok(Families(ids))
            }
        }

        deserializer.deserialize_map(InOrder)
    }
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

/// The builds of a version, newest first, and where they were read from.
async fn builds_of(f: &dyn Fetch, game: &str) -> Result<(String, Vec<PaperBuild>)> {
    let unknown = || Error::UnknownVersion(game.to_string());
    if !is_url_segment(game) {
        return Err(unknown());
    }
    let url = format!("{PROJECT}/versions/{game}/builds");
    let mut builds: Vec<PaperBuild> = get_json(f, &url)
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
        let project: Project = get_json(f, PROJECT).await?;
        if project.versions.0.is_empty() {
            return Err(bad_answer(PROJECT, "no versions"));
        }
        Ok(project
            .versions
            .0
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
            .map(|b| Build {
                id: b.id.to_string(),
                channel: match b.channel {
                    PaperChannel::Alpha | PaperChannel::Beta => Channel::Test,
                    PaperChannel::Stable | PaperChannel::Recommended => Channel::Stable,
                },
                recommended: b.channel == PaperChannel::Recommended,
            })
            .collect())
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
