//! What is read of a loader's version file, and of the list an installer carries.

use std::fs::File;
use std::path::{Path, PathBuf};

use mcsm_core::http::Hash;
use mcsm_core::store::read_up_to;
use mcsm_link::is_file_name;
use serde::Deserialize;
use serde_json::Value;

use crate::{Error, Result};

/// Far more than any version file takes.
pub(super) const MAX_VERSION: u64 = 16 << 20;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct VersionFile {
    pub id: String,
    /// The version of the game it is built on.
    pub inherits_from: String,
    #[serde(default)]
    pub libraries: Vec<Library>,
}

#[derive(Deserialize)]
pub(super) struct Library {
    pub name: String,
    /// Where the official launcher fetches it, for one that has no `downloads`.
    pub url: Option<String>,
    pub downloads: Option<Downloads>,
    /// Some libraries are only for some systems.
    pub rules: Option<Value>,
}

#[derive(Deserialize)]
pub(super) struct Downloads {
    artifact: Option<Artifact>,
}

#[derive(Deserialize)]
struct Artifact {
    path: String,
    sha1: Option<String>,
    size: Option<u64>,
}

/// A file that a list of libraries names, and what is said of it.
pub(super) struct Listed {
    /// From `libraries`.
    pub path: PathBuf,
    sha1: Option<String>,
    size: Option<u64>,
}

impl Library {
    /// Its file, `None` for one that has none of its own. A name that leads out of
    /// `libraries` is none of a loader's.
    pub fn file(&self) -> Result<Option<Listed>> {
        let listed = match &self.downloads {
            Some(downloads) => match &downloads.artifact {
                Some(artifact) => Listed {
                    path: inside(artifact.path.split('/'))?,
                    sha1: artifact.sha1.clone().filter(|sha1| !sha1.is_empty()),
                    size: artifact.size,
                },
                None => return Ok(None),
            },
            None => Listed {
                path: maven_path(&self.name)?,
                sha1: None,
                size: None,
            },
        };
        Ok(Some(listed))
    }
}

impl Listed {
    /// Whether the file at `at` is the one that is named.
    pub fn is_at(&self, at: &Path) -> bool {
        let Ok(found) = at.metadata() else {
            return false;
        };
        if !found.is_file() || self.size.is_some_and(|size| size != found.len()) {
            return false;
        }
        match &self.sha1 {
            Some(sha1) => has_sha1(at, sha1),
            None => true,
        }
    }
}

pub(super) fn has_sha1(file: &Path, sha1: &str) -> bool {
    File::open(file)
        .and_then(|file| Hash::Sha1(sha1.to_owned()).matches(file))
        .unwrap_or(false)
}

/// The way these names lead, each one a file or a folder of its own.
fn inside<'a>(names: impl Iterator<Item = &'a str>) -> Result<PathBuf> {
    let mut path = PathBuf::new();
    for name in names {
        if !is_file_name(name) {
            return Err(Error::BadLoader(
                "a library has a name that leads elsewhere",
            ));
        }
        path.push(name);
    }
    Ok(path)
}

/// Where Maven keeps what is named `group:artifact:version[:classifier][@extension]`.
pub(super) fn maven_path(name: &str) -> Result<PathBuf> {
    let (name, extension) = name.split_once('@').unwrap_or((name, "jar"));
    let parts: Vec<&str> = name.split(':').collect();
    let (group, artifact, version, classifier) = match parts[..] {
        [group, artifact, version] => (group, artifact, version, None),
        [group, artifact, version, classifier] => (group, artifact, version, Some(classifier)),
        _ => return Err(Error::BadLoader("a library has a name of no known form")),
    };
    let classifier = classifier.map(|it| format!("-{it}")).unwrap_or_default();
    let file = format!("{artifact}-{version}{classifier}.{extension}");
    inside(group.split('.').chain([artifact, version, &file]))
}

/// Whether the version `id` in the folder of the launcher is whole: its file is that
/// of this game, and the libraries it names are there. With `all` not set, one the
/// launcher can fetch by itself is left to it.
pub(super) fn is_whole(minecraft: &Path, id: &str, game: &str, all: bool) -> bool {
    let path = minecraft
        .join("versions")
        .join(id)
        .join(format!("{id}.json"));
    let file = read_up_to(&path, MAX_VERSION)
        .ok()
        .and_then(|text| serde_json::from_slice::<VersionFile>(&text).ok());
    let Some(file) = file else {
        return false;
    };
    let libraries = minecraft.join("libraries");
    file.id == id
        && file.inherits_from == game
        && file
            .libraries
            .iter()
            .filter(|library| library.rules.is_none() && (all || library.url.is_none()))
            .all(|library| match library.file() {
                Ok(Some(listed)) => listed.is_at(&libraries.join(&listed.path)),
                Ok(None) => true,
                Err(_) => false,
            })
}
