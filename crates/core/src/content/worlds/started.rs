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
                for named in class_path(&server.dir.join(file)) {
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
            if let Some(bytes) = read(&server.dir.join(file))? {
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
    /// Takes down where `written`, a path from the server folder or a full one,
    /// is: as written, and where it leads.
    fn add(&mut self, written: &Path) {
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
        if let Ok(rest) = path.strip_prefix(self.dir) {
            self.places.push(folded(&self.root.join(rest)));
        }
        if let Ok(real) = std::fs::canonicalize(&path) {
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
                    let is_path = place.contains(['/', '\\']) || self.dir.join(place).is_file();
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
