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
use mcsm_core::packs::for_players;
use mcsm_link::{File, Modpack, Pack, Place, Source};

use super::check::{Want, Wanted, folder_of};
use super::record::{self, Ours, State, is_link, plain_folder, written};
use super::{Ask, Fetch, Game, OFF, Plan, Web, failed, key, path_of, store};
use crate::Result;

/// How many other names are tried for a file whose own a file of the friend's
/// has.
const OTHER_NAMES: u32 = 9;

/// What a folder has right in it, by the names as Windows compares them.
pub(super) type Listing = HashMap<String, Entry>;

pub(super) struct Entry {
    /// As it is spelled on the disk.
    pub(super) name: String,
    pub(super) meta: Metadata,
}

impl Entry {
    pub(super) fn is_file(&self) -> bool {
        self.meta.is_file() && !is_link(&self.meta)
    }
}

/// What is in the folder `dir`, which is no link. Nothing if it is not there.
pub(super) fn listing(dir: &Path) -> Result<Listing> {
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
    /// yet, or a mod that it brought is not as it was laid.
    pub(super) pack: Option<Modpack>,
    /// Whether it is another version than the one whose settings were laid.
    pub(super) pack_is_new: bool,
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

    let pack_mods = wanted.pack_mods.iter().flatten();
    let wants: Vec<&Want> = wanted.files.iter().chain(pack_mods).collect();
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

    // The mods the modpack brought stay as they are until its file is read.
    let pack_unread = wanted.pack_mods.is_none() && wanted.modpack.is_some();
    let mut pack_is_stale = false;
    let mut gone = Vec::new();
    for ours in &record.ours {
        if is_wanted.contains(&key(ours.listed())) {
            continue;
        }
        let entry = entry_at(&ours.at).filter(|entry| entry.is_file());
        if ours.of_pack && pack_unread {
            let as_laid = match entry {
                Some(entry) => {
                    hash_now(root, &spelled(&ours.at, entry), entry, ours)?.hex() == ours.sha512
                }
                // One the friend turned off stays off.
                None => entry_at(&format!("{}{OFF}", ours.at)).is_some(),
            };
            match as_laid {
                true => kept.push(ours.clone()),
                false => pack_is_stale = true,
            }
            continue;
        }
        // What the server has no longer goes, if it is still what was laid.
        let Some(entry) = entry else {
            continue;
        };
        let there = spelled(&ours.at, entry);
        let now = hash_now(root, &there, entry, ours)?;
        // Changed since, it is the friend's by now.
        if now.hex() == ours.sha512 {
            gone.push(Gone { there, sha512: now });
        }
    }

    let hex = wanted
        .modpack
        .as_ref()
        .map(|pack| Sha512(pack.sha512).hex());
    let pack_is_new = hex.is_some() && record.pack != hex;
    let pack = wanted.modpack.clone();
    let pack = pack.filter(|_| pack_is_new || pack_is_stale);
    Ok(Looked {
        first,
        record,
        kept,
        lay,
        gone,
        pack,
        pack_is_new,
        folders,
    })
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
        let files = files.map(|file| (&file.name, file.sha512, file.size, &file.from));
        let pack = self.pack.iter();
        let pack = pack.map(|pack| (&pack.title, pack.sha512, pack.size, &pack.from));
        let all = files.chain(pack).map(|(name, sha512, size, from)| Fetch {
            name: name.clone(),
            sha512: Sha512(sha512),
            size,
            part: store::part(store, &Sha512(sha512), size),
            from: from.clone(),
        });
        let mut seen = HashSet::new();
        all.filter(|one| !by_hand(&one.from) && !store::has(store, &one.sha512, one.size))
            .filter(|one| seen.insert(one.sha512))
            .collect()
    }

    /// What the friend is to download from a page.
    fn by_hand(&self, store: &Path) -> Vec<Web> {
        let lacks = |sha512: [u8; 64], size| !store::has(store, &Sha512(sha512), size);
        let files = self.lay.iter().map(|lay| &lay.file);
        let files = files.map(|file| (&file.title, file.sha512, file.size, file.must, &file.from));
        let pack = self.pack.iter();
        let pack = pack.map(|pack| (&pack.title, pack.sha512, pack.size, false, &pack.from));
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

    /// Whether the file of the modpack is in the store and is none that is
    /// read for a player.
    fn pack_is_unread(&self, store: &Path) -> bool {
        self.pack.as_ref().is_some_and(|pack| {
            let sha512 = Sha512(pack.sha512);
            store::has(store, &sha512, pack.size)
                && matches!(
                    for_players(&store::path(store, &sha512)),
                    Err(CoreError::BadPack)
                )
        })
    }

    /// What is to do, for what the store has now.
    pub(super) fn plan(&self, store: &Path, pack: &Pack) -> Plan {
        let fetches = self.fetches(store);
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
            bytes: fetches.iter().map(|one| one.size - one.part).sum(),
            gone: self.gone.iter().map(|gone| last(&gone.there)).collect(),
            by_hand: self.by_hand(store),
            ask: match (self.first, new.is_empty()) {
                (true, _) => Ask::First,
                (false, true) => Ask::Nothing,
                (false, false) => Ask::NewFromHost(names),
            },
            from_host: new.into_iter().map(|(_, sha512)| sha512).collect(),
            lacking: pack.left_out_needed || self.pack_is_unread(store),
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
