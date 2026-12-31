//! Which folders of a server are worlds, and what is in them.

use std::fs::{DirEntry, FileType};
use std::io::{self, ErrorKind};
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};

use crate::config::world_path;
use crate::files::handles::{failed, long_name};
use crate::paths::is_stored_name;
use crate::run::record::is_record;
use crate::{Error, Result};

/// The game holds a lock on this file in a world, so it can be neither read nor
/// put back. It says nothing about the world.
pub(super) const LOCK_FILE: &str = "session.lock";
/// The files of which the game keeps one in each world: a lock right beside one
/// is the game's.
pub(super) const LEVEL_FILES: [&str; 2] = ["level.dat", "level.dat_old"];
/// Begins the names of what the app itself puts together in a server folder.
const OWN_PREFIX: &str = ".mcsm-";

/// The folders right in a server folder that a server loads programs or their
/// settings from. None is a world, whatever is in it: what is put back as a world
/// would run with the next start.
const PROGRAM_FOLDERS: [&str; 10] = [
    "plugins",
    "mods",
    "coremods",
    "libraries",
    "versions",
    "cache",
    "config",
    "bundler",
    ".fabric",
    ".quilt",
];

/// Whether the place `at` is such a folder or in one, in whatever letters.
pub(crate) fn loads_programs(at: &str) -> bool {
    let first = at.split('/').next().unwrap_or(at);
    PROGRAM_FOLDERS
        .iter()
        .any(|folder| first.eq_ignore_ascii_case(folder))
}

/// The worlds of a server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Worlds {
    /// As the settings have it, with `/` between the names.
    pub level_name: String,
    /// Their places in the server folder, with `/` between the names. None is in
    /// another. Empty for a server that has not made any.
    pub folders: Vec<String>,
}

/// The world that `level_name` names, the ones a server puts beside it, and every
/// other folder right in the server folder that has a `level.dat`. A folder the
/// server loads programs from is none, also when `level_name` names it.
///
/// [`Error::WorldIsLink`] if one of them is a link: leaving it out would look like
/// a whole backup. [`Error::BadName`] if `level_name` leads out of the folder.
pub fn find(server_dir: &Path, level_name: &str) -> Result<Worlds> {
    let level_name =
        world_path(level_name).ok_or_else(|| Error::BadName(level_name.to_string()))?;
    let root = resolved(server_dir)?;
    let mut folders = Vec::new();
    for suffix in ["", "_nether", "_the_end"] {
        let folder = folder_at(&root, &format!("{level_name}{suffix}"))?;
        folders.extend(folder.filter(|folder| !loads_programs(folder)));
    }
    let unreadable = |error| failed(&root, error);
    for entry in std::fs::read_dir(&root).map_err(unreadable)? {
        let entry = entry.map_err(unreadable)?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let kind = entry.file_type().map_err(unreadable)?;
        if name.starts_with(OWN_PREFIX) || kind.is_file() || loads_programs(&name) {
            continue;
        }
        let level = entry.path().join("level.dat");
        match std::fs::metadata(&level) {
            Ok(meta) if meta.is_file() => {}
            Ok(_) => continue,
            Err(error) if error.kind() == ErrorKind::NotFound => continue,
            // It may well be a world, which must not be missed without a word.
            Err(error) => return Err(failed(&level, error)),
        }
        if is_link(kind) {
            return Err(Error::WorldIsLink(name));
        }
        folders.push(name);
    }
    let mut seen: Vec<String> = Vec::new();
    for folder in &folders {
        let in_another = folders
            .iter()
            .any(|other| is_below(folder, other) && folder != other);
        if !in_another && !seen.contains(folder) {
            seen.push(folder.clone());
        }
    }
    Ok(Worlds {
        level_name,
        folders: seen,
    })
}

/// The place `at`, with the names it has on the disk, if a folder is there.
pub(super) fn folder_at(root: &Path, at: &str) -> Result<Option<String>> {
    let mut path = root.to_path_buf();
    let mut names: Vec<String> = Vec::new();
    for part in at.split('/') {
        path.push(part);
        let meta = match std::fs::symlink_metadata(&path) {
            Ok(meta) => meta,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(failed(&path, error)),
        };
        // `MAPS~1` and `Maps` are both `maps`, which must not count as others.
        let long = long_name(&path)?;
        names.push(
            long.file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into(),
        );
        if is_link(meta.file_type()) {
            return Err(Error::WorldIsLink(names.join("/")));
        }
        if !meta.is_dir() {
            return Ok(None);
        }
    }
    Ok(Some(names.join("/")))
}

/// Whether `path` is `folder` or in it.
pub(crate) fn is_below(path: &str, folder: &str) -> bool {
    path.strip_prefix(folder)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

/// What a file in a world is, by its name and its place in any of the dimensions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Of {
    /// Of the game, which writes it in the plain way. Each such write shows in the marks
    /// of the file at once.
    Game,
    /// The chunks of a region. Mods and tools write to these too.
    Region,
    /// Mods and plugins put files of their own into a world, databases among them,
    /// which may be written through a map of the file. Whatever has another name or
    /// another place than those of the game is taken for one of these.
    Other,
}

pub(super) fn kind_of(path: &str) -> Of {
    let parts: Vec<&str> = path.split('/').collect();
    let Some((name, folders)) = parts.split_last() else {
        return Of::Other;
    };
    let folders = match folders {
        ["DIM-1" | "DIM1", rest @ ..] | ["dimensions", _, _, rest @ ..] => rest,
        all => all,
    };
    let (stem, ending) = name.rsplit_once('.').unwrap_or((name, ""));
    let is_of_player = |endings: &[&str]| is_player(stem) && endings.contains(&ending);
    let is_games = match folders {
        [] => LEVEL_FILES.contains(name),
        ["region" | "entities" | "poi"] if matches!(ending, "mca" | "mcc") => return Of::Region,
        // With `players` before them since 26.1.
        ["playerdata"] | ["players", "data"] => is_of_player(&["dat", "dat_old"]),
        ["stats" | "advancements"] | ["players", "stats" | "advancements"] => {
            is_of_player(&["json"])
        }
        ["data"] | ["data", "minecraft"] => ending == "dat" && is_games_data(stem),
        _ => false,
    };
    match is_games {
        true => Of::Game,
        false => Of::Other,
    }
}

/// Whether it is written as the UUID of a player, which these files are named by.
fn is_player(stem: &str) -> bool {
    let is_dash = |at: usize| matches!(at, 8 | 13 | 18 | 23);
    let mut letters = stem.bytes().enumerate();
    stem.len() == 36
        && letters.all(|(at, letter)| match is_dash(at) {
            true => letter == b'-',
            false => letter.is_ascii_hexdigit(),
        })
}

/// What the game itself keeps in `data`.
fn is_games_data(stem: &str) -> bool {
    const DATA: [&str; 7] = [
        "chunks",
        "idcounts",
        "raids",
        "raids_end",
        "random_sequences",
        "scoreboard",
        "world_border",
    ];
    let map = stem.strip_prefix("map_");
    let is_map =
        |number: &str| !number.is_empty() && number.bytes().all(|letter| letter.is_ascii_digit());
    DATA.contains(&stem) || map.is_some_and(is_map)
}

/// The server folder itself may be reached through a link, as everywhere.
pub(crate) fn resolved(server_dir: &Path) -> Result<PathBuf> {
    std::fs::canonicalize(server_dir).map_err(|error| failed(server_dir, error))
}

/// The path of a place in the folder `root`.
pub(crate) fn path_of(root: &Path, at: &str) -> PathBuf {
    let mut path = root.to_path_buf();
    if !at.is_empty() {
        path.extend(at.split('/'));
    }
    path
}

/// A junction or a symbolic link. Not what OneDrive makes of a file, which is a
/// reparse point too: it is the user's file, and leaving it out would lose it.
fn is_link(kind: FileType) -> bool {
    kind.is_symlink()
}

/// The size of a file and when it was last written, as Windows counts.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Seen {
    pub(crate) size: u64,
    pub(crate) modified: u64,
}

/// Whether the worlds of a server are whole in what is read of it, look after
/// look, while it may be changing: for a whole backup and for a copy alike.
pub(crate) struct WorldsWhole<'a> {
    all: &'a [String],
    /// The worlds that had files at first: one that never had any is taken as it is.
    lived_in: Option<Vec<&'a String>>,
    /// Whether one of those had none the last time it was looked through, or a
    /// world was not there at all.
    lost: bool,
}

impl<'a> WorldsWhole<'a> {
    pub(crate) fn of(all: &'a [String]) -> WorldsWhole<'a> {
        WorldsWhole {
            all,
            lived_in: None,
            lost: false,
        }
    }

    /// Takes note of what one look through the server folder found.
    /// [`Error::WorldIsLink`] if a world is a link or is reached through one:
    /// what is read would look like a whole world without being one.
    pub(crate) fn look(&mut self, walked: &Walked) -> Result<()> {
        let has_files = |world: &String| {
            let mut files = walked.files.iter();
            files.any(|(path, _)| is_below(path, world))
        };
        let all = self.all;
        let lived_in = self
            .lived_in
            .get_or_insert_with(|| all.iter().filter(|at| has_files(at)).collect());
        self.lost = !lived_in.iter().all(|world| has_files(world))
            || !all.iter().all(|world| walked.dirs.contains(world));
        let linked = |world: &&String| walked.links.iter().any(|link| is_below(world, link));
        match all.iter().find(linked) {
            Some(world) => Err(Error::WorldIsLink(world.clone())),
            None => Ok(()),
        }
    }

    /// [`Error::NoWorld`] if a world was gone or empty at the last look: what
    /// was read has nothing in place of the world there is.
    pub(crate) fn check(&self) -> Result<()> {
        match self.lost {
            true => Err(Error::NoWorld),
            false => Ok(()),
        }
    }
}

/// Whether a backup or a copy of a server may go without the file at `path`,
/// which could not be taken for `why`: only one that a running server holds or
/// keeps changing, and nothing of a world, nor what a world is in.
pub(crate) fn may_be_left_out(running: bool, worlds: &[String], path: &str, why: &Error) -> bool {
    let held_or_changing = matches!(why, Error::InUse { .. } | Error::WorldChanging(_));
    let of_a_world = worlds
        .iter()
        .any(|world| is_below(path, world) || is_below(world, path));
    running && held_or_changing && !of_a_world
}

/// What is in some folders of a server.
#[derive(Default)]
pub(crate) struct Walked {
    /// The folders and those in them, each before those in it.
    pub(crate) dirs: Vec<String>,
    /// The junctions and symbolic links, which are not followed.
    pub(crate) links: Vec<String>,
    /// The files as the folders have them, which can be how they were before.
    pub(crate) files: Vec<(String, Seen)>,
    /// The folders that were there and could not be looked into any more.
    pub(crate) gone: Vec<String>,
}

/// Looks through `folders` of the resolved server folder `root`, of which the empty
/// one is the folder itself. Links in them are left out and named, and so are not
/// the `session.lock` of the game, which is right beside a file `level.dat` or
/// `level.dat_old`, the record of the performance, and what the app itself is
/// putting together right in the server folder: anywhere else such a name is the
/// user's, a file like any other.
/// A name that Windows would not make again is [`Error::NameUnkept`]: the whole
/// backup could not be put back for it. The name of a device is none such.
pub(crate) fn walk(root: &Path, folders: &[String]) -> Result<Walked> {
    let mut walked = Walked::default();
    for folder in folders {
        let path = path_of(root, folder);
        let meta = std::fs::symlink_metadata(&path).map_err(|error| failed(&path, error))?;
        if is_link(meta.file_type()) {
            return Err(Error::WorldIsLink(folder.clone()));
        }
    }
    let mut left: Vec<String> = folders.to_vec();
    while let Some(at) = left.pop() {
        let path = path_of(root, &at);
        let unreadable = |error| failed(&path, error);
        let entries = match std::fs::read_dir(&path) {
            Ok(entries) => entries,
            // Or a file has taken its place.
            Err(error)
                if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory)
                    && !folders.contains(&at) =>
            {
                walked.gone.push(at);
                continue;
            }
            Err(error) => return Err(unreadable(error)),
        };
        let entries: Vec<DirEntry> = entries.collect::<io::Result<_>>().map_err(unreadable)?;
        // A file of that name: a folder called so makes no world of the one it
        // is in.
        let is_level = |name: &str| {
            let is_file = |entry: &DirEntry| entry.file_type().is_ok_and(|kind| kind.is_file());
            let named = |entry: &&DirEntry| entry.file_name().eq_ignore_ascii_case(name);
            entries.iter().filter(named).any(is_file)
        };
        let is_world = LEVEL_FILES.into_iter().any(is_level);
        // What was found by now, and whether the record was among it.
        let found =
            |walked: &Walked, left: &[String]| walked.files.len() + walked.links.len() + left.len();
        let (before, mut has_record) = (found(&walked, &left), false);
        for entry in entries {
            let kind = entry.file_type().map_err(unreadable)?;
            let name = entry.file_name();
            let shown = name.to_string_lossy();
            let is_lock = is_world && name.eq_ignore_ascii_case(LOCK_FILE);
            let is_own = at.is_empty() && shown.starts_with(OWN_PREFIX);
            if is_own || (is_lock && !kind.is_dir()) {
                continue;
            }
            let place = if at.is_empty() {
                shown.into_owned()
            } else {
                format!("{at}/{shown}")
            };
            if is_link(kind) {
                walked.links.push(place);
                continue;
            }
            // The app's, as a log of what the server used: no backup and no copy
            // takes it, and nothing puts anything in its place.
            if !kind.is_dir() && is_record(root, &place) {
                has_record = true;
                continue;
            }
            if !name.to_str().is_some_and(is_stored_name) {
                return Err(Error::NameUnkept(place));
            }
            if kind.is_dir() {
                left.push(place);
            } else {
                let meta = entry.metadata().map_err(unreadable)?;
                let seen = Seen {
                    size: meta.len(),
                    modified: meta.last_write_time(),
                };
                walked.files.push((place, seen));
            }
        }
        // A folder that holds nothing but the record is as little of the server.
        let is_of_record = has_record && found(&walked, &left) == before;
        if !at.is_empty() && !is_of_record {
            walked.dirs.push(at);
        }
    }
    Ok(walked)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_the_game_itself_writes_is_told_from_everything_else() {
        const PLAYER: &str = "5afb4b3e-8e0c-4d0e-9a53-0c5f2a7b9d11";
        for path in [
            "level.dat",
            "level.dat_old",
            "DIM1/data/raids_end.dat",
            "dimensions/minecraft/overworld/data/minecraft/raids.dat",
            "data/map_7.dat",
            "data/idcounts.dat",
        ] {
            assert_eq!(kind_of(path), Of::Game, "{path}");
        }
        for (folder, ending) in [
            ("playerdata", "dat"),
            ("playerdata", "dat_old"),
            ("stats", "json"),
            ("advancements", "json"),
            ("players/data", "dat"),
            ("players/stats", "json"),
            ("players/advancements", "json"),
        ] {
            let of = |name: &str| kind_of(&format!("{folder}/{name}.{ending}"));
            assert_eq!(of(PLAYER), Of::Game, "{folder} {ending}");
            assert_eq!(of("economy"), Of::Other, "{folder} {ending}");
        }
        for path in [
            "region/r.0.-1.mca",
            "poi/r.0.0.mca",
            "DIM-1/entities/r.0.0.mca",
            "DIM1/region/c.10.12.mcc",
            "dimensions/minecraft/overworld/region/r.0.0.mca",
        ] {
            assert_eq!(kind_of(path), Of::Region, "{path}");
        }
        for path in [
            "",
            "level.db",
            "session.lock",
            "region/chunks.sqlite",
            "region/r.0.0.linear",
            "region/a/r.0.0.mca",
            "data/map.mv.db",
            "data/map_.dat",
            "data/map_a.dat",
            "data/a_mod.dat",
            "data/a_mod/things.dat",
            "dimensions/a_mod/moon/data/a_mod.dat",
            "data/DistantHorizons.sqlite",
            "data/DistantHorizons.sqlite-wal",
            "playerdata/5a.json",
            "stats/5a",
            "players/5a.dat",
            "a_mod/region/r.0.0.mca",
            "dimensions/minecraft/region/r.0.0.mca",
            "datapacks/a/data/things.dat",
            "voxy/000001.ldb",
        ] {
            assert_eq!(kind_of(path), Of::Other, "{path}");
        }
    }
}
