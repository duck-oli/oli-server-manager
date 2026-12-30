//! Mojang's own server, found through its version manifest.

use std::collections::HashMap;

use async_trait::async_trait;
use serde::Deserialize;
use serde_json::Value;

use super::{
    Build, Channel, GameVersion, InstallPlan, Listed, Method, Provider, bad_answer, checksum,
    dotted, entries, get_json, https,
};
use crate::http::{Artifact, Fetch, Hash};
use crate::{Error, Result};

const MANIFEST: &str = "https://piston-meta.mojang.com/mc/game/version_manifest_v2.json";
/// The first release Mojang has a server jar for.
const FIRST_SERVER: [u32; 3] = [1, 2, 5];

#[derive(Deserialize)]
struct Manifest {
    /// Newest first.
    versions: Listed<Entry>,
}

#[derive(Deserialize)]
struct Entry {
    id: String,
    #[serde(rename = "type")]
    kind: String,
    url: String,
}

impl Entry {
    fn is_release(&self) -> bool {
        self.kind == "release"
    }
}

/// What is read of one version's own file.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct VersionFile {
    id: String,
    /// Old versions have none.
    java_version: Option<JavaVersion>,
    downloads: Downloads,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct JavaVersion {
    major_version: u32,
}

#[derive(Deserialize)]
struct Downloads {
    /// Read only where it is asked for: what a server needs does not hang on it.
    client: Option<Value>,
    server: Option<Download>,
}

#[derive(Deserialize)]
struct Download {
    sha1: String,
    size: u64,
    url: String,
}

async fn manifest(f: &dyn Fetch) -> Result<Vec<Entry>> {
    let manifest: Manifest = get_json(f, MANIFEST).await?;
    entries(MANIFEST, manifest.versions)
}

/// The versions that can have a server jar: no alphas or betas, and nothing
/// before the first one with a server.
async fn server_versions(f: &dyn Fetch) -> Result<Vec<Entry>> {
    let mut versions = manifest(f).await?;
    // The list ends before the newest release that is too old, so snapshots
    // between releases stay, and no single row decides where that is.
    let too_old =
        |v: &Entry| v.is_release() && dotted(&v.id).is_some_and(|n| n[..] < FIRST_SERVER[..]);
    if let Some(end) = versions.iter().position(too_old) {
        versions.truncate(end);
    }
    versions.retain(|v| v.kind != "old_alpha" && v.kind != "old_beta");
    if versions.is_empty() {
        return Err(bad_answer(MANIFEST, "no versions with a server"));
    }
    Ok(versions)
}

fn find(versions: Vec<Entry>, game: &str) -> Result<Entry> {
    versions
        .into_iter()
        .find(|v| v.id == game)
        .ok_or_else(|| Error::UnknownVersion(game.to_string()))
}

/// The version's own file, and where it was read from.
async fn version_file(f: &dyn Fetch, entry: Entry) -> Result<(String, VersionFile)> {
    let url = https(MANIFEST, entry.url)?;
    let file: VersionFile = get_json(f, &url).await?;
    if file.id != entry.id {
        return Err(bad_answer(&url, "another version's file"));
    }
    Ok((url, file))
}

fn java_of(file: &VersionFile) -> u32 {
    file.java_version.as_ref().map_or(8, |j| j.major_version)
}

/// The Java version Mojang names for a game version.
pub async fn mojang_java(f: &dyn Fetch, game: &str) -> Result<u32> {
    let entry = find(manifest(f).await?, game)?;
    let (_, file) = version_file(f, entry).await?;
    Ok(java_of(&file))
}

/// The SHA-1 Mojang publishes for the game of a version, as the official launcher
/// fetches it.
pub async fn mojang_client_sha1(f: &dyn Fetch, game: &str) -> Result<String> {
    let entry = find(manifest(f).await?, game)?;
    let (url, file) = version_file(f, entry).await?;
    let client: Download = file
        .downloads
        .client
        .and_then(|client| serde_json::from_value(client).ok())
        .ok_or_else(|| bad_answer(&url, "no game"))?;
    checksum(&url, client.sha1, 40)
}

/// What installing a version's server takes, and the file that says so.
struct Server {
    url: String,
    java_major: u32,
    download: Download,
}

/// `NoBuild` when Mojang has no server for the version.
async fn server_of(f: &dyn Fetch, entry: Entry) -> Result<Server> {
    let game = entry.id.clone();
    let (url, file) = version_file(f, entry).await?;
    let java_major = java_of(&file);
    let download = file.downloads.server.ok_or(Error::NoBuild(game))?;
    Ok(Server {
        url,
        java_major,
        download,
    })
}

/// Mojang publishes one server per version, so the build is the version.
fn build_of(entry: &Entry) -> Build {
    Build {
        id: entry.id.clone(),
        channel: if entry.is_release() {
            Channel::Stable
        } else {
            Channel::Test
        },
        recommended: false,
    }
}

pub(super) struct Vanilla;

#[async_trait]
impl Provider for Vanilla {
    async fn versions(&self, f: &dyn Fetch) -> Result<Vec<GameVersion>> {
        let versions = server_versions(f).await?;
        Ok(versions
            .into_iter()
            .map(|v| GameVersion {
                stable: v.is_release(),
                id: v.id,
            })
            .collect())
    }

    async fn builds(&self, f: &dyn Fetch, game: &str) -> Result<Vec<Build>> {
        let entry = find(server_versions(f).await?, game)?;
        let build = build_of(&entry);
        server_of(f, entry).await?;
        Ok(vec![build])
    }

    /// Only the manifest: whether a version has a server is in its own file,
    /// which `builds` and `plan` read.
    async fn all_builds(&self, f: &dyn Fetch) -> Result<Option<HashMap<String, Vec<Build>>>> {
        let versions = server_versions(f).await?;
        Ok(Some(
            versions
                .iter()
                .map(|v| (v.id.clone(), vec![build_of(v)]))
                .collect(),
        ))
    }

    async fn plan(&self, f: &dyn Fetch, game: &str, build: &str) -> Result<InstallPlan> {
        let entry = find(server_versions(f).await?, game)?;
        if build != game {
            return Err(Error::UnknownBuild {
                game: game.to_string(),
                build: build.to_string(),
            });
        }
        let Server {
            url,
            java_major,
            download: server,
        } = server_of(f, entry).await?;
        Ok(InstallPlan {
            java_major,
            artifact: Artifact {
                url: https(&url, server.url)?,
                file_name: "server.jar".to_string(),
                hash: Some(Hash::Sha1(checksum(&url, server.sha1, 40)?)),
                size: Some(server.size),
            },
            method: Method::RunJar,
        })
    }
}
