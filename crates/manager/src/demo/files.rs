//! The folders of the demo's servers: trees that are only in memory, with the
//! rules of `ServerFiles` as far as a screen can meet them. What goes wrong
//! with a real folder is asked for by whoever holds the backend.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    hash::{DefaultHasher, Hash as _, Hasher as _},
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::{Duration, SystemTime},
};

use mcsm_core::{
    Error, Result,
    files::{
        EntryKind, FileEntry, Guard, Imported, LockReason, MAX_TEXT_BYTES, OnConflict, RelPath,
        TextEncoding, TextFile,
    },
    run::RunSnapshot,
};
use tokio::sync::watch;

use super::DemoBackend;
use crate::backend::{Confirmed, FilesApi, Fut, Removed};

/// What the files of a demo server were asked to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileCall {
    List(String),
    Search(String),
    CreateDir(String),
    Rename(String, String),
    Trash(Vec<String>, bool),
    DeleteForGood(Vec<String>, bool),
    Undo,
    Import(Vec<String>, String, OnConflict),
    Read(String),
    Write(String),
}

#[derive(Debug, Clone)]
struct Item {
    kind: Held,
    size: u64,
    modified: SystemTime,
}

#[derive(Debug, Clone)]
enum Held {
    Dir,
    Link,
    Text(String, TextEncoding),
    /// What is no text.
    Data,
}

/// The paths of what was taken out, each with all that was in it.
type Taken = Vec<(String, Vec<(String, Item)>)>;

#[derive(Default)]
struct Tree {
    /// Every entry by its path below the server folder.
    items: BTreeMap<String, Item>,
    /// What the file the server is started with is called.
    launch: String,
    calls: Vec<FileCall>,
    /// What each import was given.
    imports: Vec<(Vec<PathBuf>, OnConflict)>,
    bin: HashMap<u64, Taken>,
    moved: u64,
    /// The bin refused these.
    refused: HashSet<String>,
    /// How many times these are still in use.
    busy: HashMap<String, u32>,
    no_bin: HashSet<String>,
    stays_in_bin: HashSet<String>,
    /// What cannot be copied in.
    no_import: HashSet<String>,
    /// What the next import answers instead of copying.
    next_import: Option<Error>,
    search_fails: bool,
    /// How many saves do not work, from the next on.
    failing_writes: u32,
}

#[derive(Default)]
pub(super) struct Trees {
    trees: HashMap<String, Tree>,
    /// Holds the answers of a kind back until it says `false`.
    held: HashMap<Answers, watch::Sender<bool>>,
}

/// What answers can be held back.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Answers {
    Lists,
    Reads,
    Writes,
    /// Everything else that changes a folder.
    Changes,
}

pub(super) type Shared = Arc<Mutex<Trees>>;

fn lock(shared: &Shared) -> MutexGuard<'_, Trees> {
    shared.lock().unwrap_or_else(PoisonError::into_inner)
}

fn name_of(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

fn parent_of(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(parent, _)| parent)
}

fn within(path: &str, folder: &str) -> bool {
    path == folder
        || path
            .strip_prefix(folder)
            .is_some_and(|rest| rest.starts_with('/'))
}

fn not_found() -> Error {
    Error::Io {
        path: PathBuf::new(),
        source: std::io::ErrorKind::NotFound.into(),
    }
}

fn digest(text: &str) -> [u8; 32] {
    let mut hasher = DefaultHasher::new();
    text.hash(&mut hasher);
    let mut digest = [0; 32];
    digest[..8].copy_from_slice(&hasher.finish().to_le_bytes());
    digest
}

fn guard(launch: &str, running: bool, path: &str) -> Guard {
    let path = path.to_lowercase();
    if path == "server.json" {
        return Guard::Locked(LockReason::ManagerFile);
    }
    let top = path.split('/').next().unwrap_or_default();
    if ["world", "world_nether", "world_the_end"].contains(&top) {
        return if running {
            Guard::Locked(LockReason::WorldInUse)
        } else {
            Guard::Confirm
        };
    }
    let needed =
        ["libraries", "versions", "cache"].contains(&top) || within(&launch.to_lowercase(), &path);
    if running && needed {
        Guard::Locked(LockReason::NeededToStart)
    } else {
        Guard::Free
    }
}

fn unlocked(guard: Guard, name: &str) -> Result<()> {
    match guard {
        Guard::Locked(reason) => Err(Error::Locked {
            name: name.to_string(),
            reason,
        }),
        Guard::Free | Guard::Confirm => Ok(()),
    }
}

impl Tree {
    /// The path as it is written here, going by Windows, which takes no note
    /// of the case of letters.
    fn found(&self, path: &str) -> Option<&str> {
        let wanted = path.to_lowercase();
        self.items
            .keys()
            .find(|key| key.to_lowercase() == wanted)
            .map(String::as_str)
    }

    fn put(&mut self, path: &str, kind: Held, size: u64, modified: SystemTime) {
        let mut folder = parent_of(path);
        while !folder.is_empty() {
            self.items.entry(folder.to_string()).or_insert(Item {
                kind: Held::Dir,
                size: 0,
                modified,
            });
            folder = parent_of(folder);
        }
        let item = Item {
            kind,
            size,
            modified,
        };
        self.items.insert(path.to_string(), item);
    }

    fn entry(&self, path: &str, item: &Item, running: bool) -> FileEntry {
        let kind = match &item.kind {
            Held::Dir => EntryKind::Dir,
            Held::Link => EntryKind::Link,
            Held::Text(..) if item.size <= MAX_TEXT_BYTES => EntryKind::Text,
            Held::Text(..) | Held::Data => EntryKind::Other,
        };
        FileEntry {
            name: name_of(path).to_string(),
            kind,
            size: matches!(kind, EntryKind::Text | EntryKind::Other).then_some(item.size),
            modified: item.modified,
            guard: guard(&self.launch, running, path),
        }
    }

    fn list(&self, dir: &str, running: bool) -> Result<Vec<FileEntry>> {
        if !dir.is_empty()
            && !matches!(
                self.items.get(dir),
                Some(Item {
                    kind: Held::Dir,
                    ..
                })
            )
        {
            return Err(not_found());
        }
        let mut found: Vec<FileEntry> = self
            .items
            .iter()
            .filter(|(path, _)| parent_of(path) == dir)
            .map(|(path, item)| self.entry(path, item, running))
            .collect();
        found.sort_by_cached_key(|entry| (entry.kind != EntryKind::Dir, entry.name.to_lowercase()));
        Ok(found)
    }

    /// Takes an entry out, with all that is in it.
    fn take(&mut self, path: &str) -> Vec<(String, Item)> {
        let paths: Vec<String> = self
            .items
            .keys()
            .filter(|key| within(key, path))
            .cloned()
            .collect();
        paths
            .into_iter()
            .filter_map(|path| self.items.remove(&path).map(|item| (path, item)))
            .collect()
    }

    /// Whether another program has this now, which it gets over.
    fn in_use(&mut self, path: &str) -> Result<()> {
        match self.busy.get_mut(path) {
            Some(left) if *left > 0 => {
                *left -= 1;
                Err(Error::InUse {
                    name: name_of(path).to_string(),
                })
            }
            _ => Ok(()),
        }
    }

    fn removable(&self, paths: &[RelPath], confirmed: bool, running: bool) -> Result<()> {
        for path in paths {
            let path = path.as_str();
            if path.is_empty() {
                return Err(Error::RootFolder);
            }
            if !self.items.contains_key(path) {
                return Err(not_found());
            }
            let guard = guard(&self.launch, running, path);
            unlocked(guard, name_of(path))?;
            if guard == Guard::Confirm && !confirmed {
                return Err(Error::Unconfirmed {
                    name: name_of(path).to_string(),
                });
            }
        }
        Ok(())
    }

    fn free_name(&self, dir: &RelPath, name: &str) -> String {
        let (stem, extension) = match name.rfind('.') {
            Some(dot) if dot > 0 => name.split_at(dot),
            _ => (name, ""),
        };
        (2u32..)
            .map(|number| format!("{stem} ({number}){extension}"))
            .find(|name| {
                dir.join(name)
                    .is_ok_and(|path| self.found(path.as_str()).is_none())
            })
            .unwrap_or_else(|| name.to_string())
    }
}

/// The files of one demo server.
struct DemoFiles {
    id: String,
    trees: Shared,
    state: watch::Receiver<RunSnapshot>,
}

impl DemoFiles {
    fn with<T: Send + 'static>(
        &self,
        call: FileCall,
        work: impl FnOnce(&mut Tree, bool) -> Result<T>,
    ) -> Fut<Result<T>> {
        let running = !self.state.borrow().state.is_off();
        let answers = match call {
            FileCall::List(_) => Some(Answers::Lists),
            FileCall::Search(_) => None,
            FileCall::Read(_) => Some(Answers::Reads),
            FileCall::Write(_) => Some(Answers::Writes),
            _ => Some(Answers::Changes),
        };
        let mut trees = lock(&self.trees);
        let held = answers
            .and_then(|answers| trees.held.get(&answers))
            .map(watch::Sender::subscribe);
        let tree = trees.trees.entry(self.id.clone()).or_default();
        tree.calls.push(call);
        // Done as it is asked; only the answer waits.
        let done = work(tree, running);
        Box::pin(async move {
            if let Some(mut held) = held {
                let _ = held.wait_for(|held| !*held).await;
            }
            done
        })
    }
}

/// The text of `path` in the folder of `id`, if it is one.
pub(super) fn text_of(trees: &Shared, id: &str, path: &str) -> Option<String> {
    match &lock(trees).trees.get(id)?.items.get(path)?.kind {
        Held::Text(text, _) => Some(text.clone()),
        _ => None,
    }
}

/// Writes a text file there, or over it.
pub(super) fn write_text(trees: &Shared, id: &str, path: &str, text: &str) {
    let held = Held::Text(text.to_string(), TextEncoding::Utf8);
    let size = text.len() as u64;
    let mut trees = lock(trees);
    let tree = trees.trees.entry(id.to_string()).or_default();
    tree.put(path, held, size, SystemTime::now());
}

fn paths(paths: &[RelPath]) -> Vec<String> {
    paths.iter().map(|path| path.as_str().to_string()).collect()
}

impl FilesApi for DemoFiles {
    fn list(&self, dir: RelPath) -> Fut<Result<Vec<FileEntry>>> {
        self.with(FileCall::List(dir.as_str().into()), |tree, running| {
            tree.list(dir.as_str(), running)
        })
    }

    fn search(&self, query: String, limit: usize) -> Fut<Result<Vec<(RelPath, FileEntry)>>> {
        self.with(FileCall::Search(query.clone()), |tree, running| {
            if tree.search_fails {
                return Err(Error::Io {
                    path: PathBuf::new(),
                    source: std::io::ErrorKind::PermissionDenied.into(),
                });
            }
            let query = query.to_lowercase();
            let mut found: Vec<(RelPath, FileEntry)> = tree
                .items
                .iter()
                .filter(|(path, _)| name_of(path).to_lowercase().contains(&query))
                .filter_map(|(path, item)| {
                    let at = RelPath::parse(path).ok()?;
                    Some((at, tree.entry(path, item, running)))
                })
                .collect();
            // Those nearest the top first.
            found.sort_by_cached_key(|(at, _)| {
                (at.as_str().matches('/').count(), at.name().to_lowercase())
            });
            found.truncate(limit);
            Ok(found)
        })
    }

    fn create_dir(&self, at: RelPath) -> Fut<Result<()>> {
        self.with(FileCall::CreateDir(at.as_str().into()), |tree, _| {
            if tree.found(at.as_str()).is_some() {
                return Err(Error::Exists {
                    name: at.name().to_string(),
                });
            }
            tree.put(at.as_str(), Held::Dir, 0, SystemTime::now());
            Ok(())
        })
    }

    fn rename(&self, from: RelPath, name: String) -> Fut<Result<()>> {
        let call = FileCall::Rename(from.as_str().into(), name.clone());
        self.with(call, |tree, running| {
            let to = from.parent().ok_or(Error::RootFolder)?.join(&name)?;
            let old = from.as_str();
            if !tree.items.contains_key(old) {
                return Err(not_found());
            }
            unlocked(guard(&tree.launch, running, old), from.name())?;
            if tree.found(to.as_str()).is_some_and(|there| there != old) {
                return Err(Error::Exists { name });
            }
            tree.in_use(old)?;
            for (path, item) in tree.take(old) {
                let path = format!("{}{}", to.as_str(), &path[old.len()..]);
                tree.items.insert(path, item);
            }
            Ok(())
        })
    }

    fn trash(&self, list: Vec<RelPath>, confirmed: bool) -> Fut<Result<Removed>> {
        self.with(FileCall::Trash(paths(&list), confirmed), |tree, running| {
            tree.removable(&list, confirmed, running)?;
            for path in &list {
                tree.in_use(path.as_str())?;
            }
            if let Some(path) = list.iter().find(|p| tree.no_bin.contains(p.as_str())) {
                tree.refused.insert(path.as_str().to_string());
                return Err(Error::NoRecycleBin {
                    name: path.name().to_string(),
                });
            }
            let taken: Taken = list
                .iter()
                .map(|path| {
                    let path = path.as_str().to_string();
                    let items = tree.take(&path);
                    (path, items)
                })
                .collect();
            tree.moved += 1;
            tree.bin.insert(tree.moved, taken);
            Ok(Removed::Demo(tree.moved))
        })
    }

    fn delete_for_good(&self, list: Vec<RelPath>, confirmed: bool) -> Fut<Result<()>> {
        self.with(
            FileCall::DeleteForGood(paths(&list), confirmed),
            |tree, running| {
                tree.removable(&list, confirmed, running)?;
                if let Some(path) = list.iter().find(|p| !tree.refused.contains(p.as_str())) {
                    return Err(Error::BinWouldTake {
                        name: path.name().to_string(),
                    });
                }
                for path in &list {
                    tree.take(path.as_str());
                    tree.refused.remove(path.as_str());
                }
                Ok(())
            },
        )
    }

    fn undo(&self, removed: Removed) -> Fut<Result<()>> {
        self.with(FileCall::Undo, |tree, _| {
            let Removed::Demo(number) = removed else {
                return Err(Error::OtherFolder);
            };
            let Some(taken) = tree.bin.get(&number) else {
                return Ok(());
            };
            if let Some((path, _)) = taken.iter().find(|(path, _)| tree.found(path).is_some()) {
                return Err(Error::Exists {
                    name: name_of(path).to_string(),
                });
            }
            let taken = tree.bin.remove(&number).expect("checked the token above");
            let mut left = Vec::new();
            for (path, items) in taken {
                if tree.stays_in_bin.contains(&path) {
                    left.push((path, items));
                } else {
                    tree.items.extend(items);
                }
            }
            if left.is_empty() {
                Ok(())
            } else {
                let names = left.iter().map(|(path, _)| path.clone()).collect();
                tree.bin.insert(number, left);
                Err(Error::LeftInRecycleBin { names })
            }
        })
    }

    fn import(
        &self,
        sources: Vec<PathBuf>,
        into: RelPath,
        on_conflict: OnConflict,
        confirmed: Confirmed,
    ) -> Fut<Result<Imported>> {
        let last_run = self.state.borrow().last_run;
        let names: Vec<String> = sources
            .iter()
            .filter_map(|source| Some(source.file_name()?.to_string_lossy().into_owned()))
            .collect();
        let call = FileCall::Import(names.clone(), into.as_str().into(), on_conflict);
        self.with(call, |tree, running| {
            tree.imports.push((sources, on_conflict));
            if confirmed.off == running || confirmed.last_run != last_run {
                return Err(Error::RunSince(String::new()));
            }
            if on_conflict != OnConflict::Ask
                && let Some(error) = tree.next_import.take()
            {
                return Err(error);
            }
            let refused = names.iter().any(|name| tree.no_import.contains(name));
            if refused && on_conflict != OnConflict::Ask {
                return Err(Error::Io {
                    path: PathBuf::new(),
                    source: std::io::ErrorKind::PermissionDenied.into(),
                });
            }
            let mut incoming = Vec::new();
            let mut conflicts = Vec::new();
            let mut taken = HashSet::new();
            for mut name in names {
                let at = into.join(&name)?;
                let there = tree.found(at.as_str()).map(str::to_string);
                let twin = !taken.insert(name.to_lowercase());
                if there.is_some() || twin {
                    match on_conflict {
                        OnConflict::Ask => {
                            conflicts.push(name);
                            continue;
                        }
                        OnConflict::Replace if twin => return Err(Error::Exists { name }),
                        OnConflict::Replace => {
                            unlocked(guard(&tree.launch, running, at.as_str()), &name)?;
                            tree.in_use(at.as_str())?;
                        }
                        OnConflict::KeepBoth => name = tree.free_name(&into, &name),
                    }
                }
                incoming.push(name);
            }
            if !conflicts.is_empty() {
                return Ok(Imported::Conflicts(conflicts));
            }
            let mut added = Vec::new();
            for name in incoming {
                let at = into.join(&name)?;
                if let Some(there) = tree.found(at.as_str()).map(str::to_string) {
                    tree.take(&there);
                }
                let text = Held::Text(String::new(), TextEncoding::Utf8);
                tree.put(at.as_str(), text, 0, SystemTime::now());
                added.push(at);
            }
            Ok(Imported::Done {
                added,
                skipped: Vec::new(),
            })
        })
    }

    fn read_text(&self, path: RelPath) -> Fut<Result<TextFile>> {
        self.with(FileCall::Read(path.as_str().into()), |tree, _| {
            let item = tree.items.get(path.as_str()).ok_or_else(not_found)?;
            match &item.kind {
                Held::Text(text, encoding) if item.size <= MAX_TEXT_BYTES => Ok(TextFile {
                    text: text.clone(),
                    encoding: *encoding,
                    crlf: false,
                    digest: digest(text),
                }),
                Held::Link => Err(Error::Link {
                    name: path.name().to_string(),
                }),
                _ => Err(Error::NotText {
                    name: path.name().to_string(),
                }),
            }
        })
    }

    fn write_text(&self, path: RelPath, original: TextFile, text: String) -> Fut<Result<TextFile>> {
        self.with(FileCall::Write(path.as_str().into()), |tree, running| {
            unlocked(guard(&tree.launch, running, path.as_str()), path.name())?;
            if tree.failing_writes > 0 {
                tree.failing_writes -= 1;
                return Err(Error::Io {
                    path: PathBuf::new(),
                    source: std::io::ErrorKind::PermissionDenied.into(),
                });
            }
            let changed = || Error::ChangedOnDisk(PathBuf::from(path.name()));
            let item = tree.items.get_mut(path.as_str()).ok_or_else(changed)?;
            let Held::Text(now, encoding) = &mut item.kind else {
                return Err(changed());
            };
            if digest(now) != original.digest {
                return Err(changed());
            }
            // CP949 has nothing past the first plane, which holds the emoji.
            if original.encoding == TextEncoding::Cp949 && text.chars().any(|c| c > '\u{FFFF}') {
                return Err(Error::NeedsUtf8 {
                    name: path.name().to_string(),
                });
            }
            *now = text.clone();
            *encoding = original.encoding;
            item.size = text.len() as u64;
            item.modified = SystemTime::now();
            Ok(TextFile {
                digest: digest(&text),
                text,
                ..original
            })
        })
    }
}

impl DemoBackend {
    pub(super) fn files_of(&self, id: &str) -> Arc<dyn FilesApi> {
        let launch = self
            .with_server_mut(id, |server| match &server.config.launch {
                mcsm_core::model::LaunchSpec::Jar { file } => file.clone(),
                mcsm_core::model::LaunchSpec::ArgFiles { files } => {
                    files.first().cloned().unwrap_or_default()
                }
            })
            .unwrap_or_default();
        self.tree(id, |tree| tree.launch = launch);
        let state = self
            .with_server_mut(id, |server| server.state.subscribe())
            .unwrap_or_else(|| watch::channel(RunSnapshot::STOPPED).1);
        Arc::new(DemoFiles {
            id: id.to_string(),
            trees: self.trees.clone(),
            state,
        })
    }

    /// The folders, for what reads and writes them while the state is held.
    pub(super) fn folders(&self) -> Shared {
        self.trees.clone()
    }

    fn tree<R>(&self, id: &str, f: impl FnOnce(&mut Tree) -> R) -> R {
        f(lock(&self.trees).trees.entry(id.to_string()).or_default())
    }

    /// Puts a text file into a server's folder, or writes over it, as the
    /// server or another program would.
    pub fn put_file(&self, id: &str, path: &str, text: &str) {
        let held = Held::Text(text.to_string(), TextEncoding::Utf8);
        let size = text.len() as u64;
        self.tree(id, |tree| tree.put(path, held, size, SystemTime::now()));
    }

    /// The same for a text that is kept as CP949.
    pub fn put_korean_file(&self, id: &str, path: &str, text: &str) {
        let held = Held::Text(text.to_string(), TextEncoding::Cp949);
        let size = text.len() as u64;
        self.tree(id, |tree| tree.put(path, held, size, SystemTime::now()));
    }

    /// Puts a file that is no text, of this size.
    pub fn put_data(&self, id: &str, path: &str, size: u64) {
        self.tree(id, |tree| {
            tree.put(path, Held::Data, size, SystemTime::now());
        });
    }

    pub fn put_dir(&self, id: &str, path: &str) {
        self.tree(id, |tree| tree.put(path, Held::Dir, 0, SystemTime::now()));
    }

    pub fn put_link(&self, id: &str, path: &str) {
        self.tree(id, |tree| tree.put(path, Held::Link, 0, SystemTime::now()));
    }

    /// Takes an entry out, as another program would.
    pub fn remove_file(&self, id: &str, path: &str) {
        self.tree(id, |tree| {
            tree.take(path);
        });
    }

    /// What a text file holds now.
    pub fn file_text(&self, id: &str, path: &str) -> Option<String> {
        self.tree(id, |tree| match &tree.items.get(path)?.kind {
            Held::Text(text, _) => Some(text.clone()),
            _ => None,
        })
    }

    /// The paths of a server's folder.
    pub fn file_paths(&self, id: &str) -> Vec<String> {
        self.tree(id, |tree| tree.items.keys().cloned().collect())
    }

    pub fn file_calls(&self, id: &str) -> Vec<FileCall> {
        self.tree(id, |tree| tree.calls.clone())
    }

    /// The sources of every import, and what was to happen with taken names.
    pub fn file_imports(&self, id: &str) -> Vec<(Vec<PathBuf>, OnConflict)> {
        self.tree(id, |tree| tree.imports.clone())
    }

    /// The next `times` renames, removals and replacements of this meet another
    /// program.
    pub fn hold_in_use(&self, id: &str, path: &str, times: u32) {
        self.tree(id, |tree| tree.busy.insert(path.to_string(), times));
    }

    /// The Recycle Bin refuses this.
    pub fn refuse_bin(&self, id: &str, path: &str) {
        self.tree(id, |tree| tree.no_bin.insert(path.to_string()));
    }

    /// An undo cannot bring this back.
    pub fn keep_in_bin(&self, id: &str, path: &str) {
        self.tree(id, |tree| tree.stays_in_bin.insert(path.to_string()));
    }

    pub fn allow_restore(&self, id: &str, path: &str) {
        self.tree(id, |tree| tree.stays_in_bin.remove(path));
    }

    /// Makes the lists of folders asked for from now on wait for
    /// [`DemoBackend::release_file_lists`].
    pub fn hold_file_lists(&self) {
        self.hold(Answers::Lists);
    }

    pub fn release_file_lists(&self) {
        self.release(Answers::Lists);
    }

    /// The same for the texts of files that are read.
    pub fn hold_file_reads(&self) {
        self.hold(Answers::Reads);
    }

    pub fn release_file_reads(&self) {
        self.release(Answers::Reads);
    }

    /// The same for saves. What is saved is in the file at once.
    pub fn hold_file_writes(&self) {
        self.hold(Answers::Writes);
    }

    pub fn release_file_writes(&self) {
        self.release(Answers::Writes);
    }

    /// The same for every other change of a folder.
    pub fn hold_file_changes(&self) {
        self.hold(Answers::Changes);
    }

    pub fn release_file_changes(&self) {
        self.release(Answers::Changes);
    }

    fn hold(&self, answers: Answers) {
        let held = watch::Sender::new(true);
        lock(&self.trees).held.insert(answers, held);
    }

    fn release(&self, answers: Answers) {
        if let Some(held) = lock(&self.trees).held.remove(&answers) {
            held.send_replace(false);
        }
    }

    /// Copying this in does not work, once it is past the question about names.
    pub fn fail_next_import(&self, id: &str, error: Error) {
        self.tree(id, |tree| tree.next_import = Some(error));
    }

    pub fn refuse_import(&self, id: &str, name: &str) {
        self.tree(id, |tree| tree.no_import.insert(name.to_string()));
    }

    /// The next `times` saves do not work.
    pub fn fail_file_writes(&self, id: &str, times: u32) {
        self.tree(id, |tree| tree.failing_writes = times);
    }

    /// Searching this folder does not work.
    pub fn fail_file_search(&self, id: &str) {
        self.tree(id, |tree| tree.search_fails = true);
    }

    /// The folder of the first server of the mockup.
    pub(super) fn mockup_files(&self, id: &str) {
        const KB: u64 = 1024;
        const DAY: u64 = 24 * 60 * 60;
        let now = SystemTime::now();
        let today = |minutes: u64| now - Duration::from_secs(minutes * 60);
        let before = |days: u64| now - Duration::from_secs(days * DAY);
        let text = |text: &str| Held::Text(text.to_string(), TextEncoding::Utf8);
        let entries: [(&str, Held, u64, SystemTime); 16] = [
            ("config", Held::Dir, 0, today(51)),
            (
                "config/paper-global.yml",
                text(PAPER_GLOBAL),
                18 * KB,
                today(51),
            ),
            (
                "config/paper-world-defaults.yml",
                text("_version: 32\n"),
                31 * KB,
                today(51),
            ),
            ("logs", Held::Dir, 0, today(60)),
            (
                "logs/latest.log",
                text("[19:20:04] 민들레님이 접속했습니다\n"),
                42 * KB,
                today(2),
            ),
            ("plugins", Held::Dir, 0, before(3)),
            ("plugins/EssentialsX.jar", Held::Data, 3250 * KB, before(3)),
            ("world", Held::Dir, 0, today(3)),
            ("world/level.dat", Held::Data, 3 * KB, today(3)),
            ("world/region", Held::Dir, 0, today(3)),
            (
                "bukkit.yml",
                text("settings:\n  allow-end: true\n"),
                2 * KB,
                before(3),
            ),
            ("eula.txt", text("eula=true\n"), KB, before(3)),
            ("paper-26.4.1-90.jar", Held::Data, 53 * 1024 * KB, before(3)),
            ("server.json", text("{}\n"), KB, before(3)),
            (
                "server.properties",
                text(SERVER_PROPERTIES),
                2 * KB,
                today(51),
            ),
            (
                "whitelist.json",
                text("[\n  { \"name\": \"민들레\" }\n]\n"),
                KB,
                before(2),
            ),
        ];
        self.tree(id, |tree| {
            for (path, held, size, modified) in entries {
                tree.put(path, held, size, modified);
            }
        });
    }
}

const PAPER_GLOBAL: &str = "_version: 32\n\nchunk-loading-basic:\n  player-max-chunk-generate-rate: -1.0\n  player-max-chunk-load-rate: 100.0\n\ncollisions:\n  enable-player-collisions: true\n";

const SERVER_PROPERTIES: &str = "motd=참나무 마을에 어서 오세요\ndifficulty=normal\nmax-players=20\nview-distance=10\nwhite-list=true\n";
