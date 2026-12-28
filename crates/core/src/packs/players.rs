//! What of a modpack is for the game of a player, beside what a server gets of
//! it: what an `.mrpack` says of the two sides in its list, and its own file,
//! from which a player takes its settings. It is noted with the pack, and goes
//! into what friends are sent.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::{Pack, Source};
use crate::content::Sha512;
use crate::friends::{Friends, take_in};
use crate::model::ServerKind;
use crate::web_files::origin;

/// What the list of a pack says of a player's game.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Players {
    /// The files a server gets that are not for a player.
    pub not_for_players: Vec<Sha512>,
    /// The files a server gets that a player may be without.
    pub optional: Vec<Sha512>,
    /// The files for players that no server gets.
    pub files: Vec<PlayersFile>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlayersFile {
    /// Its place below the game's folder, with `/` between the names.
    pub at: String,
    pub url: String,
    pub sha512: Sha512,
    pub size: u64,
    pub optional: bool,
}

/// The same as it is noted of the pack a server was made of.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct PlayersNote {
    /// What the pack is for: its mods load in no other.
    pub(crate) game: String,
    pub(crate) kind: ServerKind,
    /// Of the pack's own file. No hash where it could not be had.
    pub(crate) size: u64,
    pub(crate) sha512: Option<Sha512>,
    /// Where Modrinth has it. `None` for a file of the user's, of which a copy
    /// is in [`players_dir`].
    pub(crate) url: Option<String>,
    /// When that copy was written.
    #[serde(default)]
    pub(crate) modified: i64,
    /// The file was downloaded from CurseForge, so it is not sent.
    #[serde(default)]
    pub(crate) curseforge: bool,
    #[serde(flatten)]
    pub(crate) players: Players,
}

/// Where among the records of the app the copy of a pack's file is kept, by its
/// hash: with the other copies of what friends are sent of the server, so that
/// it goes with them.
pub(crate) fn players_dir(state: &Path, id: &str) -> PathBuf {
    Friends::at(state).copies(id).join("pack")
}

/// What is noted of the side of the players of `pack`, which came from `source`,
/// for the server `id`. Of a file of the user's a copy is kept: friends are sent
/// it. Reads and writes the disk.
pub(super) fn players_note(
    pack: &Pack,
    source: &Source,
    state: &Path,
    id: &str,
) -> Option<PlayersNote> {
    let players = pack.players.clone()?;
    let mut note = PlayersNote {
        game: pack.game.clone(),
        kind: pack.kind,
        size: 0,
        sha512: None,
        url: None,
        modified: 0,
        curseforge: false,
        players,
    };
    match source {
        Source::Modrinth { version, .. } => {
            let file = version.main_file()?;
            note.size = file.size;
            note.sha512 = Some(file.sha512);
            note.url = Some(file.url.clone());
        }
        Source::File(file) => match take_in(&players_dir(state, id), file) {
            Ok(kept) => {
                note.size = kept.size;
                note.sha512 = Some(kept.sha512);
                note.modified = kept.modified;
                note.curseforge = origin(file).curseforge;
            }
            // Friends then take no settings from it; the server is as it is.
            Err(error) => {
                let why = error.kind();
                tracing::warn!(server = id, "no copy of the modpack is kept: {why}");
            }
        },
    }
    Some(note)
}
