//! What a friend needs of a server: the mods it runs that are not for a server
//! alone, what its modpack has for players, what the host added for friends
//! only, and what is recommended to them.
//!
//! What runs is what is in the folder: what is asked of a server that is on
//! waits outside the folder until its next start.

use std::collections::{HashMap, HashSet};
use std::fs::{File, OpenOptions};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

use mcsm_link::{
    Loader, LoaderKind, MAX_FILES, MAX_OPTIONS, MAX_SIZE, MODRINTH_FILES, Modpack, Pack, Place,
    Source, folded_name, is_version, jvm_allowed, shown_text,
};
use sha2::Digest;
use tokio::time::Instant;
use windows_sys::Win32::Storage::FileSystem::{
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_DELETE, FILE_SHARE_READ,
};

use super::{AddedFrom, Chosen, Friends, order};
use crate::Result;
use crate::content::facts::Facts;
use crate::content::{Contents, Kind, Mods, Running, Sha512, fit, sha512_of, written};
use crate::files::handles::is_link;
use crate::http::hex;
use crate::model::{ArclightLoader, Server, ServerKind};
use crate::packs::{PackNote, PlayersNote, players_dir};
use crate::web_files::{curseforge_page, origin, search_for};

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

/// The memory a friend's game is recommended with this many mods, in MiB, where
/// the host chose none.
pub fn recommended_memory(mods: usize) -> u32 {
    match mods {
        0 => 2048,
        _ => crate::packs::memory_for(mods, 4096),
    }
}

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

/// A file of a list that this PC sends, as it was when it was hashed.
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
        crate::files::reach(&self.root, &self.at).ok()?;
        let file = OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_DELETE)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(self.root.join(&self.at))
            .ok()?;
        let meta = file.metadata().ok()?;
        let same = meta.len() == self.size && written(&meta) == self.modified;
        (meta.is_file() && !is_link(&meta) && same).then_some(file)
    }
}

/// One file of a list, with what is needed to tell it from the others.
struct Entry {
    file: mcsm_link::File,
    /// Where this PC has it, if it sends it.
    given: Option<Given>,
    /// The project of Modrinth's and what the mod calls itself, as far as known.
    project: Option<String>,
    mod_id: Option<String>,
}

/// The files of a list as they are gathered: what the server has first, then
/// what the host added, then what the modpack has for players. None of a later
/// part is taken that would be an earlier one twice in the game.
#[derive(Default)]
struct Gathered {
    entries: Vec<Entry>,
    projects: HashSet<String>,
    mod_ids: HashSet<String>,
}

impl Gathered {
    /// Adds what the other side takes. `demands` says that a file that is there
    /// already must be, if this one must.
    fn add(&mut self, entry: Entry, demands: bool) {
        if !entry.file.is_sendable() {
            return;
        }
        let file = &entry.file;
        let same = self
            .entries
            .iter_mut()
            .find(|had| had.file.place == file.place && had.file.sha512 == file.sha512);
        if let Some(had) = same {
            had.file.must |= demands && file.must;
            return;
        }
        let name = folded_name(&file.name);
        let taken = self
            .entries
            .iter()
            .any(|had| had.file.place == file.place && folded_name(&had.file.name) == name);
        let is = |known: &HashSet<String>, one: &Option<String>| {
            one.as_ref().is_some_and(|one| known.contains(one))
        };
        let there = is(&self.projects, &entry.project) || is(&self.mod_ids, &entry.mod_id);
        if !taken && !(file.place == Place::Mod && there) {
            self.entries.push(entry);
        }
    }

    /// Ends a part: what comes from here on is none of its mods again.
    fn end_part(&mut self) {
        let mods = self
            .entries
            .iter()
            .filter(|one| one.file.place == Place::Mod);
        for one in mods {
            self.projects.extend(one.project.clone());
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
        let listing = self.listing(id);
        let _turn = listing.turn.lock().await;
        let mods = self.mods_now(id).await?;
        let (id, kept) = (id.to_string(), listing.clone());
        self.blocking(move |contents| contents.put_together(&id, &kept, mods))
            .await
    }

    /// The file with this hash, if it is one of a list that was made for a
    /// server that friends see, is still what was hashed, and this PC is who
    /// sends it.
    pub fn friends_bytes(&self, sha512: [u8; 64]) -> Option<File> {
        let friends = Friends::at(self.state());
        self.listings().into_iter().find_map(|(id, listing)| {
            let given = lock(&listing.given).get(&sha512).cloned()?;
            let listed = self.store().ids().contains(&id);
            (listed && friends.shown(&id))
                .then(|| given.open())
                .flatten()
        })
    }

    /// The mod loader a friend's game needs: the server's own, and Fabric for a
    /// server without mods once friends are given one.
    pub fn friends_loader(&self, id: &str) -> Result<Option<Loader>> {
        let config = self
            .store()
            .with_server(id, |server| Ok(server.config.clone()))?;
        let chosen = Friends::at(self.state()).chosen(id)?;
        let of_server = match config.kind {
            ServerKind::Fabric => Some(LoaderKind::Fabric),
            ServerKind::Quilt => Some(LoaderKind::Quilt),
            ServerKind::Forge => Some(LoaderKind::Forge),
            ServerKind::NeoForge => Some(LoaderKind::NeoForge),
            ServerKind::Arclight => config.loader.map(|loader| match loader {
                ArclightLoader::Forge => LoaderKind::Forge,
                ArclightLoader::NeoForge => LoaderKind::NeoForge,
                ArclightLoader::Fabric => LoaderKind::Fabric,
            }),
            _ => None,
        };
        let has_mods = chosen.own.iter().any(|one| one.place == Place::Mod);
        let (kind, build) = match of_server {
            // The build of Arclight is not that of its mod loader.
            Some(kind) => (
                kind,
                (config.kind != ServerKind::Arclight).then_some(config.build),
            ),
            None if config.kind != ServerKind::Arclight && has_mods => (LoaderKind::Fabric, None),
            None => return Ok(None),
        };
        let version = chosen.defaults.loader.or(build);
        Ok(Some(Loader {
            kind,
            version: version.filter(|version| is_version(version)),
        }))
    }

    fn put_together(&self, id: &str, listing: &Listing, mods: Mods) -> Result<Pack> {
        let friends = Friends::at(self.state());
        let chosen = friends.chosen(id)?;
        let Mods {
            server,
            found,
            record,
        } = mods;
        let note: Option<PackNote> = record
            .pack
            .and_then(|pack| serde_json::from_value(pack).ok());
        let players = note.as_ref().and_then(|note| note.players.as_ref());

        let mut gathered = Gathered::default();
        let config = &server.config;
        let loaders = fit(config.kind, config.loader, &config.game, Kind::Mod);
        let loaders = loaders.map(|fit| fit.loaders).unwrap_or_default();
        for one in found {
            if let Some(entry) = of_server(&server, &loaders, players, one) {
                gathered.add(entry, false);
            }
        }
        gathered.end_part();
        for entry in self.of_own(id, listing, &friends, &chosen) {
            gathered.add(entry, true);
        }
        gathered.end_part();
        for entry in of_players(&server, players) {
            gathered.add(entry, false);
        }

        let mut entries = gathered.entries;
        entries.sort_by_cached_key(|one| (order(one.file.place), folded_name(&one.file.name)));
        entries.truncate(MAX_FILES);
        let mut given = HashMap::new();
        let mut files = Vec::with_capacity(entries.len());
        for entry in entries {
            if let Some(one) = entry.given {
                given.insert(entry.file.sha512, one);
            }
            files.push(entry.file);
        }
        let modpack = note.as_ref().and_then(|note| {
            let (modpack, one) = self.modpack(id, listing, note)?;
            if let Some(one) = one {
                given.insert(modpack.sha512, one);
            }
            Some(modpack)
        });

        let mods = files.iter().filter(|file| file.place == Place::Mod).count();
        let memory = chosen.defaults.memory_mb;
        let memory = memory.unwrap_or_else(|| recommended_memory(mods));
        let options = chosen.defaults.jvm.split_whitespace();
        let mut pack = Pack {
            list: 0,
            memory_mb: memory.clamp(MEMORY.0, MEMORY.1),
            jvm: options
                .filter(|option| jvm_allowed(option))
                .take(MAX_OPTIONS)
                .map(str::to_string)
                .collect(),
            modpack,
            files,
            left_out: 0,
            left_out_needed: false,
        };
        // Names, numbers and addresses: nothing of it fails to be written.
        let written = serde_json::to_vec(&pack).unwrap_or_default();
        let digest = hex(&sha2::Sha512::digest(written));
        pack.list = friends.number(id, &digest, || {
            self.store().ids().iter().any(|listed| listed == id)
        })?;
        *lock(&listing.given) = given;
        Ok(pack)
    }

    /// What was added for friends only. One whose copy is no longer what was
    /// added is left out.
    fn of_own(
        &self,
        id: &str,
        listing: &Listing,
        friends: &Friends,
        chosen: &Chosen,
    ) -> Vec<Entry> {
        let entries = chosen.own.iter().filter_map(|added| {
            let title = titled(&added.title, &added.name);
            let mut given = None;
            let mut project = None;
            let from = match &added.from {
                AddedFrom::Host { modified } => {
                    let hex = added.sha512.hex();
                    let copy = friends.copies(id).join(&hex);
                    let (size, modified) =
                        listing.copy_is(&copy, added.sha512, added.size, *modified)?;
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
                    project: of,
                    version,
                } => {
                    project = Some(of.clone());
                    Source::Modrinth {
                        url: url.clone(),
                        project: of.clone(),
                        version: version.clone(),
                    }
                }
                AddedFrom::Web { page } => {
                    let class = match added.place {
                        Place::Mod => "mc-mods",
                        Place::ResourcePack => "texture-packs",
                        Place::Shader => "shaders",
                    };
                    web(page.as_deref(), class, &title)
                }
            };
            Some(Entry {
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
                project,
                mod_id: added.mod_id.clone(),
            })
        });
        entries.collect()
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
            from,
        };
        (modpack.size <= MAX_SIZE && modpack.from.is_sendable()).then_some((modpack, given))
    }
}

/// A mod of the server as friends get it, if they do.
fn of_server(
    server: &Server,
    loaders: &[&str],
    players: Option<&PlayersNote>,
    one: Running,
) -> Option<Entry> {
    let Running {
        name,
        at,
        known,
        facts,
    } = one;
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
    let noted = known.title.as_deref().filter(|title| !title.is_empty());
    let title = titled(noted.or(facts.name.as_deref()).unwrap_or(&name), &name);
    let modrinth = match (&known.url, &known.project, &known.version) {
        (Some(url), Some(project), Some(version)) => Some(Source::Modrinth {
            url: url.clone(),
            project: project.clone(),
            version: version.clone(),
        }),
        _ => None,
    };
    // What Modrinth has is taken from there. Else what came from CurseForge is
    // never sent from here, whether the record or the file itself says so.
    let from = modrinth.filter(Source::is_sendable).unwrap_or_else(|| {
        let here = origin(&server.dir.join(&at));
        let page = known.page.as_deref().and_then(curseforge_page);
        match known.curseforge || here.curseforge || page.is_some() {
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
        project: known.project,
        mod_id: facts.id,
    })
}

/// What the modpack has for players that no server gets. Its mods are left out
/// once the server is of another game or kind than the pack is for: they would
/// not load there.
fn of_players(server: &Server, players: Option<&PlayersNote>) -> Vec<Entry> {
    let Some(note) = players else {
        return Vec::new();
    };
    let same = note.game == server.config.game && note.kind == server.config.kind;
    let entries = note.players.files.iter().filter_map(|file| {
        let (folder, name) = file.at.split_once('/')?;
        let (place, ending) = match folder {
            "mods" if same => (Place::Mod, ".jar"),
            "resourcepacks" => (Place::ResourcePack, ".zip"),
            "shaderpacks" => (Place::Shader, ".zip"),
            _ => return None,
        };
        if !name.to_ascii_lowercase().ends_with(ending) {
            return None;
        }
        // Only Modrinth has an address a friend can be given. The rest is left
        // to whoever reads the pack's own file.
        let below = file.url.strip_prefix(MODRINTH_FILES)?;
        let mut parts = below.strip_prefix("data/")?.split('/');
        let (project, _, version) = (parts.next()?, parts.next()?, parts.next()?);
        Some(Entry {
            file: mcsm_link::File {
                place,
                name: name.to_string(),
                title: shown_text(name),
                number: None,
                size: file.size,
                sha512: file.sha512.0,
                must: !file.optional,
                from: Source::Modrinth {
                    url: file.url.clone(),
                    project: project.to_string(),
                    version: version.to_string(),
                },
            },
            given: None,
            project: Some(project.to_string()),
            mod_id: None,
        })
    });
    entries.collect()
}

/// Whether the file says that only a server needs it, as far as the loaders of
/// this server read it.
fn calls_server_only(facts: &Facts, loaders: &[&str]) -> bool {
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
