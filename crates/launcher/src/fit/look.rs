//! Looking at the folder of a game: which files of the list are there as the
//! app laid them, which are to be laid, and which of the app's go. Names are
//! compared as Windows compares them, by what the folder lists and never by
//! asking for a name, so that neither another spelling nor a short name stands
//! for a file.

use std::collections::{HashMap, HashSet};
use std::fs::Metadata;
use std::path::Path;

use mcsm_core::Error as CoreError;
use mcsm_core::content::{Sha512, sha512_of};
use mcsm_core::packs::PackFile;
use mcsm_link::{File, Modpack, Pack, Place, Source};

use super::check::{Want, Wanted, folder_of};
use super::lay::{Own, is_free, of_index};
use super::record::{self, Brought, LeftOut, Ours, State, is_link, plain_folder, written};
use super::{Ask, Fetch, Game, Lacks, OFF, Plan, Web, failed, key, once_each, path_of, store};
use crate::Result;
use crate::count::{Does, count};

/// How many other names are tried for a file whose own a file of the friend's
/// has.
const OTHER_NAMES: u32 = 9;

/// What a folder has right in it, by the names as Windows compares them.
pub(crate) type Listing = HashMap<String, Entry>;

pub(crate) struct Entry {
    /// As it is spelled on the disk.
    pub(crate) name: String,
    pub(crate) meta: Metadata,
}

impl Entry {
    pub(crate) fn is_file(&self) -> bool {
        self.meta.is_file() && !is_link(&self.meta)
    }
}

/// What is in the folder `dir`, which is no link. Nothing if it is not there.
pub(crate) fn listing(dir: &Path) -> Result<Listing> {
    count(Does::Walks, dir);
    let mut found = Listing::new();
    if !plain_folder(dir)? {
        return Ok(found);
    }
    for entry in std::fs::read_dir(dir).map_err(failed(dir))? {
        let entry = entry.map_err(failed(dir))?;
        let meta = entry.metadata().map_err(failed(dir))?;
        // One that cannot be written down is no file of a list.
        if let Ok(name) = entry.file_name().into_string() {
            found.insert(key(&name), Entry { name, meta });
        }
    }
    Ok(found)
}

/// What the folder of a game has, held against what its server has.
pub(super) struct Looked {
    /// Nothing was fitted yet.
    pub(super) first: bool,
    pub(super) record: State,
    /// The files of the app that are as the list has them.
    pub(super) kept: Vec<Ours>,
    pub(super) lay: Vec<Lay>,
    pub(super) gone: Vec<Gone>,
    /// The modpack whose own file is to be read: its settings are not laid
    /// yet, or it is not known or not had what mods it brings.
    pub(super) pack: Option<Modpack>,
    /// Whether it is another version than the one whose settings were laid.
    pub(super) pack_is_new: bool,
    /// What the modpack has beside its mods and Modrinth did not have when its settings
    /// were laid, as far as its place is free still.
    pub(super) left: Vec<PackFile>,
    /// The folders the list names, as they are.
    pub(super) folders: HashMap<Place, Listing>,
}

/// A file of the list that is to be laid.
pub(super) struct Lay {
    pub(super) file: File,
    /// Where it comes to.
    pub(super) at: String,
    /// The place the list names, where that is another.
    pub(super) of: Option<String>,
    pub(super) of_pack: bool,
    pub(super) over: Over,
}

/// What is at the place a file comes to.
pub(super) enum Over {
    Nothing,
    /// The very file the app laid, of which the list has another by now. It
    /// goes.
    Ours(Sha512),
    /// A mod of the friend's under the name of the server's, at this place. It
    /// is turned off.
    Friends {
        there: String,
        sha512: Sha512,
    },
}

/// A file of the app's that the server has no longer.
pub(super) struct Gone {
    pub(super) there: String,
    pub(super) sha512: Sha512,
}

/// The hash of a file of the app's as it is now. It is read only where it is
/// not as it was when it was laid.
fn hash_now(folder: &Path, at: &str, entry: &Entry, noted: &Ours) -> Result<Sha512> {
    let as_noted = entry.meta.len() == noted.size && written(&entry.meta) == noted.written;
    if let (true, Some(sha512)) = (as_noted, Sha512::from_hex(&noted.sha512)) {
        return Ok(sha512);
    }
    hash_of(folder, at)
}

pub(super) fn hash_of(folder: &Path, at: &str) -> Result<Sha512> {
    let path = path_of(folder, at);
    count(Does::Reads, &path);
    Ok(sha512_of(&path).map_err(failed(&path))?)
}

/// The name of a file beside one of the friend's that has its own.
fn other_name(name: &str, number: u32) -> String {
    let (stem, ending) = name.rsplit_once('.').unwrap_or((name, ""));
    match number {
        1 => format!("{stem}.server.{ending}"),
        _ => format!("{stem}.server{number}.{ending}"),
    }
}

pub(super) fn look(game: &Game, wanted: &Wanted) -> Result<Looked> {
    let root = &game.folder;
    let there = plain_folder(root)?;
    let record = record::read(game)?;
    let first = record.is_none();
    let record = record.map(|record| record.now).unwrap_or_default();
    let mut folders = HashMap::new();
    for place in [Place::Mod, Place::ResourcePack, Place::Shader] {
        let found = match there {
            true => listing(&root.join(folder_of(place)))?,
            false => Listing::new(),
        };
        folders.insert(place, found);
    }
    let entry_at = |at: &str| {
        let (folder, name) = at.split_once('/')?;
        let place = [Place::Mod, Place::ResourcePack, Place::Shader]
            .into_iter()
            .find(|place| folder_of(*place) == folder)?;
        folders[&place].get(&key(name))
    };
    let spelled = |at: &str, entry: &Entry| {
        let folder = at.split_once('/').map_or("", |(folder, _)| folder);
        format!("{folder}/{}", entry.name)
    };
    let noted: HashMap<String, &Ours> = record
        .ours
        .iter()
        .map(|ours| (key(ours.listed()), ours))
        .collect();

    // What the game is to have: the files of the list, and of the mods that
    // only the pack brings those that nothing else has.
    let hex = wanted
        .modpack
        .as_ref()
        .map(|pack| Sha512(pack.sha512).hex());
    let brought = wanted.brought.as_ref().or(record.brought.as_ref());
    let brought = brought.filter(|brought| Some(&brought.of) == hex.as_ref());
    let of_pack = match brought {
        Some(brought) => of_pack(game, wanted, &record, &folders[&Place::Mod], brought),
        None => Vec::new(),
    };
    let wants: Vec<&Want> = wanted.files.iter().chain(&of_pack).collect();
    // Every name of the list is known before a file is given another one.
    let mut listed = wanted.listed.clone();
    listed.extend(wants.iter().map(|want| key(&want.at)));
    // And no two files come to one place.
    let mut places = HashSet::new();
    let (mut kept, mut lay) = (Vec::new(), Vec::new());
    let mut is_wanted = HashSet::new();
    for Want { file, at, of_pack } in wants {
        is_wanted.insert(key(at));
        let sha512 = Sha512(file.sha512);
        let mut lay_at = |at: String, of: Option<String>, over: Over| {
            if !places.insert(key(&at)) {
                return Err(CoreError::Exists { name: at });
            }
            lay.push(Lay {
                file: file.clone(),
                at,
                of,
                of_pack: *of_pack,
                over,
            });
            Ok(())
        };
        // Where the app laid it, if that is still a file.
        let ours = noted.get(&key(at)).and_then(|ours| {
            let entry = entry_at(&ours.at).filter(|entry| entry.is_file())?;
            Some((*ours, entry))
        });
        if let Some((ours, entry)) = ours {
            let there = spelled(&ours.at, entry);
            let now = hash_now(root, &there, entry, ours)?;
            if now == sha512 {
                kept.push(Ours {
                    size: entry.meta.len(),
                    written: written(&entry.meta),
                    of_pack: *of_pack,
                    ..ours.clone()
                });
                continue;
            }
            if now.hex() == ours.sha512 {
                lay_at(there, ours.of.clone(), Over::Ours(now))?;
                continue;
            }
            // Another file than the one that was laid: the friend's by now, as
            // any other under a name of the server's.
        }
        let Some(entry) = entry_at(at) else {
            lay_at(at.clone(), None, Over::Nothing)?;
            continue;
        };
        let there = spelled(at, entry);
        if is_link(&entry.meta) {
            return Err(CoreError::Link { name: there }.into());
        }
        if !entry.is_file() {
            return Err(CoreError::Exists { name: there }.into());
        }
        // A file of the friend's has the name.
        let theirs = hash_of(root, &there)?;
        if theirs == sha512 {
            // The very file: it stays theirs.
            continue;
        }
        if file.place == Place::Mod {
            // Under one name they are taken for one mod.
            let over = Over::Friends {
                there,
                sha512: theirs,
            };
            lay_at(at.clone(), None, over)?;
            continue;
        }
        let folder = folder_of(file.place);
        let free = (1..=OTHER_NAMES)
            .map(|number| format!("{folder}/{}", other_name(&file.name, number)))
            .find(|other| entry_at(other).is_none() && !listed.contains(&key(other)));
        let free = free.ok_or(CoreError::Exists { name: there })?;
        listed.insert(key(&free));
        lay_at(free, Some(at.clone()), Over::Nothing)?;
    }

    // Until the file of a pack is read, the mods it brought stay as they are.
    let pack_unread = brought.is_none() && wanted.modpack.is_some();
    let mut gone = Vec::new();
    for ours in &record.ours {
        if is_wanted.contains(&key(ours.listed())) {
            continue;
        }
        let Some(entry) = entry_at(&ours.at).filter(|entry| entry.is_file()) else {
            continue;
        };
        let there = spelled(&ours.at, entry);
        let now = hash_now(root, &there, entry, ours)?;
        // Changed since, it is the friend's by now.
        if now.hex() != ours.sha512 {
            continue;
        }
        match ours.of_pack && pack_unread {
            true => kept.push(ours.clone()),
            // What the server has no longer goes.
            false => gone.push(Gone { there, sha512: now }),
        }
    }

    // The file of the pack is read where its settings are not laid, or where
    // it is not known what mods it brings, or one of them is not had.
    let pack_is_new = hex.is_some() && record.pack != hex;
    let left = record.left.iter().filter(|_| hex.is_some() && !pack_is_new);
    let left = left.filter(|one| !wanted.listed.contains(&key(&one.at)) && is_free(root, &one.at));
    let left = left.filter_map(LeftOut::file).collect();
    let lacks = |brought: &Brought| {
        let had = |one: &record::BroughtMod| {
            let sha512 = Sha512::from_hex(&one.sha512);
            sha512.is_some_and(|sha512| store::has(&game.store, &sha512, one.size))
        };
        !brought.mods.iter().all(had)
    };
    let pack = wanted.modpack.clone();
    let pack = pack.filter(|_| pack_is_new || brought.is_none_or(lacks));
    Ok(Looked {
        first,
        record,
        kept,
        lay,
        gone,
        pack,
        pack_is_new,
        left,
        folders,
    })
}

/// What a mod calls itself, if its file says.
pub(super) fn mod_id(file: &Path) -> Option<String> {
    crate::own::facts_at(file)?.id.clone()
}

/// Of the mods that a pack brings by itself, those the game is to have: each
/// mod once, by what it calls itself and by its place. The list goes before the
/// pack, and of two of the pack's the first; none comes at a place of the list,
/// and none that the friend turned off, under whatever name its file has now.
fn of_pack(
    game: &Game,
    wanted: &Wanted,
    record: &State,
    mods: &Listing,
    brought: &Brought,
) -> Vec<Want> {
    let store = &game.store;
    let folder = folder_of(Place::Mod);
    // What the mods of the list call themselves.
    let listed = wanted.files.iter();
    let listed = listed.filter(|want| want.file.place == Place::Mod);
    let mut ids: HashSet<String> = listed
        .filter_map(|want| {
            let sha512 = Sha512(want.file.sha512);
            let mut ours = record.ours.iter();
            let noted = ours
                .find(|ours| key(ours.listed()) == key(&want.at) && ours.sha512 == sha512.hex());
            match noted {
                Some(ours) => ours.mod_id.clone(),
                None if store::has(store, &sha512, want.file.size) => {
                    mod_id(&store::path(store, &sha512))
                }
                // The friend had this very file before: it stays theirs, and is neither
                // noted nor fetched. By its size alone, as it is hashed later: until then
                // only the plan goes by it.
                None => {
                    let there = mods.get(&key(&want.file.name));
                    let there = there
                        .filter(|entry| entry.is_file() && entry.meta.len() == want.file.size)?;
                    mod_id(&game.folder.join(folder).join(&there.name))
                }
            }
        })
        .collect();
    // What is off there and was not turned off by the app, the friend turned
    // off: by its name, and by what it calls itself.
    let mut by_app: HashSet<String> = record.turned_off.iter().map(|one| key(&one.now)).collect();
    // Nor does a file of their own that they turned off on the page of the server.
    by_app.extend(crate::own::off_here(game));
    let off = |entry: &&Entry| {
        let ending = entry.name.len().checked_sub(OFF.len());
        let ending = ending.and_then(|at| entry.name.get(at..));
        entry.is_file()
            && ending.is_some_and(|ending| ending.eq_ignore_ascii_case(OFF))
            && !by_app.contains(&key(&format!("{folder}/{}", entry.name)))
    };
    let off: Vec<&Entry> = mods.values().filter(off).collect();
    let off_names: HashSet<String> = off.iter().map(|entry| key(&entry.name)).collect();
    ids.extend(
        off.iter()
            .filter_map(|entry| mod_id(&game.folder.join(folder).join(&entry.name))),
    );

    let mut places = HashSet::new();
    let mut wants = Vec::new();
    for one in &brought.mods {
        let name = one.at.rsplit('/').next().unwrap_or(&one.at);
        let Some(sha512) = Sha512::from_hex(&one.sha512) else {
            continue;
        };
        let taken = wanted.listed.contains(&key(&one.at))
            || off_names.contains(&key(&format!("{name}{OFF}")))
            || one.mod_id.as_ref().is_some_and(|id| ids.contains(id))
            || !store::has(store, &sha512, one.size)
            || !places.insert(key(&one.at));
        if taken {
            continue;
        }
        ids.extend(one.mod_id.clone());
        wants.push(Want {
            file: File {
                place: Place::Mod,
                name: name.to_string(),
                title: name.to_string(),
                number: None,
                size: one.size,
                sha512: sha512.0,
                must: true,
                // It is in the store, and comes with the pack.
                from: Source::Modrinth {
                    url: String::new(),
                    project: String::new(),
                    version: String::new(),
                },
            },
            at: one.at.clone(),
            of_pack: true,
        });
    }
    wants
}

impl Looked {
    /// The files of the manager's own that would be laid and that the friend
    /// has not agreed to yet: their names, the title of its modpack, and the
    /// hashes.
    fn new_from_host(&self) -> Vec<(String, [u8; 64])> {
        let agreed = |sha512: &[u8; 64]| self.record.agreed.contains(&Sha512(*sha512).hex());
        let files = self.lay.iter().map(|lay| &lay.file);
        let files = files.filter(|file| file.from == Source::Host && !agreed(&file.sha512));
        let pack = self.pack.iter();
        let pack = pack.filter(|pack| pack.from == Source::Host && !agreed(&pack.sha512));
        let names = files.map(|file| (file.name.clone(), file.sha512));
        names
            .chain(pack.map(|pack| (pack.title.clone(), pack.sha512)))
            .collect()
    }

    /// Refuses unless the friend agreed, by `plan`, to the very bytes of every
    /// file of the manager's own that would be laid now and was not before.
    pub(super) fn agreed(&self, plan: &Plan) -> Result<()> {
        let new = self.new_from_host();
        let unseen = new
            .into_iter()
            .find(|(_, sha512)| !plan.from_host.contains(sha512));
        match unseen {
            Some((name, _)) => Err(CoreError::Changed { name }.into()),
            None => Ok(()),
        }
    }

    /// What is to be fetched into the store, of the list and of the modpack's
    /// own file: what is not there, and is not for the friend to download.
    /// Each hash once.
    pub(super) fn fetches(&self, store: &Path) -> Vec<Fetch> {
        let files = self.lay.iter().map(|lay| &lay.file);
        let files = files.map(|file| (&file.name, file.sha512, file.size, &file.from, file.must));
        let pack = self.pack.iter();
        let pack = pack.map(|pack| {
            let must = pack.must || !by_hand(&pack.from);
            (&pack.title, pack.sha512, pack.size, &pack.from, must)
        });
        let all = files.chain(pack);
        // Also by one that the friend downloads.
        let needed: HashSet<[u8; 64]> = all
            .clone()
            .filter_map(|(_, sha512, .., must)| must.then_some(sha512))
            .collect();
        let all = all.filter(|(.., from, _)| !by_hand(from));
        let all = all.map(|(name, sha512, size, from, _)| Fetch {
            name: name.clone(),
            sha512: Sha512(sha512),
            size,
            part: store::part(store, &Sha512(sha512), size),
            from: from.clone(),
            also: Vec::new(),
            must: needed.contains(&sha512),
        });
        let left = self.left.iter();
        let all =
            all.chain(left.map(|one| of_index(&one.at, one.sha512, one.size, &one.url, false)));
        once_each(all.filter(|one| !store::has(store, &one.sha512, one.size)))
    }

    /// What the friend is to download from a page.
    fn by_hand(&self, store: &Path) -> Vec<Web> {
        let lacks = |sha512: [u8; 64], size| !store::has(store, &Sha512(sha512), size);
        let files = self.lay.iter().map(|lay| &lay.file);
        let files = files.map(|file| (&file.title, file.sha512, file.size, file.must, &file.from));
        let pack = self.pack.iter();
        let pack = pack.map(|pack| (&pack.title, pack.sha512, pack.size, pack.must, &pack.from));
        let all = files
            .chain(pack)
            .filter_map(|(title, sha512, size, must, from)| {
                let Source::Web { page } = from else {
                    return None;
                };
                lacks(sha512, size).then(|| Web {
                    title: title.clone(),
                    page: page.clone(),
                    sha512,
                    size,
                    must,
                })
            });
        all.collect()
    }

    /// Whether a file the game may not be without is still for the friend to
    /// download: the folder is not changed without it.
    pub(super) fn waits_by_hand(&self, store: &Path) -> bool {
        self.by_hand(store).iter().any(|one| one.must)
    }

    /// What is to do, for what the store has now. `own` is what the modpack has for a
    /// player, if its file is there.
    pub(super) fn plan(&self, store: &Path, pack: &Pack, own: Option<&Own>, settled: bool) -> Plan {
        let fetches = self.fetches(store);
        let mut of_pack = own.map(|own| own.fetches(store)).unwrap_or_default();
        of_pack.retain(|one| fetches.iter().all(|other| other.sha512 != one.sha512));
        let fetched = |file: &&File| {
            let mut fetches = fetches.iter();
            fetches.any(|one| one.sha512.0 == file.sha512)
        };
        let mut seen = HashSet::new();
        let files = self.lay.iter().map(|lay| &lay.file);
        let files = files
            .filter(fetched)
            .filter(|file| seen.insert(file.sha512));
        let new = self.new_from_host();
        let names = new.iter().map(|(name, _)| name.clone()).collect();
        Plan {
            fetch: files.cloned().collect(),
            bytes: fetches
                .iter()
                .chain(&of_pack)
                .map(|one| one.size - one.part)
                .sum(),
            gone: self.gone.iter().map(|gone| last(&gone.there)).collect(),
            by_hand: self.by_hand(store),
            ask: match (self.first, new.is_empty()) {
                (true, _) => Ask::First,
                (false, true) => Ask::Nothing,
                (false, false) => Ask::NewFromHost(names),
            },
            from_host: new.into_iter().map(|(_, sha512)| sha512).collect(),
            lacking: match own.is_some_and(|own| !own.read) {
                // First what the friend can mend.
                _ if pack.unread_out > 0 => Lacks::Newer,
                true => Lacks::Owner(None),
                false if pack.left_out_needed => {
                    Lacks::Owner((pack.needed_out > 0).then_some(pack.needed_out))
                }
                false => Lacks::Nothing,
            },
            more: own.is_none() && self.pack.as_ref().is_some_and(|it| !by_hand(&it.from)),
            settled,
        }
    }
}

fn by_hand(from: &Source) -> bool {
    matches!(from, Source::Web { .. })
}

/// The last name of a place.
fn last(at: &str) -> String {
    at.rsplit('/').next().unwrap_or(at).to_string()
}
