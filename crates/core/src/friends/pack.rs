//! What a friend needs of a server: the mods it runs that are not for a server
//! alone, what its modpack has for players, what the host added for friends
//! only, and what is recommended to them.
//!
//! What runs is what is in the folder: what is asked of a server that is on
//! waits outside the folder until its next start. A jar that is put by hand
//! into the folder of a server that is on is so listed at once, though the
//! server loads it at its next start only.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs::{File, OpenOptions};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

use mcsm_link::{
    Loader, LoaderKind, MAX_FILES, MAX_FRAME, MAX_OPTIONS, MAX_SIZE, MODRINTH_FILES, Modpack, Pack,
    Place, Source, folded_name, is_version, jvm_allowed, shown_text,
};
use sha2::Digest;
use tokio::time::Instant;
use windows_sys::Win32::Storage::FileSystem::{
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_DELETE, FILE_SHARE_READ,
};

use super::{Added, AddedFrom, Chosen, Friends, LoaderFor, may_be_required, order};
use crate::content::facts::Facts;
use crate::content::{
    Contents, HASHES, Kind, Mods, NEWEST_FOR, Running, Sha512, fit, sha512_of, within, written,
};
use crate::files::handles::is_link;
use crate::http::hex;
use crate::model::{ArclightLoader, Server, ServerConfig, ServerKind};
use crate::packs::{PackNote, PlayersFile, PlayersNote, is_for_servers, players_dir, still_laid};
use crate::provider::neoforge_game;
use crate::web_files::{curseforge_page, origin, search_for};
use crate::{Error, Result};

/// The search of CurseForge, before the kind that is searched.
const SEARCH: &str = "https://www.curseforge.com/minecraft/search?class=";
/// What Modrinth calls a version that only a server needs.
const SERVER_ONLY: [&str; 2] = ["server_only", "dedicated_server_only"];
/// And one that a player may be without.
const OPTIONAL: [&str; 3] = [
    "server_only_client_optional",
    "client_or_server",
    "client_or_server_prefers_both",
];
/// What the recommended memory is held to, as the other side holds it.
const MEMORY: (u32, u32) = (512, 65536);

/// The options a friend's game is recommended: those of `jvm` that the other
/// side takes, as many as it takes.
fn options_sent(jvm: &str) -> impl Iterator<Item = &str> {
    let allowed = jvm.split_whitespace().filter(|option| jvm_allowed(option));
    allowed.take(MAX_OPTIONS)
}

/// The options of `jvm` that friends are not sent, in the order they stand.
pub fn options_not_sent(jvm: &str) -> Vec<&str> {
    let mut sent = options_sent(jvm).peekable();
    let options = jvm.split_whitespace();
    options
        .filter(|option| sent.next_if(|one| one == option).is_none())
        .collect()
}

/// The memory a friend's game is recommended with this many mods, in MiB, where
/// the host chose none.
pub fn recommended_memory(mods: usize) -> u32 {
    match mods {
        0 => 2048,
        _ => crate::packs::memory_for(mods, 4096),
    }
}

/// How many addresses in a row may give no answer in time until a look for what is lost
/// ends, as without a net.
const SILENT: usize = 3;

/// What the lists for friends of one server keep while the app runs.
#[derive(Default)]
pub(crate) struct Listing {
    /// Held while a list is made, so that its number is that of what it has.
    turn: tokio::sync::Mutex<()>,
    /// Until when Modrinth is not asked for a list, after that failed.
    pub(crate) quiet: Mutex<Option<Instant>>,
    /// The files of the last list that this PC sends, by their hashes.
    given: Mutex<HashMap<[u8; 64], Given>>,
    /// The copies of the app's own that were seen to be what they were hashed
    /// as, with their size and time of writing then.
    checked: Mutex<HashMap<PathBuf, (u64, i64)>>,
    /// What Modrinth was seen to have no more, by the hash and the address: the same bytes
    /// can be there under another.
    lost: Mutex<HashSet<([u8; 64], String)>>,
    /// Held while that is looked at.
    looking: tokio::sync::Mutex<()>,
    /// The list that was last looked through for them, and until when that holds.
    looked: Mutex<Option<(u64, Instant)>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Listing {
    /// The size and time of writing of the copy at `path`, if it is what was
    /// hashed. It is read only if it is not as it was then.
    fn copy_is(&self, path: &Path, sha512: Sha512, size: u64, noted: i64) -> Option<(u64, i64)> {
        let meta = std::fs::symlink_metadata(path).ok()?;
        if !meta.is_file() || is_link(&meta) || meta.len() != size {
            return None;
        }
        let now = (size, written(&meta));
        if now.1 == noted || lock(&self.checked).get(path) == Some(&now) {
            return Some(now);
        }
        sha512_of(path).is_ok_and(|found| found == sha512).then(|| {
            lock(&self.checked).insert(path.to_path_buf(), now);
            now
        })
    }
}

/// A file of a list that this PC sends, as it was when it was hashed. Its bytes
/// are not hashed again when it is sent: whoever takes them checks them by
/// their hash.
#[derive(Clone)]
struct Given {
    /// A folder, and the place of the file below it.
    root: PathBuf,
    at: String,
    size: u64,
    modified: i64,
}

impl Given {
    /// The file, if it is still what was hashed: no link is followed to it, and
    /// nobody writes to it while it is open.
    fn open(&self) -> Option<File> {
        let file = reached(&self.root, &self.at, |path| {
            OpenOptions::new()
                .read(true)
                .share_mode(FILE_SHARE_READ | FILE_SHARE_DELETE)
                .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
                .open(path)
                .ok()
        })?;
        let meta = file.metadata().ok()?;
        let same = meta.len() == self.size && written(&meta) == self.modified;
        (meta.is_file() && !is_link(&meta) && same).then_some(file)
    }
}

/// Does `open` with the place of `at` below `root`, if no link is on the way.
/// The folders on the way are held until that is done, so that none of them is
/// exchanged for another meanwhile.
fn reached<T>(root: &Path, at: &str, open: impl FnOnce(&Path) -> Option<T>) -> Option<T> {
    let reached = crate::files::reach(root, at).ok()?;
    open(reached.path())
}

/// One file of a list, with what is needed to tell it from the others.
#[derive(Clone)]
struct Entry {
    file: mcsm_link::File,
    /// Where this PC has it, if it sends it.
    given: Option<Given>,
    /// What the mod calls itself, as far as it is a jar that says so.
    mod_id: Option<String>,
}

/// What is not on a list, though it was to be.
#[derive(Clone, Default)]
struct Missing {
    count: usize,
    /// How much of it the game may not be without.
    needed: usize,
}

impl Missing {
    fn one(&mut self, needed: bool) {
        self.count += 1;
        self.needed += usize::from(needed);
    }
}

/// Why friends do not get a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotSent {
    /// The server has it already, or what it would be twice in the game.
    OnServer,
    /// The copy that was kept is not there as it was added.
    Gone,
    /// Another file of the server has its name.
    NameTaken,
    /// It, or the list with it, is larger than may be sent.
    TooLarge,
    /// The list has as many files as one may.
    TooMany,
    /// Its name is none that a friend's PC would take.
    BadName,
    /// Only the file of the modpack has it, and that is not sent.
    PackGone,
    /// Modrinth, where a friend would take it from, has it no more. It is the
    /// one reason for a file that is on the list.
    LeftModrinth,
}

/// What a file that friends do not get is of.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OfWhat {
    /// What was chosen for friends only.
    Own,
    /// What comes with the server or with its modpack.
    Server,
    /// It is the modpack itself.
    Modpack,
}

/// A file that friends were to get and do not.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unsent {
    pub of: OfWhat,
    pub place: Place,
    /// By which it is known among what was chosen, or the name it has on the
    /// server.
    pub name: String,
    pub title: String,
    pub sha512: [u8; 64],
    pub why: NotSent,
}

impl NotSent {
    /// Whether the file is on the list all the same.
    pub fn is_listed(self) -> bool {
        self == NotSent::LeftModrinth
    }
}

impl Unsent {
    fn of_own(added: &Added, why: NotSent) -> Unsent {
        Unsent {
            of: OfWhat::Own,
            place: added.place,
            name: added.name.clone(),
            title: titled(&added.title, &added.name),
            sha512: added.sha512.0,
            why,
        }
    }
}

/// The files of a list as they are gathered: what the server has first, then
/// what the host added, then what the modpack has for players. None of a later
/// part is taken that would be an earlier one twice in the game.
#[derive(Default)]
struct Gathered {
    missing: Missing,
    entries: Vec<Entry>,
    mod_ids: HashSet<String>,
}

impl Gathered {
    /// Adds what the other side takes. `demands` says that a file that is there
    /// already must be, if this one must.
    fn add(&mut self, entry: Entry, demands: bool) -> Option<NotSent> {
        if !entry.file.is_sendable() {
            self.missing.one(entry.file.must);
            return Some(match entry.file.size > MAX_SIZE {
                true => NotSent::TooLarge,
                false => NotSent::BadName,
            });
        }
        let file = &entry.file;
        let same = self
            .entries
            .iter_mut()
            .find(|had| had.file.place == file.place && had.file.sha512 == file.sha512);
        if let Some(had) = same {
            had.file.must |= demands && file.must;
            return Some(NotSent::OnServer);
        }
        let name = folded_name(&file.name);
        let taken = self
            .entries
            .iter()
            .any(|had| had.file.place == file.place && folded_name(&had.file.name) == name);
        // The same mod is there: nothing is lacking. A project alone does not
        // say that two files are one mod.
        let id = entry.mod_id.as_ref();
        if file.place == Place::Mod && id.is_some_and(|id| self.mod_ids.contains(id)) {
            return Some(NotSent::OnServer);
        }
        match taken {
            true => {
                self.missing.one(file.must);
                Some(NotSent::NameTaken)
            }
            false => {
                self.entries.push(entry);
                None
            }
        }
    }

    /// [`Self::add`] of what comes with the server or its modpack. What friends
    /// lack by it is told to the owner.
    fn add_of_server(&mut self, entry: Entry, unsent: &mut Vec<Unsent>) {
        let file = &entry.file;
        let mut told = Unsent {
            of: OfWhat::Server,
            place: file.place,
            name: file.name.clone(),
            title: file.title.clone(),
            sha512: file.sha512,
            why: NotSent::OnServer,
        };
        if let Some(why) = self.add(entry, false).filter(|it| *it != NotSent::OnServer) {
            told.why = why;
            unsent.push(told);
        }
    }

    /// Ends a part: what comes from here on is none of its mods again.
    fn end_part(&mut self) {
        let mods = self
            .entries
            .iter()
            .filter(|one| one.file.place == Place::Mod);
        for one in mods {
            self.mod_ids.extend(one.mod_id.clone());
        }
    }
}

impl Contents {
    /// What a friend's game needs for the server: every mod that is on and not
    /// for a server alone, as the folder has it now, what its modpack has for
    /// players and what was added for friends only. Plugins and data packs are
    /// not sent. Its number is larger than the last one's only where what is in
    /// it is not the same.
    ///
    /// New files are hashed and asked about at Modrinth, as for the list of the
    /// mods. This PC then sends the files of it that are from [`Source::Host`]
    /// while the server is shown, see [`Self::friends_bytes`].
    pub async fn for_friends(&self, id: &str) -> Result<Pack> {
        Ok(self.for_friends_told(id).await?.0)
    }

    /// [`Self::for_friends`], with what friends were to have and do not get.
    pub async fn for_friends_told(&self, id: &str) -> Result<(Pack, Vec<Unsent>)> {
        Ok(self.listed(id).await?.0)
    }

    /// Looks whether Modrinth still has the files that friends of a server they see
    /// take from there. Only a clear answer counts: a file is lost where Modrinth
    /// does not know it by its hash and has nothing at its address. What it cannot
    /// say now stays as it was.
    pub(crate) async fn look_for_lost(&self, id: &str) {
        if !Friends::at(self.state()).shown(id) {
            return;
        }
        let listing = self.listing(id);
        // One look at a time, and each with the list as it is by then.
        let _turn = listing.looking.lock().await;
        let Ok(pack) = self.for_friends(id).await else {
            return;
        };
        {
            let mut looked = lock(&listing.looked);
            if looked.is_some_and(|(list, until)| list == pack.list && Instant::now() < until) {
                return;
            }
            *looked = Some((pack.list, Instant::now() + NEWEST_FOR));
        }
        let files = pack.files.iter().map(|file| (file.sha512, &file.from));
        let modpack = pack.modpack.iter().map(|pack| (pack.sha512, &pack.from));
        let mut at_modrinth: HashMap<[u8; 64], BTreeSet<&str>> = HashMap::new();
        for (sha512, from) in files.chain(modpack) {
            if let Source::Modrinth { url, .. } = from {
                at_modrinth.entry(sha512).or_default().insert(url);
            }
        }
        let before = lock(&listing.lost).clone();
        // Of another address nothing is known.
        let mut lost = before.clone();
        lost.retain(|(sha512, url)| {
            let urls = at_modrinth.get(sha512);
            urls.is_some_and(|urls| urls.contains(url.as_str()))
        });
        let hashes: Vec<Sha512> = at_modrinth.keys().map(|sha512| Sha512(*sha512)).collect();
        // How many addresses in a row did not answer in time.
        let mut silent = 0;
        'all: for part in hashes.chunks(HASHES) {
            let Ok(found) = within(self.modrinth().by_hashes(part)).await else {
                break;
            };
            let (known, unknown): (Vec<&Sha512>, Vec<&Sha512>) =
                part.iter().partition(|sha512| found.contains_key(sha512));
            lost.retain(|(sha512, _)| !known.contains(&&Sha512(*sha512)));
            // Each can be there under its address all the same.
            let mut addresses = Vec::new();
            for sha512 in unknown {
                let urls = at_modrinth[&sha512.0].iter();
                addresses.extend(urls.map(|url| (sha512.0, url.to_string())));
            }
            for one in addresses {
                let is_gone = self.is_gone(&one.1).await;
                silent = match is_gone {
                    Ok(None) => silent + 1,
                    _ => 0,
                };
                match is_gone {
                    Ok(Some(true)) => _ = lost.insert(one),
                    Ok(Some(false)) => _ = lost.remove(&one),
                    // Nobody answers any more.
                    Err(Error::Offline | Error::TooManyRequests | Error::HttpStatus(429)) => {
                        break 'all;
                    }
                    Ok(None) if silent == SILENT => break 'all,
                    // It says nothing of the others.
                    Ok(None) | Err(_) => {}
                }
            }
        }
        if lost != before {
            *lock(&listing.lost) = lost;
            self.tell();
        }
    }

    /// [`Self::for_friends`], and whether friends are not to have it yet: the
    /// server's pack is missing on it, whose own file is still to be read, and a
    /// game may need it. See [`Self::archive_of`].
    pub async fn for_a_friend(&self, id: &str) -> Result<(Pack, bool)> {
        let ((pack, _), awaits) = self.listed(id).await?;
        Ok((pack, awaits))
    }

    async fn listed(&self, id: &str) -> Result<((Pack, Vec<Unsent>), bool)> {
        let listing = self.listing(id);
        let _turn = listing.turn.lock().await;
        let mods = self.mods_now(id).await?;
        let awaits = mods.awaits_pack;
        let (id, kept) = (id.to_string(), listing.clone());
        let made = self.blocking(move |contents| contents.put_together(&id, &kept, mods));
        Ok((made.await?, awaits))
    }

    /// The file with this hash, if it is one of a list that was made for a
    /// server that friends see, is still what was hashed, and this PC is who
    /// sends it. With it, the id of the server it is given for.
    pub fn friends_bytes(&self, sha512: [u8; 64]) -> Option<(File, String)> {
        self.friends_bytes_from(sha512, |_| true)
    }

    /// The same from a server that `may` give files now. It is asked before a
    /// file is opened, so that its folder can be moved, and once more after.
    pub fn friends_bytes_from(
        &self,
        sha512: [u8; 64],
        may: impl Fn(&str) -> bool,
    ) -> Option<(File, String)> {
        let friends = Friends::at(self.state());
        self.listings().into_iter().find_map(|(id, listing)| {
            let given = lock(&listing.given).get(&sha512).cloned()?;
            let listed = self.store().ids().contains(&id);
            (listed && friends.shown(&id) && may(&id))
                .then(|| given.open())
                .flatten()
                .filter(|_| may(&id))
                .map(|file| (file, id))
        })
    }

    /// The mod loader a friend's game needs: the server's own, and Fabric for a
    /// server without mods once friends are given one.
    pub fn friends_loader(&self, id: &str) -> Result<Option<Loader>> {
        let config = self
            .store()
            .with_server(id, |server| Ok(server.config.clone()))?;
        let chosen = Friends::at(self.state()).chosen(id)?;
        let of_server = loader_kind(config.kind, config.loader);
        let has_mods = chosen.own.iter().any(|one| one.place == Place::Mod);
        let (kind, build) = match of_server {
            // The build of Arclight is not that of its mod loader.
            Some(kind) => (
                kind,
                (config.kind != ServerKind::Arclight).then(|| config.build.clone()),
            ),
            None if config.kind != ServerKind::Arclight && has_mods => (LoaderKind::Fabric, None),
            None => return Ok(None),
        };
        let defaults = &chosen.defaults;
        let own = match (&defaults.loader, &defaults.loader_for) {
            (Some(version), None) => {
                let fits = may_be_for(version, kind, &config);
                let game = config.game.clone();
                let settled =
                    Friends::at(self.state()).settle_loader(id, LoaderFor { kind, game }, fits);
                if let Err(error) = settled {
                    let why = error.kind();
                    tracing::warn!(server = id, "what a loader is for is not noted: {why}");
                }
                fits.then_some(version.as_str())
            }
            _ => defaults.loader_of(kind, &config.game),
        };
        let version = own.map(str::to_string).or(build);
        Ok(Some(Loader {
            kind,
            version: version.filter(|version| is_version(version)),
        }))
    }

    fn put_together(&self, id: &str, listing: &Listing, mods: Mods) -> Result<(Pack, Vec<Unsent>)> {
        let friends = Friends::at(self.state());
        let chosen = friends.chosen(id)?;
        let Mods {
            server,
            found,
            record,
            ..
        } = mods;
        let note: Option<PackNote> = record
            .pack
            .and_then(|pack| serde_json::from_value(pack).ok());
        let players = note.as_ref().and_then(|note| note.players.as_ref());
        let none = BTreeSet::new();
        let curseforge = note.as_ref().map_or(&none, |note| &note.curseforge);
        let addresses = players.map(|note| note.players.addresses.iter());
        let addresses: HashMap<Sha512, &str> = addresses
            .into_iter()
            .flatten()
            .map(|(sha512, url)| (*sha512, url.as_str()))
            .collect();

        let mut gathered = Gathered::default();
        let mut unsent = Vec::new();
        let config = &server.config;
        let loaders = fit(config.kind, config.loader, &config.game, Kind::Mod);
        let noted = Noted {
            loaders: loaders.map(|fit| fit.loaders).unwrap_or_default(),
            players,
            curseforge,
            addresses,
        };
        for one in found {
            if let Some(entry) = of_server(&server, &noted, one) {
                gathered.add_of_server(entry, &mut unsent);
            }
        }
        gathered.end_part();
        unsent.extend(self.of_own(id, listing, &friends, &chosen, curseforge, &mut gathered));
        gathered.end_part();
        // A pack for another game or loader than the server has by now would keep
        // a friend's game from starting. It is kept for when that core is back,
        // and nothing of it is missing until then.
        let waits = players.is_some_and(|note| !is_for(note, config));
        let for_friends = note.as_ref().filter(|_| !waits);
        let brings = players.filter(|_| !waits);
        let (for_players, only_in_pack) = of_players(brings);
        for entry in for_players {
            gathered.add_of_server(entry, &mut unsent);
        }

        let modpack = for_friends.and_then(|note| self.modpack(id, listing, note));
        if let Some(note) = for_friends.filter(|note| lacks_pack(note, modpack.is_some())) {
            gathered.missing.one(false);
            let title = shown_text(&note.name);
            let too_large = players.is_some_and(|players| players.size > MAX_SIZE);
            unsent.push(Unsent {
                of: OfWhat::Modpack,
                place: Place::Mod,
                name: title.clone(),
                title,
                sha512: players.and_then(|it| it.sha512).map_or([0; 64], |it| it.0),
                why: match too_large {
                    true => NotSent::TooLarge,
                    false => NotSent::Gone,
                },
            });
        }
        // Also what both sides need that is not sent by itself.
        let both = brings.into_iter();
        let both = both.flat_map(|note| &note.players.needed_by_both);
        let unlisted = both.filter(|sha512| {
            let mut listed = gathered.entries.iter();
            !listed.any(|one| one.file.sha512 == sha512.0)
        });
        let unlisted = unlisted.count();
        let needs_pack = unlisted > 0 || only_in_pack.iter().any(|file| !file.optional);
        // What the pack's own file brings, too, where it is sent.
        let in_pack: HashSet<[u8; 64]> = brings
            .filter(|_| modpack.is_some())
            .into_iter()
            .flat_map(|note| &note.players.files)
            .filter(|file| listed_for_players(file).is_some())
            .map(|file| file.sha512.0)
            .collect();
        // And what of it also who has the pack already gets.
        let mods_of_pack: HashSet<[u8; 64]> = brings
            .filter(|_| modpack.is_some())
            .into_iter()
            .flat_map(|note| &note.players.files)
            .filter(|file| still_laid(&file.at).is_some())
            .map(|file| file.sha512.0)
            .collect();
        let comes_with_pack = |file: &mcsm_link::File| {
            file.place == Place::Mod && mods_of_pack.contains(&file.sha512)
        };
        let in_both: HashSet<[u8; 64]> = brings
            .into_iter()
            .flat_map(|note| &note.players.needed_by_both)
            .map(|sha512| sha512.0)
            .collect();
        // Without the pack's own file nobody brings what only it has.
        if modpack.is_none() {
            for file in &only_in_pack {
                gathered.missing.one(!file.optional);
                // One of another folder has no list of its own: that the pack is not
                // sent says it.
                let Some((place, name)) = placed(&file.at) else {
                    continue;
                };
                unsent.push(Unsent {
                    of: OfWhat::Server,
                    place,
                    name: name.to_string(),
                    title: shown_text(name),
                    sha512: file.sha512.0,
                    why: NotSent::PackGone,
                });
            }
            (0..unlisted).for_each(|_| gathered.missing.one(true));
        }
        let mut given = HashMap::new();
        let modpack = modpack.map(|(modpack, one)| {
            if let Some(one) = one {
                given.insert(modpack.sha512, one);
            }
            modpack
        });
        // Said only of one that the friend has to download: any other is fetched with
        // the rest.
        let is_by_hand = modpack
            .as_ref()
            .is_some_and(|modpack| matches!(modpack.from, Source::Web { .. }));

        let mut pack = Pack {
            list: u64::MAX,
            memory_mb: MEMORY.1,
            jvm: options_sent(&chosen.defaults.jvm)
                .map(str::to_string)
                .collect(),
            modpack,
            files: Vec::new(),
            left_out: usize::MAX,
            left_out_needed: false,
            needed_out: 0,
            unread_out: 0,
        };
        if let Some(modpack) = &mut pack.modpack {
            modpack.must = is_by_hand && needs_pack;
        }
        let Gathered {
            entries, missing, ..
        } = gathered;
        // What the list says of itself is told by what is on it. Where that makes it too
        // long there is one pass more, with all the room that it can take.
        let mut is_last = false;
        let (fit, dropped) = loop {
            let mut sized = pack.clone();
            if is_last {
                sized.needed_out = usize::MAX;
            }
            let (fit, dropped) = fitting(&sized, entries.clone());
            let mut missing = missing.clone();
            let mut needs_pack = needs_pack;
            for (file, _) in &dropped {
                let of_pack = in_pack.contains(&file.sha512) || in_both.contains(&file.sha512);
                needs_pack |= file.must && of_pack;
                if !comes_with_pack(file) {
                    missing.one(file.must);
                }
            }
            if let Some(modpack) = &mut pack.modpack {
                modpack.must = is_by_hand && needs_pack;
            }
            let mut whole = pack.clone();
            whole.files = fit.iter().map(|one| one.file.clone()).collect();
            whole.needed_out = missing.needed;
            let length = serde_json::to_vec(&whole).map_or(usize::MAX, |it| it.len());
            if is_last || length <= MAX_FRAME {
                pack.left_out = missing.count;
                pack.left_out_needed = missing.needed > 0;
                pack.needed_out = missing.needed;
                break (fit, dropped);
            }
            is_last = true;
        };
        for entry in fit {
            if let Some(one) = entry.given {
                given.insert(entry.file.sha512, one);
            }
            pack.files.push(entry.file);
        }
        // Also one that stood for the very file of the server, which is dropped.
        for (file, why) in dropped {
            // Friends get it all the same.
            if comes_with_pack(&file) {
                continue;
            }
            let is = |one: &&Added| one.place == file.place && one.sha512.0 == file.sha512;
            let mut is_chosen = false;
            for added in chosen.own.iter().filter(is) {
                is_chosen = true;
                unsent.retain(|one| {
                    let own = one.of == OfWhat::Own;
                    !(own && (one.place, &one.name) == (added.place, &added.name))
                });
                unsent.push(Unsent::of_own(added, why));
            }
            if !is_chosen {
                unsent.push(Unsent {
                    of: OfWhat::Server,
                    place: file.place,
                    name: file.name,
                    title: file.title,
                    sha512: file.sha512,
                    why,
                });
            }
        }
        let lost = lock(&listing.lost).clone();
        let is_lost = |from: &Source, sha512: &[u8; 64]| match from {
            Source::Modrinth { url, .. } => lost.contains(&(*sha512, url.clone())),
            _ => false,
        };
        let modpack = pack.modpack.iter();
        for one in modpack.filter(|one| is_lost(&one.from, &one.sha512)) {
            unsent.push(Unsent {
                of: OfWhat::Modpack,
                place: Place::Mod,
                name: one.title.clone(),
                title: one.title.clone(),
                sha512: one.sha512,
                why: NotSent::LeftModrinth,
            });
        }
        let files = pack.files.iter();
        for file in files.filter(|file| is_lost(&file.from, &file.sha512)) {
            let is = |one: &&Added| {
                (one.place, &one.name, one.sha512.0) == (file.place, &file.name, file.sha512)
            };
            unsent.push(match chosen.own.iter().find(is) {
                Some(added) => Unsent::of_own(added, NotSent::LeftModrinth),
                None => Unsent {
                    of: OfWhat::Server,
                    place: file.place,
                    name: file.name.clone(),
                    title: file.title.clone(),
                    sha512: file.sha512,
                    why: NotSent::LeftModrinth,
                },
            });
        }

        let mods = pack.files.iter().filter(|file| file.place == Place::Mod);
        let memory = chosen.defaults.memory_mb;
        let memory = memory.unwrap_or_else(|| recommended_memory(mods.count()));
        pack.memory_mb = memory.clamp(MEMORY.0, MEMORY.1);
        pack.list = 0;
        // Names, numbers and addresses: nothing of it fails to be written.
        let written = serde_json::to_vec(&pack).unwrap_or_default();
        let digest = hex(&sha2::Sha512::digest(written));
        let pack = with_number(pack, || {
            friends.number(id, &digest, || {
                self.store().ids().iter().any(|listed| listed == id)
            })
        })?;
        *lock(&listing.given) = given;
        Ok((pack, unsent))
    }

    /// What was added for friends only. One whose copy is no longer what was
    /// added is not on the list.
    fn of_own(
        &self,
        id: &str,
        listing: &Listing,
        friends: &Friends,
        chosen: &Chosen,
        curseforge: &BTreeSet<Sha512>,
        gathered: &mut Gathered,
    ) -> Vec<Unsent> {
        let mut unsent = Vec::new();
        for added in &chosen.own {
            let mut left_out = |why| unsent.push(Unsent::of_own(added, why));
            let title = titled(&added.title, &added.name);
            let mut given = None;
            let class = match added.place {
                Place::Mod => "mc-mods",
                Place::ResourcePack => "texture-packs",
                Place::Shader => "shaders",
            };
            let from = match &added.from {
                // The very bytes of a mod of a pack from CurseForge.
                AddedFrom::Host { .. } if curseforge.contains(&added.sha512) => {
                    web(None, class, &title)
                }
                AddedFrom::Host { modified } => {
                    let hex = added.sha512.hex();
                    let copy = friends.copies(id).join(&hex);
                    let Some((size, modified)) =
                        listing.copy_is(&copy, added.sha512, added.size, *modified)
                    else {
                        gathered.missing.one(added.must);
                        left_out(NotSent::Gone);
                        continue;
                    };
                    given = Some(Given {
                        root: self.state().to_path_buf(),
                        at: format!("friends/{id}/{hex}"),
                        size,
                        modified,
                    });
                    Source::Host
                }
                AddedFrom::Modrinth {
                    url,
                    project,
                    version,
                } => Source::Modrinth {
                    url: url.clone(),
                    project: project.clone(),
                    version: version.clone(),
                },
                AddedFrom::Web { page } => web(page.as_deref(), class, &title),
            };
            let entry = Entry {
                file: mcsm_link::File {
                    place: added.place,
                    name: added.name.clone(),
                    title,
                    number: numbered(added.number.as_deref()),
                    size: added.size,
                    sha512: added.sha512.0,
                    must: added.must,
                    from,
                },
                given,
                mod_id: added.mod_id.clone(),
            };
            if let Some(why) = gathered.add(entry, true) {
                left_out(why);
            }
        }
        unsent
    }

    /// The pack the server was made of, from whose file friends take its
    /// settings, and where this PC has that file if it sends it.
    fn modpack(
        &self,
        id: &str,
        listing: &Listing,
        note: &PackNote,
    ) -> Option<(Modpack, Option<Given>)> {
        let players = note.players.as_ref()?;
        let sha512 = players.sha512?;
        let title = shown_text(&note.name);
        let mut given = None;
        let from = match &players.url {
            Some(url) => Source::Modrinth {
                url: url.clone(),
                project: note.project.clone()?,
                version: note.version.clone()?,
            },
            None if players.curseforge => searched("modpacks", &title),
            None => {
                let hex = sha512.hex();
                let copy = players_dir(self.state(), id).join(&hex);
                let (size, modified) =
                    listing.copy_is(&copy, sha512, players.size, players.modified)?;
                given = Some(Given {
                    root: self.state().to_path_buf(),
                    at: format!("friends/{id}/pack/{hex}"),
                    size,
                    modified,
                });
                Source::Host
            }
        };
        let modpack = Modpack {
            title,
            number: numbered(note.number.as_deref()),
            size: players.size,
            sha512: sha512.0,
            must: false,
            from,
        };
        (modpack.size <= MAX_SIZE && modpack.from.is_sendable()).then_some((modpack, given))
    }
}

/// The mod loader of a server of this kind.
pub(crate) fn loader_kind(kind: ServerKind, loader: Option<ArclightLoader>) -> Option<LoaderKind> {
    match kind {
        ServerKind::Fabric => Some(LoaderKind::Fabric),
        ServerKind::Quilt => Some(LoaderKind::Quilt),
        ServerKind::Forge => Some(LoaderKind::Forge),
        ServerKind::NeoForge => Some(LoaderKind::NeoForge),
        ServerKind::Arclight => loader.map(|loader| match loader {
            ArclightLoader::Forge => LoaderKind::Forge,
            ArclightLoader::NeoForge => LoaderKind::NeoForge,
            ArclightLoader::Fabric => LoaderKind::Fabric,
        }),
        _ => None,
    }
}

/// Whether the pack is for the game and the mod loader the server has now.
fn is_for(note: &PlayersNote, config: &ServerConfig) -> bool {
    let of_server = loader_kind(config.kind, config.loader);
    note.game == config.game && loader_kind(note.kind, None) == of_server
}

/// Whether a version of a loader can be one of `kind` for the game of the
/// server, as far as its numbers tell: those of NeoForge name the game, those of
/// Forge begin with another one for another game, and only those of Fabric and
/// Quilt, which are for every game, begin with 0.
fn may_be_for(version: &str, kind: LoaderKind, config: &ServerConfig) -> bool {
    let first = |version: &str| version.split('.').next().map(str::to_string);
    let for_all = version.starts_with("0.");
    match kind {
        LoaderKind::Fabric | LoaderKind::Quilt => for_all,
        LoaderKind::NeoForge => neoforge_game(version).as_ref() == Some(&config.game),
        // The build of Arclight says nothing of that of its loader.
        LoaderKind::Forge if config.kind != ServerKind::Forge => !for_all,
        LoaderKind::Forge => first(version) == first(&config.build),
    }
}

/// `pack` with the number that `number` gives it. It is checked as it is sent
/// first, with the longest number there is: none is given out for a list that
/// cannot be sent.
fn with_number(mut pack: Pack, number: impl FnOnce() -> Result<u64>) -> Result<Pack> {
    pack.list = u64::MAX;
    pack.frame().map_err(|_| Error::BadValue {
        key: "friends".to_string(),
        reason: "the list cannot be sent",
    })?;
    pack.list = number()?;
    Ok(pack)
}

/// Whether the file of the server's modpack, or what a player takes from it,
/// is lacking: `given` says whether it is on the list.
fn lacks_pack(note: &PackNote, given: bool) -> bool {
    match note.players {
        Some(_) => !given,
        // A note from before the side of the players was looked at does not
        // say what kind of pack it was: it may have had something for them.
        None => !note.sided,
    }
}

/// Those of `entries` that fit into `pack` as it is sent, those the game may
/// not be without first; the rest is given with why. In the order they are listed.
fn fitting(pack: &Pack, mut entries: Vec<Entry>) -> (Vec<Entry>, Vec<(mcsm_link::File, NotSent)>) {
    let listed = |one: &Entry| (order(one.file.place), folded_name(&one.file.name));
    entries.sort_by_cached_key(|one| (!one.file.must, listed(one)));
    let length = |value: serde_json::Result<Vec<u8>>| value.map_or(MAX_FRAME, |it| it.len());
    let mut used = length(serde_json::to_vec(pack));
    let mut fit = Vec::with_capacity(entries.len().min(MAX_FILES));
    let mut dropped = Vec::new();
    for entry in entries {
        // With the comma before it.
        let size = length(serde_json::to_vec(&entry.file)).saturating_add(1);
        match fit.len() < MAX_FILES && used.saturating_add(size) <= MAX_FRAME {
            true => {
                used += size;
                fit.push(entry);
            }
            false => {
                let why = match fit.len() < MAX_FILES {
                    true => NotSent::TooLarge,
                    false => NotSent::TooMany,
                };
                dropped.push((entry.file, why));
            }
        }
    }
    fit.sort_by_cached_key(listed);
    (fit, dropped)
}

/// What is noted of a server's pack that tells of its mods.
struct Noted<'a> {
    /// The loaders whose mods the server loads.
    loaders: Vec<&'static str>,
    players: Option<&'a PlayersNote>,
    curseforge: &'a BTreeSet<Sha512>,
    /// Where Modrinth has a file, as the list of the pack says it.
    addresses: HashMap<Sha512, &'a str>,
}

/// A mod of the server as friends get it, if they do.
fn of_server(server: &Server, noted: &Noted, one: Running) -> Option<Entry> {
    let Running {
        name,
        at,
        known,
        facts,
    } = one;
    let players = noted.players;
    let loaders = &noted.loaders;
    let environment = known.environment.as_deref().unwrap_or_default();
    let of_pack = |listed: fn(&PlayersNote) -> &Vec<Sha512>| {
        players.is_some_and(|players| listed(players).contains(&known.sha512))
    };
    if SERVER_ONLY.contains(&environment)
        || calls_server_only(&facts, loaders)
        || of_pack(|note| &note.players.not_for_players)
    {
        return None;
    }
    let must = !(OPTIONAL.contains(&environment) || of_pack(|note| &note.players.optional));
    let told = known.title.as_deref().filter(|title| !title.is_empty());
    let title = titled(told.or(facts.name.as_deref()).unwrap_or(&name), &name);
    let modrinth = match (&known.url, &known.project, &known.version) {
        (Some(url), Some(project), Some(version)) => Some(Source::Modrinth {
            url: url.clone(),
            project: project.clone(),
            version: version.clone(),
        }),
        _ => None,
    };
    // What Modrinth has is taken from there, also where only the list of the
    // pack has said so. Else what came from CurseForge is never sent from
    // here, whether the record, the file itself or its pack says so.
    let indexed = noted.addresses.get(&known.sha512);
    let indexed = indexed.and_then(|url| at_modrinth(url));
    let modrinth = modrinth.filter(Source::is_sendable);
    let modrinth = modrinth.or_else(|| indexed.filter(Source::is_sendable));
    let from = modrinth.unwrap_or_else(|| {
        let here = origin(&server.dir.join(&at));
        let page = known.page.as_deref().and_then(curseforge_page);
        let of_pack = noted.curseforge.contains(&known.sha512);
        match known.curseforge || here.curseforge || page.is_some() || of_pack {
            true => web(page.or(here.page).as_deref(), "mc-mods", &title),
            false => Source::Host,
        }
    });
    let given = (from == Source::Host).then(|| Given {
        root: server.dir.clone(),
        at,
        size: known.size,
        modified: known.modified,
    });
    Some(Entry {
        file: mcsm_link::File {
            place: Place::Mod,
            name,
            title,
            number: numbered(known.number.as_deref().or(facts.version.as_deref())),
            size: known.size,
            sha512: known.sha512.0,
            must,
            from,
        },
        given,
        mod_id: facts.id,
    })
}

/// What the modpack has for players that no server gets, as far as the list
/// can name it, and the files that only the pack's own file brings them.
fn of_players(players: Option<&PlayersNote>) -> (Vec<Entry>, Vec<&PlayersFile>) {
    let (mut entries, mut only_in_pack) = (Vec::new(), Vec::new());
    let Some(note) = players else {
        return (entries, only_in_pack);
    };
    for file in &note.players.files {
        // What the players' copy would leave out anyway is not lacking.
        if is_for_servers(&file.at) {
            continue;
        }
        match listed_for_players(file) {
            Some(entry) => entries.push(entry),
            None => only_in_pack.push(file),
        }
    }
    (entries, only_in_pack)
}

/// The folder of the list that a file of a pack is for, and its name there.
fn placed(at: &str) -> Option<(Place, &str)> {
    let (folder, name) = at.split_once('/')?;
    let place = match folder {
        "mods" => Place::Mod,
        "resourcepacks" => Place::ResourcePack,
        "shaderpacks" => Place::Shader,
        _ => return None,
    };
    Some((place, name))
}

/// The entry of a file for players, if the list can name it: it has a folder of
/// the list, and Modrinth, the only address a friend can be given.
fn listed_for_players(file: &PlayersFile) -> Option<Entry> {
    let (place, name) = placed(&file.at)?;
    let ending = match place {
        Place::Mod => ".jar",
        Place::ResourcePack | Place::Shader => ".zip",
    };
    if !name.to_ascii_lowercase().ends_with(ending) {
        return None;
    }
    Some(Entry {
        file: mcsm_link::File {
            place,
            name: name.to_string(),
            title: shown_text(name),
            number: None,
            size: file.size,
            sha512: file.sha512.0,
            must: !file.optional && may_be_required(place),
            from: at_modrinth(&file.url)?,
        },
        given: None,
        mod_id: None,
    })
}

/// The source that an address of Modrinth's files is, as it names the project
/// and the version.
fn at_modrinth(url: &str) -> Option<Source> {
    let below = url.strip_prefix(MODRINTH_FILES)?;
    let mut parts = below.strip_prefix("data/")?.split('/');
    let (project, _, version) = (parts.next()?, parts.next()?, parts.next()?);
    Some(Source::Modrinth {
        url: url.to_string(),
        project: project.to_string(),
        version: version.to_string(),
    })
}

/// Whether the file says that only a server needs it, as far as the loaders of
/// this server read it.
pub fn calls_server_only(facts: &Facts, loaders: &[&str]) -> bool {
    let read = loaders.iter().find(|loader| facts.loaders.contains(loader));
    match read {
        Some(loader) => facts.server_only.contains(loader),
        // Read, if at all, by what runs the mods of another loader.
        None => {
            let mut all = facts.loaders.iter();
            !facts.loaders.is_empty() && all.all(|loader| facts.server_only.contains(loader))
        }
    }
}

/// The title as it is sent: the name of the file where there is none to show.
fn titled(title: &str, name: &str) -> String {
    let title = shown_text(title);
    match title.is_empty() {
        true => shown_text(name),
        false => title,
    }
}

fn numbered(number: Option<&str>) -> Option<String> {
    number.map(shown_text).filter(|number| !number.is_empty())
}

/// The page of CurseForge a friend takes a file from: the one that is noted,
/// or else the search for its title.
fn web(page: Option<&str>, class: &str, title: &str) -> Source {
    let noted = page
        .and_then(curseforge_page)
        .map(|page| Source::Web { page });
    noted
        .filter(Source::is_sendable)
        .unwrap_or_else(|| searched(class, title))
}

fn searched(class: &str, title: &str) -> Source {
    let search = format!("{SEARCH}{class}");
    let mut name = title.to_string();
    loop {
        let from = Source::Web {
            page: search_for(&search, &name),
        };
        // A long name in letters that an address writes out is cut until it
        // fits.
        if from.is_sendable() || name.pop().is_none() {
            return from;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_folders_that_were_looked_at_are_held_while_the_file_is_opened() {
        let dir = tempfile::tempdir().unwrap();
        let mods = dir.path().join("mods");
        std::fs::create_dir(&mods).unwrap();
        std::fs::write(mods.join("a.jar"), "a").unwrap();

        // Nobody can put another folder in the place of one of them.
        let held = reached(dir.path(), "mods/a.jar", |_| {
            Some(std::fs::rename(&mods, dir.path().join("moved")).is_err())
        });

        assert_eq!(held, Some(true));
    }

    #[test]
    fn a_list_that_cannot_be_sent_is_not_given_a_number() {
        // Nothing that is put together is such a one as the parts are now:
        // the check stands for when a limit of the words changes.
        let pack = Pack {
            list: 0,
            memory_mb: 2048,
            jvm: Vec::new(),
            modpack: None,
            files: vec![mcsm_link::File {
                place: Place::Mod,
                name: "a.jar".to_string(),
                title: "a".repeat(mcsm_link::MAX_NAME + 1),
                number: None,
                size: 1,
                sha512: [0; 64],
                must: true,
                from: Source::Host,
            }],
            left_out: 0,
            left_out_needed: false,
            needed_out: 0,
            unread_out: 0,
        };
        let mut asked = false;

        let numbered = with_number(pack, || {
            asked = true;
            Ok(1)
        });

        assert!(numbered.is_err());
        assert!(!asked);
    }
}
