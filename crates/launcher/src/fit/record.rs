//! What the app knows of the folder of a game: which files it laid there, which
//! mods of the friend's it turned off, what the friend agreed to. It is written
//! down before the folder is changed, with what it is to become, so that after an
//! end in the middle it is read off the disk which of the two the folder is.

use std::collections::HashSet;
use std::fs::Metadata;
use std::io::ErrorKind;
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};

use mcsm_core::Error as CoreError;
use mcsm_core::content::{Sha512, sha512_of};
use mcsm_core::exchange::Swap;
use mcsm_core::packs::PackFile;
use mcsm_core::store::{read_up_to, write_atomic};
use serde::{Deserialize, Serialize};
use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;

use super::{Game, HELD, failed, key, path_of};
use crate::Result;
use crate::count::{Does, count};

/// The folder of these records among those of the app.
pub(super) const RECORDS: &str = "fit";
const SCHEMA: u32 = 1;
/// More than the record of any game takes.
pub(super) const MAX_RECORD: u64 = 16 << 20;
/// How many files of a manager's own are remembered as agreed to.
const MAX_AGREED: usize = 20_000;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(super) struct Record {
    schema: u32,
    /// Whose game the folder is: the number of the manager, all of it, and the
    /// id of its server. The name of the folder has only the start of the one.
    manager: String,
    server: String,
    /// The folder as it is.
    pub(super) now: State,
    /// What it becomes by an exchange that is begun, and not known to be done.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) coming: Option<Coming>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct State {
    /// The files the app laid. All else in the folder is the friend's.
    pub(super) ours: Vec<Ours>,
    /// The mods of the friend's that the app turned off, as the server has them.
    pub(super) turned_off: Vec<Turned>,
    /// The hashes of the manager's own files that the friend agreed to take.
    pub(super) agreed: Vec<String>,
    /// The hash of the modpack whose own files were laid.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) pack: Option<String>,
    /// The mods that the modpack that was read last brings by itself. They are
    /// noted apart from what is laid: the game has them while the list has that
    /// pack, as far as neither the list nor the friend has it otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) brought: Option<Brought>,
    /// What that modpack has beside its mods and Modrinth did not have when it was to be
    /// laid.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) left: Vec<LeftOut>,
}

/// A file that a modpack names and that is not laid yet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct LeftOut {
    pub(super) at: String,
    url: String,
    sha512: String,
    size: u64,
}

impl LeftOut {
    pub(super) fn of(file: &PackFile) -> LeftOut {
        LeftOut {
            at: file.at.clone(),
            url: file.url.clone(),
            sha512: file.sha512.hex(),
            size: file.size,
        }
    }

    pub(super) fn file(&self) -> Option<PackFile> {
        Some(PackFile {
            at: self.at.clone(),
            url: self.url.clone(),
            sha512: Sha512::from_hex(&self.sha512)?,
            size: self.size,
            // Any other holds the game up.
            optional: true,
        })
    }
}

/// What a modpack brings of mods beside those of the list.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Brought {
    /// The hash of the file of the pack.
    pub(super) of: String,
    /// In the order of their places.
    pub(super) mods: Vec<BroughtMod>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct BroughtMod {
    pub(super) at: String,
    pub(super) sha512: String,
    pub(super) size: u64,
    /// What it calls itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) mod_id: Option<String>,
}

/// A file of the server in the folder of the game.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Ours {
    /// Its place, with `/` between the names.
    pub(super) at: String,
    /// The place the list names for it, where a file of the friend's is there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) of: Option<String>,
    pub(super) sha512: String,
    /// As it was when it was laid: one that is still so is not read again.
    pub(super) size: u64,
    pub(super) written: i64,
    /// What a mod calls itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) mod_id: Option<String>,
    /// The modpack brought it, and not the list.
    #[serde(default, skip_serializing_if = "is_false")]
    pub(super) of_pack: bool,
}

fn is_false(value: &bool) -> bool {
    !*value
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

impl Ours {
    /// The place the list names for it.
    pub(super) fn listed(&self) -> &str {
        self.of.as_deref().unwrap_or(&self.at)
    }
}

/// A mod of the friend's that the app turned off.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Turned {
    pub(super) was: String,
    pub(super) now: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct Coming {
    pub(super) state: State,
    /// A place where nothing was and something comes: by it the exchange is
    /// known to be done where no file of the server tells.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) sign: Option<String>,
}

impl Record {
    /// Whose game it is of: the number of the manager and the id of its server.
    pub(super) fn of(&self) -> (&str, &str) {
        (&self.manager, &self.server)
    }

    /// The hashes of all that the folder has of the store, or is about to get.
    pub(super) fn hashes(&self) -> impl Iterator<Item = &str> {
        let coming = self.coming.iter().map(|coming| &coming.state);
        std::iter::once(&self.now).chain(coming).flat_map(|state| {
            let ours = state.ours.iter().map(|ours| ours.sha512.as_str());
            let pack = state.pack.iter().map(String::as_str);
            let brought = state.brought.iter().flat_map(|brought| {
                let mods = brought.mods.iter().map(|one| one.sha512.as_str());
                std::iter::once(brought.of.as_str()).chain(mods)
            });
            ours.chain(pack).chain(brought)
        })
    }
}

/// A record as it is written, if it is one.
pub(super) fn parse(bytes: &[u8]) -> Option<Record> {
    let record = serde_json::from_slice::<Record>(bytes).ok();
    record.filter(|record| record.schema == SCHEMA)
}

impl State {
    /// With these files of the manager's own agreed to as well.
    pub(super) fn agreeing(&mut self, new: impl Iterator<Item = String>) {
        let mut had: HashSet<String> = self.agreed.drain(..).collect();
        let new: Vec<String> = new.collect();
        // Rather asked again than kept without end.
        if had.len() + new.len() > MAX_AGREED {
            had.clear();
        }
        had.extend(new);
        self.agreed = had.into_iter().collect();
        self.agreed.sort();
    }
}

/// Whether a file or folder is a link, itself.
pub(crate) fn is_link(meta: &Metadata) -> bool {
    meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

/// When a file was last written, as Windows counts it.
pub(crate) fn written(meta: &Metadata) -> i64 {
    meta.last_write_time().try_into().unwrap_or(i64::MAX)
}

fn name_of(path: &Path) -> String {
    let name = path.file_name().unwrap_or_default();
    name.to_string_lossy().into_owned()
}

/// Whether a folder is at `path`. A link there is refused, and so is a file:
/// nothing is laid through the one or over the other.
pub(super) fn plain_folder(path: &Path) -> Result<bool> {
    let name = || name_of(path);
    match std::fs::symlink_metadata(path) {
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => Err(failed(path)(error).into()),
        Ok(meta) if is_link(&meta) => Err(CoreError::Link { name: name() }.into()),
        Ok(meta) if !meta.is_dir() => Err(CoreError::Exists { name: name() }.into()),
        Ok(_) => Ok(true),
    }
}

/// The folder of the game as a place where files are exchanged.
pub(super) fn swap(game: &Game) -> Swap<'_> {
    Swap {
        state: &game.state,
        id: &game.name,
        root: &game.folder,
        held_limit: HELD,
    }
}

fn file_of(game: &Game) -> PathBuf {
    game.state.join(RECORDS).join(format!("{}.json", game.name))
}

/// `None` if nothing was fitted yet. A record that cannot be understood counts
/// as none: then all in the folder is the friend's, and nothing of it goes.
/// The record of another game is refused: a folder is the game of one server of
/// one manager, and nothing of another's is touched.
pub(super) fn read(game: &Game) -> Result<Option<Record>> {
    let file = file_of(game);
    let bytes = match read_up_to(&file, MAX_RECORD) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(failed(&file)(error).into()),
    };
    let Some(record) = parse(&bytes) else {
        tracing::warn!("the record of a game folder is not understood");
        return Ok(None);
    };
    if record.manager != hex(&game.manager) || record.server != game.server {
        let name = game.name.clone();
        return Err(CoreError::Exists { name }.into());
    }
    Ok(Some(record))
}

pub(super) fn write(game: &Game, now: State, coming: Option<Coming>) -> Result<()> {
    let record = Record {
        schema: SCHEMA,
        manager: hex(&game.manager),
        server: game.server.clone(),
        now,
        coming,
    };
    let file = file_of(game);
    count(Does::Writes, &file);
    let folder = game.state.join(RECORDS);
    std::fs::create_dir_all(&folder).map_err(failed(&folder))?;
    let bytes = serde_json::to_vec(&record).map_err(|_| crate::Error::NotWritten)?;
    Ok(write_atomic(&file, &bytes)?)
}

/// Removes the record, unless it is of another game.
pub(super) fn forget(game: &Game) -> Result<()> {
    if read(game)?.is_none() {
        return Ok(());
    }
    let file = file_of(game);
    match std::fs::remove_file(&file) {
        Err(error) if error.kind() != ErrorKind::NotFound => Err(failed(&file)(error).into()),
        _ => Ok(()),
    }
}

/// Brings an exchange that was broken off to its end or takes it back, as its
/// own record says, and then notes which of the two the folder is. Whoever calls
/// it has seen that no game runs from the folder.
pub(super) fn settle(game: &Game) -> Result<()> {
    // Whose folder it is is asked before anything of it is moved or removed.
    let record = read(game)?;
    if plain_folder(&game.folder)? {
        swap(game).recover(|| Ok(()), &|_| {})?;
    }
    let Some(record) = record else {
        return Ok(());
    };
    let Some(coming) = record.coming else {
        return Ok(());
    };
    let now = settled(&game.folder, record.now, coming);
    write(game, now, None)
}

/// What the folder is, of what it was and what it was to become.
fn settled(folder: &Path, old: State, coming: Coming) -> State {
    let is_there = |at: &str| std::fs::symlink_metadata(path_of(folder, at)).is_ok();
    let is_it = |ours: &Ours| {
        let found = sha512_of(&path_of(folder, &ours.at));
        found.is_ok_and(|found| found.hex() == ours.sha512)
    };
    let mut done = coming.sign.as_deref().is_none_or(is_there);
    let mut places = HashSet::new();
    let mut ours = Vec::new();
    for new in coming.state.ours {
        places.insert(key(&new.at));
        // One that the exchange did not touch is as it was noted.
        if old.ours.contains(&new) || is_it(&new) {
            ours.push(new);
            continue;
        }
        done = false;
        let before = old.ours.iter().find(|one| key(&one.at) == key(&new.at));
        ours.extend(before.cloned());
    }
    // What was to go and is still there is still the server's.
    for before in old.ours {
        if !places.contains(&key(&before.at)) && is_there(&before.at) {
            done = false;
            ours.push(before);
        }
    }
    let mut seen = HashSet::new();
    let turned = coming.state.turned_off.into_iter().chain(old.turned_off);
    let turned_off = turned
        .filter(|one| seen.insert(key(&one.now)) && is_there(&one.now))
        .collect();
    State {
        ours,
        turned_off,
        // The friend agreed, whatever came of it.
        agreed: coming.state.agreed,
        pack: match done {
            true => coming.state.pack,
            false => old.pack,
        },
        // What the pack has does not hang on what came of the exchange.
        brought: coming.state.brought,
        left: match done {
            true => coming.state.left,
            false => old.left,
        },
    }
}
