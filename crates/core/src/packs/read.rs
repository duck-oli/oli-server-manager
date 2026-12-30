//! Reading a modpack: an `.mrpack`, or a zip of a server. Strangers make them, so
//! nothing of one is run, and what it says of its names and sizes is checked before
//! and while anything of it is written. One name that leads out of the folder, or
//! one size that is too much, refuses the whole pack.
//!
//! The format: <https://support.modrinth.com/en/articles/8802351>

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

use reqwest::Url;
use serde::Deserialize;
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use super::archive::{
    Listed, MAX_ENTRIES, MAX_FILE, MAX_TOTAL, Names, Zip, check_place, extract, extract_new, list,
    open, put, read_entry,
};
use super::controls::{is_watched, opens_the_server};
use super::players::is_for_servers;
use super::tell::tell;
use super::{Inside, Pack, PackFile, Players, PlayersFile, Read};
use crate::backup::world::loads_programs;
use crate::config::properties::Properties;
use crate::config::world_path;
use crate::content::{OnBytes, Sha512, Tab, tabs};
use crate::java::windows_name;
use crate::model::ServerKind;
use crate::paths::is_file_name;
use crate::{Error, Result};
use mcsm_link::MODRINTH_FILES;

/// The list of a pack of Modrinth's.
pub(super) const INDEX: &str = "modrinth.index.json";
/// The list of a pack of CurseForge's.
pub(super) const MANIFEST: &str = "manifest.json";
const SETTINGS: &str = "server.properties";
/// What is laid over the downloads, in this order. `client-overrides` is not.
const LAYERS: [&str; 2] = ["overrides/", "server-overrides/"];
/// The hosts the format lets a file be taken from.
const HOSTS: [&str; 4] = [
    "cdn.modrinth.com",
    "github.com",
    "raw.githubusercontent.com",
    "gitlab.com",
];
/// The mod loaders, as the list of a pack names them.
const LOADERS: [(&str, ServerKind); 4] = [
    ("fabric-loader", ServerKind::Fabric),
    ("quilt-loader", ServerKind::Quilt),
    ("forge", ServerKind::Forge),
    ("neoforge", ServerKind::NeoForge),
];

pub(super) const MAX_INDEX: u64 = 16 << 20;
/// The longest `server.properties`, which is read whole.
const MAX_SETTINGS: u64 = 1 << 20;
const MAX_VERSION: usize = 64;
const MAX_NAME: usize = 100;

/// Reads the modpack in `file` without writing anything of it into a server.
///
/// [`Error::BadPack`] for one that is damaged or holds what must not come in.
pub fn read(file: &Path) -> Result<Read> {
    let stem = file.file_stem().unwrap_or_default().to_string_lossy();
    // One that is called so and has no list is damaged, not a server pack.
    let mrpack = file
        .extension()
        .is_some_and(|ending| ending.eq_ignore_ascii_case("mrpack"));
    read_as(file, &stem, mrpack)
}

/// `read` of a file that is kept under another name than it has: `stem` is what
/// it is called without its ending, and `mrpack` whether it has to be an
/// `.mrpack`.
pub(super) fn read_as(file: &Path, stem: &str, mrpack: bool) -> Result<Read> {
    read_zip(&mut open(file)?, stem, mrpack)
}

/// `read_as` of a file that is open.
pub(super) fn read_zip(zip: &mut Zip, stem: &str, mrpack: bool) -> Result<Read> {
    let listed = list(zip)?;
    let stem = shown(stem).unwrap_or_default();
    match listed.iter().find(|one| !one.folder && one.name == INDEX) {
        Some(index) => of_modrinth(zip, &listed, index, stem).map(Read::Pack),
        None if mrpack => Err(Error::BadPack),
        None => of_server(zip, &listed, stem),
    }
}

/// Writes what the zip of `pack` holds for a server into `into`, over what is
/// there, so that is a folder of the app's own making and no server in use.
/// `server.properties` is written without what would let the maker of the pack in.
/// A call that does not succeed leaves what it has written.
pub(super) fn unpack_from(
    zip: &mut Zip,
    pack: &Pack,
    into: &Path,
    on: OnBytes,
    cancel: &CancellationToken,
) -> Result<()> {
    let total = pack
        .inside
        .iter()
        .fold(0u64, |sum, one| sum.saturating_add(one.size));
    let mut done = 0;
    let downloads = pack.downloads.iter().map(|one| &one.at);
    let files: HashSet<PathBuf> = downloads
        .chain(pack.inside.iter().map(|one| &one.at))
        .map(|at| windows_name(Path::new(at)))
        .collect();
    for one in &pack.inside {
        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        check_place(&one.at)?;
        // The file need not be the one that was read.
        let entry = zip.by_index_raw(one.entry).map_err(|_| Error::BadPack)?;
        let name = entry.name().map_err(|_| Error::BadPack)?;
        let below = name.strip_suffix(&*one.at);
        let same = below.is_some_and(|above| above.is_empty() || above.ends_with('/'));
        if !same || entry.size() != one.size || is_refused(&one.at) {
            return Err(Error::BadPack);
        }
        drop(name);
        drop(entry);

        let to = into.join(&one.at);
        let written = if is_settings(&one.at) {
            let bytes = read_entry(zip, one.entry, one.size, MAX_SETTINGS)?;
            put(&to, &made_safe(&bytes, &files)).map(|()| {
                done += one.size;
                on(done, Some(total));
            })
        } else {
            extract(zip, one.entry, one.size, &to, &mut |length| {
                done += length;
                on(done, Some(total));
                match cancel.is_cancelled() {
                    true => Err(Error::Cancelled),
                    false => Ok(()),
                }
            })
        };
        written.map_err(|error| match error {
            Error::DiskFull { .. } => Error::DiskFull { need: Some(total) },
            other => other,
        })?;
    }
    Ok(())
}

/// Whether a server does not get the file at `at`, even from a pack: it would give
/// someone rights, run something, or take the place of what the app makes or of
/// what the server is started from.
pub(crate) fn is_refused(at: &str) -> bool {
    /// Right in the server folder, with all that is in it.
    const ROOT: [&str; 18] = [
        "EULA.TXT",
        "OPS.JSON",
        "OPS.TXT",
        // What everyone may do, the commands of an operator too.
        "PERMISSIONS.YML",
        "WHITELIST.JSON",
        "WHITE-LIST.TXT",
        "SERVER.JSON",
        "USERCACHE.JSON",
        "_BACKUPS",
        "USER_JVM_ARGS.TXT",
        // What a launcher of Fabric or Quilt reads says which jar it starts.
        "FABRIC-SERVER-LAUNCHER.PROPERTIES",
        "FABRIC-SERVER-LAUNCH.PROPERTIES",
        "QUILT-SERVER-LAUNCHER.PROPERTIES",
        // And the libraries and jars are what it starts.
        "LIBRARIES",
        "VERSIONS",
        ".FABRIC",
        ".QUILT",
        // The name of what a whole backup holds of what the app notes.
        ".OLI-CONTENTS.JSON",
    ];
    const ENDINGS: [&str; 11] = [
        "BAT", "CMD", "PS1", "SH", "EXE", "DLL", "MSI", "LNK", "VBS", "COM", "SCR",
    ];
    // As Windows compares names, which is in upper case.
    let upper = windows_name(Path::new(at)).to_string_lossy().into_owned();
    let (first, below) = match upper.split_once('/') {
        Some((first, below)) => (first, Some(below)),
        None => (&*upper, None),
    };
    let ending = |name: &str| name.rsplit_once('.').map(|(_, ending)| ending.to_string());
    let last = upper.rsplit('/').next().unwrap_or_default();
    // What the app writes itself beside the files of a server: what a settings
    // file was before it was changed, and what is being written.
    let apps = |name: &str| name.starts_with(".MCSM-");
    // Such as `OPS~1.JSO`, by which Windows may know `ops.json` once it is there.
    let short = |pair: &[u8]| pair[0] == b'~' && pair[1].is_ascii_digit();
    ROOT.contains(&first)
        || first.starts_with("BANNED-")
        // Where the files of the user's are kept that a pack took the place
        // of, under whichever number.
        || super::update::is_kept_name(first)
        || upper.split('/').any(apps)
        || ending(last).is_some_and(|ending| ending == "BAK")
        // A server cannot start with a folder in the place of its settings.
        || (below.is_some() && first == "SERVER.PROPERTIES")
        // Also a folder of such a name, which is where a jar would go.
        || ending(first).is_some_and(|ending| ending == "JAR")
        || ending(last).is_some_and(|ending| ENDINGS.contains(&&*ending))
        || upper.as_bytes().windows(2).any(short)
}

/// Whether `key` of a `server.properties` may be as the pack has it. Ports, remote
/// control and who may do what are for the user and the app to say.
fn may_set(key: &str, value: &str, files: &HashSet<PathBuf>) -> bool {
    // A byte order mark that is not the first thing in the file is not skipped, and
    // may become the first thing.
    let key = key.trim_start_matches('\u{feff}');
    match key {
        "server-port"
        | "query.port"
        | "enable-query"
        | "enable-rcon"
        | "online-mode"
        | "white-list"
        | "enforce-whitelist"
        | "op-permission-level"
        | "function-permission-level" => false,
        // An address this PC does not have keeps the server from starting.
        "server-ip" => false,
        // It sends what players say to whoever it names.
        "text-filtering-config" => false,
        "level-name" => may_be_world(value, files),
        _ => !(key.starts_with("rcon.") || key.starts_with("management-")),
    }
}

/// Whether the server may make its world where `level-name` says: below its
/// folder, where it loads no programs from, and where neither the pack, whose
/// `files` these are, nor the app puts something that is no world.
fn may_be_world(value: &str, files: &HashSet<PathBuf>) -> bool {
    if value.is_empty() {
        return true;
    }
    let Some(at) = world_path(value) else {
        return false;
    };
    // The place itself and every folder it is in.
    let ends = at.match_indices('/').map(|(end, _)| end).chain([at.len()]);
    !loads_programs(&at)
        && ends.map(|end| &at[..end]).all(|part| {
            !is_refused(part)
                && !is_settings(part)
                && !files.contains(&windows_name(Path::new(part)))
        })
}

/// A `server.properties` with only what a pack may set.
fn made_safe(bytes: &[u8], files: &HashSet<PathBuf>) -> Vec<u8> {
    let mut properties = Properties::parse(bytes);
    properties.retain(|key, value| may_set(key, value, files));
    properties.to_bytes()
}

pub(super) fn is_settings(at: &str) -> bool {
    windows_name(Path::new(at)) == windows_name(Path::new(SETTINGS))
}

/// Whether the file at `at` is a mod of the server.
fn is_mod(at: &str) -> bool {
    is_jar_in(at, "mods")
}

/// Whether the file at `at` is a jar right in this folder of the server's, which is
/// where a server loads it from.
fn is_jar_in(at: &str, wanted: &str) -> bool {
    at.split_once('/').is_some_and(|(folder, name)| {
        folder.eq_ignore_ascii_case(wanted)
            && !name.contains('/')
            && Path::new(name)
                .extension()
                .is_some_and(|ending| ending.eq_ignore_ascii_case("jar"))
    })
}

/// What a server gets of a pack, gathered layer by layer: a later one lies over an
/// earlier one.
#[derive(Default)]
struct Gathered {
    names: Names,
    downloads: BTreeMap<String, PackFile>,
    inside: BTreeMap<String, Inside>,
    left_out: BTreeSet<String>,
    players: Option<Players>,
}

impl Gathered {
    /// Whether the server gets what the pack has at `at`.
    fn take(&mut self, at: &str) -> Result<bool> {
        check_place(at)?;
        self.names.add(at, true)?;
        if is_refused(at) {
            self.leave(at);
            return Ok(false);
        }
        Ok(true)
    }

    fn leave(&mut self, at: &str) {
        let first = at.split('/').next().unwrap_or(at);
        let jar = first.len() < at.len()
            && Path::new(first)
                .extension()
                .is_some_and(|ending| ending.eq_ignore_ascii_case("jar"));
        let whole = jar
            || ["libraries", "versions", ".fabric", ".quilt"]
                .iter()
                .any(|folder| first.eq_ignore_ascii_case(folder));
        let named = if whole { first } else { at };
        self.left_out.insert(named.to_string());
    }

    fn lay(&mut self, zip: &mut Zip, at: &str, entry: &Listed) -> Result<()> {
        if !self.take(at)? {
            return Ok(());
        }
        if is_settings(at) && entry.size > MAX_SETTINGS {
            return Err(Error::BadPack);
        }
        if is_watched(at) {
            // One that is longer than any settings file cannot be looked at.
            let harmless = entry.size <= MAX_SETTINGS && {
                let bytes = read_entry(zip, entry.index, entry.size, MAX_SETTINGS)?;
                !opens_the_server(at, &bytes)
            };
            if !harmless {
                // Also not the one of a layer below: this is the file there is.
                self.inside.remove(at);
                self.leave(at);
                return Ok(());
            }
            self.left_out.remove(at);
        }
        self.downloads.remove(at);
        let file = Inside {
            at: at.to_string(),
            entry: entry.index,
            size: entry.size,
        };
        self.inside.insert(at.to_string(), file);
        Ok(())
    }

    fn into_pack(
        self,
        name: String,
        version: Option<String>,
        kind: ServerKind,
        game: String,
        build: Option<String>,
    ) -> Result<Pack> {
        let downloads: Vec<PackFile> = self.downloads.into_values().collect();
        let inside: Vec<Inside> = self.inside.into_values().collect();
        let sizes = downloads
            .iter()
            .map(|file| file.size)
            .chain(inside.iter().map(|file| file.size));
        let bytes = sizes.fold(0u64, u64::saturating_add);
        if bytes > MAX_TOTAL || downloads.len() + inside.len() > MAX_ENTRIES {
            return Err(Error::BadPack);
        }
        let places = downloads
            .iter()
            .map(|file| &file.at)
            .chain(inside.iter().map(|file| &file.at));
        let mods = places.filter(|at| is_mod(at)).count();
        Ok(Pack {
            name,
            version,
            kind,
            game,
            build,
            downloads,
            inside,
            mods,
            bytes,
            left_out: self.left_out.into_iter().collect(),
            players: self.players,
            curseforge: false,
            seen: None,
        })
    }
}

// What is read of the list of an `.mrpack`.

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Index {
    format_version: u64,
    game: String,
    name: String,
    version_id: Option<String>,
    files: Vec<IndexFile>,
    dependencies: HashMap<String, String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct IndexFile {
    path: String,
    hashes: Hashes,
    env: Option<Env>,
    downloads: Vec<String>,
    file_size: u64,
}

#[derive(Deserialize)]
struct Hashes {
    sha512: Option<String>,
}

#[derive(Deserialize)]
struct Env {
    server: Option<String>,
    client: Option<String>,
}

fn of_modrinth(zip: &mut Zip, listed: &[Listed], index: &Listed, stem: String) -> Result<Pack> {
    let bytes = read_entry(zip, index.index, index.size, MAX_INDEX)?;
    let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&bytes);
    let index: Index = serde_json::from_slice(bytes).map_err(|_| Error::BadPack)?;
    if index.format_version != 1 || index.game != "minecraft" || index.files.len() > MAX_ENTRIES {
        return Err(Error::BadPack);
    }
    let named = |key: &str| index.dependencies.get(key).map(|text| version(text));
    let game = named("minecraft").flatten().ok_or(Error::BadPack)?;
    let mut loaders = LOADERS
        .iter()
        .filter_map(|&(key, kind)| Some((kind, named(key)?)));
    let (Some((kind, Some(build))), None) = (loaders.next(), loaders.next()) else {
        return Err(Error::BadPack);
    };

    let mut gathered = Gathered::default();
    let mut players = Players::default();
    for file in index.files {
        // Also one that no server gets: what leads out refuses the pack.
        check_place(&file.path)?;
        let (server, client) = file
            .env
            .map_or((None, None), |env| (env.server, env.client));
        let not_for_players = client.as_deref() == Some("unsupported");
        if not_for_players {
            players.not_for_players_at.push(file.path.clone());
        }
        let optional = client.as_deref() == Some("optional");
        let sha512 = file.hashes.sha512.as_deref().and_then(Sha512::from_hex);
        if server.as_deref() == Some("unsupported") {
            // What a player cannot be given is left to whoever reads the pack
            // for their game.
            let urls: Vec<String> = file
                .downloads
                .iter()
                .filter_map(|url| allowed(url))
                .collect();
            let of_modrinth = urls.iter().find(|url| url.starts_with(MODRINTH_FILES));
            let url = of_modrinth.or(urls.first()).cloned();
            if let (false, Some(url), Some(sha512)) = (not_for_players, url, sha512) {
                players.files.push(PlayersFile {
                    at: file.path,
                    url,
                    sha512,
                    size: file.file_size,
                    optional,
                });
            }
            continue;
        }
        // What a player must have too. The list for friends names the mods of
        // the server, and nothing else of this.
        let of_both = !not_for_players && !optional && !is_mod(&file.path);
        if let Some(sha512) = sha512.filter(|_| of_both && !is_for_servers(&file.path)) {
            players.needed_by_both.push(sha512);
        }
        if !gathered.take(&file.path)? {
            continue;
        }
        // What it sets could not be looked at.
        if is_settings(&file.path) || is_watched(&file.path) {
            gathered.leave(&file.path);
            continue;
        }
        let urls: Vec<String> = file
            .downloads
            .iter()
            .filter_map(|url| allowed(url))
            .collect();
        let (Some(url), Some(sha512)) = (urls.first().cloned(), sha512) else {
            return Err(Error::BadPack);
        };
        if file.file_size > MAX_FILE {
            return Err(Error::BadPack);
        }
        let download = PackFile {
            at: file.path.clone(),
            url,
            sha512,
            size: file.file_size,
            optional,
        };
        if gathered.downloads.insert(file.path, download).is_some() {
            return Err(Error::BadPack);
        }
        // Where a friend can take it, whatever the server is given it from.
        if let Some(url) = urls.iter().find(|url| url.starts_with(MODRINTH_FILES)) {
            players.addresses.push((sha512, url.clone()));
        }
        if not_for_players {
            players.not_for_players.push(sha512);
        } else if optional {
            players.optional.push(sha512);
        }
    }
    gathered.players = Some(players);
    for layer in LAYERS {
        for entry in listed.iter().filter(|one| !one.folder) {
            if let Some(at) = entry.name.strip_prefix(layer) {
                gathered.lay(zip, at, entry)?;
            }
        }
    }

    let name = shown(&index.name).unwrap_or(stem);
    let version = index.version_id.as_deref().and_then(shown);
    gathered.into_pack(name, version, kind, game, Some(build))
}

/// What is laid over a player's game, in this order.
const PLAYERS_LAYERS: [&str; 2] = ["overrides/", "client-overrides/"];

/// What the file of an `.mrpack` has for a player's game beside the mods the
/// server runs, which the list for friends names: what it holds itself, and
/// what its list has Modrinth give. Every `at` is a place below the game's
/// folder, as those of a [`Pack`] are below a server's.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ForPlayers {
    /// What is downloaded, from Modrinth alone.
    pub downloads: Vec<PackFile>,
    /// What the file of the pack holds itself.
    pub inside: Vec<Inside>,
}

/// Reads what the `.mrpack` in `file`, whatever it is called, has for a player's
/// game. What only a server takes is left out, as where friends are sent a copy
/// of the pack, and so is every mod a server may run: of those a player gets the
/// ones the server has.
///
/// [`Error::BadPack`] for one that is damaged, is no `.mrpack`, or holds a name
/// that leads out of the folder.
pub fn for_players(file: &Path) -> Result<ForPlayers> {
    let zip = &mut open(file)?;
    let listed = list(zip)?;
    let index = listed.iter().find(|one| !one.folder && one.name == INDEX);
    let index = index.ok_or(Error::BadPack)?;
    let bytes = read_entry(zip, index.index, index.size, MAX_INDEX)?;
    let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&bytes);
    let index: Index = serde_json::from_slice(bytes).map_err(|_| Error::BadPack)?;
    if index.format_version != 1 || index.game != "minecraft" || index.files.len() > MAX_ENTRIES {
        return Err(Error::BadPack);
    }
    let mut names = Names::default();
    let mut downloads: BTreeMap<String, PackFile> = BTreeMap::new();
    let mut inside: BTreeMap<String, Inside> = BTreeMap::new();
    for file in index.files {
        check_place(&file.path)?;
        names.add(&file.path, true)?;
        let (server, client) = file
            .env
            .map_or((None, None), |env| (env.server, env.client));
        let is_optional = client.as_deref() == Some("optional");
        let of_server = server.as_deref() != Some("unsupported");
        if client.as_deref() == Some("unsupported")
            || is_for_servers(&file.path)
            || (of_server && is_mod(&file.path))
        {
            continue;
        }
        let urls = file.downloads.iter().filter_map(|url| allowed(url));
        let url = urls.into_iter().find(|url| url.starts_with(MODRINTH_FILES));
        let sha512 = file.hashes.sha512.as_deref().and_then(Sha512::from_hex);
        // What nobody can be given is not there for the game, as with a pack
        // that never named it.
        let (Some(url), Some(sha512), true) = (url, sha512, file.file_size <= MAX_FILE) else {
            continue;
        };
        let download = PackFile {
            at: file.path.clone(),
            url,
            sha512,
            size: file.file_size,
            optional: is_optional,
        };
        if downloads.insert(file.path, download).is_some() {
            return Err(Error::BadPack);
        }
    }
    for layer in PLAYERS_LAYERS {
        for entry in listed.iter().filter(|one| !one.folder) {
            let Some(at) = entry.name.strip_prefix(layer) else {
                continue;
            };
            check_place(at)?;
            names.add(at, true)?;
            if is_for_servers(at) {
                continue;
            }
            downloads.remove(at);
            let file = Inside {
                at: at.to_string(),
                entry: entry.index,
                size: entry.size,
            };
            inside.insert(at.to_string(), file);
        }
    }
    let sizes = downloads.values().map(|file| file.size);
    let sizes = sizes.chain(inside.values().map(|file| file.size));
    if sizes.fold(0u64, u64::saturating_add) > MAX_TOTAL
        || downloads.len() + inside.len() > MAX_ENTRIES
    {
        return Err(Error::BadPack);
    }
    Ok(ForPlayers {
        downloads: downloads.into_values().collect(),
        inside: inside.into_values().collect(),
    })
}

/// Writes those of `inside`, which [`for_players`] read of the pack in `file`,
/// below `into`: a folder of the app's own making, in which nothing is at their
/// places. Each is made as a new file: where one is there already nothing is
/// written into it, and that is [`Error::Exists`]. A call that does not succeed
/// leaves what it has written.
pub fn unpack_for_players(
    file: &Path,
    inside: &[Inside],
    into: &Path,
    cancel: &CancellationToken,
) -> Result<()> {
    let zip = &mut open(file)?;
    for one in inside {
        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        check_place(&one.at)?;
        // The file need not be the one that was read.
        let entry = zip.by_index_raw(one.entry).map_err(|_| Error::BadPack)?;
        let name = entry.name().map_err(|_| Error::BadPack)?;
        let below = name.strip_suffix(&*one.at);
        let same = below.is_some_and(|above| PLAYERS_LAYERS.contains(&above));
        if !same || entry.size() != one.size || is_for_servers(&one.at) {
            return Err(Error::BadPack);
        }
        drop(name);
        drop(entry);
        extract_new(
            zip,
            one.entry,
            one.size,
            &into.join(&one.at),
            &mut |_| match cancel.is_cancelled() {
                true => Err(Error::Cancelled),
                false => Ok(()),
            },
        )?;
    }
    Ok(())
}

/// A server pack: a zip of a server folder, or of what is put into one.
fn of_server(zip: &mut Zip, listed: &[Listed], stem: String) -> Result<Read> {
    // What macOS puts beside the files.
    let listed: Vec<&Listed> = listed
        .iter()
        .filter(|one| one.name.split('/').next() != Some("__MACOSX"))
        .collect();
    let around = folder_around(&listed);
    let files: Vec<(&str, &Listed)> = listed
        .iter()
        .filter(|one| !one.folder)
        .map(|one| (one.name.get(around..).unwrap_or_default(), *one))
        .collect();

    let manifest = files.iter().find(|(at, _)| *at == MANIFEST);
    let curseforge = match manifest {
        Some((_, manifest)) => is_of_curseforge(zip, manifest)?,
        None => false,
    };
    if curseforge && !files.iter().any(|(at, _)| is_mod(at)) {
        return Ok(Read::NoMods);
    }

    let mut gathered = Gathered::default();
    for &(at, entry) in &files {
        gathered.lay(zip, at, entry)?;
    }
    let told = tell(zip, &files)?;
    let pack = gathered.into_pack(stem, None, told.kind, told.game, told.build)?;
    let pack = Pack { curseforge, ..pack };
    // What a server of such a kind would not load would be lost. All of a server
    // pack is inside it.
    let tabs = tabs(pack.kind);
    let lost = (!tabs.contains(&Tab::Mods) && pack.mods > 0)
        || (!tabs.contains(&Tab::Plugins)
            && pack.inside.iter().any(|one| is_jar_in(&one.at, "plugins")));
    Ok(match told.sure && !lost {
        true => Read::Pack(pack),
        false => Read::AskKind(Pack {
            build: None,
            ..pack
        }),
    })
}

/// How long the name of the one folder is that everything is in, with its `/`, or
/// 0. A folder that a server has is not taken for one around it.
fn folder_around(listed: &[&Listed]) -> usize {
    let Some(first) = listed.first().and_then(|one| one.name.split('/').next()) else {
        return 0;
    };
    let below = |name: &str| {
        name.strip_prefix(first)
            .is_some_and(|rest| rest.starts_with('/'))
    };
    let all_in = listed
        .iter()
        .all(|one| below(&one.name) || (one.folder && one.name == first));
    let of_a_server = loads_programs(first)
        || ["world", "defaultconfigs", "kubejs"]
            .iter()
            .any(|folder| first.eq_ignore_ascii_case(folder));
    if all_in && !of_a_server && listed.iter().any(|one| below(&one.name)) {
        first.len() + 1
    } else {
        0
    }
}

/// Whether this `manifest.json` is the list of a modpack of CurseForge's.
fn is_of_curseforge(zip: &mut Zip, manifest: &Listed) -> Result<bool> {
    if manifest.size > MAX_INDEX {
        return Ok(false);
    }
    let bytes = read_entry(zip, manifest.index, manifest.size, MAX_INDEX)?;
    Ok(curseforge_list(&bytes).is_some())
}

/// The `manifest.json` of a modpack of CurseForge's, if that is what `bytes` are.
/// Other things are called so too.
pub(super) fn curseforge_list(bytes: &[u8]) -> Option<Value> {
    let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    let json: Value = serde_json::from_slice(bytes).ok()?;
    (json["manifestType"] == "minecraftModpack").then_some(json)
}

/// A name or a version as it can be shown.
fn shown(text: &str) -> Option<String> {
    let text: String = text
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_NAME)
        .collect();
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_string())
}

/// A version of the game or of a loader, which goes into addresses and file names.
pub(super) fn version(text: &str) -> Option<String> {
    let usable = text.len() <= MAX_VERSION
        && is_file_name(text)
        && text
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || " ._+-".contains(c));
    usable.then(|| text.to_string())
}

/// The address as it is asked for, if a file of a pack may be taken from it.
pub(super) fn allowed(url: &str) -> Option<String> {
    let url = Url::parse(url).ok()?;
    let allowed = url.scheme() == "https"
        && url.host_str().is_some_and(|host| HOSTS.contains(&host))
        && url.port().is_none()
        && url.username().is_empty()
        && url.password().is_none();
    allowed.then(|| url.into())
}

#[cfg(test)]
mod tests {
    use std::io::{Cursor, Write};
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};

    use serde_json::json;
    use zip::ZipWriter;
    use zip::write::SimpleFileOptions;

    use super::*;

    /// An `.mrpack` in a file, with these in it beside its list, and what was read
    /// of it.
    fn saved(entries: &[(&str, &[u8])]) -> (tempfile::TempDir, PathBuf, Pack) {
        saved_listing(json!([]), entries)
    }

    /// As `saved`, with these files in the list.
    fn saved_listing(
        files: Value,
        entries: &[(&str, &[u8])],
    ) -> (tempfile::TempDir, PathBuf, Pack) {
        let (folder, path) = written(files, entries);
        let Ok(Read::Pack(pack)) = read(&path) else {
            panic!("not read");
        };
        (folder, path, pack)
    }

    /// An `.mrpack` in a file, whose list names these files.
    fn written(files: Value, entries: &[(&str, &[u8])]) -> (tempfile::TempDir, PathBuf) {
        let index = json!({
            "formatVersion": 1,
            "game": "minecraft",
            "name": "a",
            "files": files,
            "dependencies": { "minecraft": "1.21.1", "forge": "52.0.1" },
        })
        .to_string();
        let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
        let all = [(INDEX, index.as_bytes())];
        for &(name, bytes) in all.iter().chain(entries) {
            zip.start_file(name, SimpleFileOptions::default()).unwrap();
            zip.write_all(bytes).unwrap();
        }
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("a.mrpack");
        std::fs::write(&path, zip.finish().unwrap().into_inner()).unwrap();
        (folder, path)
    }

    /// Unpacks, and tells what was said of how far it was.
    fn unpacked(path: &Path, pack: &Pack, into: &Path) -> (Result<()>, Vec<(u64, Option<u64>)>) {
        let said = Arc::new(Mutex::new(Vec::new()));
        let on: OnBytes = {
            let said = said.clone();
            Arc::new(move |done, total| said.lock().unwrap().push((done, total)))
        };
        let cancel = CancellationToken::new();
        let result = open(path).and_then(|mut zip| unpack_from(&mut zip, pack, into, on, &cancel));
        let said = said.lock().unwrap().clone();
        (result, said)
    }

    #[test]
    fn a_server_gets_the_files_inside_with_their_settings_made_safe() {
        let settings = concat!(
            "motd=Hi\r\n",
            "server-port=1\r\n",
            "server-ip=10.0.0.1\r\n",
            "query.port=1\r\n",
            "enable-query=true\r\n",
            // As Java reads them, these are `enable-rcon` too.
            "enable\\-rcon = true\r\n",
            "\\u0065nable-rcon:true\r\n",
            "enable-\\\r\n  rcon true\r\n",
            "rcon.password=a\r\n",
            "rcon.port=2\r\n",
            "management-server-enabled=true\r\n",
            "online-mode=false\r\n",
            "white-list=false\r\n",
            "enforce-whitelist=false\r\n",
            "op-permission-level=4\r\n",
            "function-permission-level=4\r\n",
            "text-filtering-config=a\r\n",
            "level-name=../../other\r\n",
            "max-players=5\r\n",
        );
        let (folder, path, pack) = saved(&[
            ("overrides/server.properties", settings.as_bytes()),
            ("overrides/config/a.toml", b"abc"),
            ("overrides/ops.json", b"[]"),
        ]);
        let into = folder.path().join("into");

        let (result, said) = unpacked(&path, &pack, &into);

        result.unwrap();
        let read = |name: &str| std::fs::read_to_string(into.join(name)).unwrap();
        assert_eq!(read("server.properties"), "motd=Hi\r\nmax-players=5\r\n");
        assert_eq!(read("config/a.toml"), "abc");
        assert_eq!(std::fs::read_dir(&into).unwrap().count(), 2);
        let total = settings.len() as u64 + 3;
        assert_eq!(said, [(3, Some(total)), (total, Some(total))]);
    }

    #[test]
    fn a_world_is_not_named_where_the_server_has_something_else() {
        let listed = json!([{
            "path": "notes.txt",
            "hashes": { "sha512": Sha512([1; 64]).hex() },
            "downloads": ["https://github.com/a"],
            "fileSize": 1,
        }]);
        for (world, kept) in [
            ("world", true),
            ("Sky", true),
            ("Sky/more", true),
            ("maps/a", true),
            // What the pack brings as a file.
            ("mymap", false),
            ("MyMap", false),
            ("mymap/region", false),
            ("notes.txt", false),
            ("Sky/level.dat", false),
            // What the server or the app has there.
            ("server.properties", false),
            ("Server.Properties/a", false),
            ("eula.txt", false),
            ("ops.json/a", false),
            ("a.jar", false),
            ("a.jar/world", false),
            ("maps/a.bat", false),
            ("libraries/a", false),
        ] {
            let settings = format!("motd=a\nlevel-name={world}\n");
            let (folder, path, pack) = saved_listing(
                listed.clone(),
                &[
                    ("overrides/server.properties", settings.as_bytes()),
                    ("overrides/mymap", b"x"),
                    ("overrides/Sky/level.dat", b"x"),
                ],
            );
            let into = folder.path().join("into");

            unpacked(&path, &pack, &into).0.unwrap();

            let written = std::fs::read_to_string(into.join("server.properties")).unwrap();
            let expected = if kept { &*settings } else { "motd=a\n" };
            assert_eq!(written, expected, "{world}");
        }
    }

    #[test]
    fn a_world_is_named_only_where_it_stays_in_the_folder() {
        let none = HashSet::new();
        for kept in ["", "world", "Sky Block", "maps/a"] {
            assert!(may_set("level-name", kept, &none), "{kept}");
        }
        for taken in [
            "..", "../a", r"..\a", "C:/a", "/a", "mods", "config/a", "con",
        ] {
            assert!(!may_set("level-name", taken, &none), "{taken}");
        }
        assert!(!may_set("\u{feff}enable-rcon", "true", &none));
        assert!(may_set("motd", "a", &none));
    }

    #[test]
    fn a_name_that_windows_takes_for_a_refused_one_is_refused() {
        for at in ["OPS.json", "whıtelist.json", "Banned-IPs.json", "a/b.Exe"] {
            assert!(is_refused(at), "{at}");
        }
        for at in ["ops.json.txt", "a/banned-ips.json", "a~.txt", "mods/a.jar"] {
            assert!(!is_refused(at), "{at}");
        }
    }

    #[test]
    fn what_unpacks_to_another_length_than_it_says_stops_it() {
        let (folder, path, pack) = saved(&[("overrides/a", &[7; 4096])]);
        for claimed in [10u32, 5000] {
            let mut zip = std::fs::read(&path).unwrap();
            let mut patched = 0;
            for (mark, at, name_at) in [(b"PK\x03\x04", 22, 30), (b"PK\x01\x02", 24, 46)] {
                for start in 0..zip.len() - name_at {
                    if zip[start..].starts_with(mark)
                        && zip[start + name_at..].starts_with(b"overrides/a")
                    {
                        zip[start + at..start + at + 4].copy_from_slice(&claimed.to_le_bytes());
                        patched += 1;
                    }
                }
            }
            assert_eq!(patched, 2);
            let lying = folder.path().join("lying.mrpack");
            std::fs::write(&lying, zip).unwrap();
            let Ok(Read::Pack(claims)) = read(&lying) else {
                panic!("not read");
            };
            let into = folder.path().join(claimed.to_string());

            let (result, _) = unpacked(&lying, &claims, &into);

            assert!(matches!(result, Err(Error::BadPack)), "{result:?}");
            let written = std::fs::metadata(into.join("a")).map_or(0, |found| found.len());
            assert!(written <= u64::from(claimed), "{written}");
        }
        drop(pack);
    }

    #[test]
    fn a_pack_that_is_not_the_one_that_was_read_writes_nothing() {
        let (folder, path, pack) = saved(&[("overrides/a", b"abc")]);
        let into = folder.path().join("into");
        for change in [
            |one: &mut Inside| one.at = "b".into(),
            |one: &mut Inside| one.at = "../a".into(),
            |one: &mut Inside| one.size = 4,
            |one: &mut Inside| one.entry = 9,
        ] {
            let mut other = pack.clone();
            change(&mut other.inside[0]);

            let (result, _) = unpacked(&path, &other, &into);

            assert!(matches!(result, Err(Error::BadPack)), "{result:?}");
            assert!(!into.exists());
        }
    }

    #[test]
    fn cancelling_stops_unpacking() {
        let (folder, path, pack) = saved(&[("overrides/a", b"abc"), ("overrides/b", b"d")]);
        let into = folder.path().join("into");
        let cancel = CancellationToken::new();
        let stop = cancel.clone();
        let on: OnBytes = Arc::new(move |_, _| stop.cancel());

        let result =
            open(&path).and_then(|mut zip| unpack_from(&mut zip, &pack, &into, on, &cancel));

        assert!(matches!(result, Err(Error::Cancelled)), "{result:?}");
        assert!(into.join("a").exists() && !into.join("b").exists());
    }

    fn listed(path: &str, url: &str, env: Value) -> Value {
        json!({
            "path": path,
            "hashes": { "sha512": "a".repeat(128) },
            "env": env,
            "downloads": [url],
            "fileSize": 3,
        })
    }

    #[test]
    fn a_player_gets_what_the_pack_holds_for_a_game_and_no_mod_a_server_may_run() {
        let modrinth = "https://cdn.modrinth.com/data/p/versions/v/";
        let both = json!({ "client": "required", "server": "required" });
        let players = json!({ "client": "required", "server": "unsupported" });
        let servers = json!({ "client": "unsupported", "server": "required" });
        let files = json!([
            listed(
                "mods/both.jar",
                &format!("{modrinth}both.jar"),
                both.clone()
            ),
            listed(
                "mods/mine.jar",
                &format!("{modrinth}mine.jar"),
                players.clone()
            ),
            listed("mods/theirs.jar", &format!("{modrinth}theirs.jar"), servers),
            listed(
                "resourcepacks/look.zip",
                &format!("{modrinth}look.zip"),
                both
            ),
            listed("mods/far.jar", "https://github.com/a/b/far.jar", players),
        ]);
        let (_folder, path) = written(
            files,
            &[
                ("overrides/config/a.toml", b"all"),
                ("overrides/server.properties", b"motd=x"),
                ("overrides/plugins/p.jar", b"p"),
                ("client-overrides/config/a.toml", b"players"),
                ("client-overrides/options.txt", b"lang:ko_kr"),
                ("server-overrides/config/b.toml", b"servers"),
            ],
        );

        let read = for_players(&path).unwrap();

        let downloads: Vec<&str> = read.downloads.iter().map(|one| &*one.at).collect();
        assert_eq!(downloads, ["mods/mine.jar", "resourcepacks/look.zip"]);
        let inside: Vec<&str> = read.inside.iter().map(|one| &*one.at).collect();
        assert_eq!(inside, ["config/a.toml", "options.txt"]);
        let into = tempfile::tempdir().unwrap();
        let cancel = CancellationToken::new();
        unpack_for_players(&path, &read.inside, into.path(), &cancel).unwrap();
        let text = |at: &str| std::fs::read_to_string(into.path().join(at)).unwrap();
        assert_eq!(text("config/a.toml"), "players");
        assert_eq!(text("options.txt"), "lang:ko_kr");
        assert!(!into.path().join("server.properties").exists());
    }

    #[test]
    fn what_is_unpacked_for_a_player_is_never_written_into_a_file_that_is_there() {
        let (_folder, path) = written(json!([]), &[("overrides/config/a.toml", b"new")]);
        let read = for_players(&path).unwrap();
        let into = tempfile::tempdir().unwrap();
        let there = into.path().join("config/a.toml");
        std::fs::create_dir_all(there.parent().unwrap()).unwrap();
        std::fs::write(&there, "as it was").unwrap();
        let cancel = CancellationToken::new();

        let refused = unpack_for_players(&path, &read.inside, into.path(), &cancel);

        assert!(matches!(refused, Err(Error::Exists { .. })), "{refused:?}");
        assert_eq!(std::fs::read_to_string(&there).unwrap(), "as it was");
    }

    #[test]
    fn a_pack_for_players_that_leads_out_of_the_folder_is_refused() {
        let (_folder, path, _) = saved(&[("overrides/config/a.toml", b"a")]);
        let cancel = CancellationToken::new();
        let into = tempfile::tempdir().unwrap();
        // Another entry than the one that was read.
        let other = [Inside {
            at: "config/b.toml".to_string(),
            entry: 1,
            size: 1,
        }];
        let refused = unpack_for_players(&path, &other, into.path(), &cancel);
        assert!(matches!(refused, Err(Error::BadPack)), "{refused:?}");
        // No list, so no `.mrpack`.
        let plain = into.path().join("plain");
        let mut zip = ZipWriter::new(std::fs::File::create(&plain).unwrap());
        zip.start_file("overrides/a", SimpleFileOptions::default())
            .unwrap();
        zip.finish().unwrap();
        assert!(matches!(for_players(&plain), Err(Error::BadPack)));
    }
}
