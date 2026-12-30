//! Modpacks: what one is, and what of it a server gets. Strangers make them.

mod about;
mod archive;
mod controls;
mod make;
mod players;
pub mod read;
mod tell;
mod update;

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::content::Sha512;
use crate::content::modrinth::Version;
use crate::model::ServerKind;

pub use about::{PackAbout, pack_about, read_kept};
pub(crate) use archive::reads_through;
pub use make::{PackRequest, memory_for};
pub(crate) use make::{PackTools, make_from};
pub use players::{Players, PlayersFile};
pub(crate) use players::{
    PlayersNote, backups_stay_behind, has_left_behind, is_for_servers, players_dir, unless_coming,
};
pub use read::{ForPlayers, for_players, read, unpack_for_players};
pub use update::{
    CanUpdate, KEPT_DIR, Leave, PackChanged, PackUndo, forget_kept_settings, kept_dir,
    kept_settings,
};
pub(crate) use update::{claiming_what_is_there, claims_soundly};

/// Where a modpack is had from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    /// A version of a project of Modrinth's.
    Modrinth { project: String, version: Version },
    /// An `.mrpack` or a server pack that the user has.
    File(PathBuf),
    /// Such a file that was looked at, with its hash then: nothing is made of
    /// another that lies there by now, which is [`crate::Error::Changed`].
    Looked { file: PathBuf, sha512: Sha512 },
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
    /// What the pack says of a player's game. `None` of a server pack, which
    /// says nothing of it.
    pub players: Option<Players>,
    /// It holds the list of a modpack of CurseForge's.
    pub curseforge: bool,
    /// Of a file of the user's that was looked at, its hash then.
    pub seen: Option<Sha512>,
}

/// Where a launcher that has read the file of a pack before still lays this of it: only a
/// mod, right in `mods`. All else is laid once, and is the friend's from then on. What a
/// friend lacks is counted by this, too.
pub fn still_laid(at: &str) -> Option<String> {
    let (above, name) = at.split_once('/')?;
    let ending = name.len().checked_sub(4).and_then(|at| name.get(at..));
    let is_jar = ending.is_some_and(|ending| ending.eq_ignore_ascii_case(".jar"));
    let is_mods = mcsm_link::folded_name(above) == mcsm_link::folded_name("mods");
    (is_mods && is_jar && !name.contains('/')).then(|| format!("mods/{name}"))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackFile {
    pub at: String,
    /// An `https` address of one of the hosts a pack may be taken from.
    pub url: String,
    pub sha512: Sha512,
    pub size: u64,
    /// Whether a player may be without it.
    pub optional: bool,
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

/// What is noted of the modpack a server was made of, in the record of its
/// contents.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct PackNote {
    /// Modrinth's project and version, for a pack that was taken from there.
    pub project: Option<String>,
    pub slug: Option<String>,
    pub name: String,
    pub version: Option<String>,
    /// The version as the pack or Modrinth names it.
    pub number: Option<String>,
    /// Every file that came with the pack, by its place below the server folder,
    /// as it was when the server was made. `server.properties` is as the app
    /// wrote it then, with what the pack may say of it.
    pub files: BTreeMap<String, Sha512>,
    /// Where the pack has a file in a place of the core. The core's own is there,
    /// or none.
    #[serde(default)]
    pub of_core: Vec<String>,
    /// What the pack itself said of `server.properties`, as far as a pack may:
    /// by this an update tells which of it the pack changed. `None` of a server
    /// that was made before this was noted.
    #[serde(default)]
    pub settings: Option<BTreeMap<String, String>>,
    /// The project of Modrinth's that a file of the pack is of, where its
    /// address told: by this an update knows a mod again under another name.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub projects: BTreeMap<String, String>,
    /// What the pack has for a player's game, for what friends are sent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub players: Option<PlayersNote>,
    /// The side of the players was looked at when this was noted. Without it
    /// and without `players`, a version of the app before that noted the pack.
    #[serde(default)]
    pub sided: bool,
    /// The mods that came with a pack from CurseForge, by their hashes: of
    /// this one, and of those the server had before. Friends are not sent
    /// them from this PC.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub curseforge: BTreeSet<Sha512>,
}
