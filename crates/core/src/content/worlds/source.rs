//! What a world is taken from, a folder or a zip: which worlds are in it, and
//! unpacking one of them. Nothing of it is trusted.

use std::collections::{HashMap, HashSet};
use std::fs::{File, OpenOptions};
use std::io::{self, BufReader, ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use tokio_util::sync::CancellationToken;
use zip::{ExtraField, ZipArchive};

use super::{BESIDE, LEVEL_FILE, LOCK_FILE, OLD_LEVEL_FILE, OnBytes, STAGED, is_own};
use crate::backup::world::path_of;
use crate::files::handles::failed;
use crate::level::{LevelVersion, level_version, version_of};
use crate::paths::is_file_name;
use crate::{Error, Result};

/// The most entries of a zip or a folder that are looked at, and the most places
/// the entries of a zip name, their folders among them.
const MAX_ENTRIES: usize = 1_000_000;
/// The longest path a zip may name, in bytes. Every folder of every path is kept
/// in memory while a zip is looked through.
const MAX_PATH: usize = 1024;
/// How deep a path in one may go. Worlds go about ten deep.
const MAX_DEPTH: usize = 128;
/// The most that a zip may unpack to.
const MAX_BYTES: u64 = 500 << 30;
/// More than is read of a `level.dat` in a zip.
const MAX_LEVEL: u64 = 16 * 1024 * 1024;
const CHUNK: usize = 256 * 1024;

/// What is in the folder or zip that a world is taken from.
pub(super) struct Source {
    items: Vec<Item>,
    from: Origin,
    /// What a world that is all of it is called.
    name: String,
}

enum Origin {
    Folder(PathBuf),
    Zip(Box<ZipArchive<BufReader<File>>>),
}

struct Item {
    /// With `/` between the names.
    path: String,
    kind: ItemKind,
    /// Its entry in the zip.
    number: usize,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ItemKind {
    File(u64),
    Dir,
    /// Only of a folder: a zip with one is refused.
    Link,
}

/// A world as it was found in a source.
pub(super) struct Spotted {
    pub(super) at: String,
    pub(super) name: String,
    pub(super) size: u64,
    /// The folders there that are beside it, each with what its name adds.
    pub(super) beside: Vec<(&'static str, String)>,
}

impl Source {
    pub(super) fn open(path: &Path, cancel: &CancellationToken) -> Result<Source> {
        let meta = std::fs::metadata(path).map_err(|error| failed(path, error))?;
        let named = |name: Option<&std::ffi::OsStr>| {
            let name = name.and_then(|name| name.to_str());
            name.unwrap_or("world").to_string()
        };
        if meta.is_dir() {
            // As it is named on the disk, however it was reached.
            let real = std::fs::canonicalize(path).map_err(|error| failed(path, error))?;
            return Ok(Source {
                items: walked(&real, cancel)?,
                name: named(real.file_name()),
                from: Origin::Folder(real),
            });
        }
        let name = named(path.file_name());
        let file = File::open(path).map_err(|error| failed(path, error))?;
        let zip = ZipArchive::new(BufReader::new(file));
        let mut zip = zip.map_err(|_| Error::BadArchive(name.clone()))?;
        Ok(Source {
            items: entries(&mut zip, &name)?,
            from: Origin::Zip(Box::new(zip)),
            name: named(path.file_stem()),
        })
    }

    /// The folders with a `level.dat`, those beside one counted to it. One that
    /// is in another is part of that.
    pub(super) fn worlds(&self) -> Vec<Spotted> {
        // Every folder there is, by its name in small letters.
        let mut folders: HashMap<String, &str> = HashMap::new();
        let mut files: HashSet<String> = HashSet::new();
        let mut levels = HashSet::new();
        for item in &self.items {
            let is_dir = item.kind == ItemKind::Dir;
            let own = is_dir.then_some(item.path.as_str());
            for folder in own.into_iter().chain(above(&item.path)) {
                folders.insert(folder.to_lowercase(), folder);
            }
            if matches!(item.kind, ItemKind::File(_)) {
                files.insert(item.path.to_lowercase());
                let (folder, name) = split(&item.path);
                if name.eq_ignore_ascii_case(LEVEL_FILE) {
                    levels.insert(folder);
                }
            }
        }
        let is_world = |folder: &str| levels.contains(folder);
        let mut bases: Vec<&str> = levels
            .iter()
            .copied()
            .filter(|at| {
                !above(at)
                    .chain([""])
                    .any(|up| !at.is_empty() && is_world(up))
            })
            .filter(|at| {
                !BESIDE.iter().any(|(suffix, _)| {
                    let lower = at.to_lowercase();
                    let base = lower.strip_suffix(suffix);
                    base.and_then(|base| folders.get(base))
                        .is_some_and(|base| is_world(base))
                })
            })
            .collect();
        bases.sort_unstable();
        let mut found: Vec<Spotted> = bases
            .into_iter()
            .map(|at| {
                let mut beside = Vec::new();
                for (suffix, dimension) in BESIDE.iter().filter(|_| !at.is_empty()) {
                    let Some(other) = folders.get(&format!("{}{suffix}", at.to_lowercase())) else {
                        continue;
                    };
                    let lower = other.to_lowercase();
                    let is_part = is_world(other)
                        || files.contains(&format!("{lower}/{OLD_LEVEL_FILE}"))
                        || folders.contains_key(&format!("{lower}/{}", dimension.to_lowercase()));
                    if is_part {
                        beside.push((*suffix, other.to_string()));
                    }
                }
                let name = match at {
                    "" => self.name.clone(),
                    at => split(at).1.to_string(),
                };
                Spotted {
                    at: at.to_string(),
                    name,
                    size: 0,
                    beside,
                }
            })
            .collect();
        // Which world each folder is of.
        let mut of: HashMap<String, usize> = HashMap::new();
        for (number, world) in found.iter().enumerate() {
            of.insert(world.at.clone(), number);
            for (_, other) in &world.beside {
                of.insert(other.clone(), number);
            }
        }
        for item in &self.items {
            let ItemKind::File(size) = item.kind else {
                continue;
            };
            if split(&item.path).1.eq_ignore_ascii_case(LOCK_FILE) {
                continue;
            }
            let mut up = above(&item.path).chain([""]);
            if let Some(number) = up.find_map(|folder| of.get(folder)) {
                found[*number].size += size;
            }
        }
        found
    }

    /// The version in the `level.dat` of a world there, if it can be read.
    pub(super) fn version(&mut self, world: &Spotted) -> Option<LevelVersion> {
        let is_level = |item: &&Item| {
            let (folder, name) = split(&item.path);
            folder == world.at && name.eq_ignore_ascii_case(LEVEL_FILE)
        };
        let item = self.items.iter().find(is_level)?;
        match &mut self.from {
            Origin::Folder(folder) => level_version(&path_of(folder, &item.path)).ok().flatten(),
            Origin::Zip(zip) => {
                let mut bytes = Vec::new();
                let entry = zip.by_index(item.number).ok()?;
                entry.take(MAX_LEVEL).read_to_end(&mut bytes).ok()?;
                version_of(&bytes).flatten()
            }
        }
    }

    /// Writes the world and what is beside it into the empty folder `to`, as
    /// [`STAGED`] and beside that, and without the locks. No more than `room`
    /// bytes are written, and of a zip no more of a file than it says it is.
    pub(super) fn unpack(
        &mut self,
        world: &Spotted,
        to: &Path,
        room: u64,
        on: &OnBytes,
        cancel: &CancellationToken,
    ) -> Result<()> {
        let own = ("", world.at.clone());
        let parts: Vec<(&str, String)> = std::iter::once(own)
            .chain(world.beside.iter().cloned())
            .collect();
        let zip_name = self.name.clone();
        let damaged = || Error::BadArchive(zip_name.clone());
        let mut buffer = vec![0; CHUNK];
        let mut done = 0u64;
        for item in &self.items {
            if cancel.is_cancelled() {
                return Err(Error::Cancelled);
            }
            let within = parts.iter().find_map(|(suffix, part)| {
                let below = match part.as_str() {
                    "" => Some(item.path.as_str()),
                    part if item.path == part => Some(""),
                    part => item.path.strip_prefix(part)?.strip_prefix('/'),
                };
                Some((suffix, below?))
            });
            let Some((suffix, below)) = within else {
                continue;
            };
            let mut target = to.join(format!("{STAGED}{suffix}"));
            target.extend(below.split('/').filter(|name| !name.is_empty()));
            let size = match item.kind {
                ItemKind::Dir => {
                    std::fs::create_dir_all(&target).map_err(|error| unwritten(&target, error))?;
                    continue;
                }
                // Followed or left out, the world would not be what it was.
                ItemKind::Link => {
                    return Err(Error::Link {
                        name: item.path.clone(),
                    });
                }
                ItemKind::File(size) => size,
            };
            if split(&item.path).1.eq_ignore_ascii_case(LOCK_FILE) {
                continue;
            }
            let folder = target.parent().unwrap_or(to);
            std::fs::create_dir_all(folder).map_err(|error| unwritten(folder, error))?;
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&target)
                .map_err(|error| unwritten(&target, error))?;
            // Of a file in a folder all is taken, whatever it was when listed.
            let mut limit = None;
            let (mut reader, modified): (Box<dyn Read + '_>, _) = match &mut self.from {
                Origin::Folder(folder) => {
                    let source = path_of(folder, &item.path);
                    let from = File::open(&source).map_err(|error| failed(&source, error))?;
                    let modified = from.metadata().and_then(|meta| meta.modified()).ok();
                    (Box::new(from), modified)
                }
                Origin::Zip(zip) => {
                    let entry = zip.by_index(item.number).map_err(|_| damaged())?;
                    let modified = written(&entry);
                    limit = Some(size);
                    (Box::new(entry), modified)
                }
            };
            loop {
                if cancel.is_cancelled() {
                    return Err(Error::Cancelled);
                }
                let length = match reader.read(&mut buffer) {
                    Ok(0) => break,
                    Ok(length) => length,
                    Err(error) if error.kind() == ErrorKind::Interrupted => continue,
                    Err(_) if limit.is_some() => return Err(damaged()),
                    Err(error) => return Err(failed(&target, error)),
                };
                // It may unpack to more than it says.
                if let Some(left) = &mut limit {
                    *left = left.checked_sub(length as u64).ok_or_else(damaged)?;
                }
                done += length as u64;
                if done > room {
                    return Err(Error::DiskFull { need: None });
                }
                file.write_all(&buffer[..length])
                    .map_err(|error| unwritten(&target, error))?;
                on(done, Some(world.size.max(done)));
            }
            if limit.is_some_and(|left| left > 0) {
                return Err(damaged());
            }
            // By this it is told when a world was played.
            if let Some(modified) = modified {
                file.set_modified(modified)
                    .map_err(|error| unwritten(&target, error))?;
            }
        }
        Ok(())
    }
}

/// When the file of an entry was written, if the zip says it to the second in a
/// way that names no time zone.
fn written<R: Read>(entry: &zip::read::ZipFile<'_, R>) -> Option<SystemTime> {
    /// From 1601, where Windows begins, to 1970, in its 100 ns.
    const TO_1970: u64 = 116_444_736_000_000_000;
    let ticks = entry.extra_data_fields().find_map(|field| match field {
        ExtraField::Ntfs(times) => Some(times.mtime()),
        _ => None,
    })?;
    let since = ticks.checked_sub(TO_1970)?;
    UNIX_EPOCH.checked_add(Duration::new(
        since / 10_000_000,
        (since % 10_000_000) as u32 * 100,
    ))
}

/// The folder of a path and its last name.
fn split(path: &str) -> (&str, &str) {
    path.rsplit_once('/').unwrap_or(("", path))
}

/// The folders a path is in, the nearest first.
fn above(path: &str) -> impl Iterator<Item = &str> {
    fn up<'a>(path: &&'a str) -> Option<&'a str> {
        path.rsplit_once('/').map(|(folder, _)| folder)
    }
    std::iter::successors(Some(path), up).skip(1)
}

/// All that is in the folder `root`, links not followed.
fn walked(root: &Path, cancel: &CancellationToken) -> Result<Vec<Item>> {
    let mut items = Vec::new();
    let mut left = vec![String::new()];
    while let Some(at) = left.pop() {
        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        let folder = path_of(root, &at);
        let unread = |error| failed(&folder, error);
        for entry in std::fs::read_dir(&folder).map_err(unread)? {
            let entry = entry.map_err(unread)?;
            let name = entry.file_name();
            let name = name
                .to_str()
                .ok_or_else(|| Error::BadName(name.to_string_lossy().into_owned()))?;
            let kind = entry.file_type().map_err(unread)?;
            if kind.is_dir() && is_own(name) {
                continue;
            }
            let path = match at.as_str() {
                "" => name.to_string(),
                at => format!("{at}/{name}"),
            };
            let kind = if kind.is_symlink() {
                ItemKind::Link
            } else if kind.is_dir() {
                if path.split('/').count() >= MAX_DEPTH {
                    return Err(Error::BadName(path));
                }
                left.push(path.clone());
                ItemKind::Dir
            } else {
                ItemKind::File(entry.metadata().map_err(unread)?.len())
            };
            if items.len() == MAX_ENTRIES {
                return Err(Error::BadArchive(name.to_string()));
            }
            items.push(Item {
                path,
                kind,
                number: 0,
            });
        }
    }
    items.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(items)
}

/// What is in a zip that is called `id`, if all of it can be unpacked into a
/// folder as it is named.
fn entries(zip: &mut ZipArchive<BufReader<File>>, id: &str) -> Result<Vec<Item>> {
    let damaged = || Error::BadArchive(id.to_string());
    if zip.len() > MAX_ENTRIES {
        return Err(damaged());
    }
    // Of two of one name the reader keeps only the last.
    if zip.has_duplicate_names() {
        return Err(Error::NamesAlike(id.to_string()));
    }
    let mut items = Vec::new();
    let mut bytes = 0u64;
    // How each place is spelled, and whether a file is there, by its name in
    // small letters.
    let mut places: HashMap<String, (String, bool)> = HashMap::new();
    for number in 0..zip.len() {
        let entry = zip.by_index_raw(number).map_err(|_| damaged())?;
        let name = entry.name().map_err(|_| damaged())?;
        let (path, is_dir) = match name.strip_suffix('/') {
            Some(path) => (path, true),
            None => (&*name, false),
        };
        let parts = path.split('/');
        let is_long = path.len() > MAX_PATH || parts.clone().count() > MAX_DEPTH;
        if is_long || !parts.clone().all(is_file_name) {
            return Err(Error::BadName(name.to_string()));
        }
        if entry.is_symlink() {
            return Err(Error::Link {
                name: path.to_string(),
            });
        }
        if entry.encrypted() {
            return Err(damaged());
        }
        let kind = if is_dir {
            ItemKind::Dir
        } else {
            bytes = bytes.saturating_add(entry.size());
            if bytes > MAX_BYTES {
                return Err(damaged());
            }
            ItemKind::File(entry.size())
        };
        // As Windows takes them: none lands on another.
        let own = (!is_dir).then_some((path, true));
        let folders = above(path).chain(is_dir.then_some(path));
        for (place, is_file) in own.into_iter().chain(folders.map(|folder| (folder, false))) {
            match places.get(&place.to_lowercase()) {
                Some((spelled, file)) if spelled.as_str() != place || *file || is_file => {
                    return Err(Error::NamesAlike(place.to_string()));
                }
                Some(_) => {}
                None => {
                    places.insert(place.to_lowercase(), (place.to_string(), is_file));
                }
            }
        }
        if places.len() > MAX_ENTRIES {
            return Err(damaged());
        }
        items.push(Item {
            path: path.to_string(),
            kind,
            number,
        });
    }
    Ok(items)
}

fn unwritten(path: &Path, error: io::Error) -> Error {
    match error.kind() {
        ErrorKind::StorageFull => Error::DiskFull { need: None },
        // Two names that Windows takes for one, such as with a short one.
        ErrorKind::AlreadyExists => {
            let name = path.file_name().unwrap_or_default();
            Error::NamesAlike(name.to_string_lossy().into_owned())
        }
        _ => failed(path, error),
    }
}
