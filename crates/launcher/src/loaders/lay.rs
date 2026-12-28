//! Laying a loader into the folder of the official launcher: its libraries, and then
//! its version file. Nothing is written over. A file that is there and is broken is
//! put aside beside itself, and the right one is laid.

use std::fs::File;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use mcsm_core::store::read_up_to;
use tokio_util::sync::CancellationToken;

use super::installer::Work;
use super::version::{MAX_VERSION, VersionFile};
use super::whole::{Note, Noted, no_link, sha1_of, version_path};
use super::{LoaderVersion, failed};
use crate::{Error, Result};

/// What is added to the name of a broken file that is put aside.
const ASIDE: &str = ".oli-aside";
/// How often a place is looked at again, as others write there too.
const TRIES: u32 = 5;
/// How long a new file is waited for that a virus scanner holds.
const HELD_LIMIT: Duration = Duration::from_secs(2);
const HELD_POLL: Duration = Duration::from_millis(20);

/// A loader that is made and checked, and not yet in the folder of the launcher.
pub(super) struct Made {
    pub id: String,
    pub game: String,
    pub version_file: Vec<u8>,
    pub libraries: Vec<MadeLibrary>,
    /// Whether whole means that every library it names is there, see
    /// [`super::whole::is_whole`].
    pub all: bool,
    /// Holds what is to be laid until it is.
    pub _work: Option<Work>,
}

pub(super) struct MadeLibrary {
    pub from: PathBuf,
    /// From `libraries`.
    pub path: PathBuf,
}

/// What a file that is there is, for the one that was to be laid in its place.
enum There {
    Ours,
    /// Another, which is as it should be.
    Theirs,
    Broken,
}

/// Lays `made` into `minecraft` and notes it in `notes`. The version file goes last,
/// so that a break, also by the user, leaves no half loader that looks whole.
pub(super) fn lay(
    made: Made,
    version: String,
    minecraft: &Path,
    notes: &Path,
    cancel: &CancellationToken,
) -> Result<LoaderVersion> {
    let going_on = || match cancel.is_cancelled() {
        true => Err(Error::from(mcsm_core::Error::Cancelled)),
        false => Ok(()),
    };
    let libraries = Path::new("libraries");
    let version_file = version_path(&made.id);
    // Nothing is touched before every way is looked at, and what is there as the
    // version file is known to be none that is the user's to see to.
    no_link(minecraft, &version_file)?;
    for library in &made.libraries {
        no_link(minecraft, &libraries.join(&library.path))?;
    }
    let name = format!("{}.json", made.id);
    let path = minecraft.join(&version_file);
    let note = Note::read(notes, &made.id);
    let ours_before = note.as_ref().is_some_and(|note| note.version.is_some());
    // What fits a hash that its own version file or the note of an earlier run gives
    // it is not broken, even if this run made it otherwise.
    let mut sound = match read_up_to(&path, MAX_VERSION) {
        Ok(text) => match VersionFile::usable(&text, &made.id, &made.game) {
            Some(file) => file.named(true)?,
            None if ours_before => Vec::new(),
            None => return Err(Error::LoaderDiffers(name)),
        },
        Err(error) if error.kind() == io::ErrorKind::NotFound => Vec::new(),
        Err(error) => return Err(failed(&path)(error).into()),
    };
    sound.retain(|listed| listed.sha1.is_some());
    for noted in note.iter().flat_map(|note| &note.files) {
        sound.push(noted.listed()?);
    }

    let libraries = minecraft.join(libraries);
    let mut noted = Vec::new();
    for library in &made.libraries {
        going_on()?;
        let to = libraries.join(&library.path);
        let kept = settle(
            &to,
            &|file| io::copy(&mut File::open(&library.from)?, file).map(drop),
            &|there| {
                let mut hashes = sound.iter().filter(|listed| listed.path == library.path);
                Ok(if same(&library.from, there)? {
                    There::Ours
                } else if hashes.any(|listed| listed.is_at(there)) {
                    There::Theirs
                } else {
                    There::Broken
                })
            },
        )?;
        let checked = if kept { &to } else { &library.from };
        noted.push(Noted::of(&library.path, checked)?);
    }

    going_on()?;
    let folder = path.parent().expect("it is in a folder");
    std::fs::create_dir_all(folder).map_err(failed(folder))?;
    let kept = settle(
        &path,
        &|file| file.write_all(&made.version_file),
        &|there| {
            let text = read_up_to(there, MAX_VERSION).ok();
            if text.as_ref() == Some(&made.version_file) {
                return Ok(There::Ours);
            }
            match text.and_then(|text| VersionFile::usable(&text, &made.id, &made.game)) {
                // Another writing of the same, such as the user's own install.
                Some(file) if are_there(&file, made.all, minecraft)? => Ok(There::Theirs),
                None if ours_before => Ok(There::Broken),
                _ => Err(Error::LoaderDiffers(name.clone())),
            }
        },
    )?;
    let note = Note {
        game: made.game,
        version: (!kept).then(|| sha1_of(&made.version_file)),
        files: noted,
    };
    note.write(notes, &made.id)?;
    Ok(LoaderVersion {
        id: made.id,
        version,
    })
}

/// Whether the libraries `file` names are there, see [`VersionFile::named`].
fn are_there(file: &VersionFile, all: bool, minecraft: &Path) -> Result<bool> {
    let libraries = Path::new("libraries");
    for listed in file.named(all)? {
        let way = libraries.join(&listed.path);
        no_link(minecraft, &way)?;
        if !listed.is_at(&minecraft.join(way)) {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Sees to it that `to` holds what `write` writes, or what `judge` lets stay; whether
/// it is the latter. What is found broken is put aside, also what someone else put
/// there meanwhile.
fn settle(
    to: &Path,
    write: &dyn Fn(&mut File) -> io::Result<()>,
    judge: &dyn Fn(&Path) -> Result<There>,
) -> Result<bool> {
    for _ in 0..TRIES {
        match std::fs::symlink_metadata(to) {
            Ok(found) if found.is_file() => match judge(to)? {
                There::Ours => return Ok(false),
                There::Theirs => return Ok(true),
                There::Broken => put_aside(to)?,
            },
            // A folder or a link where a file goes is none of the app's to move.
            Ok(_) => {
                let name = to.file_name().unwrap_or_default();
                return Err(Error::LoaderDiffers(name.to_string_lossy().into_owned()));
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let folder = to.parent().expect("it is in a folder");
                std::fs::create_dir_all(folder).map_err(failed(folder))?;
                if publish_new(to, write, &mut || {})? {
                    return Ok(false);
                }
            }
            Err(error) => return Err(failed(to)(error).into()),
        }
    }
    Err(mcsm_core::Error::ChangedOnDisk(to.to_path_buf()).into())
}

/// Puts what `write` writes at `to` if nothing is there, whole or not at all; whether
/// it did. `between` is called right before, so that a test can do what someone else
/// may do in that moment.
pub(super) fn publish_new(
    to: &Path,
    write: &dyn Fn(&mut File) -> io::Result<()>,
    between: &mut dyn FnMut(),
) -> Result<bool> {
    let folder = to.parent().expect("it is in a folder");
    let mut part = tempfile::NamedTempFile::new_in(folder).map_err(failed(folder))?;
    write(part.as_file_mut()).map_err(failed(to))?;
    let began = Instant::now();
    loop {
        between();
        match part.persist_noclobber(to) {
            Ok(_) => return Ok(true),
            Err(error) if error.error.kind() == io::ErrorKind::AlreadyExists => return Ok(false),
            // Access denied, or a sharing or lock violation.
            Err(error)
                if matches!(error.error.raw_os_error(), Some(5 | 32 | 33))
                    && began.elapsed() < HELD_LIMIT =>
            {
                part = error.file;
                std::thread::sleep(HELD_POLL);
            }
            Err(error) => return Err(failed(to)(error.error).into()),
        }
    }
}

/// Moves a broken file beside itself under a name of the app's, in the place of what
/// was put aside there before.
fn put_aside(file: &Path) -> Result<()> {
    let mut name = file.file_name().unwrap_or_default().to_owned();
    name.push(ASIDE);
    match std::fs::rename(file, file.with_file_name(name)) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(failed(file)(error).into()),
        _ => Ok(()),
    }
}

/// Whether two files have the same contents.
fn same(one: &Path, other: &Path) -> Result<bool> {
    let open = |path: &Path| -> Result<(File, u64)> {
        let file = File::open(path).map_err(failed(path))?;
        let length = file.metadata().map_err(failed(path))?.len();
        Ok((file, length))
    };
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
