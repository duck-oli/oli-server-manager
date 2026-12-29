//! What a server is started from. A folder right in the server folder that holds
//! any of it is no world: once it is gone with a world, the server cannot start.

use std::fs::File;
use std::io::{ErrorKind, Read};
use std::path::{Component, Path, PathBuf};

use zip::ZipArchive;

use crate::Result;
use crate::config::Properties;
use crate::files::handles::failed;
use crate::import::{claims_too_many, manifest};
use crate::java::arg_file_words;
use crate::model::{JavaChoice, LaunchSpec, Server};
use crate::run::{arg_files, split_args};
use crate::store::read_up_to;

/// The longest file of arguments, or of a launcher, that is read.
const MAX_TEXT: u64 = 1024 * 1024;
/// What Fabric and Quilt read beside their jar to learn which jar is the game.
const LAUNCHER_SETTINGS: [&str; 2] = [
    "fabric-server-launcher.properties",
    "quilt-server-launcher.properties",
];
/// The options whose value is a list of places that Java loads from.
const LISTS: [&str; 6] = [
    "-cp",
    "-classpath",
    "--class-path",
    "-p",
    "--module-path",
    "--upgrade-module-path",
];
/// The options that name what is loaded in the same word, and end it with `=`.
const AGENTS: [&str; 3] = ["-javaagent:", "-agentpath:", "-Xbootclasspath/a:"];

/// The places of what a server is started from, each as it is written and as it
/// really is, in small letters.
pub(super) struct StartedFrom(Vec<Vec<String>>);

impl StartedFrom {
    /// `root` is the server folder as it really is.
    pub(super) fn of(server: &Server, root: &Path) -> Result<StartedFrom> {
        let mut found = Found {
            dir: &server.dir,
            root,
            places: Vec::new(),
        };
        let config = &server.config;
        // Options that cannot be told apart keep the server off by themselves.
        let own = split_args(&config.jvm_args).unwrap_or_default();
        found.words(&own);
        let mut files: Vec<&str> = arg_files(&own).collect();
        match &config.launch {
            LaunchSpec::Jar { file } => {
                found.add(Path::new(file));
                let jar = found.within(Path::new(file));
                for named in jar
                    .map(|at| class_path(&server.dir.join(at)))
                    .unwrap_or_default()
                {
                    // From the folder of the jar, not from that of the server.
                    let beside = Path::new(file).parent().unwrap_or(Path::new(""));
                    found.add(&beside.join(named));
                }
                for settings in LAUNCHER_SETTINGS {
                    let Some(bytes) = read(&server.dir.join(settings))? else {
                        continue;
                    };
                    if let Some(jar) = Properties::parse(&bytes).get("serverJar") {
                        found.add(Path::new(jar));
                    }
                }
            }
            LaunchSpec::ArgFiles { files: named } => {
                files.extend(named.iter().map(String::as_str));
            }
        }
        for file in files {
            found.add(Path::new(file));
            let Some(at) = found.within(Path::new(file)) else {
                continue;
            };
            if let Some(bytes) = read(&server.dir.join(at))? {
                found.words(&arg_file_words(&String::from_utf8_lossy(&bytes)));
            }
        }
        if let JavaChoice::Custom { path } = &config.java {
            found.add(path);
        }
        Ok(StartedFrom(found.places))
    }

    /// Whether `folder`, as it really is, holds any of it or is one of it.
    pub(super) fn is_in(&self, folder: &Path) -> bool {
        let folder = folded(folder);
        self.0.iter().any(|place| place.starts_with(&folder))
    }
}

struct Found<'a> {
    dir: &'a Path,
    root: &'a Path,
    places: Vec<Vec<String>>,
}

impl Found<'_> {
    /// Where `written`, a path from the server folder or a full one, lies in it,
    /// if it is written as lying in it. Only such a one is looked at on the disk:
    /// what a file of the folder names may be on another computer, which would be
    /// told who asks.
    fn within(&self, written: &Path) -> Option<PathBuf> {
        let mut path = PathBuf::new();
        // `..` is taken as Windows takes it, before any link is followed.
        for part in self.dir.join(written).components() {
            match part {
                Component::CurDir => {}
                Component::ParentDir => {
                    path.pop();
                }
                part => path.push(part),
            }
        }
        // Also as it is written without the long prefix.
        let root = self.root.to_string_lossy();
        let root = Path::new(root.strip_prefix(r"\\?\").unwrap_or(&root));
        let names = folded(&path);
        [self.dir, root].into_iter().find_map(|base| {
            let base = folded(base);
            let rest = path.components().skip(base.len());
            names.starts_with(&base).then(|| rest.collect())
        })
    }

    /// Takes down where `written` is: as written, and where it leads.
    fn add(&mut self, written: &Path) {
        let Some(rest) = self.within(written) else {
            return;
        };
        self.places.push(folded(&self.root.join(&rest)));
        if let Ok(real) = std::fs::canonicalize(self.dir.join(rest)) {
            self.places.push(folded(&real));
        }
    }

    /// Takes down what the words of a command line name.
    fn words(&mut self, words: &[String]) {
        let mut before = "";
        for word in words {
            if LISTS.contains(&before) {
                for place in word.split(';').filter(|place| !place.is_empty()) {
                    self.add(Path::new(place));
                }
            } else if let Some(agent) = AGENTS.iter().find_map(|with| word.strip_prefix(with)) {
                let named = agent.split('=').next().unwrap_or(agent);
                for place in named.split(';') {
                    self.add(Path::new(place));
                }
            } else {
                for place in word.split([';', '=']) {
                    // A word alone that only happens to be the name of a folder
                    // names no place.
                    let is_path = place.contains(['/', '\\'])
                        || self
                            .within(Path::new(place))
                            .is_some_and(|at| self.dir.join(at).is_file());
                    if !place.is_empty() && is_path {
                        self.add(Path::new(place));
                    }
                }
            }
            before = word;
        }
    }
}

/// The names of a path in small letters, as Windows takes a name in any.
fn folded(path: &Path) -> Vec<String> {
    path.components()
        .map(|part| part.as_os_str().to_string_lossy().to_lowercase())
        .collect()
}

/// What a file says, if it is there and not too long to be one that is read.
fn read(path: &Path) -> Result<Option<Vec<u8>>> {
    if !path.is_file() {
        return Ok(None);
    }
    match read_up_to(path, MAX_TEXT) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::FileTooLarge) => {
            Ok(None)
        }
        // What it names is not known then, so no folder is said to be free of it.
        Err(error) => Err(failed(path, error)),
    }
}

/// What the manifest of a jar has Java load beside it: paths from its folder.
/// Nothing for what cannot be read as a jar, which keeps the server off too.
fn class_path(jar: &Path) -> Vec<String> {
    let text = || -> Option<String> {
        let file = File::open(jar).ok()?;
        let length = file.metadata().ok()?.len();
        if claims_too_many(&file, length).ok()? {
            return None;
        }
        let mut archive = ZipArchive::new(file).ok()?;
        let entry = archive.by_name("META-INF/MANIFEST.MF").ok()?;
        let mut text = String::new();
        entry.take(MAX_TEXT).read_to_string(&mut text).ok()?;
        Some(text)
    };
    let Some(text) = text() else {
        return Vec::new();
    };
    let named = manifest(&text).remove("Class-Path").unwrap_or_default();
    named
        .split_whitespace()
        .map(|url| url.strip_prefix("file:").unwrap_or(url).replace("%20", " "))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a folder of somebody else's names may be on another computer, and
    /// to look at it there tells that computer who asks.
    #[test]
    fn only_what_is_written_as_lying_in_the_server_folder_is_looked_at() {
        let dir = Path::new(r"C:\servers\oak");
        let root = Path::new(r"\\?\D:\real\oak");
        let found = Found {
            dir,
            root,
            places: Vec::new(),
        };
        let within = |written: &str| found.within(Path::new(written));

        for (written, rest) in [
            ("lib/a.jar", r"lib\a.jar"),
            (r".\lib\..\jre", "jre"),
            (r"c:\Servers\OAK\lib", "lib"),
            // As it really is.
            (r"D:\real\oak\lib", "lib"),
        ] {
            assert_eq!(within(written), Some(PathBuf::from(rest)), "{written}");
        }
        for written in [
            r"\\elsewhere\share\a.jar",
            r"\\?\UNC\elsewhere\share\a.jar",
            r"\\.\pipe\a",
            r"C:\servers\oaks\a.jar",
            r"C:\Windows\a.jar",
            r"..\..\a.jar",
        ] {
            assert_eq!(within(written), None, "{written}");
        }
    }
}
