//! Which folders of a server are worlds, and what is in them.

use std::fs::{DirEntry, FileType};
use std::io::{self, ErrorKind};
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};

use crate::config::world_path;
use crate::files::handles::{failed, long_name};
use crate::install::{launch_files, relative};
use crate::model::Server;
use crate::paths::is_stored_name;
use crate::run::{arg_files, split_args};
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
fn is_program_folder(at: &str) -> bool {
    let first = at.split('/').next().unwrap_or(at);
    PROGRAM_FOLDERS
        .iter()
        .any(|folder| first.eq_ignore_ascii_case(folder))
}

/// Which folders a server loads programs from: the fixed ones, and wherever the
/// files lie that this server is started from. The one rule for what a backup
/// lists as a world and for what is put back as one.
#[derive(Debug, Default)]
pub struct Programs {
    /// The jar or the argument files of the server, and the argument files among
    /// its own options, by their places in the server folder in small letters.
    started_from: Vec<String>,
}

impl Programs {
    /// Of the server as it is set up now. A path that Java is never given, as one
    /// that leads out of the folder, starts nothing.
    pub fn of(server: &Server) -> Programs {
        let config = &server.config;
        let own = split_args(&config.jvm_args).unwrap_or_default();
        let launch = launch_files(&config.launch).iter().map(String::as_str);
        let files = launch.chain(arg_files(&own));
        let places = files.filter_map(|file| relative(file, "server.json").ok());
        Programs {
            started_from: places
                .map(|file| on_disk(&server.dir, &file).to_lowercase())
                .collect(),
        }
    }

    /// Whether the place `at` is a folder the server loads programs from, is in
    /// a fixed one, or has in it what the server is started from.
    pub(crate) fn loads(&self, at: &str) -> bool {
        let at = at.to_lowercase();
        let starts = |file: &String| is_below(file, &at);
        is_program_folder(&at) || self.started_from.iter().any(starts)
    }
}

/// The place `at` with the names its parts have on the disk, as far as they are
/// there: `BIN~1` and `Binaries` are one folder.
fn on_disk(dir: &Path, at: &str) -> String {
    let mut path = dir.to_path_buf();
    let names = at.split('/').map(|part| {
        path.push(part);
        let long = long_name(&path).ok();
        let name = long.as_deref().and_then(Path::file_name);
        name.map_or_else(|| part.to_string(), |name| name.to_string_lossy().into())
    });
    names.collect::<Vec<String>>().join("/")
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
pub fn find_of(server: &Server, level_name: &str) -> Result<Worlds> {
    find_but(&server.dir, level_name, &Programs::of(server))
}

/// [`find_of`] for a folder of which only the fixed folders of programs are
/// known.
pub fn find(server_dir: &Path, level_name: &str) -> Result<Worlds> {
    find_but(server_dir, level_name, &Programs::default())
}

fn find_but(server_dir: &Path, level_name: &str, programs: &Programs) -> Result<Worlds> {
    let level_name =
        world_path(level_name).ok_or_else(|| Error::BadName(level_name.to_string()))?;
    let root = resolved(server_dir)?;
    let mut folders = Vec::new();
    for suffix in ["", "_nether", "_the_end"] {
        let folder = folder_at(&root, &format!("{level_name}{suffix}"))?;
        folders.extend(folder.filter(|folder| !programs.loads(folder)));
    }
    let unreadable = |error| failed(&root, error);
    for entry in std::fs::read_dir(&root).map_err(unreadable)? {
        let entry = entry.map_err(unreadable)?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let kind = entry.file_type().map_err(unreadable)?;
        if name.starts_with(OWN_PREFIX) || kind.is_file() || programs.loads(&name) {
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
/// `level.dat_old`, and what the app itself is putting together right in the
/// server folder: anywhere else such a name is the user's, a file like any other.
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
        if !at.is_empty() {
            walked.dirs.push(at);
        }
    }
    Ok(walked)
}
