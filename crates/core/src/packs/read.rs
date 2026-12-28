//! Reading a modpack: an `.mrpack`, or a zip of a server. Strangers make them, so
//! nothing of one is run, and what it says of its names and sizes is checked before
//! and while anything of it is written. One name that leads out of the folder, or
//! one size that is too much, refuses the whole pack.
//!
//! The format: <https://support.modrinth.com/en/articles/8802351>

use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs::File;
use std::io::{BufReader, ErrorKind, Read as _, Seek, Write};
use std::path::{Path, PathBuf};

use reqwest::Url;
use serde::Deserialize;
use serde_json::Value;
use tokio_util::sync::CancellationToken;
use zip::{CompressionMethod, ZipArchive};

use super::{Inside, Pack, PackFile, Read};
use crate::backup::world::loads_programs;
use crate::config::properties::Properties;
use crate::config::world_path;
use crate::content::{OnBytes, Sha512};
use crate::files::RelPath;
use crate::http::write_error_to_error;
use crate::import::{claims_too_many, told};
use crate::java::windows_name;
use crate::model::ServerKind;
use crate::paths::is_file_name;
use crate::{Error, Result};

/// The list of a pack of Modrinth's.
const INDEX: &str = "modrinth.index.json";
/// The list of a pack of CurseForge's.
const MANIFEST: &str = "manifest.json";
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

/// The most entries of a zip, and the most files of a list.
const MAX_ENTRIES: usize = 100_000;
/// The longest one file may be, and all of them together.
const MAX_FILE: u64 = 2 << 30;
const MAX_TOTAL: u64 = 20 << 30;
/// The longest path below the server folder, as Windows counts it.
const MAX_PATH: usize = 200;
/// How much longer a name in the zip may be: the folder it is all in.
const MAX_AROUND: usize = 256;
const MAX_INDEX: u64 = 16 << 20;
/// The longest `server.properties`, which is read whole.
const MAX_SETTINGS: u64 = 1 << 20;
const MAX_VERSION: usize = 64;
const MAX_NAME: usize = 100;
/// The most that is unpacked of the jars of a server pack to tell its loader, and
/// the longest script or file of arguments that is.
const MAX_LOOKED: u64 = 512 << 20;
const MAX_SCRIPT: u64 = 1 << 20;
const CHUNK: usize = 64 * 1024;

type Zip = ZipArchive<BufReader<File>>;

/// Reads the modpack in `file` without writing anything of it into a server.
///
/// [`Error::BadPack`] for one that is damaged or holds what must not come in.
pub fn read(file: &Path) -> Result<Read> {
    let mut zip = open(file)?;
    let listed = list(&mut zip)?;
    let stem = file.file_stem().unwrap_or_default().to_string_lossy();
    let stem = shown(&stem).unwrap_or_default();
    match listed.iter().find(|one| !one.folder && one.name == INDEX) {
        Some(index) => of_modrinth(&mut zip, &listed, index, stem).map(Read::Pack),
        None => of_server(&mut zip, &listed, stem),
    }
}

/// Writes what the zip of `pack` holds for a server into `into`, over what is
/// there, so that is a folder of the app's own making and no server in use.
/// `server.properties` is written without what would let the maker of the pack in.
/// A call that does not succeed leaves what it has written.
#[cfg_attr(not(test), expect(dead_code, reason = "for making a server of a pack"))]
pub(crate) fn unpack(
    file: &Path,
    pack: &Pack,
    into: &Path,
    on: OnBytes,
    cancel: &CancellationToken,
) -> Result<()> {
    let mut zip = open(file)?;
    let total = pack
        .inside
        .iter()
        .fold(0u64, |sum, one| sum.saturating_add(one.size));
    let mut done = 0;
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
        let unwritten = |source: std::io::Error| match write_error_to_error(source.kind()) {
            Error::DiskFull { .. } => Error::DiskFull { need: Some(total) },
            _ => Error::Io {
                path: to.clone(),
                source,
            },
        };
        if let Some(parent) = to.parent() {
            std::fs::create_dir_all(parent).map_err(unwritten)?;
        }
        if is_settings(&one.at) {
            let bytes = read_entry(&mut zip, one.entry, one.size, MAX_SETTINGS)?;
            std::fs::write(&to, made_safe(&bytes)).map_err(unwritten)?;
            done += one.size;
            on(done, Some(total));
            continue;
        }
        let mut out = File::create(&to).map_err(unwritten)?;
        drain(&mut zip, one.entry, one.size, &mut |chunk| {
            if cancel.is_cancelled() {
                return Err(Error::Cancelled);
            }
            out.write_all(chunk).map_err(unwritten)?;
            done += chunk.len() as u64;
            on(done, Some(total));
            Ok(())
        })?;
    }
    Ok(())
}

/// Whether a server does not get the file at `at`, even from a pack: it would give
/// someone rights, run something, or take the place of what the app makes or of
/// what the server is started from.
pub(crate) fn is_refused(at: &str) -> bool {
    /// Right in the server folder, with all that is in it.
    const ROOT: [&str; 16] = [
        "EULA.TXT",
        "OPS.JSON",
        "OPS.TXT",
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
    // Such as `OPS~1.JSO`, by which Windows may know `ops.json` once it is there.
    let short = |pair: &[u8]| pair[0] == b'~' && pair[1].is_ascii_digit();
    ROOT.contains(&first)
        || first.starts_with("BANNED-")
        || first.starts_with(".MCSM-")
        // A server cannot start with a folder in the place of its settings.
        || (below.is_some() && first == "SERVER.PROPERTIES")
        || (below.is_none() && ending(first).is_some_and(|ending| ending == "JAR"))
        || ending(last).is_some_and(|ending| ENDINGS.contains(&&*ending))
        || upper.as_bytes().windows(2).any(short)
}

/// Whether `key` of a `server.properties` may be as the pack has it. Ports, remote
/// control and who may do what are for the user and the app to say.
fn may_set(key: &str, value: &str) -> bool {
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
        // The server makes its world wherever this says.
        "level-name" => {
            value.is_empty() || world_path(value).is_some_and(|at| !loads_programs(&at))
        }
        _ => !(key.starts_with("rcon.") || key.starts_with("management-")),
    }
}

/// A `server.properties` with only what a pack may set.
fn made_safe(bytes: &[u8]) -> Vec<u8> {
    let mut properties = Properties::parse(bytes);
    properties.retain(may_set);
    properties.to_bytes()
}

fn is_settings(at: &str) -> bool {
    windows_name(Path::new(at)) == windows_name(Path::new(SETTINGS))
}

/// Whether the file at `at` is a mod of the server.
fn is_mod(at: &str) -> bool {
    at.split_once('/').is_some_and(|(folder, name)| {
        folder.eq_ignore_ascii_case("mods")
            && !name.contains('/')
            && Path::new(name)
                .extension()
                .is_some_and(|ending| ending.eq_ignore_ascii_case("jar"))
    })
}

fn open(path: &Path) -> Result<Zip> {
    let unreadable = |source| Error::Io {
        path: path.to_path_buf(),
        source,
    };
    let mut file = File::open(path).map_err(unreadable)?;
    let length = file.metadata().map_err(unreadable)?.len();
    // The room for the entries a zip claims would be made before they are read.
    if claims_too_many(&file, length).map_err(unreadable)? {
        return Err(Error::BadPack);
    }
    file.rewind().map_err(unreadable)?;
    ZipArchive::new(BufReader::new(file)).map_err(|_| Error::BadPack)
}

/// An entry of the zip, without the `/` a folder ends in.
struct Listed {
    index: usize,
    name: String,
    folder: bool,
    size: u64,
}

/// Every entry of the zip, each with a name and a size that are no harm.
fn list(zip: &mut Zip) -> Result<Vec<Listed>> {
    // Of two of one name the reader keeps only the last.
    if zip.len() > MAX_ENTRIES || zip.has_duplicate_names() {
        return Err(Error::BadPack);
    }
    let mut listed = Vec::with_capacity(zip.len());
    let mut names = Names::default();
    let mut total = 0u64;
    for index in 0..zip.len() {
        let entry = zip.by_index_raw(index).map_err(|_| Error::BadPack)?;
        let name = entry.name().map_err(|_| Error::BadPack)?;
        let (name, folder) = match name.strip_suffix('/') {
            Some(name) => (name, true),
            None => (&*name, false),
        };
        let known = matches!(
            entry.compression(),
            CompressionMethod::Stored | CompressionMethod::Deflated
        );
        let size = entry.size();
        total = total.saturating_add(size);
        // The length first: what is done with a name takes as long as it is.
        if name.encode_utf16().count() > MAX_PATH + MAX_AROUND
            || !name.split('/').all(is_file_name)
            || entry.is_symlink()
            || entry.encrypted()
            || !known
            || size > MAX_FILE
            || total > MAX_TOTAL
        {
            return Err(Error::BadPack);
        }
        names.add(name, !folder)?;
        listed.push(Listed {
            index,
            name: name.to_string(),
            folder,
            size,
        });
    }
    Ok(listed)
}

/// Names as Windows takes them, so that no two of a pack are one on the disk, and
/// none is both a file and a folder.
#[derive(Default)]
struct Names(HashMap<(usize, PathBuf), Node>);

struct Node {
    /// What its children name it by. The server folder is 0.
    id: usize,
    spelled: String,
    file: bool,
}

impl Names {
    /// Takes a path, with `/` between the names. `false` if it was taken before,
    /// spelled the same and as much a file as now.
    fn add(&mut self, path: &str, file: bool) -> Result<bool> {
        let mut parent = 0;
        let mut new = false;
        let mut parts = path.split('/').peekable();
        while let Some(part) = parts.next() {
            let file = file && parts.peek().is_none();
            let id = self.0.len() + 1;
            let node = match self.0.entry((parent, windows_name(Path::new(part)))) {
                Entry::Occupied(taken) => {
                    new = false;
                    taken.into_mut()
                }
                Entry::Vacant(free) => {
                    new = true;
                    free.insert(Node {
                        id,
                        spelled: part.to_string(),
                        file,
                    })
                }
            };
            if node.spelled != part || node.file != file {
                return Err(Error::BadPack);
            }
            parent = node.id;
        }
        Ok(new)
    }
}

/// Refuses the pack unless `at` is a place below the server folder.
fn check_place(at: &str) -> Result<()> {
    let inside =
        !at.is_empty() && at.encode_utf16().count() <= MAX_PATH && RelPath::parse(at).is_ok();
    if inside { Ok(()) } else { Err(Error::BadPack) }
}

/// What a server gets of a pack, gathered layer by layer: a later one lies over an
/// earlier one.
#[derive(Default)]
struct Gathered {
    names: Names,
    downloads: BTreeMap<String, PackFile>,
    inside: BTreeMap<String, Inside>,
    left_out: BTreeSet<String>,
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
        let whole = ["libraries", "versions", ".fabric", ".quilt"]
            .iter()
            .any(|folder| first.eq_ignore_ascii_case(folder));
        let named = if whole { first } else { at };
        self.left_out.insert(named.to_string());
    }

    fn lay(&mut self, at: &str, entry: &Listed) -> Result<()> {
        if !self.take(at)? {
            return Ok(());
        }
        if is_settings(at) && entry.size > MAX_SETTINGS {
            return Err(Error::BadPack);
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
        if bytes > MAX_TOTAL {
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
    for file in index.files {
        // Also one that no server gets: what leads out refuses the pack.
        check_place(&file.path)?;
        let server = file.env.and_then(|env| env.server);
        if server.as_deref() == Some("unsupported") || !gathered.take(&file.path)? {
            continue;
        }
        // What it sets could not be looked at.
        if is_settings(&file.path) {
            gathered.leave(&file.path);
            continue;
        }
        let url = file.downloads.iter().find_map(|url| allowed(url));
        let sha512 = file.hashes.sha512.as_deref().and_then(Sha512::from_hex);
        let (Some(url), Some(sha512)) = (url, sha512) else {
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
        };
        if gathered.downloads.insert(file.path, download).is_some() {
            return Err(Error::BadPack);
        }
    }
    for layer in LAYERS {
        for entry in listed.iter().filter(|one| !one.folder) {
            if let Some(at) = entry.name.strip_prefix(layer) {
                gathered.lay(at, entry)?;
            }
        }
    }

    let name = shown(&index.name).unwrap_or(stem);
    let version = index.version_id.as_deref().and_then(shown);
    gathered.into_pack(name, version, kind, game, Some(build))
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
    if let Some((_, manifest)) = manifest
        && !files.iter().any(|(at, _)| is_mod(at))
        && is_of_curseforge(zip, manifest)?
    {
        return Ok(Read::NoMods);
    }

    let mut gathered = Gathered::default();
    for &(at, entry) in &files {
        gathered.lay(at, entry)?;
    }
    let told = tell(zip, &files)?;
    let pack = gathered.into_pack(stem, None, told.kind, told.game, told.build)?;
    Ok(match told.sure {
        true => Read::Pack(pack),
        false => Read::AskKind(pack),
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
    let json: Option<Value> = serde_json::from_slice(&bytes).ok();
    Ok(json.is_some_and(|json| json["manifestType"] == "minecraftModpack"))
}

/// What server a server pack is for.
struct Told {
    kind: ServerKind,
    game: String,
    build: Option<String>,
    /// Whether it is a mod loader with its game version, so that nobody is asked.
    sure: bool,
}

/// What `import` tells of a server folder, asked of the files of the pack that it
/// reads, which are unpacked on the side for that.
fn tell(zip: &mut Zip, files: &[(&str, &Listed)]) -> Result<Told> {
    let unwritten = |source: std::io::Error| write_error_to_error(source.kind());
    let side = tempfile::tempdir().map_err(unwritten)?;
    let mut jars = MAX_LOOKED;
    for &(at, entry) in files {
        let parts: Vec<&str> = at.split('/').collect();
        let wanted = match parts[..] {
            [name] => {
                let jar = Path::new(name)
                    .extension()
                    .is_some_and(|ending| ending.eq_ignore_ascii_case("jar"));
                let script = name.eq_ignore_ascii_case("run.bat")
                    || name.eq_ignore_ascii_case("user_jvm_args.txt");
                if jar && entry.size <= jars {
                    jars -= entry.size;
                    true
                } else {
                    script && entry.size <= MAX_SCRIPT
                }
            }
            [
                "libraries",
                "net",
                "neoforged" | "minecraftforge",
                _,
                _,
                "win_args.txt",
            ] => entry.size <= MAX_SCRIPT,
            _ => false,
        };
        if !wanted {
            continue;
        }
        check_place(at)?;
        let to = side.path().join(at);
        if let Some(parent) = to.parent() {
            std::fs::create_dir_all(parent).map_err(unwritten)?;
        }
        let mut out = File::create(&to).map_err(unwritten)?;
        drain(zip, entry.index, entry.size, &mut |chunk| {
            out.write_all(chunk).map_err(unwritten)
        })?;
    }

    let found = told(side.path());
    let usable = |text: &Option<String>| text.as_deref().and_then(version);
    // Arclight needs to be told its mod loader, and brings Forge and such along.
    let arclight = found
        .iter()
        .any(|(kind, ..)| *kind == Some(ServerKind::Arclight));
    let loader = found
        .iter()
        .find_map(|(kind, game, build)| {
            let kind = kind.filter(|kind| LOADERS.iter().any(|(_, loader)| loader == kind))?;
            Some((kind, usable(game), usable(build)))
        })
        .filter(|_| !arclight);
    Ok(match loader {
        Some((kind, Some(game), build)) => Told {
            kind,
            game,
            build,
            sure: true,
        },
        Some((kind, None, _)) => Told {
            kind,
            game: String::new(),
            build: None,
            sure: false,
        },
        None => Told {
            kind: ServerKind::Vanilla,
            game: found
                .iter()
                .find_map(|(_, game, _)| usable(game))
                .unwrap_or_default(),
            build: None,
            sure: false,
        },
    })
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
fn version(text: &str) -> Option<String> {
    let usable = text.len() <= MAX_VERSION
        && is_file_name(text)
        && text
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || " ._+-".contains(c));
    usable.then(|| text.to_string())
}

/// The address as it is asked for, if a file of a pack may be taken from it.
fn allowed(url: &str) -> Option<String> {
    let url = Url::parse(url).ok()?;
    let allowed = url.scheme() == "https"
        && url.host_str().is_some_and(|host| HOSTS.contains(&host))
        && url.port().is_none()
        && url.username().is_empty()
        && url.password().is_none();
    allowed.then(|| url.into())
}

/// Gives what `entry` unpacks to to `sink`, and refuses the pack where that is not
/// as long as it says, whatever it claims.
fn drain(
    zip: &mut Zip,
    entry: usize,
    size: u64,
    sink: &mut dyn FnMut(&[u8]) -> Result<()>,
) -> Result<()> {
    let mut from = zip.by_index(entry).map_err(|_| Error::BadPack)?;
    let mut buffer = vec![0; CHUNK];
    let mut left = size;
    loop {
        // The CRC is checked when the end is reached.
        let length = match from.read(&mut buffer) {
            Ok(0) => break,
            Ok(length) => length,
            Err(error) if error.kind() == ErrorKind::Interrupted => continue,
            Err(_) => return Err(Error::BadPack),
        };
        left = left.checked_sub(length as u64).ok_or(Error::BadPack)?;
        sink(&buffer[..length])?;
    }
    if left > 0 {
        return Err(Error::BadPack);
    }
    Ok(())
}

/// All of an entry that is `size` bytes, if that is no more than `limit`.
fn read_entry(zip: &mut Zip, entry: usize, size: u64, limit: u64) -> Result<Vec<u8>> {
    if size > limit {
        return Err(Error::BadPack);
    }
    let mut bytes = Vec::new();
    drain(zip, entry, size, &mut |chunk| {
        bytes.extend_from_slice(chunk);
        Ok(())
    })?;
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;
    use std::sync::{Arc, Mutex};

    use serde_json::json;
    use zip::ZipWriter;
    use zip::write::SimpleFileOptions;

    use super::*;

    /// An `.mrpack` in a file, with these in it beside its list, and what was read
    /// of it.
    fn saved(entries: &[(&str, &[u8])]) -> (tempfile::TempDir, PathBuf, Pack) {
        let index = json!({
            "formatVersion": 1,
            "game": "minecraft",
            "name": "a",
            "files": [],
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
        let Ok(Read::Pack(pack)) = read(&path) else {
            panic!("not read");
        };
        (folder, path, pack)
    }

    /// Unpacks, and tells what was said of how far it was.
    fn unpacked(path: &Path, pack: &Pack, into: &Path) -> (Result<()>, Vec<(u64, Option<u64>)>) {
        let said = Arc::new(Mutex::new(Vec::new()));
        let on: OnBytes = {
            let said = said.clone();
            Arc::new(move |done, total| said.lock().unwrap().push((done, total)))
        };
        let result = unpack(path, pack, into, on, &CancellationToken::new());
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
    fn a_world_is_named_only_where_it_stays_in_the_folder() {
        for kept in ["", "world", "Sky Block", "maps/a"] {
            assert!(may_set("level-name", kept), "{kept}");
        }
        for taken in [
            "..", "../a", r"..\a", "C:/a", "/a", "mods", "config/a", "con",
        ] {
            assert!(!may_set("level-name", taken), "{taken}");
        }
        assert!(!may_set("\u{feff}enable-rcon", "true"));
        assert!(may_set("motd", "a"));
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

        let result = unpack(&path, &pack, &into, on, &cancel);

        assert!(matches!(result, Err(Error::Cancelled)), "{result:?}");
        assert!(into.join("a").exists() && !into.join("b").exists());
    }
}
