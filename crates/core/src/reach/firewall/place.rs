//! Paths, looked at so that nothing is opened on another PC, no link is followed
//! and nothing is exchanged behind the look.

use std::fs::File;
use std::path::{Component, Path, PathBuf, Prefix};

use windows_sys::Win32::Storage::FileSystem::GetDriveTypeW;
use windows_sys::Win32::System::WindowsProgramming::{DRIVE_FIXED, DRIVE_REMOVABLE};

use super::wide;
use crate::Error;
use crate::files::handles::{Identity, id_of, open_held, open_still};
use crate::paths::simplified;

/// A file and every folder above it, held: none of them can be renamed, deleted or
/// made a link, and the file not be written to, until this is dropped.
pub(super) struct Held {
    /// Which file it is.
    pub(super) id: Identity,
    _files: Vec<File>,
}

/// Why a file was not held.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Stop {
    Gone,
    /// There is a link on the way, or it cannot be told what is there.
    Unsure,
}

/// Holds the file at `path`, which must be on a drive of this PC.
pub(super) fn hold(path: &Path) -> Result<Held, Stop> {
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
    Ok(Held { id, _files: files })
}

/// Holds the `java.exe` at `path`. `None` if that is not the one plain spelling of
/// where a file of this name is, which is what a rule can name.
pub(super) fn hold_java(path: &Path) -> Option<Held> {
    if !is_java_path(path) {
        return None;
    }
    let held = hold(path).ok()?;
    // Short names and another case are other spellings of it.
    (resolved(path)? == path).then_some(held)
}

/// Where what `path` leads to really is. `None` unless both are on a drive of
/// this PC, which is looked at before anything is opened.
pub(super) fn resolved(path: &Path) -> Option<PathBuf> {
    if !on_local_drive(path) {
        return None;
    }
    let real = std::fs::canonicalize(path).map(simplified).ok()?;
    on_local_drive(&real).then_some(real)
}

/// Whether this is the full path of a `java.exe` that a rule reads as it stands.
/// `%` is where one puts in a variable.
pub(super) fn is_java_path(path: &Path) -> bool {
    let text = path.to_str();
    is_plain_path(path) && text.is_some_and(|text| is_java(text) && !text.contains('%'))
}

/// Whether this is a full path on a drive with a letter, in the one plain
/// spelling.
fn is_plain_path(path: &Path) -> bool {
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
        && text.get(3..).is_some_and(|names| {
            names.split('\\').all(|name| {
                // `:` leads into a stream.
                !name.is_empty()
                    && !name.ends_with(['.', ' '])
                    && !name.contains([':', '"', '/', '<', '>', '|', '?', '*'])
                    && !name.chars().any(char::is_control)
            })
        })
}

/// Whether the last name in `path` is `java.exe`.
pub(super) fn is_java(path: &str) -> bool {
    let name = path.rsplit(['\\', '/']).next().unwrap_or(path);
    name.eq_ignore_ascii_case("java.exe")
}

/// Whether `path` is a full one on a drive of this PC, and not on one of the
/// network. Opens nothing.
fn on_local_drive(path: &Path) -> bool {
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
pub(super) mod tests {
    use super::*;

    /// A `java.exe` that is none, by its real path.
    pub(in crate::reach::firewall) fn java_in(dir: &Path) -> PathBuf {
        let bin = dir.join("bin");
        std::fs::create_dir(&bin).unwrap();
        let java = bin.join("java.exe");
        std::fs::write(&java, "").unwrap();
        resolved(&java).unwrap()
    }

    /// A junction, which needs no right that a link to a folder needs.
    pub(in crate::reach::firewall) fn junction(at: &Path, to: &Path) {
        let made = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .args([at, to])
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");
    }

    #[test]
    fn a_java_is_held_only_if_no_link_is_on_the_way() {
        let temp = tempfile::tempdir().unwrap();
        let java = java_in(temp.path());
        let home = java.parent().unwrap().parent().unwrap();
        let held = hold_java(&java).unwrap();
        assert!(std::fs::rename(home.join("bin"), home.join("moved")).is_err());
        assert!(std::fs::remove_file(&java).is_err());
        assert!(std::fs::write(&java, "other").is_err());
        drop(held);

        junction(&home.join("linked"), &home.join("bin"));
        let linked = home.join(r"linked\java.exe");
        assert!(hold_java(&linked).is_none());
        assert_eq!(hold(&linked).err(), Some(Stop::Unsure));

        // Another spelling, a folder of that name, and nothing at all.
        assert!(hold_java(&home.join(r"BIN\java.exe")).is_none());
        std::fs::create_dir_all(home.join(r"folder\java.exe")).unwrap();
        assert!(hold_java(&home.join(r"folder\java.exe")).is_none());
        assert_eq!(hold(&home.join(r"no\java.exe")).err(), Some(Stop::Gone));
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
