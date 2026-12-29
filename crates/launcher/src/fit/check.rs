//! A list as it came from the manager is looked at once more, as a stranger's,
//! before anything is done with it: it need not have come by the words of the
//! link, which refuse most of this already.

use std::collections::HashSet;

use mcsm_core::Error as CoreError;
use mcsm_link::{File, MAX_FILES, MAX_SIZE, Modpack, Pack, Place, Source, folded_name};
use reqwest::Url;

use super::record::Brought;
use super::{Game, MAX_BYTES};
use crate::Result;

/// The host of the files of Modrinth.
const MODRINTH: &str = "cdn.modrinth.com";

/// What the game of a server gets of its list.
#[derive(Debug, Clone)]
pub(super) struct Wanted {
    /// The files the game may not be without, and those the friend left on.
    pub(super) files: Vec<Want>,
    /// The places of all the list names, also of what is turned off.
    pub(super) listed: HashSet<String>,
    pub(super) modpack: Option<Modpack>,
    /// The mods that only the modpack brings, where its file was read just
    /// now. Else what was noted of it when it was read counts.
    pub(super) brought: Option<Brought>,
}

#[derive(Debug, Clone)]
pub(super) struct Want {
    pub(super) file: File,
    /// Its place in the folder of the game, with `/` between the names.
    pub(super) at: String,
    /// The modpack brings it, and not the list.
    pub(super) of_pack: bool,
}

/// The place of a file of a list in the folder of the game.
fn place_of(file: &File) -> String {
    format!("{}/{}", folder_of(file.place), file.name)
}

/// The folder of the game that the files of a kind are in.
pub(super) fn folder_of(place: Place) -> &'static str {
    match place {
        Place::Mod => "mods",
        Place::ResourcePack => "resourcepacks",
        Place::Shader => "shaderpacks",
    }
}

/// How the name of a file of this kind ends. Nothing else is laid into the folders
/// the game loads from.
fn ending_of(place: Place) -> &'static str {
    match place {
        Place::Mod => ".jar",
        Place::ResourcePack | Place::Shader => ".zip",
    }
}

fn refused(reason: &'static str) -> crate::Error {
    let key = "list".to_string();
    CoreError::BadValue { key, reason }.into()
}

/// Whether the game may not be without a file of a list. A shader is only laid,
/// and the friend's to choose whatever the list says.
pub(crate) fn must(file: &File) -> bool {
    file.must && file.place != Place::Shader
}

/// Refuses a list of which anything is not what the manager may say, and tells
/// what the game gets of one that is.
pub(super) fn wanted(game: &Game, pack: &Pack) -> Result<Wanted> {
    if !mcsm_link::is_file_name(&game.name) {
        return Err(CoreError::BadName(game.name.clone()).into());
    }
    if pack.files.len() > MAX_FILES {
        return Err(refused("too many files"));
    }
    let mut names = HashSet::new();
    let mut bytes = 0u64;
    for file in &pack.files {
        // Its name is one of a file of this folder, and no short one of Windows,
        // which could stand for a file of the friend's.
        if !file.is_sendable() {
            return Err(refused("a file that is not taken"));
        }
        let ending = file.name.len().checked_sub(ending_of(file.place).len());
        let ending = ending.and_then(|at| file.name.get(at..));
        if !ending.is_some_and(|ending| ending.eq_ignore_ascii_case(ending_of(file.place))) {
            return Err(refused("a file of another kind"));
        }
        if !names.insert((file.place, folded_name(&file.name))) {
            return Err(refused("two files of one name"));
        }
        from_where(&file.from)?;
        bytes = bytes.saturating_add(file.size);
    }
    if let Some(modpack) = &pack.modpack {
        if modpack.size > MAX_SIZE || !modpack.from.is_sendable() {
            return Err(refused("a modpack that is not taken"));
        }
        from_where(&modpack.from)?;
        bytes = bytes.saturating_add(modpack.size);
    }
    if bytes > MAX_BYTES {
        return Err(refused("too much"));
    }
    let is_off = |file: &File| {
        let name = folded_name(&file.name);
        let mut off = game.off.iter();
        off.any(|(place, off)| *place == file.place && folded_name(off) == name)
    };
    // What the game may not be without has no switch.
    let on = pack.files.iter().filter(|file| must(file) || !is_off(file));
    let files = on.map(|file| Want {
        file: File {
            must: must(file),
            ..file.clone()
        },
        at: place_of(file),
        of_pack: false,
    });
    let listed = pack.files.iter().map(|file| folded_name(&place_of(file)));
    Ok(Wanted {
        files: files.collect(),
        listed: listed.collect(),
        modpack: pack.modpack.clone(),
        brought: None,
    })
}

/// Refuses an address that is not one of Modrinth's own host, over https.
fn from_where(from: &Source) -> Result<()> {
    let Source::Modrinth { url, .. } = from else {
        return Ok(());
    };
    let is_modrinth = Url::parse(url).is_ok_and(|url| {
        url.scheme() == "https"
            && url.host_str() == Some(MODRINTH)
            && url.port().is_none()
            && url.username().is_empty()
            && url.password().is_none()
    });
    match is_modrinth {
        true => Ok(()),
        false => Err(refused("an address that is not Modrinth's")),
    }
}
