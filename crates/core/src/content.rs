//! What is put into a server from outside: mods, plugins, data packs and worlds.

pub mod facts;
pub mod modrinth;

use std::fmt;
use std::sync::Arc;

use serde::{Deserialize, Deserializer, Serialize, Serializer, de};

use crate::http::hex;
use crate::model::{ArclightLoader, ServerKind};

/// What a file that is put into a server is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Mod,
    Plugin,
    DataPack,
}

/// A tab of the content screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Tab {
    Mods,
    Plugins,
    DataPacks,
    Worlds,
}

/// The tabs a server of this kind has, in the order they are shown.
pub fn tabs(kind: ServerKind) -> &'static [Tab] {
    use Tab::{DataPacks, Mods, Plugins, Worlds};
    match kind {
        ServerKind::Paper | ServerKind::Purpur | ServerKind::Spigot => {
            &[Plugins, DataPacks, Worlds]
        }
        ServerKind::Fabric | ServerKind::Quilt | ServerKind::Forge | ServerKind::NeoForge => {
            &[Mods, DataPacks, Worlds]
        }
        ServerKind::Arclight => &[Mods, Plugins, DataPacks, Worlds],
        ServerKind::Vanilla => &[DataPacks, Worlds],
    }
}

/// What a version has to be made for, to run in one server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fit {
    pub kind: Kind,
    /// Modrinth's names. A version that names any of them will do.
    pub loaders: Vec<&'static str>,
    pub game: String,
}

/// What fits a server. `None` if it takes nothing of this kind, or, for the mods
/// of Arclight, if its mod loader is not known.
pub fn fit(
    server: ServerKind,
    loader: Option<ArclightLoader>,
    game: &str,
    kind: Kind,
) -> Option<Fit> {
    let tab = match kind {
        Kind::Mod => Tab::Mods,
        Kind::Plugin => Tab::Plugins,
        Kind::DataPack => Tab::DataPacks,
    };
    if !tabs(server).contains(&tab) {
        return None;
    }
    let loaders = match kind {
        Kind::DataPack => vec!["datapack"],
        Kind::Plugin => match server {
            ServerKind::Paper => vec!["paper", "spigot", "bukkit"],
            ServerKind::Purpur => vec!["purpur", "paper", "spigot", "bukkit"],
            // Spigot, and Arclight, which runs the plugins of it.
            _ => vec!["spigot", "bukkit"],
        },
        Kind::Mod => {
            let base = match (server, loader) {
                (ServerKind::Arclight, Some(ArclightLoader::Forge)) => ServerKind::Forge,
                (ServerKind::Arclight, Some(ArclightLoader::NeoForge)) => ServerKind::NeoForge,
                (ServerKind::Arclight, Some(ArclightLoader::Fabric)) => ServerKind::Fabric,
                _ => server,
            };
            match base {
                ServerKind::Fabric => vec!["fabric"],
                ServerKind::Quilt => vec!["quilt", "fabric"],
                ServerKind::Forge => vec!["forge"],
                // The first NeoForge ran the mods of Forge as they were.
                ServerKind::NeoForge if game == "1.20.1" => vec!["neoforge", "forge"],
                ServerKind::NeoForge => vec!["neoforge"],
                _ => return None,
            }
        }
    };
    Some(Fit {
        kind,
        loaders,
        game: game.to_string(),
    })
}

/// The SHA-512 of a file, by which Modrinth knows it. Records keep it as hex
/// digits.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Sha512(pub [u8; 64]);

impl Sha512 {
    pub fn hex(&self) -> String {
        hex(&self.0)
    }

    /// `None` unless `text` is 128 hex digits.
    pub fn from_hex(text: &str) -> Option<Sha512> {
        let digits = text.as_bytes();
        if digits.len() != 128 || !digits.iter().all(u8::is_ascii_hexdigit) {
            return None;
        }
        let mut bytes = [0; 64];
        for (byte, pair) in bytes.iter_mut().zip(digits.chunks(2)) {
            let pair = std::str::from_utf8(pair).ok()?;
            *byte = u8::from_str_radix(pair, 16).ok()?;
        }
        Some(Sha512(bytes))
    }
}

impl fmt::Debug for Sha512 {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "Sha512({})", self.hex())
    }
}

impl Serialize for Sha512 {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.hex())
    }
}

impl<'de> Deserialize<'de> for Sha512 {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Sha512, D::Error> {
        let text = String::deserialize(deserializer)?;
        Sha512::from_hex(&text).ok_or_else(|| de::Error::custom("not a SHA-512"))
    }
}

/// Told how far a transfer is: the bytes done, and all of them if known.
pub type OnBytes = Arc<dyn Fn(u64, Option<u64>) + Send + Sync>;
