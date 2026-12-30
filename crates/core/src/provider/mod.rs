//! Where each server kind comes from: its versions, its builds and how one
//! build is installed. Every kind is a `Provider` of its own, so a change at one
//! publisher touches no other kind.

mod arclight;
mod fabric;
mod forge;
mod neoforge;
mod paper;
mod purpur;
mod quilt;
mod spigot;
mod vanilla;

use std::collections::HashMap;
use std::fmt;
use std::marker::PhantomData;

use async_trait::async_trait;
use reqwest::Url;
use serde::Deserialize;
use serde::de::{DeserializeOwned, Deserializer, SeqAccess, Visitor};
use serde_json::Value;

use crate::http::{Artifact, Fetch, Hash};
use crate::model::{ArclightLoader, ServerKind};
use crate::paths::is_file_name;
use crate::{Error, Result};

pub use neoforge::neoforge_game;
pub use vanilla::{mojang_client_sha1, mojang_java};

/// Whether a version or build id can be put into an address as it is.
pub(crate) use mcsm_link::is_url_segment;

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
    /// The builds of every version at once, by game version, in as few requests
    /// as possible. A version may be left out; an empty list says that nothing
    /// can be installed for it. `None`: the source has to be asked version by
    /// version.
    async fn all_builds(&self, _f: &dyn Fetch) -> Result<Option<HashMap<String, Vec<Build>>>> {
        Ok(None)
    }
    /// Whether `all_builds` gives only the newest builds of a version.
    fn all_builds_newest_only(&self) -> bool {
        false
    }
    async fn plan(&self, f: &dyn Fetch, game: &str, build: &str) -> Result<InstallPlan>;
}

/// The provider of a kind. Only Arclight reads `loader`, and needs it.
pub fn provider(kind: ServerKind, loader: Option<ArclightLoader>) -> Box<dyn Provider> {
    match kind {
        ServerKind::Vanilla => Box::new(vanilla::Vanilla),
        ServerKind::Paper => Box::new(paper::Paper),
        ServerKind::Purpur => Box::new(purpur::Purpur),
        ServerKind::Arclight => Box::new(arclight::Arclight { loader }),
        ServerKind::Fabric => Box::new(fabric::Fabric),
        ServerKind::Forge => Box::new(forge::Forge),
        ServerKind::NeoForge => Box::new(neoforge::NeoForge),
        ServerKind::Quilt => Box::new(quilt::Quilt),
        ServerKind::Spigot => Box::new(spigot::Spigot),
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

// What the providers share. Answers come from outside: whatever of them ends up
// in an address, a file name or a checksum is checked first.

pub(crate) fn bad_answer(url: &str, reason: impl ToString) -> Error {
    Error::BadAnswer {
        url: url.to_string(),
        reason: reason.to_string(),
    }
}

async fn get_json<T: DeserializeOwned>(f: &dyn Fetch, url: &str) -> Result<T> {
    let body = f.get(url).await?;
    serde_json::from_slice(&body).map_err(|error| bad_answer(url, error))
}

// Lists are read entry by entry: one broken row must not take the rest with it.
// A record an install plan is made from is read as a whole instead.

/// The entries of a list that have the shape of `T`, and how many it has in all. What
/// else is in them is let go while the list is read: some publishers send whole texts
/// with each entry.
struct Listed<T> {
    fitting: Vec<T>,
    count: usize,
}

impl<'de, T: DeserializeOwned> Deserialize<'de> for Listed<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Entries<T>(PhantomData<T>);

        impl<'de, T: DeserializeOwned> Visitor<'de> for Entries<T> {
            type Value = Listed<T>;

            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("a list")
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut list: A) -> Result<Listed<T>, A::Error> {
                let (mut fitting, mut count) = (Vec::new(), 0);
                // By way of a `Value`, as all of the list was before: it takes the last of
                // two members of one name, and refuses what cannot be read of the rest too.
                while let Some(entry) = list.next_element::<Value>()? {
                    count += 1;
                    fitting.extend(serde_json::from_value::<T>(entry).ok());
                }
                Ok(Listed { fitting, count })
            }
        }

        deserializer.deserialize_seq(Entries(PhantomData))
    }
}

/// The entries that have the shape of `T`, of what may be a list.
fn fitting<T: DeserializeOwned>(list: Vec<Value>) -> Vec<T> {
    list.into_iter()
        .filter_map(|entry| serde_json::from_value(entry).ok())
        .collect()
}

/// The entries, where a list of which nothing fits is a `BadAnswer`. An empty list
/// stays empty: what that means is for the caller to say.
fn entries<T>(url: &str, list: Listed<T>) -> Result<Vec<T>> {
    if list.count > 0 && list.fitting.is_empty() {
        return Err(bad_answer(url, "no usable entries"));
    }
    Ok(list.fitting)
}

/// The entries of the list that is the whole answer at `url`.
async fn get_list<T: DeserializeOwned>(f: &dyn Fetch, url: &str) -> Result<Vec<T>> {
    entries(url, get_json(f, url).await?)
}

/// Says what an address that is not there stands for.
fn not_found(error: Error, meaning: impl FnOnce() -> Error) -> Error {
    match error {
        Error::HttpStatus(404) => meaning(),
        other => other,
    }
}

/// Whether an id from a list can be handed to an installer. One that starts
/// with a dash would be read as an option of its own.
fn is_argument(id: &str) -> bool {
    !id.is_empty() && !id.starts_with('-') && !id.chars().any(char::is_control)
}

/// The numbers of a dotted version such as `1.21.1`: digits only, where `parse`
/// alone would take a sign too.
fn dotted(version: &str) -> Option<Vec<u32>> {
    let number = |part: &str| {
        let digits = part.bytes().all(|b| b.is_ascii_digit());
        part.parse().ok().filter(|_| digits)
    };
    version.split('.').map(number).collect()
}

/// What orders versions, the greater the newer: the numbers, then whether it is
/// finished, then which trial it is, as in `-beta.9`, `-pre5` or `-rc-4`.
pub fn version_key(version: &str) -> (Vec<u32>, bool, String, u32) {
    let (release, trial) = version.split_once('-').unwrap_or((version, ""));
    let label = trial.chars().filter(char::is_ascii_alphabetic).collect();
    let digits: String = trial.chars().filter(char::is_ascii_digit).collect();
    (
        dotted(release).unwrap_or_default(),
        trial.is_empty(),
        label,
        digits.parse().unwrap_or(0),
    )
}

pub(crate) fn file_name(url: &str, name: String) -> Result<String> {
    if is_file_name(&name) {
        Ok(name)
    } else {
        Err(bad_answer(url, format!("unusable file name {name:?}")))
    }
}

/// A checksum of `digits` hex digits.
pub(crate) fn checksum(url: &str, hex: String, digits: usize) -> Result<String> {
    if hex.len() == digits && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        Ok(hex)
    } else {
        Err(bad_answer(url, format!("unusable checksum {hex:?}")))
    }
}

/// An address to go on to, which has to be an encrypted one that names a host
/// and carries no sign-in.
pub(crate) fn https(url: &str, address: String) -> Result<String> {
    // The parser alone would take `https:host` too.
    let usable = address.starts_with("https://")
        && Url::parse(&address).is_ok_and(|parsed| {
            parsed.host_str().is_some_and(|host| !host.is_empty())
                && parsed.username().is_empty()
                && parsed.password().is_none()
        });
    if usable {
        Ok(address)
    } else {
        Err(bad_answer(url, format!("unusable address {address:?}")))
    }
}

/// An installer's address and the file name it ends in, both checked. `list` is
/// where the address was read from.
fn installer_file(list: &str, address: String) -> Result<(String, String)> {
    let url = https(list, address)?;
    let name = url.rsplit('/').next().unwrap_or_default().to_string();
    let name = file_name(list, name)?;
    Ok((url, name))
}

/// A game version as Fabric's and Quilt's meta services list it.
#[derive(Deserialize)]
struct MetaGame {
    version: String,
    stable: bool,
}

/// The game versions of the meta service at `meta`, newest first and never empty.
async fn meta_games(f: &dyn Fetch, meta: &str) -> Result<Vec<GameVersion>> {
    let url = format!("{meta}/game");
    let games: Vec<MetaGame> = get_list(f, &url).await?;
    let games: Vec<GameVersion> = games
        .into_iter()
        .filter(|game| is_argument(&game.version))
        .map(|game| GameVersion {
            id: game.version,
            stable: game.stable,
        })
        .collect();
    if games.is_empty() {
        return Err(bad_answer(&url, "no versions"));
    }
    Ok(games)
}

/// `UnknownVersion` unless the meta service lists `game`.
async fn meta_game(f: &dyn Fetch, meta: &str, game: &str) -> Result<()> {
    if meta_games(f, meta).await?.iter().any(|g| g.id == game) {
        Ok(())
    } else {
        Err(Error::UnknownVersion(game.to_string()))
    }
}

/// The SHA-256 a Maven repository keeps beside the file at `url`.
async fn sidecar_sha256(f: &dyn Fetch, url: &str) -> Result<String> {
    sidecar(f, format!("{url}.sha256"), 64).await
}

/// The checksum of `digits` hex digits in the file at `address`.
async fn sidecar(f: &dyn Fetch, address: String, digits: usize) -> Result<String> {
    let body = f.get(&address).await?;
    let text = String::from_utf8(body).map_err(|error| bad_answer(&address, error))?;
    checksum(&address, text.trim().to_string(), digits)
}

/// The plan of a Forge or NeoForge installer, kept as
/// `<maven>/<version>/<name>-<version>-installer.jar`. `version` is one the
/// publisher lists and passes `is_url_segment`.
async fn maven_installer(
    f: &dyn Fetch,
    maven: &str,
    name: &str,
    version: &str,
    game: &str,
) -> Result<InstallPlan> {
    let installer = format!("{name}-{version}-installer.jar");
    let url = format!("{maven}/{version}/{installer}");
    let file_name = file_name(&url, installer)?;
    let hash = match sidecar_sha256(f, &url).await {
        // The newest Forge for 1.12.2 has only the older kind.
        Err(Error::HttpStatus(404)) => Hash::Sha1(sidecar(f, format!("{url}.sha1"), 40).await?),
        sha256 => Hash::Sha256(sha256?),
    };
    Ok(InstallPlan {
        java_major: mojang_java(f, game).await?,
        artifact: Artifact {
            url,
            file_name,
            hash: Some(hash),
            size: None,
        },
        method: Method::Installer {
            args: vec!["--installServer".to_string()],
            launch: LaunchDetect::ForgeLike,
        },
    })
}
