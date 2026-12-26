//! Where each server kind comes from: its versions, its builds and how one
//! build is installed. Every kind is a `Provider` of its own, so a change at one
//! publisher touches no other kind.

mod arclight;
mod paper;
mod purpur;
mod vanilla;

use async_trait::async_trait;
use serde::de::DeserializeOwned;

use crate::http::{Artifact, Fetch};
use crate::model::{ArclightLoader, ServerKind};
use crate::paths::is_file_name;
use crate::{Error, Result};

pub use vanilla::mojang_java;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GameVersion {
    pub id: String,
    pub stable: bool,
}

/// How finished a build is. The screen calls `Test` "시험판".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Channel {
    Stable,
    Test,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Build {
    pub id: String,
    pub channel: Channel,
    pub recommended: bool,
}

/// How to find what Java starts once an installer has run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LaunchDetect {
    Jar(String),
    ForgeLike,
}

/// What is done with the downloaded file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Method {
    /// It is the server.
    RunJar,
    /// It is an installer, run with these arguments.
    Installer {
        args: Vec<String>,
        launch: LaunchDetect,
    },
    /// It is Spigot's BuildTools.
    BuildTools { rev: String, sha256: Option<String> },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallPlan {
    pub java_major: u32,
    pub artifact: Artifact,
    pub method: Method,
}

#[async_trait]
pub trait Provider: Send + Sync {
    /// Newest first.
    async fn versions(&self, f: &dyn Fetch) -> Result<Vec<GameVersion>>;
    /// Newest first, never empty on `Ok`.
    async fn builds(&self, f: &dyn Fetch, game: &str) -> Result<Vec<Build>>;
    async fn plan(&self, f: &dyn Fetch, game: &str, build: &str) -> Result<InstallPlan>;
}

/// The provider of a kind. Only Arclight reads `loader`, and needs it.
pub fn provider(kind: ServerKind, loader: Option<ArclightLoader>) -> Box<dyn Provider> {
    match kind {
        ServerKind::Vanilla => Box::new(vanilla::Vanilla),
        ServerKind::Paper => Box::new(paper::Paper),
        ServerKind::Purpur => Box::new(purpur::Purpur),
        ServerKind::Arclight => Box::new(arclight::Arclight { loader }),
        ServerKind::Fabric
        | ServerKind::Forge
        | ServerKind::NeoForge
        | ServerKind::Quilt
        | ServerKind::Spigot => Box::new(Unsupported(kind)),
    }
}

/// The build to take when the user chooses none: the recommended one, else the
/// newest stable one, else the newest.
///
/// `builds` is newest first, as `Provider::builds` returns it.
///
/// # Panics
///
/// If `builds` is empty, which `Provider::builds` never returns.
pub fn default_build(builds: &[Build]) -> &Build {
    builds
        .iter()
        .find(|build| build.recommended)
        .or_else(|| builds.iter().find(|build| build.channel == Channel::Stable))
        .unwrap_or(&builds[0])
}

/// Stands in for a kind that has no provider.
struct Unsupported(ServerKind);

#[async_trait]
impl Provider for Unsupported {
    async fn versions(&self, _: &dyn Fetch) -> Result<Vec<GameVersion>> {
        Err(Error::Unsupported(self.0))
    }

    async fn builds(&self, _: &dyn Fetch, _: &str) -> Result<Vec<Build>> {
        Err(Error::Unsupported(self.0))
    }

    async fn plan(&self, _: &dyn Fetch, _: &str, _: &str) -> Result<InstallPlan> {
        Err(Error::Unsupported(self.0))
    }
}

// What the providers share. Answers come from outside: whatever of them ends up
// in an address, a file name or a checksum is checked first.

fn bad_answer(url: &str, reason: impl ToString) -> Error {
    Error::BadAnswer {
        url: url.to_string(),
        reason: reason.to_string(),
    }
}

async fn get_json<T: DeserializeOwned>(f: &dyn Fetch, url: &str) -> Result<T> {
    let body = f.get(url).await?;
    serde_json::from_slice(&body).map_err(|error| bad_answer(url, error))
}

/// Says what an address that is not there stands for.
fn not_found(error: Error, meaning: impl FnOnce() -> Error) -> Error {
    match error {
        Error::HttpStatus(404) => meaning(),
        other => other,
    }
}

/// Whether a version or build id can be put into an address as it is.
fn is_url_segment(id: &str) -> bool {
    !id.is_empty()
        && !id.starts_with('.')
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
}

fn file_name(url: &str, name: String) -> Result<String> {
    if is_file_name(&name) {
        Ok(name)
    } else {
        Err(bad_answer(url, format!("unusable file name {name:?}")))
    }
}

/// A checksum of `digits` hex digits.
fn checksum(url: &str, hex: String, digits: usize) -> Result<String> {
    if hex.len() == digits && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        Ok(hex)
    } else {
        Err(bad_answer(url, format!("unusable checksum {hex:?}")))
    }
}

/// An address to go on to, which has to be an encrypted one.
fn https(url: &str, address: String) -> Result<String> {
    if address.starts_with("https://") {
        Ok(address)
    } else {
        Err(bad_answer(url, format!("unusable address {address:?}")))
    }
}
