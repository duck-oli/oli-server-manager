//! Paths, looked at so that nothing is opened on another PC, no link is followed
//! and nothing is exchanged behind the look.

use std::fs::File;
use std::path::{Component, Path, PathBuf, Prefix};

use windows_sys::Win32::Storage::FileSystem::GetDriveTypeW;
use windows_sys::Win32::System::WindowsProgramming::{DRIVE_FIXED, DRIVE_REMOVABLE};

use super::wide;
use crate::Error;
use crate::files::handles::{Identity, id_of, open_held, open_still};
use crate::install::private::others_may_change;
use crate::paths::{is_device, simplified};

/// A file and every folder above it, held: none of them can be renamed, deleted or
/// made a link, and the file not be written to, until this is dropped.
pub(crate) struct Held {
    /// Which file it is.
    pub(crate) id: Identity,
    /// The folders from the drive down, and the file.
    files: Vec<File>,
}

impl Held {
    /// Whether another account may change the file without being an administrator, or
    /// put something beside it, from where a program loads its parts. Also if that
    /// cannot be told.
    pub(crate) fn others_may_change(&self) -> bool {
        // Right on a drive it has no folder.
        let [.., folder, file] = self.files.as_slice() else {
            return true;
        };
        [folder, file]
            .into_iter()
            .any(|held| others_may_change(held).unwrap_or(true))
    }
}

/// Why a file was not held.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Stop {
    Gone,
    /// There is a link on the way, or it cannot be told what is there.
    Unsure,
}

/// Holds the file at `path`, which must be on a drive of this PC.
pub(crate) fn hold(path: &Path) -> Result<Held, Stop> {
    if !is_plain_path(path) || !on_local_drive(path) {
        return Err(Stop::Unsure);
    }
    let stop = |error| match error {
        Error::Io { source, .. } if source.kind() == std::io::ErrorKind::NotFound => Stop::Gone,
        _ => Stop::Unsure,
    };
    let above = path.ancestors().skip(1);
    let mut above: Vec<&Path> = above.filter(|part| part.file_name().is_some()).collect();
    // From the drive down: nothing is opened below a folder that is not held yet,
    // or a link put there could lead to another PC.
    above.reverse();
    let mut files = Vec::with_capacity(above.len() + 1);
    for folder in above {
        let (file, meta) = open_held(folder).map_err(stop)?;
        if !meta.is_dir() {
            return Err(Stop::Gone);
        }
        files.push(file);
    }
    let (file, meta) = open_still(path).map_err(stop)?;
    if !meta.is_file() {
        return Err(Stop::Gone);
    }
    let id = id_of(&file).map_err(|_| Stop::Unsure)?;
    files.push(file);
    Ok(Held { id, files })
}

/// Where what `path` leads to really is. `None` unless both are on a drive of
/// this PC, which is looked at before anything is opened.
pub(crate) fn resolved(path: &Path) -> Option<PathBuf> {
    if !on_local_drive(path) {
        return None;
    }
    let real = std::fs::canonicalize(path).map(simplified).ok()?;
    on_local_drive(&real).then_some(real)
}

/// The most a path in the plain spelling may have, in units of UTF-16: beyond it
/// Windows takes a path only in another spelling.
const MAX_PLAIN_PATH: usize = 259;

/// Whether this is a full path on a drive with a letter, in the one plain
/// spelling: one that Windows reads as it is written, wherever it is handed to.
pub(crate) fn is_plain_path(path: &Path) -> bool {
    let Some(text) = path.to_str() else {
        return false;
    };
    let mut parts = path.components();
    let on_drive = matches!(
        parts.next(),
        Some(Component::Prefix(prefix)) if matches!(prefix.kind(), Prefix::Disk(_))
    );
    on_drive
        && parts.next() == Some(Component::RootDir)
        && parts.all(|part| matches!(part, Component::Normal(_)))
        && text.get(2..3) == Some("\\")
        && text.encode_utf16().count() <= MAX_PLAIN_PATH
        && text.get(3..).is_some_and(|names| {
            names.split('\\').all(|name| {
                // `:` leads into a stream.
                !name.is_empty()
                    && !name.ends_with(['.', ' '])
                    && !name.contains([':', '"', '/', '<', '>', '|', '?', '*'])
                    && !name.chars().any(char::is_control)
                    // Before any ending, such a name is a device and no file.
                    && !is_device(name.split('.').next().unwrap_or(name))
            })
        })
}

/// Whether `path` is a full one on a drive of this PC, and not on one of the
/// network. Opens nothing.
pub(crate) fn on_local_drive(path: &Path) -> bool {
    let mut parts = path.components();
    let Some(Component::Prefix(prefix)) = parts.next() else {
        return false;
    };
    let (Prefix::Disk(letter) | Prefix::VerbatimDisk(letter)) = prefix.kind() else {
        return false;
    };
    let root = wide(format!("{}:\\", char::from(letter)).as_ref());
    // SAFETY: the string ends in a zero and outlives the call.
    let kind = unsafe { GetDriveTypeW(root.as_ptr()) };
    parts.next() == Some(Component::RootDir) && matches!(kind, DRIVE_FIXED | DRIVE_REMOVABLE)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_plain_path_names_no_device_and_is_no_longer_than_windows_takes() {
        for path in [
            r"C:\con",
            r"C:\CON\java.exe",
            r"C:\Java\nul",
            r"C:\Java\NUL.txt",
            r"C:\Java\aux.d\java.exe",
            r"C:\com1\java.exe",
            r"C:\Java\LPT9.exe",
            r"C:\Java\conin$",
        ] {
            assert!(!is_plain_path(Path::new(path)), "{path}");
        }
        for path in [
            r"C:\console\java.exe",
            r"C:\Java\com10",
            r"C:\nullable\a.con",
        ] {
            assert!(is_plain_path(Path::new(path)), "{path}");
        }
        let long = |length: usize| format!(r"C:\{}", "가".repeat(length - 3));
        assert!(is_plain_path(Path::new(&long(259))));
        assert!(!is_plain_path(Path::new(&long(260))));
        let deep = format!(r"C:{}", r"\twenty letters long".repeat(13));
        assert!(!is_plain_path(Path::new(&deep)), "{}", deep.len());
    }

    #[test]
    fn only_a_full_path_on_a_drive_of_this_pc_is_opened() {
        let temp = tempfile::tempdir().unwrap();
        assert!(on_local_drive(temp.path()));
        for path in [
            "java.exe",
            r"\Java\java.exe",
            r"C:java.exe",
            r"\\pc\share\java.exe",
            r"\\?\UNC\pc\share\java.exe",
            r"\\.\pipe\java.exe",
        ] {
            assert!(!on_local_drive(Path::new(path)), "{path}");
            assert_eq!(resolved(Path::new(path)), None);
        }
    }
}
