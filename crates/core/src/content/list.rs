//! What is in the folders of a server, and what it is: the folders say which
//! files there are, the files themselves and Modrinth what they are.
//!
//! Modrinth is sent the SHA-512 of files, never a file or its name.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Weak};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures_util::StreamExt;
use serde_json::Value;
use sha2::Digest;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use super::change::Step;
use super::change::later::{self, There};
use super::facts::{Facts, facts_of, facts_of_folder};
use super::modrinth::{Channel, HASHES, How, IDS, Need, Page, Project, Query, Version};
use super::{
    Contents, Fit, From, Held, Item, ItemId, Kind, Known, Newer, Offer, Record, Sha512, Wait, fit,
    kind_of, lock, tab, tabs,
};
use crate::config::world;
use crate::files::RelPath;
use crate::files::handles::{is_link, open_plain};
use crate::friends::loader_kind;
use crate::model::{Server, ServerConfig, ServerKind};
use crate::packs::{self, PackNote, PlayersNote, Source};
use crate::web_files::curseforge_page;
use crate::{Error, Result, exchange, files};

/// How long a question to Modrinth may take as a whole: nothing else limits it.
const QUESTION: Duration = Duration::from_secs(15);
/// How many files are hashed at once.
const AT_ONCE: usize = 4;
/// After how long a file Modrinth did not know, or a project it did not name,
/// is asked about again.
const UNKNOWN_FOR: Duration = Duration::from_secs(24 * 60 * 60);
/// How long nothing is asked again of what got an answer that cannot be used.
const UNUSABLE_FOR: Duration = Duration::from_secs(5 * 60);
/// How long an answer about the newest version of a file is taken as it is.
pub(super) const NEWEST_FOR: Duration = Duration::from_secs(5 * 60);
/// The end of the name of a file that is off.
pub(super) const OFF: &str = ".disabled";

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
    pub(super) fn name_on(&self) -> &str {
        match self.folder {
            true => &self.file,
            false => without_off(&self.file).unwrap_or(&self.file),
        }
    }
}

/// The mods of a server as they are in its folder, for a list for friends.
pub(crate) struct Mods {
    pub(crate) server: Server,
    /// Those that are on.
    pub(crate) found: Vec<Running>,
    pub(crate) record: Record,
    /// For how long the file of an old modpack has been on its way that may be for
    /// the server as it is now.
    pub(crate) pack_comes: Option<Duration>,
}

/// A mod that is on, with all that is known of it.
pub(crate) struct Running {
    /// Its name in `mods`.
    pub(crate) name: String,
    /// Where it is below the server's folder.
    pub(crate) at: String,
    pub(crate) known: Known,
    pub(crate) facts: Facts,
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

    /// The projects of which the server has something of this kind, or is to
    /// have once what waits is done.
    pub async fn projects(&self, id: &str, kind: Kind) -> Result<HashSet<String>> {
        let listed = self.list(id, kind).await?;
        let mut projects: HashSet<String> = listed
            .into_iter()
            .filter_map(|item| match item.from {
                From::Modrinth { project, .. } => Some(project),
                From::Own => None,
            })
            .collect();
        let id = id.to_string();
        let coming = self.blocking(move |contents| contents.coming(&id, kind));
        projects.extend(coming.await);
        Ok(projects)
    }

    /// One page of what Modrinth finds. It is sent what is searched for, what
    /// is narrowed by and the order.
    pub async fn search(&self, query: &Query) -> Result<Page> {
        within(self.modrinth.search(query)).await
    }

    /// Where the settings of the plugin or mod at `at` are, if it has made any:
    /// the folder, and the file in it where they are a single one.
    pub async fn settings_of(
        &self,
        id: &str,
        at: &ItemId,
    ) -> Result<Option<(RelPath, Option<String>)>> {
        let (id, at) = (id.to_string(), at.clone());
        self.blocking(move |contents| {
            let held = contents.held(&id);
            contents.store.with_server(&id, |server| {
                for kind in [Kind::Mod, Kind::Plugin] {
                    if !tabs(server.config.kind).contains(&tab(kind)) {
                        continue;
                    }
                    // What a link leads to is left alone.
                    let Ok(entries) = scan(&server.dir, kind) else {
                        continue;
                    };
                    if let Some(entry) = entries.iter().find(|entry| entry.at == at.0) {
                        let facts = facts_for(&held, &server.dir, entry);
                        return Ok(settings_at(&server.dir, kind, &facts));
                    }
                }
                Ok(None)
            })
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
        let asked: Result<()> = async {
            let mut sent = false;
            for (kind, entries) in &look.found {
                if let Some(fit) = fit_of(&look.server, *kind) {
                    sent |= self
                        .ask_newest(id, &held, *kind, &fit, entries, &mut unusable)
                        .await?;
                }
            }
            // Modrinth is asked anyway, so what was not noted is made good now.
            if sent {
                self.ask_names(id, &held, &look, true, &mut unusable)
                    .await?;
            }
            Ok(())
        }
        .await;
        // What was answered counts, whether or not all of it was.
        self.count(id, &held, &look);
        asked?;
        unusable.map_or(Ok(()), Err)
    }

    /// Counts the updates there are, from what was found and what was answered.
    /// What waits for the next start is chosen already, and not counted.
    fn count(&self, id: &str, held: &Held, look: &Look) {
        let waiting = self.waiting_at(id);
        let mut memory = lock(&held.memory);
        let record = self.record(id, &mut memory).clone();
        let of_pack = of_pack(&record);
        let counts: HashMap<Kind, usize> = look
            .found
            .iter()
            .filter_map(|(kind, entries)| {
                let fit = fit_of(&look.server, *kind)?;
                let left = entries
                    .iter()
                    .filter(|entry| !waiting.contains_key(&super::change::key(&entry.path)));
                let offered = left.filter(|entry| {
                    let known = known(&record, entry);
                    // What is of a pack is not updated on its own.
                    let own = !is_of_pack(&of_pack, entry, known);
                    known.filter(|_| own).is_some_and(|known| {
                        let offer = memory.newer.get(&(*kind, known.sha512));
                        newer(known, &fit, offer).is_some()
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
    }

    /// Drops the counts of the kinds the server has no more.
    fn keep_counts(&self, held: &Held, server: ServerKind) {
        let mut updates = lock(&held.updates);
        let before: usize = updates.values().sum();
        updates.retain(|kind, _| tabs(server).contains(&tab(*kind)));
        if before != updates.values().sum::<usize>() {
            self.tell();
        }
    }

    pub(crate) async fn blocking<T: Send + 'static>(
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
        let record = self.record(id, &mut lock(&held.memory)).clone();
        let facts: Vec<Facts> = entries
            .iter()
            .map(|entry| {
                // Nothing of what the file says of itself would be shown then.
                let told = kind != Kind::DataPack && known(&record, entry).is_some_and(tells_all);
                match told {
                    true => Facts::default(),
                    false => facts_for(held, &server.dir, entry),
                }
            })
            .collect();
        let fit = fit_of(server, kind);
        let of_pack = of_pack(&record);
        let memory = lock(&held.memory);
        let mut items: Vec<Item> = entries
            .iter()
            .zip(&facts)
            .map(|(entry, facts)| {
                let known = known(&record, entry);
                let offered = known.zip(fit.as_ref()).and_then(|(known, fit)| {
                    newer(known, fit, memory.newer.get(&(kind, known.sha512)))
                });
                let in_pack = is_of_pack(&of_pack, entry, known);
                item(entry, kind, facts, known, fit.as_ref(), offered, in_pack)
            })
            .collect();
        drop(memory);
        let waiting = self.waiting_at(id);
        for (item, entry) in items.iter_mut().zip(entries) {
            item.waiting = waiting.get(&super::change::key(&entry.path)).cloned();
        }
        name_needs(kind, &mut items, entries, &record, &self.waiting_steps(id));
        items.sort_by_cached_key(|item| (item.name.to_lowercase(), item.at.clone()));

        self.keep_counts(held, server.config.kind);
        let left = items.iter().filter(|item| item.waiting.is_none());
        let offered = left.filter(|item| item.newer.is_some()).count();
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
        let look = self.look_and_hash(id, held).await?;
        let unusable = self.ask_all(id, held, &look).await?;
        Ok((look, unusable))
    }

    /// Looks into the folders and hashes what is new or changed there. Nobody
    /// is asked about anything.
    async fn look_and_hash(&self, id: &str, held: &Arc<Held>) -> Result<Look> {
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
                    let sha512 = sha512_if(&file, entry.size, entry.modified).ok()?;
                    Some((entry.at, Known::new(entry.size, entry.modified, sha512)))
                })
            })
            .buffer_unordered(AT_ONCE)
            .filter_map(|done| async move { done.ok().flatten() })
            .collect()
            .await;
        if !hashed.is_empty() {
            // While the record cannot be read this goes into its stand-in, and is
            // hashed again: as a record it would take the place of that one.
            self.record(id, &mut lock(&held.memory))
                .files
                .extend(hashed);
            self.write(id, held).await;
        }
        Ok(look)
    }

    /// Asks Modrinth what the files are that were found and are not known.
    async fn ask_all(&self, id: &str, held: &Arc<Held>, look: &Look) -> Result<Option<Error>> {
        let mut unusable = None;
        let sent = self.ask_what(id, held, look, &mut unusable).await?;
        self.ask_names(id, held, look, sent, &mut unusable).await?;
        Ok(unusable)
    }

    /// Asks once more about the files whose version is known and whose address
    /// is not: a record of an earlier version of the app has none.
    async fn ask_addresses(&self, id: &str, held: &Arc<Held>, look: &Look) -> Result<()> {
        let unnoted: HashSet<Sha512> = {
            let mut memory = lock(&held.memory);
            let record = self.record(id, &mut memory).clone();
            look.entries()
                .filter_map(|entry| known(&record, entry))
                .filter(|known| known.version.is_some() && known.url.is_none())
                .filter(|known| !memory.waits(&Wait::Address(known.sha512)))
                .map(|known| known.sha512)
                .collect()
        };
        let unnoted: Vec<Sha512> = unnoted.into_iter().collect();
        for part in unnoted.chunks(HASHES) {
            let found = within(self.modrinth.by_hashes(part)).await?;
            {
                let mut memory = lock(&held.memory);
                memory.hold_off(part.iter().map(|hash| Wait::Address(*hash)), UNKNOWN_FOR);
                for known in self.record(id, &mut memory).files.values_mut() {
                    let version = found.get(&known.sha512);
                    let of_it =
                        |version: &&Version| Some(&version.project) == known.project.as_ref();
                    if let Some(version) = version.filter(of_it) {
                        known.url = address_in(version, known.sha512);
                    }
                }
            }
            self.write(id, held).await;
        }
        Ok(())
    }

    /// Asks about the file of the modpack of a server that was noted without
    /// the side of the players: where Modrinth has it is all that can be had of
    /// that side by now. What is answered is noted, and not asked again.
    /// The pack's own file is downloaded for it only if it `fetches`.
    async fn ask_pack(&self, id: &str, held: &Arc<Held>, fetches: bool) -> Result<()> {
        let noted = {
            let mut memory = lock(&held.memory);
            if memory.waits(&Wait::Pack) {
                return Ok(());
            }
            self.record(id, &mut memory).pack.clone()
        };
        let note = noted.clone();
        let note: Option<PackNote> = note.and_then(|note| serde_json::from_value(note).ok());
        let (Some(noted), Some(note)) = (noted, note) else {
            return Ok(());
        };
        if note.sided || note.players.is_some() {
            return Ok(());
        }
        let (Some(project), Some(version)) = (&note.project, &note.version) else {
            return Ok(());
        };
        let of_it = |one: &&Version| one.id == *version && one.project == *project;
        let unclear = lock(&held.memory).unclear_pack.clone();
        let found = match unclear.filter(|one| of_it(&one)) {
            Some(version) => vec![version],
            None => within(self.modrinth.by_ids(std::slice::from_ref(version))).await?,
        };
        let version = found.iter().find(of_it);
        let file = version.and_then(|version| Some((version, version.main_file()?)));
        // The note stays as it is until that is told.
        let Some((version, file)) = file else {
            lock(&held.memory).hold_off([Wait::Pack], UNKNOWN_FOR);
            return Ok(());
        };
        // Not by the server, whose core may have been changed since.
        if let Some((game, kind)) = only_for(version) {
            let players = PlayersNote::of_modrinth(game, kind, file);
            self.note_players(id, &noted, players).await;
            return Ok(());
        }
        // Then the pack's own file says it. Nobody waits for that download: the
        // list is without the pack until then. While it goes on it is not asked for.
        {
            let mut memory = lock(&held.memory);
            memory.unclear_pack = Some(version.clone());
            if !fetches {
                return Ok(());
            }
            memory.hold_off([Wait::Pack], UNKNOWN_FOR);
            memory.pack_comes = (!memory.pack_failed).then(Instant::now);
        }
        // Always there: this is a method of it.
        let contents = self.me.upgrade().expect("the contents are held");
        let (id, version, file) = (id.to_string(), version.clone(), file.clone());
        tokio::spawn(async move {
            let told = contents.pack_says(version, file.sha512).await;
            let wait = match told {
                Ok(Some((game, kind))) => {
                    let players = PlayersNote::of_modrinth(&game, kind, &file);
                    contents.note_players(&id, &noted, players).await;
                    return;
                }
                Ok(None) => UNKNOWN_FOR,
                Err(error) => {
                    let why = kind_of(&error);
                    tracing::info!(server = id, "the file of the pack is not had yet: {why}");
                    UNUSABLE_FOR
                }
            };
            {
                let held = contents.held(&id);
                let mut memory = lock(&held.memory);
                memory.hold_off([Wait::Pack], wait);
                memory.pack_comes = None;
                memory.pack_failed = true;
            }
            // Who waits for the list has it without the pack.
            contents.tell();
        });
        Ok(())
    }

    /// The game and the kind of server a modpack of Modrinth's is for, by its own
    /// file, which is downloaded for it. `None` if that does not tell.
    async fn pack_says(
        self: &Arc<Self>,
        version: Version,
        sha512: Sha512,
    ) -> Result<Option<(String, ServerKind)>> {
        // One after another for one file: the second finds it in the cache.
        let turn = {
            let mut turns = lock(&self.reading_packs);
            turns.retain(|_, turn| turn.strong_count() > 0);
            let turn = turns.get(&sha512).and_then(Weak::upgrade);
            turn.unwrap_or_else(|| {
                let turn = Arc::default();
                turns.insert(sha512, Arc::downgrade(&turn));
                turn
            })
        };
        let _turn = turn.lock().await;
        let source = Source::Modrinth {
            project: version.project.clone(),
            version,
        };
        match self.look_at_pack(&source, &CancellationToken::new()).await {
            Ok(packs::Read::Pack(pack)) => Ok(Some((pack.game, pack.kind))),
            Ok(_) | Err(Error::BadPack) => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// Notes the side of the players of the pack that was `noted` of a server, but
    /// not over the note of one that has come meanwhile.
    async fn note_players(&self, id: &str, noted: &Value, players: PlayersNote) {
        // As it is by now: the server may have been taken off the list and added again.
        let held = self.held(id);
        {
            let mut memory = lock(&held.memory);
            memory.waits.remove(&Wait::Pack);
            memory.pack_comes = None;
            let record = self.record(id, &mut memory);
            let note = record.pack.as_ref().filter(|pack| *pack == noted);
            let Some(Ok(mut note)) = note.cloned().map(serde_json::from_value::<PackNote>) else {
                return;
            };
            note.players = Some(players);
            note.sided = true;
            record.pack = serde_json::to_value(&note).ok();
        }
        self.write(id, &held).await;
    }

    /// The mods of a server that are on, as they are in its folder now: those
    /// it runs, also while something else waits for its next start. What is new
    /// is hashed and Modrinth asked about it first, as for the list of the mods;
    /// what Modrinth does not tell is not known.
    ///
    /// Fails while what is noted of the contents cannot be read, or is not that of
    /// the folder yet: [`Error::PackUnsettled`].
    ///
    /// The file of an old modpack is had only if it `fetches`.
    pub(crate) async fn mods_now(&self, id: &str, fetches: bool) -> Result<Mods> {
        let held = self.held(id);
        let since = held.exchanged.load(Ordering::SeqCst);
        let turn = held.asking.lock().await;
        let look = self.look_and_hash(id, &held).await?;
        let quiet = lock(&held.friends.quiet).is_some_and(|until| Instant::now() < until);
        if !quiet {
            let asked: Result<()> = async {
                self.ask_all(id, &held, &look).await?;
                self.ask_addresses(id, &held, &look).await?;
                self.ask_pack(id, &held, fetches).await
            }
            .await;
            // A list is made for every friend who asks: what failed is not
            // tried again for each of them.
            if asked.is_err() {
                *lock(&held.friends.quiet) = Some(Instant::now() + UNUSABLE_FOR);
            }
        }
        drop(turn);

        let id = id.to_string();
        self.blocking(move |contents| contents.mods_of(&id, &held, look, since))
            .await
    }

    fn mods_of(&self, id: &str, held: &Held, look: Look, since: u64) -> Result<Mods> {
        let server = look.server;
        // Half of one folder and half of another is no list.
        if exchange::is_unfinished(&self.state, id, &server.dir) {
            return Err(Error::RestoreUnfinished(id.to_string()));
        }
        let has_mods = tabs(server.config.kind).contains(&tab(Kind::Mod));
        let entries = look.found.into_iter().find(|(kind, _)| *kind == Kind::Mod);
        // What a link leads to is left alone, and no list is made of the rest.
        if has_mods && entries.is_none() {
            return Err(Error::Link {
                name: "mods".to_string(),
            });
        }
        // What is noted may be of the files from before until that is settled.
        if crate::core_change::pack_pends(self, id) {
            return Err(Error::PackUnsettled(id.to_string()));
        }
        // Before the record is read: one that has the pack by then waits for nothing.
        let pack_comes = {
            let memory = lock(&held.memory);
            let version = memory.unclear_pack.as_ref();
            let fits = version.is_some_and(|version| may_be_for(version, &server.config));
            memory.pack_comes.filter(|_| fits)
        };
        // It says what is never sent from this PC, so nothing stands in for it.
        let record = self.record_read(id)?;
        let is_told = |pack: &Value| pack.get("players").is_some_and(|told| !told.is_null());
        let pack_comes = pack_comes.filter(|_| !record.pack.as_ref().is_some_and(is_told));
        let mut found = Vec::new();
        for entry in entries.into_iter().flat_map(|(_, entries)| entries) {
            if !entry.on {
                continue;
            }
            let known = match known(&record, &entry) {
                Some(known) => known.clone(),
                // It could not be hashed a moment ago, or has changed since.
                None => {
                    let file = server.dir.join(&entry.path);
                    let sha512 = sha512_if(&file, entry.size, entry.modified)
                        .map_err(|error| crate::files::handles::failed(&file, error))?;
                    Known::new(entry.size, entry.modified, sha512)
                }
            };
            let facts = facts_for(held, &server.dir, &entry);
            found.push(Running {
                name: entry.file,
                at: entry.path,
                known,
                facts,
            });
        }
        if held.exchanged.load(Ordering::SeqCst) != since {
            return Err(Error::Changing(id.to_string()));
        }
        Ok(Mods {
            server,
            found,
            record,
            pack_comes: pack_comes.map(|since| since.elapsed()),
        })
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
        self.keep_counts(held, look.server.config.kind);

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
    /// about lately, and tells whether there was any to ask about.
    async fn ask_what(
        &self,
        id: &str,
        held: &Arc<Held>,
        look: &Look,
        unusable: &mut Option<Error>,
    ) -> Result<bool> {
        let now = seconds(SystemTime::now());
        let unknown: HashSet<Sha512> = {
            let mut memory = lock(&held.memory);
            let record = self.record(id, &mut memory).clone();
            look.entries()
                .filter_map(|entry| known(&record, entry))
                .filter(|known| known.version.is_none())
                // One asked about "later than now" is asked again as well: the
                // clock of the PC was set back.
                .filter(|known| {
                    let since = known.asked.map(|asked| now - asked);
                    let lately = 0..UNKNOWN_FOR.as_secs() as i64;
                    since.is_none_or(|since| !lately.contains(&since))
                })
                .filter(|known| !memory.waits(&Wait::Version(known.sha512)))
                .map(|known| known.sha512)
                .collect()
        };
        let unknown: Vec<Sha512> = unknown.into_iter().collect();
        for part in unknown.chunks(HASHES) {
            let answer = within(self.modrinth.by_hashes(part)).await;
            let Some(found) = put_off(answer, unusable)? else {
                let part = part.iter().map(|hash| Wait::Version(*hash));
                lock(&held.memory).hold_off(part, UNUSABLE_FOR);
                continue;
            };
            {
                let part: HashSet<&Sha512> = part.iter().collect();
                let mut memory = lock(&held.memory);
                for known in self.record(id, &mut memory).files.values_mut() {
                    if !part.contains(&known.sha512) {
                        continue;
                    }
                    known.asked = Some(now);
                    if let Some(version) = found.get(&known.sha512) {
                        known.take(version);
                    }
                }
            }
            self.write(id, held).await;
        }
        Ok(!unknown.is_empty())
    }

    /// Asks for the titles and images of the projects that have none yet, and in
    /// the same questions for those of mods and plugins of which it was never
    /// noted whether they make terrain. For these alone it asks only where
    /// Modrinth is asked `anyway`.
    async fn ask_names(
        &self,
        id: &str,
        held: &Arc<Held>,
        look: &Look,
        anyway: bool,
        unusable: &mut Option<Error>,
    ) -> Result<()> {
        let asked: HashSet<String> = {
            let mut memory = lock(&held.memory);
            let record = self.record(id, &mut memory).clone();
            let free = |known: &&Known| {
                let project = known.project.clone();
                project.is_some_and(|project| !memory.waits(&Wait::Project(project)))
            };
            let untitled: Vec<&Known> = look
                .entries()
                .filter_map(|entry| known(&record, entry))
                .filter(|known| known.title.is_none())
                .filter(free)
                .collect();
            if untitled.is_empty() && !anyway {
                return Ok(());
            }
            let untold = look
                .found
                .iter()
                .filter(|(kind, _)| *kind != Kind::DataPack)
                .flat_map(|(_, entries)| entries)
                .filter_map(|entry| known(&record, entry))
                .filter(|known| !known.terrain_told)
                .filter(free);
            untitled
                .into_iter()
                .chain(untold)
                .filter_map(|known| known.project.clone())
                .collect()
        };
        let asked: Vec<String> = asked.into_iter().collect();
        for part in asked.chunks(IDS) {
            let answer = within(self.modrinth.projects(part)).await;
            let Some(projects) = put_off(answer, unusable)? else {
                let part = part.iter().cloned().map(Wait::Project);
                lock(&held.memory).hold_off(part, UNUSABLE_FOR);
                continue;
            };
            {
                let mut memory = lock(&held.memory);
                // One that a right answer does not name is not listed there.
                let unnamed = part
                    .iter()
                    .filter(|asked| !projects.iter().any(|project| project.id == **asked));
                memory.hold_off(unnamed.cloned().map(Wait::Project), UNKNOWN_FOR);
                for known in self.record(id, &mut memory).files.values_mut() {
                    let project = projects
                        .iter()
                        .find(|project| Some(&project.id) == known.project.as_ref());
                    if let Some(project) = project {
                        known.name(project);
                    }
                }
            }
            if !projects.is_empty() {
                self.write(id, held).await;
            }
        }
        Ok(())
    }

    /// Asks for the newest versions that fit of the files of one kind: releases,
    /// and betas for those that are betas. Where no release fits and what is there
    /// does not either, a beta is the newest there is.
    pub(super) async fn ask_newest(
        &self,
        id: &str,
        held: &Held,
        kind: Kind,
        fit: &Fit,
        entries: &[Entry],
        unusable: &mut Option<Error>,
    ) -> Result<bool> {
        let mut releases = HashSet::new();
        let mut early = HashSet::new();
        let mut unfit = HashSet::new();
        {
            let mut memory = lock(&held.memory);
            let record = self.record(id, &mut memory).clone();
            for known in entries.iter().filter_map(|entry| known(&record, entry)) {
                let fresh = memory
                    .newer
                    .get(&(kind, known.sha512))
                    .is_some_and(|offer| offer.fit == *fit && offer.at.elapsed() < NEWEST_FOR);
                let waits = memory.waits(&Wait::Newest(kind, known.sha512));
                if fresh || waits || known.version.is_none() {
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

        // What asks about betas alone counts as well.
        let sent = !releases.is_empty() || !early.is_empty();
        let releases: Vec<Sha512> = releases.into_iter().collect();
        let mut early: Vec<Sha512> = early.into_iter().collect();
        for part in releases.chunks(HASHES) {
            let found = self.newest_of(held, kind, fit, false, part, unusable);
            let Some(found) = found.await? else {
                continue;
            };
            // One that does not fit and has no release is asked about among the
            // betas, and noted then.
            let (without, told): (Vec<Sha512>, Vec<Sha512>) = part
                .iter()
                .partition(|hash| unfit.contains(*hash) && !found.contains_key(*hash));
            early.extend(without);
            self.note_newest(held, kind, fit, &told, &found);
        }
        for part in early.chunks(HASHES) {
            let found = self.newest_of(held, kind, fit, true, part, unusable);
            if let Some(found) = found.await? {
                self.note_newest(held, kind, fit, part, &found);
            }
        }
        Ok(sent)
    }

    /// One part of the question about the newest versions. `None` if the answer
    /// cannot be used: what it was about waits then.
    async fn newest_of(
        &self,
        held: &Held,
        kind: Kind,
        fit: &Fit,
        betas: bool,
        part: &[Sha512],
        unusable: &mut Option<Error>,
    ) -> Result<Option<HashMap<Sha512, Version>>> {
        let answer = within(self.modrinth.newest(part, fit, betas)).await;
        let found = put_off(answer, unusable)?;
        if found.is_none() {
            let part = part.iter().map(|hash| Wait::Newest(kind, *hash));
            lock(&held.memory).hold_off(part, UNUSABLE_FOR);
        }
        Ok(found)
    }

    /// Keeps what was answered about these files, and tells if it is another
    /// version than before.
    fn note_newest(
        &self,
        held: &Held,
        kind: Kind,
        fit: &Fit,
        asked: &[Sha512],
        found: &HashMap<Sha512, Version>,
    ) {
        let mut told = false;
        {
            let mut memory = lock(&held.memory);
            let at = Instant::now();
            for hash in asked {
                let version = found.get(hash).cloned();
                let offer = Offer {
                    at,
                    fit: fit.clone(),
                    version,
                };
                let now = offer.version.as_ref().map(|version| version.id.clone());
                let before = memory.newer.insert((kind, *hash), offer);
                told |= before
                    .and_then(|offer| offer.version)
                    .map(|version| version.id)
                    != now;
            }
        }
        if told {
            self.tell();
        }
    }
}

impl Known {
    pub(super) fn new(size: u64, modified: i64, sha512: Sha512) -> Known {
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
            url: None,
            curseforge: false,
            needs: Vec::new(),
            asked: None,
            games: Vec::new(),
            loaders: Vec::new(),
            published: None,
            terrain: false,
            terrain_told: false,
            before: None,
            later: serde_json::Map::new(),
        }
    }

    /// Notes which version of Modrinth's the file is.
    pub(super) fn take(&mut self, version: &Version) {
        self.project = Some(version.project.clone());
        self.version = Some(version.id.clone());
        self.number = Some(version.number.clone());
        self.channel = Some(version.channel);
        self.environment = version.environment.clone();
        self.url = address_in(version, self.sha512);
        self.needs = version.needs.clone();
        self.games = version.games.clone();
        self.loaders = version.loaders.clone();
        self.published = Some(seconds(version.published));
    }

    fn name(&mut self, project: &Project) {
        self.slug = Some(project.slug.clone());
        self.title = Some(project.title.clone());
        self.icon = project.icon.clone();
        (self.terrain, self.terrain_told) = (project.makes_terrain(), true);
    }
}

/// Where the version has the file with this hash.
fn address_in(version: &Version, sha512: Sha512) -> Option<String> {
    let mut files = version.files.iter();
    let file = files.find(|file| file.sha512 == sha512);
    file.map(|file| file.url.clone())
}

/// What is known at once of the content in the folder `dir` of a server that
/// was made just now, by its ids: every file that is at a place of `files`,
/// which are in lower case, with the hash that is told there.
pub(super) fn known_in(dir: &Path, files: &HashMap<String, Sha512>) -> Vec<(String, Known)> {
    let mut known = Vec::new();
    for kind in [Kind::Mod, Kind::Plugin, Kind::DataPack] {
        // It only helps: what is not found here is read at the first look.
        let entries = scan(dir, kind).unwrap_or_default();
        for entry in entries.into_iter().filter(|entry| !entry.folder) {
            if let Some(sha512) = files.get(&entry.path.to_lowercase()) {
                let noted = Known::new(entry.size, entry.modified, *sha512);
                known.push((entry.at, noted));
            }
        }
    }
    known
}

/// The files of the modpack the server was made of, by their places in lower
/// case, as far as the record tells.
fn of_pack(record: &Record) -> HashMap<String, Sha512> {
    let pack = record.pack.clone();
    let pack: Option<PackNote> = pack.and_then(|pack| serde_json::from_value(pack).ok());
    pack.map_or_else(HashMap::new, |pack| by_place(&pack))
}

/// The files of a modpack by their places in lower case.
pub(super) fn by_place(pack: &PackNote) -> HashMap<String, Sha512> {
    let files = pack.files.iter();
    files
        .map(|(at, sha512)| (at.to_lowercase(), *sha512))
        .collect()
}

/// Whether the file is still the one that came with the modpack: it has the
/// hash of the pack's file at its place, or at the place it has while it is on
/// or off, as a pack can bring a file either way and the user turn it.
fn is_of_pack(of_pack: &HashMap<String, Sha512>, entry: &Entry, known: Option<&Known>) -> bool {
    let Some(known) = known else {
        return false;
    };
    let turned = |place: &str| match without_off(place) {
        Some(on) => on.to_string(),
        None => format!("{place}{OFF}"),
    };
    let (path, at) = (entry.path.to_lowercase(), entry.at.to_lowercase());
    let places = [turned(&path), turned(&at), path, at];
    places
        .iter()
        .any(|place| of_pack.get(place) == Some(&known.sha512))
}

/// What is noted of the file as it is now.
pub(super) fn known<'a>(record: &'a Record, entry: &Entry) -> Option<&'a Known> {
    let known = record.files.get(&entry.at)?;
    let same = !entry.folder && known.size == entry.size && known.modified == entry.modified;
    same.then_some(known)
}

/// The title that is noted, if it says something.
fn title(known: &Known) -> Option<&str> {
    known.title.as_deref().filter(|title| !title.is_empty())
}

/// Whether the record tells all that is shown of a mod or plugin.
fn tells_all(known: &Known) -> bool {
    title(known).is_some() && known.number.is_some() && known.version.is_some()
}

pub(super) fn fit_of(server: &Server, kind: Kind) -> Option<Fit> {
    let config = &server.config;
    fit(config.kind, config.loader, &config.game, kind)
}

/// Whether what a file is made for, as far as told, is what the server takes.
pub fn any_fits(loaders: &[impl AsRef<str>], fit: &Fit) -> bool {
    let mut loaders = loaders.iter().map(AsRef::as_ref).peekable();
    loaders.peek().is_none() || loaders.any(|loader| fit.loaders.contains(&loader))
}

/// Whether the version of Modrinth's the file is fits.
fn version_fits(known: &Known, fit: &Fit) -> bool {
    let game = known.games.is_empty() || known.games.contains(&fit.game);
    game && any_fits(&known.loaders, fit)
}

/// Whether a version can be put into the server: it names its game and a loader
/// of it, is not for players alone, and has a file. What is chosen has to say so;
/// of what is there already, saying nothing is let pass.
pub(super) fn takes(version: &Version, fit: &Fit) -> bool {
    let loader = |loader: &String| fit.loaders.contains(&loader.as_str());
    version.games.contains(&fit.game)
        && version.loaders.iter().any(loader)
        && version.environment.as_deref() != Some("client_only")
        && version.main_file().is_some()
}

/// Whether the server can take `version` in the place of the file. What Modrinth
/// answers as the newest is not taken at its word.
fn takes_place(version: &Version, known: &Known, fit: &Fit) -> bool {
    let loader = |loader: &String| fit.loaders.contains(&loader.as_str());
    let made_for_it = version.games.contains(&fit.game) && version.loaders.iter().any(loader);
    // A beta for one that is early itself, or where what is there does not fit.
    let early = matches!(known.channel, Some(Channel::Beta | Channel::Alpha));
    let channel = match version.channel {
        Channel::Release => true,
        Channel::Beta => early || !version_fits(known, fit),
        Channel::Alpha => false,
    };
    Some(&version.project) == known.project.as_ref()
        && made_for_it
        && channel
        && version.environment.as_deref() != Some("client_only")
        && version.main_file().is_some()
}

/// The newer version that was offered for the file, if it is one.
fn newer(known: &Known, fit: &Fit, offer: Option<&Offer>) -> Option<Newer> {
    let version = offer.filter(|offer| offer.fit == *fit)?.version.as_ref()?;
    // What fits takes the place of what does not, whenever it was published. With
    // no date of what is there, none is told to be later than it.
    let later = known
        .published
        .is_some_and(|published| seconds(version.published) > published);
    let is_newer = Some(&version.id) != known.version.as_ref()
        && (later || !version_fits(known, fit))
        && takes_place(version, known, fit);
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
    in_pack: bool,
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
        .and_then(title)
        .map(str::to_string)
        .or_else(|| facts.name.clone())
        .unwrap_or_else(|| entry.name_on().to_string());
    Item {
        at: ItemId(entry.at.clone()),
        file: entry.file.clone(),
        name,
        version: known
            .and_then(|known| known.number.clone())
            .or_else(|| facts.version.clone()),
        on: entry.on,
        folder: entry.folder,
        from,
        // A pack keeps its versions together, so none of it is updated on its own.
        newer: offered.filter(|_| !in_pack),
        fits,
        needed_by: Vec::new(),
        // Filled in by whoever knows what waits.
        waiting: None,
        before: known
            .and_then(|known| known.before.as_ref())
            .map(|before| before.number.clone().unwrap_or_else(|| before.file.clone())),
        in_pack,
        // Looked at again: the record is a file that can say anything.
        page: known
            .and_then(|known| known.page.as_deref())
            .and_then(curseforge_page),
        curseforge: known.is_some_and(|known| known.curseforge),
        makes_terrain: match kind {
            Kind::DataPack => facts.makes_terrain,
            Kind::Mod | Kind::Plugin => known.is_some_and(|known| known.terrain),
        },
        icon: known.and_then(|known| known.icon.clone()),
        beta: of_modrinth
            .and_then(|known| known.channel)
            .is_some_and(|channel| channel != Channel::Release),
        // Modrinth names them from the oldest to the newest.
        made_for: of_modrinth
            .zip(fit)
            .filter(|(known, fit)| !known.games.contains(&fit.game))
            .and_then(|(known, _)| known.games.last().cloned()),
    }
}

/// Fills in, for each item, the names of those that need it and are on once
/// all that waits is done. `items` and `entries` are of the same files.
fn name_needs(kind: Kind, items: &mut [Item], entries: &[Entry], record: &Record, waits: &[Step]) {
    let known: Vec<Option<&Known>> = entries.iter().map(|entry| known(record, entry)).collect();
    let now = items.iter().zip(entries).zip(&known);
    let now: Vec<There> = now
        .map(|((item, entry), known)| There {
            kind,
            place: super::change::key(&entry.path),
            on: item.on,
            known: known.cloned(),
            name: item.name.clone(),
        })
        .collect();
    let mut needed: Vec<Vec<String>> = vec![Vec::new(); items.len()];
    for needing in later::after(&now, waits).iter().filter(|one| one.on) {
        let Some(of) = &needing.known else {
            continue;
        };
        for need in of.needs.iter().filter(|need| need.how == How::Required) {
            for (needed, other) in needed.iter_mut().zip(&known) {
                let meant = other.is_some_and(|other| is_meant(need, of, other));
                if meant && !needed.contains(&needing.name) {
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

/// Whether `other` is what `need` of the one noted as `of` means.
fn is_meant(need: &Need, of: &Known, other: &Known) -> bool {
    let meant = match &need.project {
        Some(project) => other.project.as_ref() == Some(project),
        None => need.version.is_some() && other.version == need.version,
    };
    // Another file of the same project is it, not one that needs it.
    meant && other.project != of.project
}

/// What the file says of itself, read again only when it changed.
pub(super) fn facts_for(held: &Held, server_dir: &Path, entry: &Entry) -> Facts {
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

/// What a plugin or mod with these facts has made for its settings. A file names
/// itself, so only a name that stays in its folder is looked for.
fn settings_at(server_dir: &Path, kind: Kind, facts: &Facts) -> Option<(RelPath, Option<String>)> {
    let (top, own) = match kind {
        Kind::Plugin => ("plugins", facts.name.as_deref()?),
        Kind::Mod => ("config", facts.id.as_deref()?),
        Kind::DataPack => return None,
    };
    let top = RelPath::parse(top).ok()?;
    let folder = top.join(own).ok()?;
    let there = |at: &RelPath| folder_at(server_dir, at.as_str()).ok().flatten();
    if there(&folder).is_some() {
        return Some((folder, None));
    }
    if kind == Kind::Plugin {
        return None;
    }
    // A mod calls a single file after itself, or several things that begin so.
    let found = std::fs::read_dir(there(&top)?).ok()?.flatten();
    let mut found: Vec<(String, bool)> = found
        .filter_map(|found| {
            let meta = std::fs::symlink_metadata(found.path()).ok()?;
            let name = found.file_name().into_string().ok()?;
            (!is_link(&meta)).then(|| (name, meta.is_dir()))
        })
        .collect();
    found.sort();
    let begins = |name: &str, after: char| {
        let start = format!("{own}{after}").to_lowercase();
        name.to_lowercase().starts_with(&start)
    };
    let (name, is_dir) = found
        .iter()
        .find(|(name, is_dir)| !is_dir && begins(name, '.'))
        .or_else(|| {
            found
                .iter()
                .find(|(name, _)| begins(name, '-') || begins(name, '_'))
        })?;
    match is_dir {
        true => Some((top.join(name).ok()?, None)),
        false => Some((top, Some(name.clone()))),
    }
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
    // Windows takes a name in any case, so no two ids differ in that alone. A
    // place that is where another one is, or that another has, is not taken: where
    // a file is, no other is.
    let paths: HashSet<String> = on
        .iter()
        .chain(&off)
        .map(|(_, entry)| entry.path.to_lowercase())
        .collect();
    let mut taken = HashSet::new();
    let entries = on.into_iter().chain(off).map(|(place, mut entry)| {
        let lower = place.to_lowercase();
        let of_another = lower != entry.path.to_lowercase() && paths.contains(&lower);
        entry.at = match !of_another && taken.insert(lower) {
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

pub(super) fn ends_in(name: &str, ending: &str) -> bool {
    let end = name.len().checked_sub(ending.len());
    let end = end.and_then(|at| name.get(at..));
    end.is_some_and(|end| end.eq_ignore_ascii_case(ending))
}

/// The name without the ending of a file that is off, if it has it.
pub(super) fn without_off(name: &str) -> Option<&str> {
    ends_in(name, OFF).then(|| &name[..name.len() - OFF.len()])
}

/// When a file was last written, as Windows counts it.
pub(crate) fn written(meta: &std::fs::Metadata) -> i64 {
    use std::os::windows::fs::MetadataExt;
    meta.last_write_time().try_into().unwrap_or(i64::MAX)
}

pub(super) fn seconds(time: SystemTime) -> i64 {
    let since = time.duration_since(UNIX_EPOCH).unwrap_or_default();
    since.as_secs().try_into().unwrap_or(i64::MAX)
}

/// The SHA-512 of a file that is no link, as long as nobody writes to it.
pub fn sha512_of(file: &Path) -> io::Result<Sha512> {
    let opened = open_plain(file)?;
    let meta = opened.metadata()?;
    sha512_as(&opened, &opened, meta.len(), written(&meta))
}

/// The SHA-512 of a file that is no link, if it is of this size and time.
fn sha512_if(file: &Path, size: u64, modified: i64) -> io::Result<Sha512> {
    let opened = open_plain(file)?;
    sha512_as(&opened, &opened, size, modified)
}

/// The SHA-512 of what `from` reads of the opened file, if that is all of the
/// file of this size and time, and it stays so while it is read.
pub(super) fn sha512_as(
    opened: &File,
    mut from: impl Read,
    size: u64,
    modified: i64,
) -> io::Result<Sha512> {
    let check = || {
        let meta = opened.metadata()?;
        let plain = !is_link(&meta) && meta.is_file();
        match plain && meta.len() == size && written(&meta) == modified {
            true => Ok(()),
            false => Err(io::Error::from(io::ErrorKind::InvalidData)),
        }
    };
    check()?;
    let mut digest = sha2::Sha512::new();
    let mut buffer = vec![0; 64 * 1024];
    let mut all = 0;
    loop {
        match from.read(&mut buffer)? {
            0 => break,
            read => {
                digest.update(&buffer[..read]);
                all += read as u64;
            }
        }
    }
    check()?;
    match all == size {
        true => Ok(Sha512(digest.finalize().into())),
        false => Err(io::ErrorKind::UnexpectedEof.into()),
    }
}

/// An answer of Modrinth's that cannot be used says nothing of what it was asked
/// about, and the other questions are still asked: it is kept in `unusable` for
/// the end, and `None` is given. Any other error ends the asking at once.
fn put_off<T>(answer: Result<T>, unusable: &mut Option<Error>) -> Result<Option<T>> {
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
pub async fn within<T>(question: impl Future<Output = Result<T>>) -> Result<T> {
    let answered = tokio::time::timeout(QUESTION, question).await;
    answered.unwrap_or(Err(Error::Offline))
}

/// The kinds of server a version of a modpack names.
fn kinds_of(version: &Version) -> impl Iterator<Item = ServerKind> {
    let loaders = version.loaders.iter();
    loaders.filter_map(|loader| match loader.as_str() {
        "fabric" => Some(ServerKind::Fabric),
        "quilt" => Some(ServerKind::Quilt),
        "forge" => Some(ServerKind::Forge),
        "neoforge" => Some(ServerKind::NeoForge),
        "minecraft" => Some(ServerKind::Vanilla),
        _ => None,
    })
}

/// Whether a version of a modpack names the game and the mod loader of the server:
/// one without a loader needs nothing of a pack.
fn may_be_for(version: &Version, config: &ServerConfig) -> bool {
    let of_server = loader_kind(config.kind, config.loader);
    of_server.is_some()
        && version.games.contains(&config.game)
        && kinds_of(version).any(|kind| loader_kind(kind, None) == of_server)
}

/// The game and the kind of server a version of a modpack is for, if it names no
/// more than one of each.
fn only_for(version: &Version) -> Option<(&str, ServerKind)> {
    let mut kinds = kinds_of(version);
    match (&version.games[..], kinds.next(), kinds.next()) {
        ([game], Some(kind), None) => Some((game, kind)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::content::modrinth::Modrinth;
    use crate::http::Http;
    use crate::model::{JavaChoice, LaunchSpec, ServerConfig, ServerKind};
    use crate::paths::Paths;
    use crate::store::Store;

    #[test]
    fn a_record_of_before_curseforge_was_noted_reads_as_it_did() {
        let page = "https://www.curseforge.com/minecraft/mc-mods/jei";
        let mut written = serde_json::to_value(Known::new(1, 2, Sha512([0; 64]))).unwrap();
        let fields = written.as_object_mut().unwrap();
        fields.remove("curseforge");
        fields.insert("page".into(), page.into());
        let read: Known = serde_json::from_value(written).unwrap();
        assert_eq!((read.curseforge, read.page.as_deref()), (false, Some(page)));
    }

    /// A file that is written to while it is read.
    struct WrittenMeanwhile<'a>(&'a File, &'a Path);

    impl Read for WrittenMeanwhile<'_> {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            let read = self.0.read(buffer)?;
            let later = SystemTime::now() + Duration::from_secs(60);
            File::options()
                .write(true)
                .open(self.1)?
                .set_modified(later)?;
            Ok(read)
        }
    }

    #[test]
    fn a_hash_is_taken_only_of_the_file_that_was_looked_at() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.jar");
        fs::write(&file, b"twelve bytes").unwrap();
        let meta = fs::metadata(&file).unwrap();
        let (size, modified) = (meta.len(), written(&meta));
        assert!(sha512_if(&file, size, modified).is_ok());

        assert!(sha512_if(&file, size + 1, modified).is_err());
        assert!(sha512_if(&file, size, modified - 1).is_err());
        let opened = open_plain(&file).unwrap();
        let short = (&opened).take(size - 1);
        assert!(sha512_as(&opened, short, size, modified).is_err());
        let opened = open_plain(&file).unwrap();
        let meanwhile = WrittenMeanwhile(&opened, &file);
        assert!(sha512_as(&opened, meanwhile, size, modified).is_err());
    }

    #[tokio::test]
    async fn a_file_the_record_tells_all_about_is_not_opened() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::with_roots(&dir.path().join("home"), &dir.path().join("local"));
        let store = Arc::new(Store::open(&paths).unwrap());
        let server = dir.path().join("server");
        let config = ServerConfig {
            schema: 1,
            id: "a".to_string(),
            name: "서버".to_string(),
            kind: ServerKind::Paper,
            loader: None,
            game: "1.21.1".to_string(),
            build: "7".to_string(),
            java: JavaChoice::Auto,
            java_major: 21,
            memory_mb: 2048,
            jvm_args: String::new(),
            launch: LaunchSpec::Jar {
                file: "server.jar".to_string(),
            },
            color: 0,
            settings_ready: false,
        };
        store.add(&server, &config).unwrap();
        fs::create_dir_all(server.join("plugins")).unwrap();
        let mut record = Record::default();
        for (name, title, number) in [
            ("told", "Told", Some("1")),
            ("blank", "", Some("1")),
            ("unnumbered", "Unnumbered", None),
        ] {
            let file = server.join(format!("plugins/{name}.jar"));
            fs::write(&file, b"not a zip").unwrap();
            let meta = fs::metadata(&file).unwrap();
            let mut known = Known::new(meta.len(), written(&meta), Sha512([0; 64]));
            known.version = Some("v1".to_string());
            known.title = Some(title.to_string());
            known.number = number.map(str::to_string);
            record.files.insert(format!("plugins/{name}.jar"), known);
        }
        let http = Arc::new(Http::new(&paths).unwrap());
        // The list asks nobody.
        let modrinth = Modrinth::at(http.clone(), "http://127.0.0.1:1".to_string());
        let contents = Contents::new(&paths, store, http, modrinth);
        let held = contents.held("a");
        lock(&held.memory).record = Some(record);

        let items = contents.list("a", Kind::Plugin).await.unwrap();
        let names: Vec<&str> = items.iter().map(|item| item.name.as_str()).collect();
        // An empty title is none.
        assert_eq!(names, ["blank.jar", "Told", "Unnumbered"]);
        let mut opened: Vec<String> = lock(&held.memory).facts.keys().cloned().collect();
        opened.sort();
        assert_eq!(opened, ["plugins/blank.jar", "plugins/unnumbered.jar"]);
    }
}
