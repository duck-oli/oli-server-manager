//! Whether a loader in the folder of the launcher is whole: by its version file, and
//! by what the app noted of the run that laid it. A link anywhere on the way there
//! is refused, as what is read or written through it is somewhere else.

use std::fs::File;
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};

use mcsm_core::store::{read_up_to, write_atomic};
use serde::{Deserialize, Serialize};
use sha1::{Digest, Sha1};

use super::version::{Listed, MAX_VERSION, VersionFile, inside};
use super::{Right, failed};
use crate::{Error, Result};

/// Far more than any note takes.
const MAX_NOTE: u64 = 4 << 20;

/// What a run has checked of a loader, written before its first file is laid.
#[derive(Serialize, Deserialize)]
pub(super) struct Note {
    pub game: String,
    /// Set when the run is through: until then it is gone through again.
    pub whole: bool,
    /// The SHA-1 of each version file that is the app's: the one of its own that was
    /// there when this was written, and the one it is about to lay. See
    /// [`Note::claims`].
    pub ours: Vec<String>,
    /// The SHA-1 of the version file the note is of.
    pub version: String,
    pub files: Vec<Noted>,
}

/// One file under `libraries`, as it was checked.
#[derive(Serialize, Deserialize)]
pub(super) struct Noted {
    /// With `/` between the names.
    path: String,
    size: u64,
    sha1: String,
}

impl Note {
    /// The note of the version `id` for `game`, if it says something while `there` is
    /// its version file: once another's has changed, the note is of what is no more.
    pub fn of(notes: &Path, id: &str, game: &str, there: Option<&[u8]>) -> Option<Note> {
        let note = Note::read(&Note::place(notes, id))?;
        let changed = there.is_some_and(|text| sha1_of(text) != note.version);
        let claimed = there.is_some_and(|text| note.claims(text));
        (note.game == game && (claimed || !changed)).then_some(note)
    }

    /// Whether `text` is a version file of the app's. After a run that is through, what
    /// is there is, also once it is changed. A run that is not through claims only the
    /// very files it names, also after a break: none of other bytes that someone else
    /// has put there since.
    pub fn claims(&self, text: &[u8]) -> bool {
        let sha1 = sha1_of(text);
        self.ours.iter().any(|ours| self.whole || *ours == sha1)
    }

    /// Every file that the note of a finished run names.
    pub fn all_whole_files(notes: &Path) -> Vec<Noted> {
        std::fs::read_dir(notes)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|entry| Note::read(&entry.path()))
            .filter(|note| note.whole)
            .flat_map(|note| note.files)
            .collect()
    }

    /// One that cannot be read is none.
    fn read(file: &Path) -> Option<Note> {
        let text = read_up_to(file, MAX_NOTE).ok()?;
        serde_json::from_slice(&text).ok()
    }

    pub fn write(&self, notes: &Path, id: &str) -> Result<()> {
        std::fs::create_dir_all(notes).map_err(failed(notes))?;
        let text = serde_json::to_vec(self).expect("it is texts and numbers");
        Ok(write_atomic(&Note::place(notes, id), &text)?)
    }

    fn place(notes: &Path, id: &str) -> PathBuf {
        notes.join(format!("{id}.json"))
    }
}

impl Noted {
    /// `path` from `libraries`, with what `file` holds.
    pub fn of(path: &Path, file: &Path) -> Result<Noted> {
        let (size, sha1) = hashed(file).map_err(failed(file))?;
        let names: Vec<_> = path
            .components()
            .map(|it| it.as_os_str().to_string_lossy())
            .collect();
        Ok(Noted {
            path: names.join("/"),
            size,
            sha1,
        })
    }

    pub fn listed(&self) -> Result<Listed> {
        Ok(Listed {
            path: inside(self.path.split('/'))?,
            sha1: Some(self.sha1.clone()),
            size: Some(self.size),
        })
    }
}

/// The size and the SHA-1 of a file.
fn hashed(file: &Path) -> io::Result<(u64, String)> {
    let mut file = File::open(file)?;
    let mut digest = Sha1::new();
    let mut buffer = vec![0u8; 64 * 1024];
    let mut size = 0;
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        digest.update(&buffer[..read]);
        size += read as u64;
    }
    Ok((size, sha1_text(&digest.finalize())))
}

pub(crate) fn sha1_of(bytes: &[u8]) -> String {
    sha1_text(&Sha1::digest(bytes))
}

fn sha1_text(digest: &[u8]) -> String {
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Refuses a link anywhere on the way from `root` to `relative` in it; `root` itself
/// may be one.
pub(super) fn no_link(root: &Path, relative: &Path) -> Result<()> {
    let mut at = root.to_path_buf();
    let mut first = "";
    for (depth, part) in relative.components().enumerate() {
        let Component::Normal(name) = part else {
            return Err(Error::BadLoader("a name leads elsewhere"));
        };
        if depth == 0 {
            first = name.to_str().unwrap_or_default();
        }
        at.push(name);
        match std::fs::symlink_metadata(&at) {
            Ok(found) if found.is_symlink() => {
                return Err(Error::Linked(match (first, depth) {
                    ("versions", 0) => "versions",
                    ("libraries", 0) => "libraries",
                    ("versions", _) => "a folder or a file under versions",
                    _ => "a folder or a file under libraries",
                }));
            }
            Ok(_) => {}
            // Nothing below it is there either.
            Err(error) if error.kind() == io::ErrorKind::NotFound => break,
            Err(error) => return Err(failed(&at)(error).into()),
        }
    }
    Ok(())
}

/// Where the version file of `id` is, from the folder of the launcher.
pub(super) fn version_path(id: &str) -> PathBuf {
    Path::new("versions").join(id).join(format!("{id}.json"))
}

/// The text of the version file at `path`, if something is there. One too large to be
/// used reads as empty, which no version file is.
pub(super) fn text_at(path: &Path) -> Result<Option<Vec<u8>>> {
    match read_up_to(path, MAX_VERSION) {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) if error.kind() == io::ErrorKind::FileTooLarge => Ok(Some(Vec::new())),
        Err(error) => Err(failed(path)(error).into()),
    }
}

/// Whether the version `id` in the folder of the launcher is whole: its file can be
/// that of this game and the libraries it names are there. Where the app has noted a
/// run, that run is through, and the version file and every file of it are as noted.
/// With `all` not set, the libraries the launcher can fetch by itself are left to it.
/// Tells of a whole one which files were read and are right.
///
/// A version file that cannot be one of a loader, and is not one the app laid, is the
/// user's to see to: [`Error::LoaderDiffers`].
pub(super) fn is_whole(
    minecraft: &Path,
    notes: &Path,
    id: &str,
    game: &str,
    all: bool,
) -> Result<Option<Right>> {
    let version = version_path(id);
    no_link(minecraft, &version)?;
    if all {
        no_link(minecraft, Path::new("libraries"))?;
    }
    let Some(text) = text_at(&minecraft.join(&version))? else {
        return Ok(None);
    };
    let note = Note::of(notes, id, game, Some(&text));
    let Some(file) = VersionFile::usable(&text, id, game) else {
        return match note {
            Some(note) if note.claims(&text) => Ok(None),
            _ => Err(Error::LoaderDiffers(minecraft.join(&version))),
        };
    };
    let mut files = file.named(all)?;
    if let Some(note) = note {
        if !note.whole || note.version != sha1_of(&text) {
            return Ok(None);
        }
        for noted in &note.files {
            files.push(noted.listed()?);
        }
    }
    // Every way is looked at before any file is judged.
    let libraries = Path::new("libraries");
    for listed in &files {
        no_link(minecraft, &libraries.join(&listed.path))?;
    }
    let mut right = Right::new();
    for listed in &files {
        let way = libraries.join(&listed.path);
        let at = minecraft.join(&way);
        // The version file and the note can both name it.
        let is_read = |sha1: &String| right.get(&way) == Some(sha1);
        let is_it = match listed.sha1.as_ref().is_some_and(is_read) {
            true => listed.is_as_large(&at),
            false => listed.is_at(&at),
        };
        if !is_it.map_err(failed(&at))? {
            return Ok(None);
        }
        if let Some(sha1) = &listed.sha1 {
            right.insert(way, sha1.clone());
        }
    }
    Ok(Some(right))
}
