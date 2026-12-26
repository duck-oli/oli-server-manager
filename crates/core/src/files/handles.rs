//! Work on the disk through handles: checking and holding folders, so that
//! no link is followed, and renaming, copying and deleting.

use std::ffi::OsString;
use std::fs::{File, Metadata, OpenOptions};
use std::io::{ErrorKind, Read};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};

use windows_sys::Win32::Foundation::GENERIC_READ;
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, DELETE, FILE_ATTRIBUTE_READONLY, FILE_ATTRIBUTE_REPARSE_POINT,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ, FILE_SHARE_WRITE,
    FILE_WRITE_ATTRIBUTES, GetFileInformationByHandle, GetLongPathNameW, MoveFileExW,
};

use super::text::MAX_TEXT_BYTES;
use crate::http::handle;
use crate::{Error, Result};

/// Which file or folder is at a path, and as it is: its volume, its number
/// there, when it was last written, and its size.
pub(super) type Identity = (u32, u64, u64, u64);

/// A place in the folder, checked on the way there.
pub(super) struct Place {
    /// With the long names Windows has for what is there.
    pub(super) path: PathBuf,
    /// The names below the server folder, in lowercase.
    pub(super) key: Vec<String>,
    /// Of the place itself, a link not followed. `None` when nothing is there.
    pub(super) meta: Option<Metadata>,
    /// The folders on the way.
    pub(super) _held: Vec<File>,
}

impl Place {
    pub(super) fn existing(&self) -> Result<&Metadata> {
        self.meta
            .as_ref()
            .ok_or_else(|| failed(&self.path, ErrorKind::NotFound.into()))
    }

    /// The path, if it is a folder and no link.
    pub(super) fn folder(&self) -> Option<&Path> {
        let is_folder = self
            .meta
            .as_ref()
            .is_some_and(|meta| !is_link(meta) && meta.is_dir());
        is_folder.then_some(self.path.as_path())
    }
}

/// The bytes of a file, no more than one past the limit of a text file.
pub(super) fn read_bounded(path: &Path) -> Result<Vec<u8>> {
    let file = open_plain(path).map_err(|error| failed(path, error))?;
    let meta = file.metadata().map_err(|error| failed(path, error))?;
    if is_link(&meta) {
        return Err(Error::Link {
            name: name_of(path),
        });
    }
    let mut bytes = Vec::new();
    file.take(MAX_TEXT_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| failed(path, error))?;
    Ok(bytes)
}

/// Opens a file for reading, a link itself rather than what it points at.
pub(super) fn open_plain(path: &Path) -> std::io::Result<File> {
    OpenOptions::new()
        .read(true)
        // Backup semantics also open a junction, to tell that it is a link.
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)
}

/// Checks that `folder` is a folder and no link. While the handle is open it
/// cannot be renamed or removed, so it stays one.
pub(super) fn hold(folder: &Path) -> Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(folder)
        .map_err(|error| failed(folder, error))?;
    let meta = file.metadata().map_err(|error| failed(folder, error))?;
    if is_link(&meta) {
        return Err(Error::Link {
            name: name_of(folder),
        });
    }
    if !meta.is_dir() {
        return Err(failed(folder, ErrorKind::NotADirectory.into()));
    }
    Ok(file)
}

pub(super) fn is_link(meta: &Metadata) -> bool {
    meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

/// Whether another handle keeps `path` from being renamed or deleted.
pub(super) fn held_by_another(path: &Path) -> bool {
    let opened = OpenOptions::new()
        .access_mode(DELETE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path);
    opened.is_err_and(|error| is_sharing_violation(&error))
}

/// `ERROR_SHARING_VIOLATION` or `ERROR_LOCK_VIOLATION`.
pub(super) fn is_sharing_violation(error: &std::io::Error) -> bool {
    matches!(error.raw_os_error(), Some(32 | 33))
}

pub(super) fn failed(path: &Path, source: std::io::Error) -> Error {
    // Replacing a file that is open is refused as "access denied".
    let busy = is_sharing_violation(&source)
        || (source.kind() == ErrorKind::PermissionDenied && held_by_another(path));
    if busy {
        Error::InUse {
            name: name_of(path),
        }
    } else {
        Error::Io {
            path: path.to_path_buf(),
            source,
        }
    }
}

pub(super) fn name_of(path: &Path) -> String {
    path.file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}

pub(super) fn wide(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain([0]).collect()
}

/// `path` with the long name of each part that was given as a short one.
pub(super) fn long_name(path: &Path) -> Result<PathBuf> {
    let short = wide(path);
    let mut long = vec![0u16; 32_768];
    // SAFETY: `short` ends in a zero, and `long` has the length that is given.
    let length =
        unsafe { GetLongPathNameW(short.as_ptr(), long.as_mut_ptr(), long.len() as u32) } as usize;
    if length == 0 || length >= long.len() {
        return Err(failed(path, std::io::Error::last_os_error()));
    }
    Ok(OsString::from_wide(&long[..length]).into())
}

/// Renames, never over something that is there. Both are full `\\?\` paths.
pub(super) fn move_new(from: &Path, to: &Path) -> Result<()> {
    let (old, new) = (wide(from), wide(to));
    // SAFETY: both end in a zero and outlive the call.
    if unsafe { MoveFileExW(old.as_ptr(), new.as_ptr(), 0) } != 0 {
        return Ok(());
    }
    let error = std::io::Error::last_os_error();
    if error.kind() == ErrorKind::AlreadyExists {
        Err(Error::Exists { name: name_of(to) })
    } else {
        Err(failed(from, error))
    }
}

/// Copies a file or a folder to where nothing is. Links inside a folder are left
/// out and named in `skipped`.
pub(super) fn copy(source: &Path, to: &Path, skipped: &mut Vec<String>) -> Result<()> {
    let mut left = vec![(source.to_path_buf(), to.to_path_buf(), name_of(source))];
    while let Some((from, to, shown)) = left.pop() {
        let meta = std::fs::symlink_metadata(&from).map_err(|error| failed(&from, error))?;
        if is_link(&meta) {
            skipped.push(shown);
        } else if meta.is_dir() {
            std::fs::create_dir(&to).map_err(|error| failed(&to, error))?;
            for entry in std::fs::read_dir(&from).map_err(|error| failed(&from, error))? {
                let name = entry.map_err(|error| failed(&from, error))?.file_name();
                let shown = format!("{shown}/{}", name.to_string_lossy());
                left.push((from.join(&name), to.join(&name), shown));
            }
        } else {
            std::fs::copy(&from, &to).map_err(|error| failed(&from, error))?;
        }
    }
    Ok(())
}

pub(super) fn identity(path: &Path) -> Result<Identity> {
    let file = OpenOptions::new()
        .access_mode(0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .map_err(|error| failed(path, error))?;
    // SAFETY: a structure of numbers, for which zeroes are values.
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: the handle stays open for the call, which fills `info`.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return Err(failed(path, std::io::Error::last_os_error()));
    }
    let long = |high: u32, low: u32| u64::from(high) << 32 | u64::from(low);
    Ok((
        info.dwVolumeSerialNumber,
        long(info.nFileIndexHigh, info.nFileIndexLow),
        long(
            info.ftLastWriteTime.dwHighDateTime,
            info.ftLastWriteTime.dwLowDateTime,
        ),
        long(info.nFileSizeHigh, info.nFileSizeLow),
    ))
}

/// Deletes a file, a link, or a folder with all in it, each through the handle
/// it was checked on, so that a link is removed and never followed. Without
/// `really`, only finds out whether all of it can be opened for that.
pub(super) fn erase(path: &Path, really: bool) -> Result<()> {
    // The folders being emptied, each held so that it stays the folder it is,
    // with the names still in it.
    let mut open: Vec<(File, PathBuf, Vec<OsString>)> = Vec::new();
    let mut next = Some(path.to_path_buf());
    loop {
        if let Some(path) = next.take() {
            let file = open_to_delete(&path)?;
            let meta = file.metadata().map_err(|error| failed(&path, error))?;
            if !is_link(&meta) && meta.is_dir() {
                let names = std::fs::read_dir(&path)
                    .and_then(|entries| {
                        entries
                            .map(|entry| Ok(entry?.file_name()))
                            .collect::<std::io::Result<Vec<_>>>()
                    })
                    .map_err(|error| failed(&path, error))?;
                open.push((file, path, names));
            } else if really {
                remove(file, &path)?;
            }
        }
        let Some((_, folder, names)) = open.last_mut() else {
            return Ok(());
        };
        if let Some(name) = names.pop() {
            next = Some(folder.join(name));
        } else {
            let emptied = open.pop();
            if really && let Some((file, path, _)) = emptied {
                remove(file, &path)?;
            }
        }
    }
}

/// Opens what is at `path`, a link itself, so that nobody else can write to a
/// file, or rename or delete either, until it is closed.
pub(super) fn open_to_delete(path: &Path) -> Result<File> {
    let meta = std::fs::symlink_metadata(path).map_err(|error| failed(path, error))?;
    // Others may make things in a folder; that only keeps it from being removed.
    let share = if meta.is_dir() {
        FILE_SHARE_READ | FILE_SHARE_WRITE
    } else {
        FILE_SHARE_READ
    };
    OpenOptions::new()
        .access_mode(GENERIC_READ | DELETE | FILE_WRITE_ATTRIBUTES)
        .share_mode(share)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .map_err(|error| failed(path, error))
}

/// Deletes what `open_to_delete` opened, also when it is read-only.
pub(super) fn remove(file: File, path: &Path) -> Result<()> {
    // Not `failed`: the handle held here would look like another's use.
    let io = |source| Error::Io {
        path: path.to_path_buf(),
        source,
    };
    let attributes = file.metadata().map_err(io)?.file_attributes();
    if attributes & FILE_ATTRIBUTE_READONLY != 0 {
        handle::clear_readonly(&file, attributes).map_err(io)?;
    }
    handle::delete(&file).map_err(io)
}
