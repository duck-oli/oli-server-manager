//! The store does not grow without end: at the start of the launcher, what no
//! game folder and no list of a server uses goes, a month after it was last
//! used. When that was is written down here, as Windows does not tell it
//! safely: an empty file beside the store for each, whose time it is.
//!
//! Only files under a name the store gives go. Where it cannot be told what is
//! used, nothing does.

use std::collections::{HashMap, HashSet};
use std::fs::{Metadata, OpenOptions};
use std::io::ErrorKind;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::time::{Duration, SystemTime};

use mcsm_core::content::Sha512;
use mcsm_core::store::read_up_to;
use mcsm_link::{MAX_FRAME, Pack};
use tokio::sync::{OwnedRwLockReadGuard, RwLock};
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, FILE_FLAG_OPEN_REPARSE_POINT, GetFileInformationByHandle,
};

use super::record::{self, is_link, plain_folder};
use super::{Had, STORE, key};
use crate::paths::Paths;

const DAY: Duration = Duration::from_secs(24 * 60 * 60);
/// How long a file stays that nothing uses.
const UNUSED: Duration = Duration::from_secs(30 * 24 * 60 * 60);
/// How long what a download left stays, that broke off.
const BROKEN: Duration = DAY.saturating_mul(7);
/// The folder, beside the store, of when each file was last used.
const USED: &str = "used";
/// The folder of the lists as they came last, among what is kept.
const LISTS: &str = "lists";

/// By the store: whoever uses it now.
static IN_USE: LazyLock<Mutex<HashMap<String, Arc<RwLock<()>>>>> = LazyLock::new(Default::default);

fn lock_of(store: &Path) -> Arc<RwLock<()>> {
    let mut all = IN_USE.lock().unwrap_or_else(PoisonError::into_inner);
    let name = key(&store.to_string_lossy());
    all.entry(name).or_default().clone()
}

/// While this is kept nothing goes from the store. Waits for a look through it
/// that is under way.
pub(super) async fn in_use(store: &Path) -> OwnedRwLockReadGuard<()> {
    lock_of(store).read_owned().await
}

/// The folder of the notes, if a plain one is there: nothing is looked at or
/// removed through a link.
fn notes_of(store: &Path) -> Option<PathBuf> {
    let notes = store.parent()?.join(USED);
    plain_folder(&notes).ok()?.then_some(notes)
}

/// A note that is there, itself: a link is left alone.
fn plain_note(note: &Path) -> Option<Metadata> {
    let found = std::fs::symlink_metadata(note).ok()?;
    (found.is_file() && !is_link(&found)).then_some(found)
}

fn mark_at(store: &Path, hex: &str, at: SystemTime) {
    let written = || {
        let notes = store.parent()?.join(USED);
        if !plain_folder(&notes).ok()? {
            std::fs::create_dir(&notes).ok()?;
        }
        let note = notes_of(store)?.join(hex);
        let mut options = OpenOptions::new();
        let options = options.write(true).create(true).truncate(false);
        // One that is a link is opened itself, and not what it leads to.
        let options = options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
        let file = options.open(note).ok()?;
        (!is_link(&file.metadata().ok()?)).then_some(())?;
        file.set_modified(at).ok()
    };
    // Else the times of the file itself count.
    let _ = written();
}

/// Writes down that a file of the store is used now: laid into a folder, or
/// read for one.
pub(super) fn mark(store: &Path, sha512: &Sha512) {
    mark_at(store, &sha512.hex(), SystemTime::now());
}

/// What a name in the store is of.
enum Named<'a> {
    /// A file that came whole.
    Whole(&'a str),
    /// What a download or a copy left that did not come to its end.
    Broken,
}

fn named(name: &str) -> Option<Named<'_>> {
    let (hex, ending) = name.split_at_checked(128)?;
    let is_hex = hex
        .bytes()
        .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte));
    match ending {
        _ if !is_hex => None,
        "" => Some(Named::Whole(hex)),
        ".coming" | ".taken" | ".part" => Some(Named::Broken),
        _ => None,
    }
}

/// Which servers have what they had.
struct Servers<'a> {
    paths: &'a Paths,
    kept: HashSet<(String, &'a str)>,
    chosen: HashMap<(String, &'a str), &'a Path>,
}

fn hex(manager: &[u8; 32]) -> String {
    manager.iter().map(|byte| format!("{byte:02x}")).collect()
}

impl<'a> Servers<'a> {
    fn of(paths: &'a Paths, had: &'a Had) -> Servers<'a> {
        let kept = had.kept.iter();
        let chosen = had.folders.iter();
        Servers {
            paths,
            kept: kept
                .map(|(manager, id)| (hex(manager), id.as_str()))
                .collect(),
            chosen: chosen
                .map(|(manager, id, folder)| ((hex(manager), id.as_str()), folder.as_path()))
                .collect(),
        }
    }

    /// Whether the folder of the game of a server is there, or may be: a folder
    /// on a drive that is not there now is not gone. `name` is that of its own
    /// folder of the launcher.
    fn has_folder(&self, manager: &str, id: &str, name: &str) -> bool {
        let may_be = |folder: &Path| folder.try_exists().unwrap_or(true);
        match self.chosen.get(&(manager.to_string(), id)) {
            Some(chosen) => {
                may_be(chosen)
                    || chosen
                        .ancestors()
                        .last()
                        .is_some_and(|drive| !may_be(drive))
            }
            None => may_be(&self.paths.games.join(name)),
        }
    }

    fn is_kept(&self, manager: &str, id: &str) -> bool {
        self.kept.contains(&(manager.to_string(), id))
    }
}

/// The files of this kind in a folder of what the launcher keeps, each with its
/// name without the ending, and what is in it. `None` where one cannot be read.
fn all_of(folder: &Path, most: u64) -> Option<Vec<(String, Vec<u8>)>> {
    let entries = match std::fs::read_dir(folder) {
        Ok(entries) => entries,
        Err(error) if error.kind() == ErrorKind::NotFound => return Some(Vec::new()),
        Err(_) => return None,
    };
    let mut all = Vec::new();
    for entry in entries {
        let path = entry.ok()?.path();
        if path.extension().is_none_or(|ending| ending != "json") {
            continue;
        }
        let Some(name) = path.file_stem().and_then(|name| name.to_str()) else {
            continue;
        };
        match read_up_to(&path, most) {
            Ok(bytes) => all.push((name.to_string(), bytes)),
            // Gone meanwhile.
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(_) => return None,
        }
    }
    Some(all)
}

/// The hashes of all that a game folder or a list uses, as they are written in
/// the names of the store. `None` where that cannot be told: also of a record or
/// a list that is there and cannot be read as one.
fn used(paths: &Paths, had: &Had) -> Option<HashSet<String>> {
    let servers = Servers::of(paths, had);
    let mut used = HashSet::new();
    for (name, bytes) in all_of(&paths.state.join(record::RECORDS), record::MAX_RECORD)? {
        let record = record::parse(&bytes)?;
        let (manager, id) = record.of();
        if servers.has_folder(manager, id, &name) {
            used.extend(record.hashes().map(str::to_string));
        }
    }
    // A list as it is kept: whose it is in the first line, see `hands`.
    let most = MAX_FRAME as u64 + 1024;
    for (name, bytes) in all_of(&paths.state.join(LISTS), most)? {
        let end = bytes.iter().position(|byte| *byte == b'\n')?;
        let whose = std::str::from_utf8(&bytes[..end]).ok()?;
        let (manager, id) = whose.split_once(' ')?;
        let (_, list) = crate::hands::kept_list(&bytes[end + 1..]);
        let list = Pack::read(list).ok()?;
        if !servers.is_kept(manager, id) && !servers.has_folder(manager, id, &name) {
            continue;
        }
        let files = list.files.iter().map(|file| file.sha512);
        let modpack = list.modpack.iter().map(|pack| pack.sha512);
        used.extend(files.chain(modpack).map(|sha512| Sha512(sha512).hex()));
    }
    Some(used)
}

/// The later of when a file was made and last written.
fn born(found: &Metadata) -> Option<SystemTime> {
    found.created().ok().max(found.modified().ok())
}

fn is_old(since: Option<SystemTime>, now: SystemTime, than: Duration) -> bool {
    since.is_some_and(|since| now.duration_since(since).is_ok_and(|age| age >= than))
}

/// How many names the file has on the disk: a game folder has one of its own of
/// a jar or zip it was given. `None` if Windows does not tell.
fn names_of(file: &Path) -> Option<u32> {
    let mut options = OpenOptions::new();
    // For what is told of it alone, which nobody who holds it keeps from others.
    let options = options.access_mode(0);
    let options = options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    let file = options.open(file).ok()?;
    let mut told = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: the file is open, and `told` outlives the call.
    let done = unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut told) };
    (done != 0).then_some(told.nNumberOfLinks)
}

/// Removes a file unless it is only to be read. One that something holds stays
/// as well, and is tried the next time.
fn remove(file: &Path, found: &Metadata) -> bool {
    !found.permissions().readonly() && std::fs::remove_file(file).is_ok()
}

/// See [`super::tidy`].
pub(super) fn tidy(paths: &Paths, had: &Had, busy: &dyn Fn() -> bool, now: SystemTime) {
    let store = paths.cache.join(STORE);
    // Nothing is waited for: whoever uses the store is not held up by this.
    let Ok(_alone) = lock_of(&store).try_write_owned() else {
        return;
    };
    if busy() || !plain_folder(&store).unwrap_or(false) {
        return;
    }
    let Some(used) = used(paths, had) else {
        return;
    };
    let Ok(entries) = std::fs::read_dir(&store) else {
        return;
    };
    for entry in entries.flatten() {
        // A game may have been begun meanwhile.
        if busy() {
            return;
        }
        let file = entry.path();
        let name = entry.file_name();
        let Some(named) = name.to_str().and_then(named) else {
            continue;
        };
        let found = std::fs::symlink_metadata(&file);
        let Some(found) = found.ok().filter(|it| it.is_file() && !is_link(it)) else {
            continue;
        };
        // One with another name is in use, and so is one that cannot be asked.
        if names_of(&file) != Some(1) {
            if let Named::Whole(hex) = named {
                mark_at(&store, hex, now);
            }
            continue;
        }
        match named {
            Named::Broken => {
                if is_old(born(&found), now, BROKEN) {
                    remove(&file, &found);
                }
            }
            Named::Whole(hex) if used.contains(hex) => mark_at(&store, hex, now),
            Named::Whole(hex) => {
                let note = notes_of(&store).map(|notes| notes.join(hex));
                let noted = note.as_deref().and_then(plain_note);
                let written = noted.as_ref().and_then(|it| it.modified().ok());
                let is_unused = is_old(born(&found).max(written), now, UNUSED);
                if is_unused && remove(&file, &found) && noted.is_some() {
                    note.map(std::fs::remove_file);
                }
            }
        }
    }
    // What was written down of files that are no longer there.
    let Some(notes) = notes_of(&store) else {
        return;
    };
    for entry in std::fs::read_dir(notes).into_iter().flatten().flatten() {
        let name = entry.file_name();
        let Some(Named::Whole(hex)) = name.to_str().and_then(named) else {
            continue;
        };
        let gone = std::fs::symlink_metadata(store.join(hex))
            .is_err_and(|error| error.kind() == ErrorKind::NotFound);
        if gone && plain_note(&entry.path()).is_some() {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}
