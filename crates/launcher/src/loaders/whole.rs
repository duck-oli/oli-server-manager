//! Whether a loader in the folder of the launcher is whole: by its version file, and
//! by what the app noted of the run that made it. A link anywhere on the way there
//! is refused, as what is read or written through it is somewhere else.

use std::fs::File;
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};

use mcsm_core::store::{read_up_to, write_atomic};
use serde::{Deserialize, Serialize};
use sha1::{Digest, Sha1};

use super::failed;
use super::version::{Listed, MAX_VERSION, VersionFile, inside};
use crate::{Error, Result};

/// Far more than any note takes.
const MAX_NOTE: u64 = 4 << 20;

/// What a finished run has checked of a loader.
#[derive(Serialize, Deserialize)]
pub(super) struct Note {
    pub game: String,
    /// The SHA-1 of the version file, if it is the one that was laid: another's stays
    /// another's.
    pub version: Option<String>,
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
    /// The note of the version `id`. One that cannot be read is none.
    pub fn read(notes: &Path, id: &str) -> Option<Note> {
        let text = read_up_to(&Note::place(notes, id), MAX_NOTE).ok()?;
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

pub(super) fn sha1_of(bytes: &[u8]) -> String {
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

/// Whether the version `id` in the folder of the launcher is whole: its file can be
/// that of this game, the libraries it names are there, and so is every file noted of
/// the run that made it. With `all` not set, the libraries the launcher can fetch by
/// itself are left to it.
///
/// A version file that cannot be one of a loader, and is not one the app laid, is the
/// user's to see to: [`Error::LoaderDiffers`].
pub(super) fn is_whole(
    minecraft: &Path,
    notes: &Path,
    id: &str,
    game: &str,
    all: bool,
) -> Result<bool> {
    let version = version_path(id);
    no_link(minecraft, &version)?;
    if all {
        no_link(minecraft, Path::new("libraries"))?;
    }
    let note = Note::read(notes, id).filter(|note| note.game == game);
    let path = minecraft.join(&version);
    let text = match read_up_to(&path, MAX_VERSION) {
        Ok(text) => Some(text),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) if error.kind() == io::ErrorKind::FileTooLarge => None,
        Err(error) => return Err(failed(&path)(error).into()),
    };
    let Some(file) = text.and_then(|text| VersionFile::usable(&text, id, game)) else {
        return match note.and_then(|note| note.version) {
            Some(_) => Ok(false),
            None => Err(Error::LoaderDiffers(format!("{id}.json"))),
        };
    };
    let mut files = file.named(all)?;
    for noted in note.iter().flat_map(|note| &note.files) {
        files.push(noted.listed()?);
    }
    // Every way is looked at before any file is judged.
    let libraries = Path::new("libraries");
    for listed in &files {
        no_link(minecraft, &libraries.join(&listed.path))?;
    }
    let libraries = minecraft.join(libraries);
    Ok(files
        .iter()
        .all(|listed| listed.is_at(&libraries.join(&listed.path))))
}
