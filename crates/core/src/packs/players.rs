//! What of a modpack is for the game of a player, beside what a server gets of
//! it: what an `.mrpack` says of the two sides in its list, and its own file,
//! from which a player takes its settings. It is noted with the pack, and goes
//! into what friends are sent. Of a file of the user's, friends are sent a copy
//! with only what a player takes of it.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio_util::sync::CancellationToken;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

use super::archive::{Listed, Zip, extract, hold, list, open_file, read_entry};
use super::make::{check_looked, sha512_of};
use super::read::{INDEX, MAX_INDEX, is_refused, is_settings};
use super::{Pack, Source};
use crate::content::facts::facts_of;
use crate::content::modrinth::VersionFile;
use crate::content::{Kind, Sha512, fit};
use crate::files::handles::failed;
use crate::friends::{Friends, Kept, calls_server_only, take_in};
use crate::java::windows_name;
use crate::model::ServerKind;
use crate::web_files::origin;
use crate::{Error, Result};

/// What is laid over every game, and over a player's.
const OVERRIDES: &str = "overrides/";
const CLIENT_OVERRIDES: &str = "client-overrides/";
/// Folders of a server that no player takes anything from.
const OF_SERVERS: [&str; 5] = [
    "PLUGINS",
    "DATAPACKS",
    "WORLD",
    "WORLD_NETHER",
    "WORLD_THE_END",
];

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
    /// Where Modrinth has the files a server gets, as the list of the pack
    /// says it.
    pub addresses: Vec<(Sha512, String)>,
    /// The files both sides must have that are not mods: only the pack's own
    /// file brings them to a player.
    pub needed_by_both: Vec<Sha512>,
    /// The places the list says no player has anything at.
    #[serde(skip)]
    pub not_for_players_at: Vec<String>,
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

impl PlayersNote {
    /// What can be known of the side of the players of a pack of Modrinth's
    /// that was noted without it: where its file is.
    pub(crate) fn of_modrinth(game: &str, kind: ServerKind, file: &VersionFile) -> PlayersNote {
        PlayersNote {
            game: game.to_string(),
            kind,
            size: file.size,
            sha512: Some(file.sha512),
            url: Some(file.url.clone()),
            modified: 0,
            curseforge: false,
            players: Players::default(),
        }
    }
}

/// Where among the records of the app the copy of a pack's file is kept, by its
/// hash: with the other copies of what friends are sent of the server, so that
/// it goes with them.
pub(crate) fn players_dir(state: &Path, id: &str) -> PathBuf {
    Friends::at(state).copies(id).join("pack")
}

/// The folders of such copies in which one is written that nothing noted names yet.
static COMING: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

fn coming() -> MutexGuard<'static, Vec<PathBuf>> {
    COMING.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Keeps the copies in a folder from being tidied up, until what is noted of the
/// server names the one that comes.
pub(super) struct Coming(PathBuf);

impl Coming {
    pub(super) fn into(folder: PathBuf) -> Coming {
        coming().push(folder.clone());
        Coming(folder)
    }
}

impl Drop for Coming {
    fn drop(&mut self) {
        let mut coming = coming();
        if let Some(at) = coming.iter().position(|folder| *folder == self.0) {
            coming.swap_remove(at);
        }
    }
}

/// Does `work` unless a copy is coming into `folder`. None begins to meanwhile.
pub(crate) fn unless_coming(folder: &Path, work: impl FnOnce() -> Result<()>) -> Result<()> {
    let coming = coming();
    match coming.iter().any(|one| one == folder) {
        true => Ok(()),
        false => work(),
    }
}

/// The file in a folder of such copies that says that nobody knows which of them
/// are needed.
const LEFT_BEHIND: &str = "backups-left-behind";

/// Notes that backups of the server stay in a folder that is not theirs any more.
/// The user can choose it again, and what is in them then needs its copy.
pub(crate) fn backups_stay_behind(state: &Path, id: &str) -> Result<()> {
    let folder = players_dir(state, id);
    let mark = folder.join(LEFT_BEHIND);
    match folder.is_dir() {
        true => std::fs::write(&mark, b"").map_err(|error| failed(&mark, error)),
        false => Ok(()),
    }
}

/// Whether [`backups_stay_behind`] was ever noted in `folder`.
pub(crate) fn has_left_behind(folder: &Path) -> bool {
    std::fs::symlink_metadata(folder.join(LEFT_BEHIND)).is_ok()
}

/// How much room the copy of the pack that is kept for friends takes among the
/// records: never more than twice the pack, as it is put together there first.
/// Reads the disk.
pub(super) fn room_for_copy(pack: &Pack, source: &Source) -> u64 {
    let (Source::File(file) | Source::Looked { file, .. }) = source else {
        return 0;
    };
    if pack.players.is_none() || is_of_curseforge(pack, source) {
        return 0;
    }
    let size = std::fs::metadata(file).map_or(0, |found| found.len());
    size.saturating_mul(2)
}

/// Whether the pack that came from `source` is from CurseForge: by its own
/// list, or by what Windows noted of the download. Reads the disk.
fn is_of_curseforge(pack: &Pack, source: &Source) -> bool {
    pack.curseforge
        || matches!(source, Source::File(file) | Source::Looked { file, .. }
            if origin(file).curseforge)
}

/// The mods that are noted as come from CurseForge once `files`, by their
/// places, have come with the pack: those noted `before`, and these if the
/// pack is from there. Reads the disk.
pub(super) fn curseforge_mods(
    pack: &Pack,
    source: &Source,
    files: &BTreeMap<String, Sha512>,
    mut before: BTreeSet<Sha512>,
) -> BTreeSet<Sha512> {
    if is_of_curseforge(pack, source) {
        let in_mods = |at: &str| {
            let folder = at.split_once('/').map(|(folder, _)| folder);
            folder.is_some_and(|folder| folder.eq_ignore_ascii_case("mods"))
        };
        let mods = files.iter().filter(|(at, _)| in_mods(at));
        before.extend(mods.map(|(_, sha512)| *sha512));
    }
    before
}

/// What is noted of the side of the players of `pack`, which came from `source`,
/// for the server `id`, whose `files` came with it. Of a file of the user's a
/// copy is made of what a player takes of it: friends are sent that. Reads and
/// writes the disk.
pub(super) fn players_note(
    pack: &Pack,
    source: &Source,
    state: &Path,
    id: &str,
    files: &BTreeMap<String, Sha512>,
) -> Option<PlayersNote> {
    let mut players = pack.players.clone()?;
    // Also what the pack holds itself at such a place is not for a player.
    let out: HashSet<PathBuf> = players
        .not_for_players_at
        .iter()
        .map(|at| place(at))
        .collect();
    let there = files.iter().filter(|(at, _)| out.contains(&place(at)));
    players
        .not_for_players
        .extend(there.map(|(_, sha512)| *sha512));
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
        Source::File(file) | Source::Looked { file, .. } => {
            note.curseforge = is_of_curseforge(pack, source);
            // Another that lies there by now is not what the server is of.
            let seen = match source {
                Source::Looked { sha512, .. } => Some(*sha512),
                _ => None,
            };
            let kept = match note.curseforge {
                // Friends take it from CurseForge, as it is there.
                true => measured(file, seen),
                false => client_copy(&players_dir(state, id), file, seen, pack),
            };
            match kept {
                Ok(kept) => {
                    note.size = kept.size;
                    note.sha512 = Some(kept.sha512);
                    note.modified = kept.modified;
                }
                // Friends then take no settings from it; the server is as it is.
                Err(error) => {
                    let why = error.kind();
                    tracing::warn!(server = id, "no copy of the modpack is kept: {why}");
                }
            }
        }
    }
    Some(note)
}

/// The size and hash of a file of which no copy is kept.
fn measured(file: &Path, seen: Option<Sha512>) -> Result<Kept> {
    let (mut held, cancel) = (hold(file)?, CancellationToken::new());
    let size = held.metadata().map_err(|error| failed(file, error))?;
    let sha512 = match seen {
        Some(seen) => check_looked(&mut held, file, seen, &cancel).map(|()| seen)?,
        None => sha512_of(&mut held, file, &cancel)?,
    };
    Ok(Kept {
        sha512,
        size: size.len(),
        modified: 0,
    })
}

/// A place below a game folder as Windows compares it.
fn place(at: &str) -> PathBuf {
    windows_name(Path::new(at))
}

/// Puts into `folder`, under its SHA-512, what of the `.mrpack` in `file` is
/// for a player: its list without the files that are not, and what it lays over
/// every game and over a player's, without what only a server takes and what
/// stands where the list has nothing for a player.
fn client_copy(folder: &Path, file: &Path, seen: Option<Sha512>, pack: &Pack) -> Result<Kept> {
    let unwritten = |error| failed(folder, error);
    let loaders = fit(pack.kind, None, &pack.game, Kind::Mod);
    let loaders = loaders.map(|fit| fit.loaders).unwrap_or_default();
    let mut held = hold(file)?;
    if let Some(seen) = seen {
        check_looked(&mut held, file, seen, &CancellationToken::new())?;
    }
    let mut zip = open_file(held, file)?;
    let listed = list(&mut zip)?;
    std::fs::create_dir_all(folder).map_err(unwritten)?;
    let work = tempfile::tempdir_in(folder).map_err(unwritten)?;
    let made = work.path().join("made");
    let mut out = ZipWriter::new(File::create(&made).map_err(unwritten)?);
    let index = listed.iter().find(|one| !one.folder && one.name == INDEX);
    let kept_out = write_list(&mut zip, index.ok_or(Error::BadPack)?, &mut out, folder)?;
    for one in listed.iter().filter(|one| !one.folder) {
        let below = one.name.strip_prefix(OVERRIDES);
        let below = below.or_else(|| one.name.strip_prefix(CLIENT_OVERRIDES));
        let Some(at) = below else {
            continue;
        };
        if is_for_servers(at)
            || kept_out.contains(&place(at))
            || is_server_mod(&mut zip, one, at, work.path(), &loaders)?
        {
            continue;
        }
        let entry = zip.by_index_raw(one.index).map_err(|_| Error::BadPack)?;
        out.raw_copy_file(entry)
            .map_err(|error| unwritten(error.into()))?;
    }
    // Closed, so that all of it is written before it is read.
    out.finish().map_err(|error| unwritten(error.into()))?;
    take_in(folder, &made)
}

/// Writes the list of the pack without the files that are not for a player, and
/// tells the places at which it says a player has nothing.
fn write_list(
    zip: &mut Zip,
    index: &Listed,
    out: &mut ZipWriter<File>,
    folder: &Path,
) -> Result<HashSet<PathBuf>> {
    let unwritten = |error: std::io::Error| failed(folder, error);
    let bytes = read_entry(zip, index.index, index.size, MAX_INDEX)?;
    let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&bytes);
    let mut list: Value = serde_json::from_slice(bytes).map_err(|_| Error::BadPack)?;
    let mut kept_out = HashSet::new();
    if let Some(files) = list.get_mut("files").and_then(Value::as_array_mut) {
        files.retain(|file| {
            let at = file["path"].as_str();
            let unsupported = file["env"]["client"] == "unsupported";
            if let Some(at) = at.filter(|_| unsupported) {
                kept_out.insert(place(at));
            }
            !unsupported && !at.is_some_and(is_for_servers)
        });
    }
    let bytes = serde_json::to_vec(&list).map_err(|_| Error::BadPack)?;
    let deflated = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
    out.start_file(INDEX, deflated)
        .map_err(|error| unwritten(error.into()))?;
    out.write_all(&bytes).map_err(unwritten)?;
    Ok(kept_out)
}

/// Whether the place `at` of a game folder is one only a server has something
/// for: its settings and lists of players, what it is started from, plugins,
/// data packs and worlds.
pub(crate) fn is_for_servers(at: &str) -> bool {
    let first = at.split('/').next().unwrap_or(at);
    let first = windows_name(Path::new(first));
    is_refused(at) || is_settings(at) || OF_SERVERS.iter().any(|one| first == Path::new(one))
}

/// Whether the entry is a mod that says of itself that only a server needs it.
fn is_server_mod(
    zip: &mut Zip,
    entry: &Listed,
    at: &str,
    work: &Path,
    loaders: &[&str],
) -> Result<bool> {
    let lower = at.to_ascii_lowercase();
    if !lower.starts_with("mods/") || !lower.ends_with(".jar") {
        return Ok(false);
    }
    let jar = work.join("mod");
    extract(zip, entry.index, entry.size, &jar, &mut |_| Ok(()))?;
    let facts = facts_of(&jar)?;
    // It would take room beside the copy, which is not counted.
    std::fs::remove_file(&jar).map_err(|error| failed(&jar, error))?;
    Ok(calls_server_only(&facts, loaders))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The room for the copy counts none of what a mod takes unpacked.
    #[test]
    fn a_mod_that_was_looked_at_does_not_stay_beside_the_copy() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("pack.mrpack");
        let options = SimpleFileOptions::default();
        let mut jar = ZipWriter::new(std::io::Cursor::new(Vec::new()));
        jar.start_file("a.txt", options).unwrap();
        let jar = jar.finish().unwrap().into_inner();
        let mut pack = ZipWriter::new(File::create(&file).unwrap());
        pack.start_file("overrides/mods/a.jar", options).unwrap();
        pack.write_all(&jar).unwrap();
        pack.finish().unwrap();
        let mut zip = open_file(hold(&file).unwrap(), &file).unwrap();
        let listed = list(&mut zip).unwrap();
        let entry = listed.iter().find(|one| !one.folder).unwrap();
        let work = tempfile::tempdir().unwrap();

        let of_server = is_server_mod(&mut zip, entry, "mods/a.jar", work.path(), &["fabric"]);

        assert!(!of_server.unwrap());
        assert_eq!(std::fs::read_dir(work.path()).unwrap().count(), 0);
    }
}
