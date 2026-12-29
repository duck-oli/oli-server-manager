//! The zip of a modpack: opened, looked through and unpacked by the same rules
//! when it is looked at and when it is unpacked. Strangers make it.

use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::fs::{File, OpenOptions};
use std::io::{BufReader, ErrorKind, Read as _, Seek, Write};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ;
use zip::{CompressionMethod, ZipArchive};

use crate::files::RelPath;
use crate::files::handles::open_plain;
use crate::http::write_error_to_error;
use crate::import::claims_too_many;
use crate::java::windows_name;
use crate::paths::is_file_name;
use crate::{Error, Result};

/// The most entries of a zip, and the most files of a list or of a server.
pub(super) const MAX_ENTRIES: usize = 100_000;
/// The longest one file may be, and all of them together.
pub(super) const MAX_FILE: u64 = 2 << 30;
pub(super) const MAX_TOTAL: u64 = 20 << 30;
/// The longest path below the server folder, as Windows counts it.
const MAX_PATH: usize = 200;
/// How much longer a name in the zip may be: the folder it is all in.
const MAX_AROUND: usize = 256;
const CHUNK: usize = 64 * 1024;

pub(super) type Zip = ZipArchive<BufReader<File>>;

pub(super) fn open(path: &Path) -> Result<Zip> {
    let file = File::open(path).map_err(|source| Error::Io {
        path: path.to_path_buf(),
        source,
    })?;
    open_file(file, path)
}

/// Opens the file at `path` so that, for as long as it is open, nobody writes
/// to it, puts another in its place or deletes it.
pub(super) fn hold(path: &Path) -> Result<File> {
    let held = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .open(path);
    held.map_err(|source| Error::Io {
        path: path.to_path_buf(),
        source,
    })
}

/// The zip in a file that is open, which is at `path`.
pub(super) fn open_file(mut file: File, path: &Path) -> Result<Zip> {
    let unreadable = |source| Error::Io {
        path: path.to_path_buf(),
        source,
    };
    let length = file.metadata().map_err(unreadable)?.len();
    // The room for the entries a zip claims would be made before they are read.
    if claims_too_many(&file, length).map_err(unreadable)? {
        return Err(Error::BadPack);
    }
    file.rewind().map_err(unreadable)?;
    ZipArchive::new(BufReader::new(file)).map_err(|_| Error::BadPack)
}

/// Whether all of the zip at `path`, which is no link, can be read: every entry
/// of a kind of compression the app reads, none encrypted, each as long as it
/// says and with its checksum, and none longer than one of a pack may be, nor
/// all of them together.
pub(crate) fn reads_through(path: &Path) -> bool {
    read_through(path).is_ok()
}

fn read_through(path: &Path) -> Result<()> {
    let file = open_plain(path).map_err(|source| Error::Io {
        path: path.to_path_buf(),
        source,
    })?;
    let mut zip = open_file(file, path)?;
    // Of two of one name the reader keeps only the last.
    if zip.len() > MAX_ENTRIES || zip.has_duplicate_names() {
        return Err(Error::BadPack);
    }
    let mut total = 0u64;
    for index in 0..zip.len() {
        let entry = zip.by_index_raw(index).map_err(|_| Error::BadPack)?;
        let size = entry.size();
        total = total.saturating_add(size);
        let known = is_known(entry.compression());
        if !known || entry.encrypted() || size > MAX_FILE || total > MAX_TOTAL {
            return Err(Error::BadPack);
        }
        drop(entry);
        drain(&mut zip, index, size, &mut |_| Ok(()))?;
    }
    Ok(())
}

/// Whether the app reads what is compressed so.
fn is_known(method: CompressionMethod) -> bool {
    matches!(
        method,
        CompressionMethod::Stored | CompressionMethod::Deflated
    )
}

/// An entry of the zip, without the `/` a folder ends in.
pub(super) struct Listed {
    pub(super) index: usize,
    pub(super) name: String,
    pub(super) folder: bool,
    pub(super) size: u64,
}

/// Every entry of the zip, each with a name and a size that are no harm.
pub(super) fn list(zip: &mut Zip) -> Result<Vec<Listed>> {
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
        let known = is_known(entry.compression());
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
pub(super) struct Names(HashMap<(usize, PathBuf), Node>);

struct Node {
    /// What its children name it by. The server folder is 0.
    id: usize,
    spelled: String,
    file: bool,
}

impl Names {
    /// Takes a path, with `/` between the names. `false` if it was taken before,
    /// spelled the same and as much a file as now.
    pub(super) fn add(&mut self, path: &str, file: bool) -> Result<bool> {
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
pub(super) fn check_place(at: &str) -> Result<()> {
    let inside =
        !at.is_empty() && at.encode_utf16().count() <= MAX_PATH && RelPath::parse(at).is_ok();
    if inside { Ok(()) } else { Err(Error::BadPack) }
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
pub(super) fn read_entry(zip: &mut Zip, entry: usize, size: u64, limit: u64) -> Result<Vec<u8>> {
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

/// The error for a file that could not be written at `path`.
fn unwritten(path: &Path, source: std::io::Error) -> Error {
    match write_error_to_error(source.kind()) {
        full @ Error::DiskFull { .. } => full,
        _ => Error::Io {
            path: path.to_path_buf(),
            source,
        },
    }
}

/// Makes the folders that `to` is in.
fn make_above(to: &Path) -> Result<()> {
    let made = to.parent().map_or(Ok(()), std::fs::create_dir_all);
    made.map_err(|source| unwritten(to, source))
}

/// Writes `bytes` to `to`, over what is there.
pub(super) fn put(to: &Path, bytes: &[u8]) -> Result<()> {
    make_above(to)?;
    std::fs::write(to, bytes).map_err(|source| unwritten(to, source))
}

/// Writes what an entry of `size` bytes unpacks to to `to`, over what is there.
/// `each` is told the length of every piece that was written, and stops it with
/// an error.
pub(super) fn extract(
    zip: &mut Zip,
    entry: usize,
    size: u64,
    to: &Path,
    each: &mut dyn FnMut(u64) -> Result<()>,
) -> Result<()> {
    make_above(to)?;
    let out = File::create(to).map_err(|source| unwritten(to, source))?;
    write_out(zip, entry, size, to, out, each)
}

/// `extract` to where nothing is: it makes a new file, and never writes into one
/// that is there, which is [`Error::Exists`].
pub(super) fn extract_new(
    zip: &mut Zip,
    entry: usize,
    size: u64,
    to: &Path,
    each: &mut dyn FnMut(u64) -> Result<()>,
) -> Result<()> {
    make_above(to)?;
    let mut new = std::fs::OpenOptions::new();
    let out = new.write(true).create_new(true).open(to);
    let out = out.map_err(|source| match source.kind() {
        std::io::ErrorKind::AlreadyExists => Error::Exists {
            name: to
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned(),
        },
        _ => unwritten(to, source),
    })?;
    write_out(zip, entry, size, to, out, each)
}

fn write_out(
    zip: &mut Zip,
    entry: usize,
    size: u64,
    to: &Path,
    mut out: File,
    each: &mut dyn FnMut(u64) -> Result<()>,
) -> Result<()> {
    drain(zip, entry, size, &mut |piece| {
        out.write_all(piece)
            .map_err(|source| unwritten(to, source))?;
        each(piece.len() as u64)
    })
}
