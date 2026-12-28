//! Laying a loader into the folder of the official launcher: the libraries that are
//! missing, and then its version file. Nothing that is there is written over.

use std::fs::File;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use mcsm_core::store::{read_up_to, write_atomic_if};
use tokio_util::sync::CancellationToken;

use super::installer::Work;
use super::version::{MAX_VERSION, is_whole};
use super::{LoaderVersion, failed};
use crate::{Error, Result};

/// A loader that is made and checked, and not yet in the folder of the launcher.
pub(super) struct Made {
    pub id: String,
    pub game: String,
    pub version_file: Vec<u8>,
    pub libraries: Vec<MadeLibrary>,
    /// Whether whole means that every library it names is there, see [`is_whole`].
    pub all: bool,
    /// Holds what is to be laid until it is.
    pub _work: Option<Work>,
}

pub(super) struct MadeLibrary {
    pub from: PathBuf,
    /// From `libraries`.
    pub path: PathBuf,
    /// Whether the game needs this very file.
    pub matters: bool,
}

/// Lays `made` into `minecraft`. The version file goes last, so that a break, also by
/// the user, leaves no half loader that looks whole.
pub(super) fn lay(
    made: Made,
    version: String,
    minecraft: &Path,
    cancel: &CancellationToken,
) -> Result<LoaderVersion> {
    let going_on = || match cancel.is_cancelled() {
        true => Err(Error::from(mcsm_core::Error::Cancelled)),
        false => Ok(()),
    };
    let versions = minecraft.join("versions");
    let folder = versions.join(&made.id);
    // What is written there would go elsewhere.
    for (name, part) in [("versions", &versions), ("the loader's version", &folder)] {
        if std::fs::symlink_metadata(part).is_ok_and(|found| found.is_symlink()) {
            return Err(Error::Linked(name));
        }
    }
    let libraries = minecraft.join("libraries");
    for library in &made.libraries {
        going_on()?;
        let to = libraries.join(&library.path);
        if !put_if_missing(&library.from, &to)? && library.matters {
            let name = library.path.file_name().unwrap_or_default();
            return Err(Error::LoaderDiffers(name.to_string_lossy().into_owned()));
        }
    }

    going_on()?;
    let file = format!("{}.json", made.id);
    let path = folder.join(&file);
    match read_up_to(&path, MAX_VERSION) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            std::fs::create_dir_all(&folder).map_err(failed(&folder))?;
            write_atomic_if(&path, &made.version_file, || match path.exists() {
                true => Err(mcsm_core::Error::ChangedOnDisk(path.clone())),
                false => Ok(()),
            })?;
        }
        Err(error) => return Err(failed(&path)(error).into()),
        Ok(there) if there == made.version_file => {}
        // Another writing of the same, such as the user's own install.
        Ok(_) if is_whole(minecraft, &made.id, &made.game, made.all) => {}
        Ok(_) => return Err(Error::LoaderDiffers(file)),
    }
    Ok(LoaderVersion {
        id: made.id,
        version,
    })
}

/// Copies `from` to `to` if nothing is there. `false` if something else is, which
/// stays. It appears only whole.
fn put_if_missing(from: &Path, to: &Path) -> Result<bool> {
    match std::fs::symlink_metadata(to) {
        Ok(_) => same(from, to),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let folder = to.parent().expect("a library has a folder");
            std::fs::create_dir_all(folder).map_err(failed(folder))?;
            let mut part = tempfile::NamedTempFile::new_in(folder).map_err(failed(folder))?;
            let mut source = File::open(from).map_err(failed(from))?;
            io::copy(&mut source, part.as_file_mut()).map_err(failed(to))?;
            match part.persist_noclobber(to) {
                Ok(_) => Ok(true),
                // Someone else put it there meanwhile.
                Err(error) if error.error.kind() == io::ErrorKind::AlreadyExists => same(from, to),
                Err(error) => Err(failed(to)(error.error).into()),
            }
        }
        Err(error) => Err(failed(to)(error).into()),
    }
}

/// Whether two files have the same contents.
fn same(one: &Path, other: &Path) -> Result<bool> {
    let open = |path: &Path| -> Result<(File, u64)> {
        let file = File::open(path).map_err(failed(path))?;
        let length = file.metadata().map_err(failed(path))?.len();
        Ok((file, length))
    };
    // What cannot be opened as a file is not the same either.
    if !other.is_file() {
        return Ok(false);
    }
    let ((mut one_file, one_length), (mut other_file, other_length)) = (open(one)?, open(other)?);
    if one_length != other_length {
        return Ok(false);
    }
    let mut buffers = (vec![0u8; 64 * 1024], vec![0u8; 64 * 1024]);
    loop {
        let read = one_file.read(&mut buffers.0).map_err(failed(one))?;
        if read == 0 {
            return Ok(true);
        }
        other_file
            .read_exact(&mut buffers.1[..read])
            .map_err(failed(other))?;
        if buffers.0[..read] != buffers.1[..read] {
            return Ok(false);
        }
    }
}
