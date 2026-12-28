//! Modpacks: what one is, and what of it a server gets. Strangers make them.

mod archive;
pub mod read;
mod tell;

use std::path::PathBuf;

use crate::content::Sha512;
use crate::content::modrinth::Version;
use crate::model::ServerKind;

pub use read::read;

/// Where a modpack is had from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    /// A version of a project of Modrinth's.
    Modrinth { project: String, version: Version },
    /// An `.mrpack` or a server pack that the user has.
    File(PathBuf),
}

/// What was read of a modpack. Every `at` is a place below the server folder, with
/// `/` between the names, and none of them is one with another, or inside another
/// that is a file, as Windows takes names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pack {
    pub name: String,
    pub version: Option<String>,
    pub kind: ServerKind,
    pub game: String,
    /// The version of the mod loader. `None` where the pack does not say.
    pub build: Option<String>,
    /// What is downloaded.
    pub downloads: Vec<PackFile>,
    /// What the file of the pack holds itself.
    pub inside: Vec<Inside>,
    /// How many of them are mods.
    pub mods: usize,
    /// How long they are together.
    pub bytes: u64,
    /// What the pack holds that a server does not get, sorted. A folder of what
    /// the server is started from is named once.
    pub left_out: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackFile {
    pub at: String,
    /// An `https` address of one of the hosts a pack may be taken from.
    pub url: String,
    pub sha512: Sha512,
    pub size: u64,
}

/// A file in the zip of a pack.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Inside {
    pub at: String,
    /// Its number in the zip.
    pub entry: usize,
    pub size: u64,
}

/// What the file of a modpack turned out to be.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Read {
    Pack(Pack),
    /// A modpack of CurseForge that names its mods by numbers instead of holding
    /// them.
    NoMods,
    /// A server pack whose files do not agree on what server it is for, or do not
    /// say it, or is for Arclight, whose mod loader is to be chosen, or holds mods
    /// or plugins for a kind that loads none. So the user is asked.
    /// `kind` is what to begin with, Vanilla where nothing was told, `game` is
    /// empty where no version was, and `build` is `None`.
    AskKind(Pack),
}
