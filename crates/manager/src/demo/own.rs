//! What the demo has of the user's own files and of worlds: what a file or a
//! zip is taken for, and the worlds of each server as a list.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, SystemTime},
};

use mcsm_core::{
    Error, Result,
    backup::MayStop,
    content::{
        Kind, Looked, OnBytes, Own, Tab,
        facts::Facts,
        worlds::{FolderId, FoundWorld, PutWorld, World},
    },
    core_change::Why,
    level::LevelVersion,
    model::ServerKind,
    run::RunState,
    web_files::WebFile,
};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use super::{Call, DemoBackend, Inner, refuse_another_run, set_state_in};
use crate::backend::Fut;

const GIB: f64 = 1024. * 1024. * 1024.;
const MIB: u64 = 1024 * 1024;

#[derive(Default)]
pub(super) struct DemoOwn {
    /// The names of what is a folder, among what can be let go of.
    folders: HashSet<String>,
    /// The worlds in a folder or zip, by its name.
    found: HashMap<String, Vec<FoundWorld>>,
    /// Why a folder or zip cannot be read for worlds, by its name.
    unreadable: HashMap<String, Error>,
    /// What a file or address is taken for, by its name or the address.
    looked: HashMap<String, Looked>,
    /// What each look that was asked for answers, instead of that.
    look_errors: VecDeque<Error>,
    /// What each address was asked with, to see whether it was cancelled.
    downloads: Vec<CancellationToken>,
    worlds: HashMap<String, Vec<World>>,
    sizes: HashMap<(String, String), u64>,
    /// The servers whose owner was told that a file of theirs is a program.
    warned: HashSet<String>,
    held_looks: Option<watch::Sender<bool>>,
    held_sizes: Option<watch::Sender<bool>>,
    held_puts: Option<watch::Sender<bool>>,
    held_uses: Option<watch::Sender<bool>>,
    held_newer: Option<watch::Sender<bool>>,
    /// How far a download says it is, and how large it is.
    download_bytes: Option<(u64, u64)>,
    /// What the next put, change and deletion of a world answer.
    put_error: Option<Error>,
    use_error: Option<Error>,
    trash_error: Option<Error>,
    put_as_it_is: Option<Why>,
    /// What has come into the downloads folder, and who watches it.
    downloads_came: Vec<WebFile>,
    /// The names of those that are not there any more.
    gone: HashSet<String>,
    /// The page noted beside a file, by its name.
    noted: HashMap<String, String>,
    /// The names of those that are noted to be from CurseForge.
    from_curseforge: HashSet<String>,
    watchers: Vec<watch::Sender<Vec<WebFile>>>,
    watches: usize,
    unwatchable: bool,
}

/// The name of a file, folder or address as the demo knows it.
fn name_of(path: &Path) -> String {
    let name = path.file_name().unwrap_or_default();
    name.to_string_lossy().into_owned()
}

fn ends_in(name: &str, ending: &str) -> bool {
    name.to_lowercase().ends_with(ending)
}

/// `gate` says `false`, if there is one.
async fn opened(gate: Option<watch::Receiver<bool>>) {
    if let Some(mut gate) = gate {
        let _ = gate.wait_for(|held| !*held).await;
    }
}

fn gate(held: &Option<watch::Sender<bool>>) -> Option<watch::Receiver<bool>> {
    held.as_ref().map(watch::Sender::subscribe)
}

fn release(held: &mut Option<watch::Sender<bool>>) {
    if let Some(held) = held.take() {
        held.send_replace(false);
    }
}

fn hold(held: &mut Option<watch::Sender<bool>>) {
    *held = Some(watch::Sender::new(true));
}

/// What the demo takes a file, folder or address for that it was not told
/// about: what its ending says.
fn taken_for(kind: ServerKind, from: PathBuf, name: String, folder: bool) -> Result<Looked> {
    let jar = match mcsm_core::content::tabs(kind).contains(&Tab::Plugins) {
        true => Kind::Plugin,
        false => Kind::Mod,
    };
    let kinds = if folder || ends_in(&name, ".zip") {
        vec![Kind::DataPack]
    } else if ends_in(&name, ".jar") {
        vec![jar]
    } else {
        return Err(Error::NotContent);
    };
    let title = name
        .rsplit_once('.')
        .map_or(name.as_str(), |(stem, _)| stem);
    Ok(Looked {
        from,
        title: title.to_string(),
        name,
        version: None,
        kinds,
        known: None,
        has: None,
        fits: true,
        page: None,
        curseforge: false,
        sha512: None,
        has_sha512: None,
        facts: Facts::default(),
        coming: None,
    })
}

/// Another folder than any before.
fn folder_id() -> FolderId {
    static LAST: AtomicU64 = AtomicU64::new(0);
    FolderId::stand_in(LAST.fetch_add(1, Ordering::Relaxed))
}

/// A world as the demo keeps it.
fn world(name: &str, in_use: bool, days: u64) -> World {
    let played = SystemTime::now() - Duration::from_secs(days * 24 * 60 * 60);
    World {
        name: name.to_string(),
        folders: vec![name.to_string()],
        ids: vec![folder_id()],
        in_use,
        last_played: Some(played),
        version: Some(LevelVersion {
            name: "26.4.1".to_string(),
            data: 4700,
        }),
    }
}

impl DemoBackend {
    /// What is let go of under one of these names is a folder.
    pub fn set_folders(&self, names: &[&str]) {
        self.lock().own.folders = names.iter().map(|name| name.to_string()).collect();
    }

    /// The worlds in the folder or zip of this name: name and size of each.
    pub fn set_found_worlds(&self, source: &str, worlds: &[(&str, u64)]) {
        let worlds = worlds
            .iter()
            .map(|&(name, size)| FoundWorld {
                at: name.to_string(),
                name: name.to_string(),
                size,
                version: None,
            })
            .collect();
        self.lock().own.found.insert(source.to_string(), worlds);
    }

    /// The folder or zip of this name cannot be read for worlds.
    pub fn fail_worlds_in(&self, source: &str, error: Error) {
        let own = &mut self.lock().own;
        own.unreadable.insert(source.to_string(), error);
    }

    /// What the file of this name, or the address, is taken for.
    pub fn set_looked(&self, what: &str, looked: Looked) {
        self.lock().own.looked.insert(what.to_string(), looked);
    }

    /// What was set of the file of this name, once looks are not held back.
    pub(super) fn looked_of(&self, name: &str) -> Fut<Option<Looked>> {
        let inner = self.lock();
        let looked = inner.own.looked.get(name).cloned();
        let gate = gate(&inner.own.held_looks);
        Box::pin(async move {
            opened(gate).await;
            looked
        })
    }

    /// The next look does not work.
    pub fn fail_look(&self, error: Error) {
        self.lock().own.look_errors.push_back(error);
    }

    /// Holds back what is told of files and addresses, until it is released.
    pub fn hold_looks(&self) {
        hold(&mut self.lock().own.held_looks);
    }

    pub fn release_looks(&self) {
        release(&mut self.lock().own.held_looks);
    }

    /// Whether each download that was asked for was cancelled.
    pub fn downloads_cancelled(&self) -> Vec<bool> {
        let downloads = &self.lock().own.downloads;
        downloads
            .iter()
            .map(CancellationToken::is_cancelled)
            .collect()
    }

    /// The owner of the server was told already that a file of theirs is a
    /// program.
    pub fn set_warned(&self, id: &str) {
        self.lock().own.warned.insert(id.to_string());
    }

    /// The worlds of a server, each with its size.
    pub fn set_worlds(&self, id: &str, worlds: Vec<(World, u64)>) {
        let own = &mut self.lock().own;
        for (world, size) in &worlds {
            own.sizes
                .insert((id.to_string(), world.name.clone()), *size);
        }
        let worlds = worlds.into_iter().map(|(world, _)| world).collect();
        own.worlds.insert(id.to_string(), worlds);
    }

    /// Holds back the sizes of worlds, until they are released.
    pub fn hold_world_sizes(&self) {
        hold(&mut self.lock().own.held_sizes);
    }

    pub fn release_world_sizes(&self) {
        release(&mut self.lock().own.held_sizes);
    }

    /// Holds back the worlds that are put in, until they are released.
    pub fn hold_world_puts(&self) {
        hold(&mut self.lock().own.held_puts);
    }

    pub fn release_world_puts(&self) {
        release(&mut self.lock().own.held_puts);
    }

    /// Holds back the changes of the world, until they are released.
    pub fn hold_world_uses(&self) {
        hold(&mut self.lock().own.held_uses);
    }

    pub fn release_world_uses(&self) {
        release(&mut self.lock().own.held_uses);
    }

    /// Holds back whether a version is newer than another, until released.
    pub fn hold_newer_games(&self) {
        hold(&mut self.lock().own.held_newer);
    }

    pub fn release_newer_games(&self) {
        release(&mut self.lock().own.held_newer);
    }

    /// `answer`, once it is not held back any more.
    pub(super) fn newer_answered(&self, answer: bool) -> Fut<bool> {
        let gate = gate(&self.lock().own.held_newer);
        Box::pin(async move {
            opened(gate).await;
            answer
        })
    }

    /// Downloads say from now on that `done` of `total` bytes are there.
    pub fn set_download_bytes(&self, done: u64, total: u64) {
        self.lock().own.download_bytes = Some((done, total));
    }

    /// Something was changed beside the app, and the page hears of it.
    pub fn tell_content_changed(&self) {
        self.lock().content.tell();
    }

    /// These have come into the downloads folder: whoever watches it now, or
    /// begins to, is told.
    pub fn set_came(&self, files: Vec<WebFile>) {
        let own = &mut self.lock().own;
        for file in &files {
            own.gone.remove(&file.name);
            if let Some(page) = &file.page {
                own.noted.insert(file.name.clone(), page.clone());
            }
        }
        own.downloads_came.clone_from(&files);
        for watcher in &own.watchers {
            watcher.send_replace(files.clone());
        }
    }

    /// Windows was told that the file of this name came from CurseForge, and
    /// no page of it.
    pub fn set_from_curseforge(&self, name: &str) {
        self.lock().own.from_curseforge.insert(name.to_string());
    }

    /// A file of the downloads folder is deleted or moved away: whoever watches
    /// the folder now is told.
    pub fn remove_download(&self, name: &str) {
        let own = &mut self.lock().own;
        own.gone.insert(name.to_string());
        own.downloads_came.retain(|file| file.name != name);
        for watcher in &own.watchers {
            watcher.send_replace(own.downloads_came.clone());
        }
    }

    /// The downloads folder cannot be read.
    pub fn set_downloads_unwatchable(&self) {
        self.lock().own.unwatchable = true;
    }

    /// How many watch the downloads folder now.
    pub fn watching(&self) -> usize {
        let watchers = &self.lock().own.watchers;
        watchers
            .iter()
            .filter(|watcher| watcher.receiver_count() > 0)
            .count()
    }

    /// How often it was begun to watch it.
    pub fn watches_begun(&self) -> usize {
        self.lock().own.watches
    }

    /// Which of these were removed from the downloads folder.
    pub(super) fn gone_downloads(&self, mut files: Vec<PathBuf>) -> Vec<PathBuf> {
        let gone = &self.lock().own.gone;
        files.retain(|file| gone.contains(&name_of(file)));
        files
    }

    pub(super) fn watch_came(&self) -> watch::Receiver<Vec<WebFile>> {
        let own = &mut self.lock().own;
        own.watches += 1;
        let (tell, told) = watch::channel(own.downloads_came.clone());
        // One that is not kept is closed.
        if !own.unwatchable {
            own.watchers.push(tell);
        }
        told
    }

    pub fn fail_world_put(&self, error: Error) {
        self.lock().own.put_error = Some(error);
    }

    pub fn fail_world_use(&self, error: Error) {
        self.lock().own.use_error = Some(error);
    }

    pub fn fail_world_trash(&self, error: Error) {
        self.lock().own.trash_error = Some(error);
    }

    /// Worlds are put in as they are from now on, for this reason.
    pub fn set_put_as_it_is(&self, why: Why) {
        self.lock().own.put_as_it_is = Some(why);
    }

    pub(super) fn folder_at(&self, path: &Path) -> bool {
        self.lock().own.folders.contains(&name_of(path))
    }

    pub(super) fn looked_at(
        &self,
        id: &str,
        what: Own,
        on: OnBytes,
        cancel: CancellationToken,
    ) -> Fut<Result<Looked>> {
        let (from, name, key, folder, url) = match what {
            Own::File(file) => {
                let name = name_of(&file);
                (file, name.clone(), name, false, false)
            }
            Own::Folder(dir) => {
                let name = name_of(&dir);
                (dir, name.clone(), name, true, false)
            }
            Own::Downloaded { file, name } => (file, name.clone(), name, false, false),
            Own::Url(address) => {
                let name = address.rsplit('/').next().unwrap_or_default().to_string();
                (PathBuf::from("own-download"), name, address, false, true)
            }
        };
        self.call(Call::LookAt(id.to_string(), key.clone()));
        let kind = self.with_server_mut(id, |server| server.config.kind);
        let mut inner = self.lock();
        if url {
            inner.own.downloads.push(cancel.clone());
            if let Some((done, total)) = inner.own.download_bytes {
                on(done, Some(total));
            }
        }
        let answer = match inner.own.look_errors.pop_front() {
            Some(error) => Err(error),
            None => match inner.own.looked.get(&key) {
                Some(looked) => Ok(Looked {
                    from,
                    ..looked.clone()
                }),
                None => match kind {
                    Some(kind) => taken_for(kind, from, name, folder),
                    None => Err(Error::UnknownServer(id.to_string())),
                },
            },
        };
        // As the core reads it beside a file.
        let noted = (!url && !folder).then(|| inner.own.noted.get(&key));
        let noted = noted.flatten().cloned();
        let curseforge =
            noted.is_some() || (!url && !folder && inner.own.from_curseforge.contains(&key));
        let answer = answer.map(|looked| Looked {
            curseforge: curseforge || looked.curseforge,
            page: noted.or(looked.page.clone()),
            ..looked
        });
        let gate = gate(&inner.own.held_looks);
        Box::pin(async move {
            tokio::select! {
                biased;
                () = cancel.cancelled() => Err(Error::Cancelled),
                () = opened(gate) => answer,
            }
        })
    }

    pub(super) fn worlds_of(&self, id: &str) -> Vec<World> {
        let mut worlds = self.lock().own.worlds.get(id).cloned().unwrap_or_default();
        worlds.sort_by_key(|world| !world.in_use);
        worlds
    }

    pub(super) fn size_of_world(&self, id: &str, name: &str) -> Fut<Result<u64>> {
        let inner = self.lock();
        let key = (id.to_string(), name.to_string());
        let size = inner.own.sizes.get(&key).copied().unwrap_or_default();
        let gate = gate(&inner.own.held_sizes);
        Box::pin(async move {
            opened(gate).await;
            Ok(size)
        })
    }

    pub(super) fn found_in(&self, source: &Path) -> Result<Vec<FoundWorld>> {
        let name = name_of(source);
        let own = &mut self.lock().own;
        match own.unreadable.remove(&name) {
            Some(error) => Err(error),
            None => Ok(own.found.get(&name).cloned().unwrap_or_default()),
        }
    }

    pub(super) fn world_put(
        &self,
        id: &str,
        source: &Path,
        at: &str,
        on: OnBytes,
        cancel: CancellationToken,
    ) -> Fut<Result<PutWorld>> {
        let found = self.lock().own.found.get(&name_of(source)).cloned();
        let world = found
            .unwrap_or_default()
            .into_iter()
            .find(|world| world.at == at);
        let (name, size) =
            world.map_or_else(|| (name_of(source), 0), |world| (world.name, world.size));
        self.call(Call::PutWorld(id.to_string(), name.clone()));
        let (error, as_it_is, gate) = {
            let own = &mut self.lock().own;
            let as_it_is = own.put_as_it_is.clone();
            (own.put_error.take(), as_it_is, gate(&own.held_puts))
        };
        on(size / 2, Some(size));
        let (inner, id) = (self.inner.clone(), id.to_string());
        Box::pin(async move {
            // Held back, a put that is cancelled is not back yet either: what
            // was put together is taken away first.
            opened(gate).await;
            if cancel.is_cancelled() {
                return Err(Error::Cancelled);
            }
            if let Some(error) = error {
                return Err(error);
            }
            let name = added(&mut lock(&inner), &id, &name, size);
            Ok(PutWorld { name, as_it_is })
        })
    }

    pub(super) fn world_used(&self, id: &str, name: &str, may_stop: MayStop) -> Fut<Result<()>> {
        let stops = self.stops(may_stop);
        self.call(Call::UseWorld(id.to_string(), name.to_string(), stops));
        let (error, gate) = {
            let own = &mut self.lock().own;
            (own.use_error.take(), gate(&own.held_uses))
        };
        let off = self
            .with_server_mut(id, |server| server.state.borrow().state.is_off())
            .unwrap_or(true);
        let (inner, id, name) = (self.inner.clone(), id.to_string(), name.to_string());
        Box::pin(async move {
            opened(gate).await;
            if let Some(error) = error {
                return Err(error);
            }
            refuse_another_run(&inner, &id, may_stop)?;
            if !off {
                if !stops {
                    return Err(Error::AlreadyRunning(id));
                }
                set_state_in(&inner, &id, RunState::Stopped);
            }
            let mut inner = lock(&inner);
            for world in inner.own.worlds.entry(id).or_default() {
                world.in_use = world.name == name;
            }
            Ok(())
        })
    }

    pub(super) fn world_trashed(&self, id: &str, seen: &World) -> Fut<Result<()>> {
        let name = seen.name.as_str();
        self.call(Call::TrashWorld(id.to_string(), name.to_string()));
        let own = &mut self.lock().own;
        let result = match own.trash_error.take() {
            Some(error) => Err(error),
            None => {
                let worlds = own.worlds.entry(id.to_string()).or_default();
                match worlds.iter().find(|world| world.name == name) {
                    Some(there) if there.ids != seen.ids => Err(Error::Changed {
                        name: name.to_string(),
                    }),
                    Some(there) if there.in_use => Err(Error::WorldInUse),
                    _ => {
                        worlds.retain(|world| world.name != name);
                        Ok(())
                    }
                }
            }
        };
        Box::pin(std::future::ready(result))
    }

    pub(super) fn warned_of(&self, id: &str) -> bool {
        self.lock().own.warned.contains(id)
    }

    pub(super) fn note_warned(&self, id: &str) {
        self.call(Call::Warned(id.to_string()));
        self.set_warned(id);
    }

    /// The worlds of the mockup, for its page of contents.
    pub(super) fn add_mockup_worlds(&self) {
        let size = |gib: f64| (gib * GIB) as u64;
        self.set_worlds(
            "oak",
            vec![
                (world("world", true, 0), size(1.9)),
                (world("하늘섬", false, 8), 212 * MIB),
            ],
        );
        self.set_worlds("lab", vec![(world("world", true, 1), 640 * MIB)]);
    }
}

fn lock(inner: &Arc<std::sync::Mutex<Inner>>) -> std::sync::MutexGuard<'_, Inner> {
    inner
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Adds a world under a name that none has, and gives that.
fn added(inner: &mut Inner, id: &str, name: &str, size: u64) -> String {
    let worlds = inner.own.worlds.entry(id.to_string()).or_default();
    let taken = |name: &str| worlds.iter().any(|world| world.name == name);
    let mut free = name.to_string();
    let mut number = 2;
    while taken(&free) {
        free = format!("{name} ({number})");
        number += 1;
    }
    worlds.push(world(&free, false, 0));
    inner.own.sizes.insert((id.to_string(), free.clone()), size);
    free
}
