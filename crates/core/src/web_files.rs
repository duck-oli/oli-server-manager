//! Files that are downloaded in the browser, as from CurseForge, which the app
//! cannot ask itself: what has come into the downloads folder since it began to
//! look, and the page a file was downloaded from.
//!
//! The folder is the user's own. Of it, only jars, zips and modpacks are looked
//! at: their names, their sizes and what Windows noted of where they came from.
//! None of that is logged, and of what is not put into a server none is kept
//! once the screen that asked is left.

use std::cmp::Reverse;
use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use reqwest::Url;
use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_DELETE, FILE_SHARE_READ};
use windows_sys::Win32::UI::Shell::FOLDERID_Downloads;

use crate::{Error, Result};

/// What a mod, plugin, data pack, world or modpack is downloaded as. A download
/// that is under way has another ending, such as `.crdownload` or `.part`.
const ENDINGS: [&str; 3] = [".jar", ".zip", ".mrpack"];

/// How an address of CurseForge begins.
const CURSEFORGE: [&str; 2] = ["https://www.curseforge.com/", "https://curseforge.com/"];

/// The longest address that is noted, and how much is read of what Windows
/// keeps of a download: a few lines.
const MAX_PAGE: usize = 2000;
const MAX_STREAM: u64 = 16 * 1024;

/// A file that was downloaded while the folder was watched.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebFile {
    pub path: PathBuf,
    pub name: String,
    pub size: u64,
    /// The page of CurseForge it was downloaded from, if Windows was told.
    pub page: Option<String>,
}

/// Where Windows has the user's downloads.
pub fn downloads_folder() -> Option<PathBuf> {
    crate::paths::known_folder(&FOLDERID_Downloads)
}

/// The watching of a folder for what comes into it. It only looks when asked,
/// and ends when it is dropped.
pub struct Watching {
    folder: PathBuf,
    /// The names that were there at the start, and are there still.
    old: HashSet<String>,
    new: HashMap<String, New>,
    /// Counts the files that were found whole, for their order.
    whole: u64,
}

/// A file that has come since.
struct New {
    /// As it was at the last look.
    size: u64,
    /// Once it is whole: its number, and the page it is from.
    whole: Option<(u64, Option<String>)>,
}

impl Watching {
    /// Begins to watch: what is in the folder now is never shown.
    pub fn begin(folder: &Path) -> Result<Watching> {
        let old = listed(folder).map_err(|source| Error::Io {
            path: folder.to_path_buf(),
            source,
        })?;
        Ok(Watching {
            folder: folder.to_path_buf(),
            old,
            new: HashMap::new(),
            whole: 0,
        })
    }

    /// The files that have come since and are whole, the last one first. One is
    /// whole once it has had the same size twice in a row and nobody writes
    /// into it, so this is asked about once a second. Reads the disk, which can
    /// take a while.
    pub fn new_ones(&mut self) -> Vec<WebFile> {
        // A look that fails, as of a drive that is busy, takes nothing back.
        if let Ok(there) = listed(&self.folder) {
            self.note(there);
        }
        let mut found: Vec<(u64, WebFile)> = self
            .new
            .iter()
            .filter_map(|(name, new)| {
                let (number, page) = new.whole.clone()?;
                let file = WebFile {
                    path: self.folder.join(name),
                    name: name.clone(),
                    size: new.size,
                    page,
                };
                Some((number, file))
            })
            .collect();
        found.sort_by_key(|(number, _)| Reverse(*number));
        found.into_iter().map(|(_, file)| file).collect()
    }

    /// Notes what has become of the files of the folder, which has these now.
    fn note(&mut self, there: HashSet<String>) {
        // What is gone and comes again is new.
        self.old.retain(|name| there.contains(name));
        self.new.retain(|name, _| there.contains(name));
        for name in there {
            if self.old.contains(&name) {
                continue;
            }
            let path = self.folder.join(&name);
            // Asked of the file: the folder can be behind with a size.
            let Ok(meta) = fs::symlink_metadata(&path) else {
                self.new.remove(&name);
                continue;
            };
            let size = meta.len();
            match self.new.entry(name) {
                Entry::Vacant(at) => {
                    at.insert(New { size, whole: None });
                }
                Entry::Occupied(mut at) => {
                    let new = at.get_mut();
                    if new.size != size {
                        *new = New { size, whole: None };
                    } else if new.whole.is_none() && size > 0 && opens(&path) {
                        // Nothing in it is one that only holds the place, as
                        // Firefox does while it writes another file.
                        self.whole += 1;
                        new.whole = Some((self.whole, came_from(&path)));
                    }
                }
            }
        }
    }
}

/// The names of the files in the folder that can be downloads of what a server
/// takes. No other name is kept, and no folder below it is looked into.
fn listed(folder: &Path) -> io::Result<HashSet<String>> {
    let mut names = HashSet::new();
    for entry in fs::read_dir(folder)? {
        let entry = entry?;
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        let lower = name.to_ascii_lowercase();
        if ENDINGS.iter().any(|ending| lower.ends_with(ending)) && entry.file_type()?.is_file() {
            names.insert(name);
        }
    }
    Ok(names)
}

/// Whether it can be read while nobody is let write: a program that still
/// writes into it has it open for that.
fn opens(file: &Path) -> bool {
    OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_DELETE)
        .open(file)
        .is_ok()
}

/// The page of CurseForge a file was downloaded from, as far as Windows was
/// told: the browser writes it beside the file, in its stream
/// `Zone.Identifier`. That is text like any that comes from outside.
pub fn came_from(file: &Path) -> Option<String> {
    let mut stream = file.as_os_str().to_owned();
    stream.push(":Zone.Identifier");
    let mut bytes = Vec::new();
    let mut read = File::open(stream).ok()?.take(MAX_STREAM);
    read.read_to_end(&mut bytes).ok()?;
    let text = String::from_utf8_lossy(&bytes);
    // The page that led to the file, or else where the file itself was.
    ["ReferrerUrl=", "HostUrl="].iter().find_map(|key| {
        let address = text.lines().find_map(|line| line.strip_prefix(key))?;
        curseforge_page(address.trim_end_matches(['\0', ' ']))
    })
}

/// The address as it is noted, and opened: only a page of CurseForge, without
/// what it was asked with, and written so that nothing in it is more than a
/// part of an address.
pub(crate) fn curseforge_page(address: &str) -> Option<String> {
    if !CURSEFORGE.iter().any(|start| address.starts_with(start)) {
        return None;
    }
    let mut url = Url::parse(address).ok()?;
    url.set_query(None);
    url.set_fragment(None);
    // The front page is no page of a file, and a browser says no more than that
    // of one that another site sends.
    (url.path() != "/" && url.as_str().len() <= MAX_PAGE).then(|| url.into())
}
