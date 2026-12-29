//! Files that are downloaded in the browser, as from CurseForge, which the app
//! cannot ask itself: what has come into the downloads folder since it began to
//! look, whether a file was downloaded from CurseForge, and from what page.
//!
//! The folder is the user's own. Of it, only jars, zips and modpacks are looked
//! at: their names, their sizes and what Windows noted of where they came from.
//! None of that is logged, and of what is not put into a server none is kept
//! once the screen that asked is left.

use std::cmp::Reverse;
use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use reqwest::Url;
use tokio::sync::watch;
use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_DELETE, FILE_SHARE_READ};
use windows_sys::Win32::UI::Shell::FOLDERID_Downloads;

use crate::{Error, Result};

/// What a mod, plugin, data pack, world or modpack is downloaded as. A download
/// that is under way has another ending, such as `.crdownload` or `.part`.
const ENDINGS: [&str; 3] = [".jar", ".zip", ".mrpack"];

/// How an address of CurseForge begins.
const CURSEFORGE: [&str; 2] = ["https://www.curseforge.com/", "https://curseforge.com/"];

/// The hosts of the pages of CurseForge, and the one under which its files lie:
/// a browser says no more of where a file of another site came from than the
/// front page of that site and the address of the file.
const CURSEFORGE_PAGES: [&str; 2] = ["www.curseforge.com", "curseforge.com"];
const CURSEFORGE_FILES: &str = "forgecdn.net";

/// The longest address that is noted, and how much is read of what Windows
/// keeps of a download: a few lines.
const MAX_PAGE: usize = 2000;
const MAX_STREAM: u64 = 16 * 1024;
/// How often the downloads folder is looked at while it is watched.
pub const LOOK: Duration = Duration::from_secs(1);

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
    /// The files that were there at the start, and are there still as they were.
    old: Listed,
    new: HashMap<String, New>,
    /// Counts the files that were found whole, for their order.
    whole: u64,
}

/// A file that has come since.
struct New {
    /// As it was at the last look.
    stamp: Stamp,
    /// Once it is whole: its number, and the page it is from.
    whole: Option<(u64, Option<String>)>,
}

impl Watching {
    /// Begins to watch: what is in the folder now is never shown.
    pub fn begin(folder: &Path) -> Result<Watching> {
        let there = listed(folder).map_err(|source| Error::Io {
            path: folder.to_path_buf(),
            source,
        })?;
        Ok(Watching::among(folder, &there))
    }

    /// The same for who has walked through the folder already, see [`listed`]: what
    /// it had then is never shown.
    pub fn among(folder: &Path, there: &Listed) -> Watching {
        Watching {
            folder: folder.to_path_buf(),
            old: there.clone(),
            new: HashMap::new(),
            whole: 0,
        }
    }

    /// The files that have come since and are whole, the last one first. One is
    /// whole once it has had the same size twice in a row and nobody writes
    /// into it, so this is asked about once a second. Reads the disk, which can
    /// take a while.
    pub fn new_ones(&mut self) -> Vec<WebFile> {
        self.new_among(listed(&self.folder).ok().as_ref())
    }

    /// The same for who has walked through the folder already: `there` is what it has
    /// now, `None` if it could not be told. So one walk serves all who watch it.
    pub fn new_among(&mut self, there: Option<&Listed>) -> Vec<WebFile> {
        // A look that fails, as of a drive that is busy, takes nothing back.
        if let Some(there) = there {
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
                    size: new.stamp.size,
                    page,
                };
                Some((number, file))
            })
            .collect();
        found.sort_by_key(|(number, _)| Reverse(*number));
        found.into_iter().map(|(_, file)| file).collect()
    }

    /// How a file that has come was at the last look, by which it is told from one
    /// that takes its name later.
    pub fn stamp(&self, name: &str) -> Option<Stamp> {
        self.new.get(name).map(|new| new.stamp)
    }

    /// Notes what has become of the files of the folder, which has these now.
    fn note(&mut self, there: &Listed) {
        // What is gone and comes again is new, and so is what takes the place of one.
        self.old.retain(|name, was| there.get(name) == Some(was));
        self.new.retain(|name, _| there.contains_key(name));
        for name in there.keys() {
            if self.old.contains_key(name) {
                continue;
            }
            let path = self.folder.join(name);
            // Asked of the file: the folder can be behind with a size.
            let Ok(meta) = fs::symlink_metadata(&path) else {
                self.new.remove(name);
                continue;
            };
            let stamp = Stamp::of(&meta);
            match self.new.entry(name.clone()) {
                Entry::Vacant(at) => {
                    at.insert(New { stamp, whole: None });
                }
                Entry::Occupied(mut at) => {
                    let new = at.get_mut();
                    if new.stamp != stamp {
                        *new = New { stamp, whole: None };
                    } else if new.whole.is_none() && stamp.size > 0 && opens(&path) {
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

/// By this a file is told from another that has taken its name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stamp {
    size: u64,
    written: Option<SystemTime>,
}

impl Stamp {
    fn of(meta: &fs::Metadata) -> Stamp {
        Stamp {
            size: meta.len(),
            written: meta.modified().ok(),
        }
    }
}

/// The files of a folder by their names, see [`listed`].
pub type Listed = HashMap<String, Stamp>;

/// The files in the folder that can be downloads of what a server takes. No other
/// is kept, and no folder below it is looked into. Reads the disk, which can take
/// a while; of each file no more is asked than the folder tells of it.
pub fn listed(folder: &Path) -> io::Result<Listed> {
    let mut files = HashMap::new();
    for entry in fs::read_dir(folder)? {
        let entry = entry?;
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        let lower = name.to_ascii_lowercase();
        if ENDINGS.iter().any(|ending| lower.ends_with(ending)) {
            let meta = entry.metadata()?;
            if meta.is_file() {
                files.insert(name, Stamp::of(&meta));
            }
        }
    }
    Ok(files)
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

/// What Windows was told of where a file was downloaded from, as far as that is
/// CurseForge.
#[derive(Debug, Default)]
pub(crate) struct Origin {
    /// It was downloaded from there.
    pub(crate) curseforge: bool,
    /// The page of it there, if so much was told.
    pub(crate) page: Option<String>,
}

/// The page of CurseForge a file was downloaded from, if Windows was told.
pub fn came_from(file: &Path) -> Option<String> {
    origin(file).page
}

/// What the browser wrote beside a file, in its stream `Zone.Identifier`. That
/// is text like any that comes from outside.
pub(crate) fn origin(file: &Path) -> Origin {
    let mut stream = file.as_os_str().to_owned();
    stream.push(":Zone.Identifier");
    let mut bytes = Vec::new();
    let read = File::open(stream).and_then(|read| read.take(MAX_STREAM).read_to_end(&mut bytes));
    if read.is_err() {
        return Origin::default();
    }
    let text = String::from_utf8_lossy(&bytes);
    let address = |key| {
        let address = text.lines().find_map(|line| line.strip_prefix(key))?;
        Some(address.trim_end_matches(['\0', ' ']))
    };
    // The page that led to the file, and where the file itself was.
    let (referrer, host) = (address("ReferrerUrl="), address("HostUrl="));
    let page = [referrer, host]
        .into_iter()
        .flatten()
        .find_map(curseforge_page);
    let led_from_there = referrer
        .and_then(https_host)
        .is_some_and(|host| CURSEFORGE_PAGES.contains(&host.as_str()));
    let lay_there = host.and_then(https_host).is_some_and(|host| {
        let before = host.strip_suffix(CURSEFORGE_FILES);
        before.is_some_and(|before| before.is_empty() || before.ends_with('.'))
    });
    Origin {
        curseforge: page.is_some() || led_from_there || lay_there,
        page,
    }
}

/// The host of an https address.
fn https_host(address: &str) -> Option<String> {
    let url = Url::parse(address).ok()?;
    let host = url.host_str().filter(|_| url.scheme() == "https")?;
    Some(host.to_string())
}

/// The address of the search of CurseForge at `search`, narrowed to what is
/// called `name`, for a file of which no page is known.
pub fn search_for(search: &str, name: &str) -> String {
    let Ok(mut url) = Url::parse(search) else {
        return search.to_string();
    };
    url.query_pairs_mut().append_pair("search", name);
    url.into()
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

/// Those of these that are not there. One that cannot be asked about is taken
/// to be there.
pub fn gone_of(files: Vec<PathBuf>) -> Vec<PathBuf> {
    files
        .into_iter()
        .filter(|file| {
            matches!(fs::symlink_metadata(file), Err(error) if error.kind() == io::ErrorKind::NotFound)
        })
        .collect()
}

/// Looks at the folder once a second and tells what has come into it, until
/// nobody listens. Off the threads of the runtime: a drive can be slow or
/// asleep. Ends at once if the folder cannot be read.
pub async fn watch_folder(
    folder: impl FnOnce() -> Option<PathBuf> + Send + 'static,
    tell: watch::Sender<Vec<WebFile>>,
) {
    let begun = tokio::task::spawn_blocking(|| Watching::begin(&folder()?).ok());
    let Ok(Some(mut watching)) = begun.await else {
        // Not the folder: its path has the user's name.
        tracing::info!("the downloads folder cannot be watched");
        return;
    };
    loop {
        tokio::select! {
            () = tell.closed() => return,
            () = tokio::time::sleep(LOOK) => {}
        }
        let looked = tokio::task::spawn_blocking(move || {
            let found = watching.new_ones();
            (watching, found)
        });
        let Ok((back, found)) = looked.await else {
            return;
        };
        watching = back;
        tell.send_if_modified(|told| {
            let other = *told != found;
            if other {
                *told = found;
            }
            other
        });
    }
}
