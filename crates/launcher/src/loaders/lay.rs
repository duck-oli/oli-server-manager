//! Laying a loader into the folder of the game files: its libraries, and then
//! its version file. Every file is judged before the first is touched, and the run is
//! noted before the first is laid. Nothing is written over: a file that a hash shows
//! to be broken is put aside beside itself, and the right one is laid. So is one that
//! differs and of which no hash says anything: the folder is the launcher's own, and
//! what is aside is not lost.

use std::collections::HashMap;
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use tokio_util::sync::CancellationToken;
use windows_sys::Win32::Storage::FileSystem::MoveFileExW;

use super::installer::Work;
use super::version::{Listed, VersionFile};
use super::whole::{Note, Noted, no_link, sha1_of, text_at, version_path};
use super::{LoaderVersion, failed};
use crate::{Error, Result};

/// What is added to the name of a broken file that is put aside.
const ASIDE: &str = ".oli-aside";
/// How many broken files of one name are kept.
const ASIDES: u32 = 9;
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

/// What is to be done where a file goes.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Step {
    /// What is there stays.
    Keep,
    Lay,
    /// What is there is broken, and is put aside first.
    Replace,
}

/// Lays `made` into `minecraft` and notes it in `notes`. The version file goes last,
/// so that a break, also by the user, leaves no half loader that looks whole.
///
/// A file that is there and cannot be used is put aside, and all is judged anew. Only what
/// is no file, or has been put aside too often, is told: [`Error::LoaderDiffers`].
pub(super) fn lay(
    made: Made,
    version: String,
    minecraft: &Path,
    notes: &Path,
    cancel: &CancellationToken,
) -> Result<LoaderVersion> {
    loop {
        let laid = lay_once(&made, version.clone(), minecraft, notes, cancel);
        let Err(Error::LoaderDiffers(at)) = &laid else {
            return laid;
        };
        let is_file = std::fs::symlink_metadata(at).is_ok_and(|found| found.is_file());
        // Each name is put aside a few times at the most, so this comes to an end.
        match at.strip_prefix(minecraft).ok().filter(|_| is_file) {
            Some(way) => put_aside(minecraft, way)?,
            None => return laid,
        }
    }
}

fn lay_once(
    made: &Made,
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
    no_link(minecraft, &version_file)?;
    for library in &made.libraries {
        no_link(minecraft, &libraries.join(&library.path))?;
    }

    let version_at = minecraft.join(&version_file);
    let usable = |text: &[u8]| VersionFile::usable(text, &made.id, &made.game);
    let there = text_at(&minecraft.join(&version_file))?;
    let note = Note::of(notes, &made.id, &made.game, there.as_deref());
    // A version file the app laid, which it may take away.
    let own = there
        .as_ref()
        .filter(|text| note.as_ref().is_some_and(|it| it.claims(text)));
    // One that is another's stays, and its list counts.
    let theirs = match (&there, own) {
        (Some(text), None) => {
            Some(usable(text).ok_or_else(|| Error::LoaderDiffers(version_at.clone()))?)
        }
        _ => None,
    };
    let list = match &theirs {
        Some(file) => file.named(true)?,
        None => usable(&made.version_file)
            .expect("it was checked when it was made")
            .named(true)?,
    };
    let listed = |files: Vec<Noted>| -> Vec<Listed> {
        files.iter().filter_map(|it| it.listed().ok()).collect()
    };
    let noted = listed(Note::all_whole_files(notes));
    let of_this = listed(note.map(|it| it.files).unwrap_or_default());

    let judge = |library: &MadeLibrary, to: &Path| -> Result<Step> {
        match std::fs::symlink_metadata(to) {
            Ok(found) if found.is_file() => {}
            // A folder or a link where a file goes is none of the app's to move.
            Ok(_) => return Err(differs(to)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Step::Lay),
            Err(error) => return Err(failed(to)(error).into()),
        }
        let here = |it: &&Listed| it.path == library.path;
        let mut hashes = list.iter().filter(here).filter(|it| it.sha1.is_some());
        // The version's own list goes before all else.
        if let Some(first) = hashes.next() {
            let fits = is_any(std::iter::once(first).chain(hashes), to)?;
            return Ok(if fits { Step::Keep } else { Step::Replace });
        }
        if same(&library.from, to)?
            || is_any(noted.iter().filter(here), to)?
            || is_any(of_this.iter().filter(here), to)?
        {
            Ok(Step::Keep)
        } else if of_this.iter().any(|it| here(&it)) {
            Ok(Step::Replace)
        } else {
            Err(differs(to))
        }
    };

    let mut steps = Vec::new();
    let mut files = Vec::new();
    // What will be where, once it is laid.
    let mut planned = HashMap::new();
    for library in &made.libraries {
        going_on()?;
        let way = libraries.join(&library.path);
        let to = minecraft.join(&way);
        let step = judge(library, &to)?;
        if step == Step::Replace {
            free_aside(minecraft, &way)?;
        }
        let becomes = match step {
            Step::Keep => to,
            _ => library.from.clone(),
        };
        files.push(Noted::of(&library.path, &becomes)?);
        planned.insert(library.path.as_path(), becomes);
        steps.push(step);
    }
    if let Some(file) = &theirs
        && !satisfied(file, made.all, minecraft, &planned)?
    {
        return Err(Error::LoaderDiffers(version_at));
    }
    let step = match &there {
        None => Step::Lay,
        Some(text) if theirs.is_some() || *text == made.version_file => Step::Keep,
        Some(_) => Step::Replace,
    };
    if step == Step::Replace {
        free_aside(minecraft, &version_file)?;
    }

    let mut record = Note {
        game: made.game.clone(),
        whole: false,
        // Nothing else that may come there before the run is through is the app's.
        ours: own
            .map(|text| sha1_of(text))
            .into_iter()
            .chain((step != Step::Keep).then(|| sha1_of(&made.version_file)))
            .collect(),
        version: sha1_of(match (&theirs, &there) {
            (Some(_), Some(text)) => text,
            _ => &made.version_file,
        }),
        files,
    };
    record.write(notes, &made.id)?;

    for (at, (library, step)) in made.libraries.iter().zip(steps).enumerate() {
        if step == Step::Keep {
            continue;
        }
        going_on()?;
        let way = libraries.join(&library.path);
        let copy = |file: &mut File| io::copy(&mut File::open(&library.from)?, file).map(drop);
        if settle(minecraft, &way, &copy, &|to| judge(library, to))? {
            record.files[at] = Noted::of(&library.path, &minecraft.join(way))?;
        }
    }
    if step != Step::Keep {
        going_on()?;
        let write = |file: &mut File| file.write_all(&made.version_file);
        let judge = |to: &Path| {
            let Some(text) = text_at(to)? else {
                return Ok(Step::Lay);
            };
            if text != made.version_file && own == Some(&text) {
                return Ok(Step::Replace);
            }
            // Another's, which came first, such as the user's own install.
            match usable(&text) {
                Some(file) if satisfied(&file, made.all, minecraft, &planned)? => Ok(Step::Keep),
                _ => Err(Error::LoaderDiffers(version_at.clone())),
            }
        };
        if settle(minecraft, &version_file, &write, &judge)? {
            let stays = text_at(&minecraft.join(&version_file))?.unwrap_or_default();
            record.ours.clear();
            record.version = sha1_of(&stays);
        }
    }
    record.whole = true;
    record.write(notes, &made.id)?;
    Ok(LoaderVersion {
        id: made.id.clone(),
        version,
    })
}

/// Whether the libraries `file` names will be there, see [`VersionFile::named`];
/// `planned` tells of those that are to be laid.
fn satisfied(
    file: &VersionFile,
    all: bool,
    minecraft: &Path,
    planned: &HashMap<&Path, PathBuf>,
) -> Result<bool> {
    for listed in file.named(all)? {
        let at = match planned.get(listed.path.as_path()) {
            Some(at) => at.clone(),
            None => {
                let way = Path::new("libraries").join(&listed.path);
                no_link(minecraft, &way)?;
                minecraft.join(way)
            }
        };
        if !is_any(std::iter::once(&listed), &at)? {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Whether the file at `at` is one of those `listed` tells of.
fn is_any<'a>(listed: impl Iterator<Item = &'a Listed>, at: &Path) -> Result<bool> {
    for one in listed {
        if one.is_at(at).map_err(failed(at))? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Lays what `write` writes at `way`, where `judge` finds room or a broken file;
/// whether something that someone else has put there meanwhile stays instead. The new
/// file is ready beside before a broken one is moved.
pub(super) fn settle(
    minecraft: &Path,
    way: &Path,
    write: &dyn Fn(&mut File) -> io::Result<()>,
    judge: &dyn Fn(&Path) -> Result<Step>,
) -> Result<bool> {
    let to = minecraft.join(way);
    let folder = to.parent().expect("it is in a folder");
    std::fs::create_dir_all(folder).map_err(failed(folder))?;
    for _ in 0..TRIES {
        let step = judge(&to)?;
        if step == Step::Keep {
            return Ok(true);
        }
        let mut clear = || match step {
            Step::Replace => put_aside(minecraft, way),
            _ => Ok(()),
        };
        if publish_new(&to, write, &mut clear)? {
            return Ok(false);
        }
    }
    Err(mcsm_core::Error::ChangedOnDisk(to).into())
}

/// Puts what `write` writes at `to` if nothing is there, whole or not at all; whether
/// it did. `before` is called once the new file is written beside, right before it
/// takes its place.
pub(super) fn publish_new(
    to: &Path,
    write: &dyn Fn(&mut File) -> io::Result<()>,
    before: &mut dyn FnMut() -> Result<()>,
) -> Result<bool> {
    let folder = to.parent().expect("it is in a folder");
    let mut part = tempfile::NamedTempFile::new_in(folder).map_err(failed(folder))?;
    write(part.as_file_mut()).map_err(failed(to))?;
    before()?;
    let began = Instant::now();
    loop {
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

/// The first name beside the file at `way` that nothing has yet, for it to be moved
/// to when it is broken.
fn free_aside(minecraft: &Path, way: &Path) -> Result<PathBuf> {
    let name = way.file_name().unwrap_or_default();
    for number in 1..=ASIDES {
        let mut aside = name.to_owned();
        aside.push(ASIDE);
        if number > 1 {
            aside.push(format!("-{number}"));
        }
        let aside = way.with_file_name(aside);
        no_link(minecraft, &aside)?;
        let at = minecraft.join(&aside);
        match std::fs::symlink_metadata(&at) {
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(aside),
            Err(error) => return Err(failed(&at)(error).into()),
        }
    }
    Err(differs(&minecraft.join(way)))
}

/// Moves a broken file beside itself, over nothing.
fn put_aside(minecraft: &Path, way: &Path) -> Result<()> {
    let from = minecraft.join(way);
    let to = minecraft.join(free_aside(minecraft, way)?);
    match rename_new(&from, &to) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(failed(&from)(error).into()),
        _ => Ok(()),
    }
}

/// Renames a file in its folder, never over something that is there, which the
/// standard library does.
pub(crate) fn rename_new(from: &Path, to: &Path) -> io::Result<()> {
    // In its long form, so that a long way is no hindrance.
    let folder = std::fs::canonicalize(from.parent().expect("it is in a folder"))?;
    let wide = |file: &Path| -> Vec<u16> {
        let path = folder.join(file.file_name().unwrap_or_default());
        path.as_os_str().encode_wide().chain([0]).collect()
    };
    let (old, new) = (wide(from), wide(to));
    // SAFETY: both end in a zero and outlive the call.
    match unsafe { MoveFileExW(old.as_ptr(), new.as_ptr(), 0) } {
        0 => Err(io::Error::last_os_error()),
        _ => Ok(()),
    }
}

/// The file at `path` is there and cannot be used.
fn differs(path: &Path) -> Error {
    Error::LoaderDiffers(path.to_path_buf())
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
