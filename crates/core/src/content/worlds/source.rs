//! What a world is taken from, a folder or a zip: which worlds are in it, and
//! unpacking one of them. Nothing of it is trusted.

use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{self, BufReader, ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use tokio_util::sync::CancellationToken;
use windows_sys::Win32::Globalization::{CP_OEMCP, MB_ERR_INVALID_CHARS, MultiByteToWideChar};
use zip::{ExtraField, ZipArchive};

use super::{BESIDE, LEVEL_FILE, LOCK_FILE, OnBytes, STAGED, is_beside, is_own};
use crate::backup::world::path_of;
use crate::files::handles::{failed, is_at, is_link, open_plain};
use crate::level::{LevelVersion, version_of};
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
/// The bit of an entry of a zip that says that its name is UTF-8.
const UTF8_MARK: u16 = 1 << 11;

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
    pub(super) version: Option<LevelVersion>,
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
            items: entries(&mut zip, &name, CP_OEMCP)?,
            from: Origin::Zip(Box::new(zip)),
            name: named(path.file_stem()),
        })
    }

    /// The folders with a `level.dat` that can be read as one, those beside one
    /// counted to it. One that is in another is part of that.
    pub(super) fn worlds(&mut self, cancel: &CancellationToken) -> Result<Vec<Spotted>> {
        // Every folder there is, by its name in small letters.
        let mut folders: HashMap<String, String> = HashMap::new();
        let mut marked = Vec::new();
        for (number, item) in self.items.iter().enumerate() {
            let is_dir = item.kind == ItemKind::Dir;
            let own = is_dir.then_some(item.path.as_str());
            for folder in own.into_iter().chain(above(&item.path)) {
                folders.insert(folder.to_lowercase(), folder.to_string());
            }
            let is_level = split(&item.path).1.eq_ignore_ascii_case(LEVEL_FILE);
            if is_level && matches!(item.kind, ItemKind::File(_)) {
                marked.push(number);
            }
        }
        // The worlds, by their folders in small letters.
        let mut levels = HashMap::new();
        for number in marked {
            if cancel.is_cancelled() {
                return Err(Error::Cancelled);
            }
            if let Some(version) = self.level(number) {
                let folder = split(&self.items[number].path).0.to_string();
                levels.insert(folder.to_lowercase(), (folder, version));
            }
        }
        let is_world = |folder: &str| levels.contains_key(folder);
        let has = |folder: &str, inner: &str| {
            folders.contains_key(&format!("{folder}/{}", inner.to_lowercase()))
        };
        let mut bases: Vec<_> = levels
            .iter()
            .filter(|(key, (at, _))| {
                let mut ups = above(key).chain([""]);
                let is_within = !at.is_empty() && ups.any(is_world);
                !is_within && !is_beside(key, &is_world, &has)
            })
            .collect();
        bases.sort_unstable_by(|(_, (a, _)), (_, (b, _))| a.cmp(b));
        let mut found: Vec<Spotted> = bases
            .into_iter()
            .map(|(key, (at, version))| {
                let mut beside = Vec::new();
                for (suffix, ..) in BESIDE.iter().filter(|_| !at.is_empty()) {
                    let other = format!("{key}{suffix}");
                    if is_beside(&other, &is_world, &has) {
                        beside.extend(folders.get(&other).map(|name| (*suffix, name.clone())));
                    }
                }
                let name = match at.as_str() {
                    "" => self.name.clone(),
                    at => split(at).1.to_string(),
                };
                Spotted {
                    at: at.clone(),
                    name,
                    size: 0,
                    version: version.clone(),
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
            let mut up = above(&item.path).chain([""]);
            if let Some(number) = up.find_map(|folder| of.get(folder)) {
                found[*number].size += size;
            }
        }
        Ok(found)
    }

    /// The version in the `level.dat` that is the item `number`, or `None` if it
    /// cannot be read as one.
    fn level(&mut self, number: usize) -> Option<Option<LevelVersion>> {
        let item = &self.items[number];
        let mut bytes = Vec::new();
        match &mut self.from {
            Origin::Folder(folder) => {
                let file = open_unlinked(&path_of(folder, &item.path)).ok()?;
                file.take(MAX_LEVEL).read_to_end(&mut bytes).ok()?;
            }
            Origin::Zip(zip) => {
                let entry = zip.by_index(item.number).ok()?;
                entry.take(MAX_LEVEL).read_to_end(&mut bytes).ok()?;
            }
        }
        version_of(&bytes)
    }

    /// Writes the world and what is beside it into the empty folder `to`, as
    /// [`STAGED`] and beside that. No more than `room` bytes are written, and of
    /// a zip no more of a file than it says it is.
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
                    let from = open_unlinked(&source)?;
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

/// Whether a path is what the game locks a world by, or is below that, whether
/// it is a file or a folder. Nothing of it is taken or looked at.
fn is_locked(below: &str) -> bool {
    below
        .split('/')
        .any(|name| name.eq_ignore_ascii_case(LOCK_FILE))
}

/// Whether `path` can be made in a folder as it is written: no name in it leads
/// out of there, and none is one that Windows cannot keep.
fn is_kept(path: &str) -> bool {
    let parts = path.split('/');
    path.len() <= MAX_PATH && parts.clone().count() <= MAX_DEPTH && { parts }.all(is_file_name)
}

/// Opens a file of a folder that a world is taken from, if no link is on the way
/// to it by now: that would lead who knows where.
fn open_unlinked(path: &Path) -> Result<File> {
    let unread = |error| failed(path, error);
    let mut file = open_plain(path).map_err(unread)?;
    let meta = file.metadata().map_err(unread)?;
    let is_symlink = meta.file_type().is_symlink();
    if is_link(&meta) && !is_symlink {
        // What OneDrive has to fetch first is only read when it is not opened as
        // the reparse point it is.
        file = File::open(path).map_err(unread)?;
    }
    if is_symlink || !is_at(&file, path).map_err(unread)? {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        return Err(Error::Link {
            name: name.into_owned(),
        });
    }
    Ok(file)
}

/// Takes into `places` the file or folder at `path`, and each folder it is in:
/// how it is spelled and whether it is a file, by its name in small letters. Two
/// that Windows takes for one are an error.
fn take_places(
    places: &mut HashMap<String, (String, bool)>,
    path: &str,
    is_dir: bool,
) -> Result<()> {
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
    Ok(())
}

/// The name of an entry of a zip. One that is not UTF-8 and not `marked` to be
/// it is in the code page `code_page`, as programs of Windows write it, such as
/// 949 in Korea.
fn decoded(name: &[u8], marked: bool, code_page: u32) -> Option<String> {
    if let Ok(name) = std::str::from_utf8(name) {
        return Some(name.to_string());
    }
    if marked {
        return None;
    }
    let length = i32::try_from(name.len()).ok()?;
    // No code page makes more of a name than it has bytes.
    let mut wide = vec![0u16; name.len()];
    // SAFETY: both have the length that is given.
    let made = unsafe {
        MultiByteToWideChar(
            code_page,
            MB_ERR_INVALID_CHARS,
            name.as_ptr(),
            length,
            wide.as_mut_ptr(),
            length,
        )
    };
    let made = usize::try_from(made).ok().filter(|made| *made > 0)?;
    String::from_utf16(&wide[..made]).ok()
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
    let mut places = HashMap::new();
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
            if (kind.is_dir() && is_own(name)) || is_locked(name) {
                continue;
            }
            let path = match at.as_str() {
                "" => name.to_string(),
                at => format!("{at}/{name}"),
            };
            if !is_kept(&path) {
                return Err(Error::BadName(path));
            }
            let kind = if kind.is_symlink() {
                ItemKind::Link
            } else if kind.is_dir() {
                left.push(path.clone());
                ItemKind::Dir
            } else {
                ItemKind::File(entry.metadata().map_err(unread)?.len())
            };
            // A folder of the Linux that Windows runs can keep apart what
            // differs only in letters.
            take_places(&mut places, &path, kind == ItemKind::Dir)?;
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
fn entries(zip: &mut ZipArchive<BufReader<File>>, id: &str, code_page: u32) -> Result<Vec<Item>> {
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
    let mut places = HashMap::new();
    for number in 0..zip.len() {
        let entry = zip.by_index_raw(number).map_err(|_| damaged())?;
        let raw = entry.name_raw();
        let marked = entry.flags().as_u16() & UTF8_MARK != 0;
        let name = decoded(raw, marked, code_page)
            .ok_or_else(|| Error::BadName(String::from_utf8_lossy(raw).into_owned()))?;
        // Windows PowerShell writes one so. Every check comes after this.
        let name = name.replace('\\', "/");
        let (path, is_dir) = match name.strip_suffix('/') {
            Some(path) => (path, true),
            None => (name.as_str(), false),
        };
        if !is_kept(path) {
            return Err(Error::BadName(name.clone()));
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
        take_places(&mut places, path, is_dir)?;
        if places.len() > MAX_ENTRIES {
            return Err(damaged());
        }
        if is_locked(path) {
            continue;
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

#[cfg(test)]
mod tests {
    use std::io::{Cursor, Write};

    use zip::ZipWriter;
    use zip::write::SimpleFileOptions;

    use super::*;

    #[test]
    fn a_name_that_is_not_marked_as_utf8_is_read_as_the_code_page_writes_it() {
        // Two Korean words, one as Windows in Korea writes it and one as UTF-8,
        // neither with the mark: the writer here puts it on every such name.
        let in_949: &[u8] = &[0xBF, 0xF9, 0xB5, 0xE5];
        let in_utf8: &[u8] = &[0xEB, 0x84, 0xA4, 0xEB, 0x8D, 0x94];
        let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
        for name in ["QQQQ/level.dat", "UUUUUU/level.dat"] {
            zip.start_file(name, SimpleFileOptions::default()).unwrap();
            zip.write_all(b"x").unwrap();
        }
        let mut bytes = zip.finish().unwrap().into_inner();
        for (from, to) in [(&b"QQQQ"[..], in_949), (&b"UUUUUU"[..], in_utf8)] {
            let found: Vec<usize> = (0..bytes.len() - from.len())
                .filter(|at| bytes[*at..].starts_with(from))
                .collect();
            for at in found {
                bytes[at..at + to.len()].copy_from_slice(to);
            }
        }
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(&bytes).unwrap();
        let mut zip = ZipArchive::new(BufReader::new(file)).unwrap();
        let items = entries(&mut zip, "x", 949).unwrap();
        let paths: Vec<&str> = items.iter().map(|item| item.path.as_str()).collect();
        assert_eq!(
            paths,
            ["\u{c6d4}\u{b4dc}/level.dat", "\u{b124}\u{b354}/level.dat"]
        );
    }

    #[test]
    fn a_name_that_is_marked_as_utf8_and_is_none_refuses_the_zip() {
        // The writer marks a name that is not ASCII. What Windows in Korea
        // writes, of the same length, is put in its place.
        let marked = "\u{e9}\u{e9}";
        let in_949: &[u8] = &[0xBF, 0xF9, 0xB5, 0xE5];
        let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
        let name = format!("{marked}/level.dat");
        zip.start_file(name, SimpleFileOptions::default()).unwrap();
        zip.write_all(b"x").unwrap();
        let mut bytes = zip.finish().unwrap().into_inner();
        let found: Vec<usize> = (0..bytes.len() - in_949.len())
            .filter(|at| bytes[*at..].starts_with(marked.as_bytes()))
            .collect();
        assert_eq!(found.len(), 2);
        for at in found {
            bytes[at..at + in_949.len()].copy_from_slice(in_949);
        }
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(&bytes).unwrap();
        let mut zip = ZipArchive::new(BufReader::new(file)).unwrap();
        let paths = entries(&mut zip, "x", 949)
            .map(|items| items.into_iter().map(|item| item.path).collect::<Vec<_>>());
        assert!(matches!(paths, Err(Error::BadName(_))), "{paths:?}");
    }
}
