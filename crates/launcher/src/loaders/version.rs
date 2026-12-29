//! What is read of a loader's version file, and of the list an installer carries.

use std::collections::HashMap;
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};

use mcsm_core::http::Hash;
use mcsm_link::is_file_name;
use serde::Deserialize;
use serde_json::Value;

use crate::count::{Does, count};
use crate::{Error, Result};

/// Far more than any version file takes.
pub(crate) const MAX_VERSION: u64 = 16 << 20;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct VersionFile {
    pub id: String,
    /// The version of the game it is built on.
    pub inherits_from: String,
    main_class: Option<String>,
    #[serde(default)]
    pub libraries: Vec<Library>,
}

#[derive(Deserialize)]
pub(super) struct Library {
    pub name: String,
    /// Where it is fetched from, for one that has no `downloads`.
    pub url: Option<String>,
    pub downloads: Option<Downloads>,
    /// Some libraries are only for some systems.
    pub rules: Option<Value>,
}

#[derive(Deserialize)]
pub(super) struct Downloads {
    artifact: Option<Artifact>,
    /// The files of one system each, of a library with code of its own for it.
    #[serde(default)]
    classifiers: HashMap<String, Artifact>,
}

#[derive(Deserialize)]
struct Artifact {
    path: String,
    sha1: Option<String>,
    size: Option<u64>,
}

impl VersionFile {
    /// Whether it can be the file of `id` for `game`: a version with a main class and
    /// libraries, none of which leads out of `libraries`, also those that are only
    /// for some systems.
    pub fn check(&self, id: &str, game: &str) -> Result<()> {
        if self.id != id || self.inherits_from != game {
            return Err(Error::BadLoader("its version file is of another version"));
        }
        let starts = self.main_class.as_ref().is_some_and(|it| !it.is_empty());
        if !starts || self.libraries.is_empty() {
            return Err(Error::BadLoader(
                "its version file has no main class or no libraries",
            ));
        }
        for library in &self.libraries {
            maven_path(&library.name)?;
            if let Some(downloads) = &library.downloads {
                for file in downloads
                    .artifact
                    .iter()
                    .chain(downloads.classifiers.values())
                {
                    inside(file.path.split('/'))?;
                }
            }
        }
        Ok(())
    }

    /// The file of `text`, if it can be that of `id` for `game`.
    pub fn usable(text: &[u8], id: &str, game: &str) -> Option<VersionFile> {
        let file: VersionFile = serde_json::from_slice(text).ok()?;
        file.check(id, game).ok()?;
        Some(file)
    }

    /// The files its libraries name, but those that are only for some systems. With
    /// `all` not set, also but those the game's own part fetches.
    pub fn named(&self, all: bool) -> Result<Vec<Listed>> {
        self.libraries
            .iter()
            .filter(|library| library.rules.is_none() && (all || library.url.is_none()))
            .filter_map(|library| library.file().transpose())
            .collect()
    }
}

/// A file that a list of libraries names, and what is said of it.
pub(super) struct Listed {
    /// From `libraries`.
    pub path: PathBuf,
    pub sha1: Option<String>,
    pub size: Option<u64>,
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
    /// Whether the file at `at` is the one that is named. One that is there and cannot
    /// be read is neither: that is an error.
    pub fn is_at(&self, at: &Path) -> io::Result<bool> {
        if !self.is_as_large(at)? {
            return Ok(false);
        }
        match &self.sha1 {
            Some(sha1) => {
                count(Does::Reads, at);
                Hash::Sha1(sha1.clone()).matches(File::open(at)?)
            }
            None => Ok(true),
        }
    }

    /// Whether a file of its size is at `at`.
    pub fn is_as_large(&self, at: &Path) -> io::Result<bool> {
        match at.metadata() {
            Ok(found) => Ok(found.is_file() && self.size.is_none_or(|size| size == found.len())),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error),
        }
    }
}

pub(super) fn has_sha1(file: &Path, sha1: &str) -> bool {
    File::open(file)
        .and_then(|file| Hash::Sha1(sha1.to_owned()).matches(file))
        .unwrap_or(false)
}

/// The way these names lead, each one a file or a folder of its own.
pub(crate) fn inside<'a>(names: impl Iterator<Item = &'a str>) -> Result<PathBuf> {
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
pub(crate) fn maven_path(name: &str) -> Result<PathBuf> {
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
