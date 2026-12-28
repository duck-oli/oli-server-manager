//! What is in the folders of a server, and what it is: the folders say which
//! files there are, the files themselves and Modrinth what they are.
//!
//! Modrinth is sent the SHA-512 of files, never a file or its name.

use std::collections::{HashMap, HashSet};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use futures_util::StreamExt;
use sha2::Digest;

use super::facts::{Facts, facts_of, facts_of_folder};
use super::modrinth::{Channel, How, Project, Version};
use super::{
    Contents, Fit, From, Held, Item, ItemId, Kind, Known, Newer, Offer, Record, Sha512, fit, lock,
    tab, tabs,
};
use crate::config::world;
use crate::files::handles::{is_link, open_plain};
use crate::model::Server;
use crate::{Error, Result, exchange, files};

/// How long a question to Modrinth may take as a whole: nothing else limits it.
const QUESTION: Duration = Duration::from_secs(15);
/// How many files are hashed at once.
const AT_ONCE: usize = 4;
/// After how many seconds a file Modrinth did not know is asked about again.
const UNKNOWN_FOR: i64 = 24 * 60 * 60;
/// How long an answer about the newest version of a file is taken as it is.
const NEWEST_FOR: Duration = Duration::from_secs(5 * 60);
/// The end of the name of a file that is off.
const OFF: &str = ".disabled";

/// A file or folder of a server that is content.
#[derive(Clone)]
pub(crate) struct Entry {
    /// Its [`ItemId`].
    pub(crate) at: String,
    /// Where it is below the server's folder, with `/` between the names.
    pub(crate) path: String,
    /// Its name there.
    pub(crate) file: String,
    pub(crate) on: bool,
    /// A data pack that is a folder. It has no size, time or hash.
    pub(crate) folder: bool,
    pub(crate) size: u64,
    pub(crate) modified: i64,
}

impl Entry {
    /// What it is called while it is on.
    fn name_on(&self) -> &str {
        match self.folder {
            true => &self.file,
            false => without_off(&self.file).unwrap_or(&self.file),
        }
    }
}

/// What a look into the folders of a server found.
pub(super) struct Look {
    pub(super) server: Server,
    pub(super) found: Vec<(Kind, Vec<Entry>)>,
    /// Every folder was looked into, so what was not found is not there.
    whole: bool,
}

impl Look {
    fn entries(&self) -> impl Iterator<Item = &Entry> {
        self.found.iter().flat_map(|(_, entries)| entries)
    }
}

impl Contents {
    /// What the server has of this kind. Only the folders are looked at, and
    /// what is noted already: nothing waits for the internet.
    pub async fn list(&self, id: &str, kind: Kind) -> Result<Vec<Item>> {
        let id = id.to_string();
        self.blocking(move |contents| {
            let held = contents.held(&id);
            let (server, entries) = contents.store.with_server(&id, |server| {
                let entries = match tabs(server.config.kind).contains(&tab(kind)) {
                    true => scan(&server.dir, kind)?,
                    false => Vec::new(),
                };
                Ok((server.clone(), entries))
            })?;
            Ok(contents.items(&id, &held, &server, kind, &entries))
        })
        .await
    }

    /// Hashes the files that are new or changed, asks Modrinth what they are and
    /// notes it.
    pub async fn recognise(&self, id: &str) -> Result<()> {
        let held = self.held(id);
        let _turn = held.asking.lock().await;
        let (_, unusable) = self.recognise_in_turn(id, &held).await?;
        unusable.map_or(Ok(()), Err)
    }

    /// Asks Modrinth for newer versions of what it knows, after `recognise`. A
    /// file that was asked about in the last five minutes is not asked about
    /// again, so this can be called whenever the tab is opened.
    pub async fn look_for_updates(&self, id: &str) -> Result<()> {
        let held = self.held(id);
        let _turn = held.asking.lock().await;
        let (look, mut unusable) = self.recognise_in_turn(id, &held).await?;
        for (kind, entries) in &look.found {
            let Some(fit) = fit_of(&look.server, *kind) else {
                continue;
            };
            let asked = self.ask_newest(id, &held, &fit, entries).await;
            put_off(asked, &mut unusable)?;
        }

        let mut memory = lock(&held.memory);
        let record = self.record(id, &mut memory).clone();
        let counts: HashMap<Kind, usize> = look
            .found
            .iter()
            .filter_map(|(kind, entries)| {
                let fit = fit_of(&look.server, *kind)?;
                let offered = entries.iter().filter(|entry| {
                    let known = known(&record, entry);
                    known.is_some_and(|known| {
                        newer(known, &fit, memory.newer.get(&known.sha512)).is_some()
                    })
                });
                Some((*kind, offered.count()))
            })
            .collect();
        drop(memory);
        let mut updates = lock(&held.updates);
        if *updates != counts {
            *updates = counts;
            self.tell();
        }
        unusable.map_or(Ok(()), Err)
    }

    pub(super) async fn blocking<T: Send + 'static>(
        &self,
        work: impl FnOnce(&Contents) -> T + Send + 'static,
    ) -> T {
        // Always there: this is a method of it.
        let contents = self.me.upgrade().expect("the contents are held");
        match tokio::task::spawn_blocking(move || work(&contents)).await {
            Ok(done) => done,
            Err(broke) => std::panic::resume_unwind(broke.into_panic()),
        }
    }

    /// The list of one kind, from what was found and what is noted.
    pub(super) fn items(
        &self,
        id: &str,
        held: &Held,
        server: &Server,
        kind: Kind,
        entries: &[Entry],
    ) -> Vec<Item> {
        let facts: Vec<Facts> = entries
            .iter()
            .map(|entry| facts_for(held, &server.dir, entry))
            .collect();
        let fit = fit_of(server, kind);
        let mut memory = lock(&held.memory);
        let record = self.record(id, &mut memory).clone();
        let mut items: Vec<Item> = entries
            .iter()
            .zip(&facts)
            .map(|(entry, facts)| {
                let known = known(&record, entry);
                let offered = known
                    .zip(fit.as_ref())
                    .and_then(|(known, fit)| newer(known, fit, memory.newer.get(&known.sha512)));
                item(entry, kind, facts, known, fit.as_ref(), offered)
            })
            .collect();
        drop(memory);
        name_needs(&mut items, entries, &record);
        items.sort_by_cached_key(|item| (item.name.to_lowercase(), item.at.clone()));

        let offered = items.iter().filter(|item| item.newer.is_some()).count();
        let before = lock(&held.updates).insert(kind, offered);
        if before.unwrap_or(0) != offered {
            self.tell();
        }
        items
    }

    /// `recognise`, for whoever holds the server's turn to ask. With what was
    /// found comes an answer that could not be used, if there was one.
    pub(super) async fn recognise_in_turn(
        &self,
        id: &str,
        held: &Arc<Held>,
    ) -> Result<(Look, Option<Error>)> {
        let (of, kept) = (id.to_string(), held.clone());
        let (look, unhashed) = self
            .blocking(move |contents| contents.take_stock(&of, &kept))
            .await?;

        let dir = &look.server.dir;
        let hashed: Vec<(String, Known)> = futures_util::stream::iter(unhashed)
            .map(|entry| {
                let file = dir.join(&entry.path);
                tokio::task::spawn_blocking(move || {
                    // One that cannot be read now is tried again at the next look.
                    let sha512 = sha512_of(&file).ok()?;
                    Some((entry.at, Known::new(entry.size, entry.modified, sha512)))
                })
            })
            .buffer_unordered(AT_ONCE)
            .filter_map(|done| async move { done.ok().flatten() })
            .collect()
            .await;
        if !hashed.is_empty() {
            lock(&held.memory)
                .record
                .get_or_insert_default()
                .files
                .extend(hashed);
            self.write(id, held).await;
        }

        let mut unusable = None;
        put_off(self.ask_what(id, held, &look).await, &mut unusable)?;
        put_off(self.ask_names(id, held, &look).await, &mut unusable)?;
        Ok((look, unusable))
    }

    /// Looks into the folders, drops from the record what is there no more, and
    /// tells which files are to be hashed.
    fn take_stock(&self, id: &str, held: &Held) -> Result<(Look, Vec<Entry>)> {
        let look = self.store.with_server(id, |server| {
            let mut found = Vec::new();
            let mut whole = true;
            for kind in [Kind::Mod, Kind::Plugin, Kind::DataPack] {
                if !tabs(server.config.kind).contains(&tab(kind)) {
                    continue;
                }
                match scan(&server.dir, kind) {
                    Ok(entries) => found.push((kind, entries)),
                    // What a link leads to is left alone.
                    Err(Error::Link { .. }) => whole = false,
                    Err(error) => return Err(error),
                }
            }
            Ok(Look {
                server: server.clone(),
                found,
                whole,
            })
        })?;

        let mut memory = lock(&held.memory);
        let record = self.record(id, &mut memory);
        let unhashed = look
            .entries()
            .filter(|entry| !entry.folder && known(record, entry).is_none())
            .cloned()
            .collect();
        let current: HashSet<&str> = look
            .entries()
            .filter(|entry| known(record, entry).is_some())
            .map(|entry| entry.at.as_str())
            .collect();
        // While files are being put back, one that is away is not gone.
        let prune = look.whole && !exchange::is_unfinished(&self.state, id, &look.server.dir);
        let before = record.files.len();
        if prune {
            record.files.retain(|at, _| current.contains(at.as_str()));
        }
        let dropped = record.files.len() != before;
        drop(memory);
        if dropped {
            self.save(id, held);
            self.tell();
        }
        Ok((look, unhashed))
    }

    /// Writes the record on another thread, and tells that it changed.
    async fn write(&self, id: &str, held: &Arc<Held>) {
        let (id, held) = (id.to_string(), held.clone());
        self.blocking(move |contents| contents.save(&id, &held))
            .await;
        self.tell();
    }

    /// Asks which versions the files are that are not known and were not asked
    /// about lately.
    async fn ask_what(&self, id: &str, held: &Arc<Held>, look: &Look) -> Result<()> {
        let now = seconds(SystemTime::now());
        let unknown: HashSet<Sha512> = {
            let mut memory = lock(&held.memory);
            let record = self.record(id, &mut memory);
            look.entries()
                .filter_map(|entry| known(record, entry))
                .filter(|known| known.version.is_none())
                // One asked about "later than now" is asked again as well: the
                // clock of the PC was set back.
                .filter(|known| {
                    let since = known.asked.map(|asked| now - asked);
                    since.is_none_or(|since| !(0..UNKNOWN_FOR).contains(&since))
                })
                .map(|known| known.sha512)
                .collect()
        };
        if unknown.is_empty() {
            return Ok(());
        }
        let hashes: Vec<Sha512> = unknown.iter().copied().collect();
        let found = within(self.modrinth.by_hashes(&hashes)).await?;
        {
            let mut memory = lock(&held.memory);
            for known in self.record(id, &mut memory).files.values_mut() {
                if !unknown.contains(&known.sha512) {
                    continue;
                }
                known.asked = Some(now);
                if let Some(version) = found.get(&known.sha512) {
                    known.take(version);
                }
            }
        }
        self.write(id, held).await;
        Ok(())
    }

    /// Asks for the titles and images of the projects that have none yet.
    async fn ask_names(&self, id: &str, held: &Arc<Held>, look: &Look) -> Result<()> {
        let untitled: HashSet<String> = {
            let mut memory = lock(&held.memory);
            let record = self.record(id, &mut memory);
            look.entries()
                .filter_map(|entry| known(record, entry))
                .filter(|known| known.title.is_none())
                .filter_map(|known| known.project.clone())
                .collect()
        };
        if untitled.is_empty() {
            return Ok(());
        }
        let ids: Vec<String> = untitled.into_iter().collect();
        let projects = within(self.modrinth.projects(&ids)).await?;
        if projects.is_empty() {
            return Ok(());
        }
        {
            let mut memory = lock(&held.memory);
            for known in self.record(id, &mut memory).files.values_mut() {
                let project = projects
                    .iter()
                    .find(|project| Some(&project.id) == known.project.as_ref());
                if let Some(project) = project {
                    known.name(project);
                }
            }
        }
        self.write(id, held).await;
        Ok(())
    }

    /// Asks for the newest versions that fit of the files of one kind: releases,
    /// and betas for those that are betas. Where no release fits and what is there
    /// does not either, a beta is the newest there is.
    pub(super) async fn ask_newest(
        &self,
        id: &str,
        held: &Held,
        fit: &Fit,
        entries: &[Entry],
    ) -> Result<()> {
        let mut releases = HashSet::new();
        let mut early = HashSet::new();
        let mut unfit = HashSet::new();
        {
            let mut memory = lock(&held.memory);
            let record = self.record(id, &mut memory).clone();
            for known in entries.iter().filter_map(|entry| known(&record, entry)) {
                let fresh = memory
                    .newer
                    .get(&known.sha512)
                    .is_some_and(|offer| offer.fit == *fit && offer.at.elapsed() < NEWEST_FOR);
                if fresh || known.version.is_none() {
                    continue;
                }
                match known.channel {
                    Some(Channel::Beta | Channel::Alpha) => early.insert(known.sha512),
                    _ => releases.insert(known.sha512),
                };
                if !version_fits(known, fit) {
                    unfit.insert(known.sha512);
                }
            }
        }

        // What an unusable answer was about stays unasked, and the rest is noted.
        let mut unusable = None;
        let mut newest = HashMap::new();
        if !releases.is_empty() {
            let asked: Vec<Sha512> = releases.iter().copied().collect();
            let answer = within(self.modrinth.newest(&asked, fit, false)).await;
            match put_off(answer, &mut unusable)? {
                Some(found) => newest = found,
                None => releases.clear(),
            }
        }
        let without = releases
            .iter()
            .filter(|hash| unfit.contains(hash) && !newest.contains_key(hash));
        let asked: Vec<Sha512> = early.iter().chain(without).copied().collect();
        if !asked.is_empty() {
            let answer = within(self.modrinth.newest(&asked, fit, true)).await;
            match put_off(answer, &mut unusable)? {
                Some(found) => newest.extend(found),
                None => {
                    for hash in &asked {
                        releases.remove(hash);
                        early.remove(hash);
                    }
                }
            }
        }

        let mut told = false;
        {
            let mut memory = lock(&held.memory);
            let at = Instant::now();
            for hash in releases.into_iter().chain(early) {
                let version = newest.get(&hash).cloned();
                let offer = Offer {
                    at,
                    fit: fit.clone(),
                    version,
                };
                let now = offer.version.as_ref().map(|version| version.id.clone());
                let before = memory.newer.insert(hash, offer);
                told |= before
                    .and_then(|offer| offer.version)
                    .map(|version| version.id)
                    != now;
            }
        }
        if told {
            self.tell();
        }
        unusable.map_or(Ok(()), Err)
    }
}

impl Known {
    fn new(size: u64, modified: i64, sha512: Sha512) -> Known {
        Known {
            size,
            modified,
            sha512,
            project: None,
            slug: None,
            version: None,
            number: None,
            title: None,
            icon: None,
            channel: None,
            environment: None,
            page: None,
            needs: Vec::new(),
            asked: None,
            games: Vec::new(),
            loaders: Vec::new(),
            published: None,
            terrain: false,
            later: serde_json::Map::new(),
        }
    }

    /// Notes which version of Modrinth's the file is.
    fn take(&mut self, version: &Version) {
        self.project = Some(version.project.clone());
        self.version = Some(version.id.clone());
        self.number = Some(version.number.clone());
        self.channel = Some(version.channel);
        self.environment = version.environment.clone();
        self.needs = version.needs.clone();
        self.games = version.games.clone();
        self.loaders = version.loaders.clone();
        self.published = Some(seconds(version.published));
    }

    fn name(&mut self, project: &Project) {
        self.slug = Some(project.slug.clone());
        self.title = Some(project.title.clone());
        self.icon = project.icon.clone();
        self.terrain = project.categories.iter().any(|name| name == "worldgen");
    }
}

/// What is noted of the file as it is now.
pub(super) fn known<'a>(record: &'a Record, entry: &Entry) -> Option<&'a Known> {
    let known = record.files.get(&entry.at)?;
    let same = !entry.folder && known.size == entry.size && known.modified == entry.modified;
    same.then_some(known)
}

pub(super) fn fit_of(server: &Server, kind: Kind) -> Option<Fit> {
    let config = &server.config;
    fit(config.kind, config.loader, &config.game, kind)
}

/// Whether what a file is made for, as far as told, is what the server takes.
fn any_fits(loaders: &[impl AsRef<str>], fit: &Fit) -> bool {
    let mut loaders = loaders.iter().map(AsRef::as_ref).peekable();
    loaders.peek().is_none() || loaders.any(|loader| fit.loaders.contains(&loader))
}

/// Whether the version of Modrinth's the file is fits.
fn version_fits(known: &Known, fit: &Fit) -> bool {
    let game = known.games.is_empty() || known.games.contains(&fit.game);
    game && any_fits(&known.loaders, fit)
}

/// Whether a version can be put into the server: it is made for it, is not for
/// players alone, and has a file.
pub(super) fn takes(version: &Version, fit: &Fit) -> bool {
    let game = version.games.is_empty() || version.games.contains(&fit.game);
    game && any_fits(&version.loaders, fit)
        && version.environment.as_deref() != Some("client_only")
        && version.main_file().is_some()
}

/// The newer version that was offered for the file, if it is one.
fn newer(known: &Known, fit: &Fit, offer: Option<&Offer>) -> Option<Newer> {
    let version = offer.filter(|offer| offer.fit == *fit)?.version.as_ref()?;
    // The answer is from outside: it could name anything.
    if Some(&version.project) != known.project.as_ref() || !takes(version, fit) {
        return None;
    }
    // What fits takes the place of what does not, whenever it was published.
    let later = known
        .published
        .is_none_or(|published| seconds(version.published) > published);
    let is_newer =
        Some(&version.id) != known.version.as_ref() && (later || !version_fits(known, fit));
    is_newer.then(|| Newer {
        version: version.id.clone(),
        number: version.number.clone(),
        beta: version.channel != Channel::Release,
    })
}

fn item(
    entry: &Entry,
    kind: Kind,
    facts: &Facts,
    known: Option<&Known>,
    fit: Option<&Fit>,
    offered: Option<Newer>,
) -> Item {
    let of_modrinth = known.filter(|known| known.version.is_some());
    let from = of_modrinth
        .and_then(|known| {
            let project = known.project.clone()?;
            Some(From::Modrinth {
                slug: known.slug.clone().unwrap_or_else(|| project.clone()),
                project,
                version: known.version.clone()?,
            })
        })
        .unwrap_or(From::Own);
    let fits = fit.is_none_or(|fit| match of_modrinth {
        Some(known) => version_fits(known, fit),
        None => any_fits(&facts.loaders, fit),
    });
    let name = known
        .and_then(|known| known.title.clone())
        .or_else(|| facts.name.clone())
        .unwrap_or_else(|| entry.name_on().to_string());
    // A pack keeps its versions together, so none of it is updated on its own.
    let in_pack = false;
    Item {
        at: ItemId(entry.at.clone()),
        file: entry.file.clone(),
        name,
        version: known
            .and_then(|known| known.number.clone())
            .or_else(|| facts.version.clone()),
        on: entry.on,
        from,
        newer: offered.filter(|_| !in_pack),
        fits,
        needed_by: Vec::new(),
        waiting: None,
        before: None,
        in_pack,
        makes_terrain: match kind {
            Kind::DataPack => facts.makes_terrain,
            Kind::Mod | Kind::Plugin => known.is_some_and(|known| known.terrain),
        },
        icon: known.and_then(|known| known.icon.clone()),
    }
}

/// Fills in, for each item, the names of those that are on and need it. `items`
/// and `entries` are of the same files.
fn name_needs(items: &mut [Item], entries: &[Entry], record: &Record) {
    let known: HashMap<&str, &Known> = entries
        .iter()
        .filter_map(|entry| Some((entry.at.as_str(), known(record, entry)?)))
        .collect();
    let mut needed: Vec<Vec<String>> = vec![Vec::new(); items.len()];
    for needing in items.iter().filter(|item| item.on) {
        let Some(of) = known.get(needing.at.as_str()) else {
            continue;
        };
        for need in of.needs.iter().filter(|need| need.how == How::Required) {
            for (needed, item) in needed.iter_mut().zip(items.iter()) {
                let Some(other) = known.get(item.at.as_str()) else {
                    continue;
                };
                let meant = match &need.project {
                    Some(project) => other.project.as_ref() == Some(project),
                    None => need.version.is_some() && other.version == need.version,
                };
                // Another file of the same project is it, not one that needs it.
                if meant && other.project != of.project && !needed.contains(&needing.name) {
                    needed.push(needing.name.clone());
                }
            }
        }
    }
    for (item, mut names) in items.iter_mut().zip(needed) {
        names.sort_by_cached_key(|name| name.to_lowercase());
        item.needed_by = names;
    }
}

/// What the file says of itself, read again only when it changed.
fn facts_for(held: &Held, server_dir: &Path, entry: &Entry) -> Facts {
    let file = server_dir.join(&entry.path);
    // A folder is small to read, and does not tell when a file in it changed.
    if entry.folder {
        return facts_of_folder(&file).unwrap_or_default();
    }
    if let Some((size, modified, facts)) = lock(&held.memory).facts.get(&entry.at)
        && (*size, *modified) == (entry.size, entry.modified)
    {
        return facts.clone();
    }
    // Nothing is kept of one that cannot be opened for now.
    let Ok(facts) = facts_of(&file) else {
        return Facts::default();
    };
    let read = (entry.size, entry.modified, facts.clone());
    lock(&held.memory).facts.insert(entry.at.clone(), read);
    facts
}

/// The content of this kind that is in the server folder now. [`Error::Link`] if
/// the folder for it is a link, or is below one.
pub(crate) fn scan(server_dir: &Path, kind: Kind) -> Result<Vec<Entry>> {
    // Where they are, and for data packs where the folders that are off are.
    let folders = match kind {
        Kind::Mod => vec![("mods".to_string(), false)],
        Kind::Plugin => vec![("plugins".to_string(), false)],
        // None where `level-name` would leave the server's folder.
        Kind::DataPack => world(server_dir).map_or_else(Vec::new, |world| {
            vec![
                (format!("{world}/datapacks"), false),
                (format!("{world}/datapacks-disabled"), true),
            ]
        }),
    };
    let ending = match kind {
        Kind::Mod | Kind::Plugin => ".jar",
        Kind::DataPack => ".zip",
    };

    // Those that are on, and those that are off with their place while on.
    let mut on = Vec::new();
    let mut off = Vec::new();
    for (folder, aside) in &folders {
        let Some(dir) = folder_at(server_dir, folder)? else {
            continue;
        };
        let failed = |source| Error::Io {
            path: dir.clone(),
            source,
        };
        for found in std::fs::read_dir(&dir).map_err(failed)? {
            let found = found.map_err(failed)?;
            let Ok(file) = found.file_name().into_string() else {
                continue;
            };
            let Ok(meta) = std::fs::symlink_metadata(found.path()) else {
                continue;
            };
            if is_link(&meta) {
                continue;
            }
            let is_dir = meta.is_dir();
            // The game reads a folder of packs whatever it is called.
            let stripped = without_off(&file).filter(|_| !is_dir);
            let name = stripped.unwrap_or(&file);
            let taken = match is_dir {
                true => kind == Kind::DataPack && holds_pack(&found.path()),
                false => ends_in(name, ending),
            };
            if !taken {
                continue;
            }
            let on_place = format!("{}/{name}", folders[0].0);
            let entry = Entry {
                at: String::new(),
                path: format!("{folder}/{file}"),
                on: !(*aside || stripped.is_some()),
                folder: is_dir,
                size: if is_dir { 0 } else { meta.len() },
                modified: if is_dir { 0 } else { written(&meta) },
                file,
            };
            match entry.on {
                true => on.push((on_place, entry)),
                false => off.push((on_place, entry)),
            }
        }
    }

    on.sort_by(|a, b| a.1.path.cmp(&b.1.path));
    off.sort_by(|a, b| a.1.path.cmp(&b.1.path));
    // Windows takes a name in any case, so no two ids differ in that alone.
    let mut taken = HashSet::new();
    let entries = on.into_iter().chain(off).map(|(place, mut entry)| {
        entry.at = match taken.insert(place.to_lowercase()) {
            true => place,
            false => entry.path.clone(),
        };
        entry
    });
    Ok(entries.collect())
}

/// The folder at `at` below the server folder, if there is one.
fn folder_at(server_dir: &Path, at: &str) -> Result<Option<PathBuf>> {
    // One name at a time: what is asked for must be in a folder that is there.
    let ends = at.match_indices('/').map(|(end, _)| end).chain([at.len()]);
    for end in ends {
        if !files::reach(server_dir, &at[..end])?.is_dir() {
            return Ok(None);
        }
    }
    Ok(Some(server_dir.join(at)))
}

fn holds_pack(dir: &Path) -> bool {
    let meta = std::fs::symlink_metadata(dir.join("pack.mcmeta"));
    meta.is_ok_and(|meta| meta.is_file() && !is_link(&meta))
}

fn ends_in(name: &str, ending: &str) -> bool {
    let end = name.len().checked_sub(ending.len());
    let end = end.and_then(|at| name.get(at..));
    end.is_some_and(|end| end.eq_ignore_ascii_case(ending))
}

/// The name without the ending of a file that is off, if it has it.
fn without_off(name: &str) -> Option<&str> {
    ends_in(name, OFF).then(|| &name[..name.len() - OFF.len()])
}

/// When a file was last written, as Windows counts it.
fn written(meta: &std::fs::Metadata) -> i64 {
    use std::os::windows::fs::MetadataExt;
    meta.last_write_time().try_into().unwrap_or(i64::MAX)
}

fn seconds(time: SystemTime) -> i64 {
    let since = time.duration_since(UNIX_EPOCH).unwrap_or_default();
    since.as_secs().try_into().unwrap_or(i64::MAX)
}

/// The SHA-512 of a file that is no link.
fn sha512_of(file: &Path) -> io::Result<Sha512> {
    let mut opened = open_plain(file)?;
    let meta = opened.metadata()?;
    if is_link(&meta) || !meta.is_file() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let mut digest = sha2::Sha512::new();
    let mut buffer = vec![0; 64 * 1024];
    loop {
        match opened.read(&mut buffer)? {
            0 => return Ok(Sha512(digest.finalize().into())),
            read => digest.update(&buffer[..read]),
        }
    }
}

/// An answer of Modrinth's that cannot be used says nothing of what it was asked
/// about, and the other questions are still asked: it is kept in `unusable` for
/// the end, and `None` is given. Any other error ends the asking at once.
pub(super) fn put_off<T>(answer: Result<T>, unusable: &mut Option<Error>) -> Result<Option<T>> {
    match answer {
        Ok(answer) => Ok(Some(answer)),
        Err(error @ Error::BadAnswer { .. }) => {
            unusable.get_or_insert(error);
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

/// A question to Modrinth that is not waited for without end.
pub(super) async fn within<T>(question: impl Future<Output = Result<T>>) -> Result<T> {
    let answered = tokio::time::timeout(QUESTION, question).await;
    answered.unwrap_or(Err(Error::Offline))
}
