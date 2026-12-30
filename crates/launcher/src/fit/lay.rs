//! Changing the folder of a game, once all that comes is in the store: every
//! file is put beside first, and then all are exchanged at once, as the server
//! manager exchanges the contents of a server. Whenever the launcher ends, the
//! folder is as it was or as it was to be.
//!
//! Before the first file is put beside, the place of every one is settled, and
//! no two are one as Windows compares names. What is put beside is always a new
//! file: nothing is written into one that is there.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use mcsm_core::Error as CoreError;
use mcsm_core::content::{Sha512, sha512_of};
use mcsm_core::exchange::{Purpose, Unit, spot};
use mcsm_core::packs::{Inside, PackFile, for_players, still_laid, unpack_for_players};
use mcsm_core::store::read_up_to;
use mcsm_link::{Modpack, Place, Source};
use tokio_util::sync::CancellationToken;
use windows_sys::Win32::Foundation::{
    ERROR_INVALID_FUNCTION, ERROR_NOT_SAME_DEVICE, ERROR_NOT_SUPPORTED,
};

use super::check::{Wanted, folder_of};
use super::look::{Entry, Gone, Lay, Listing, Looked, Over, hash_of, look, mod_id};
use super::record::{
    self, Brought, BroughtMod, Coming, LeftOut, Ours, State, Turned, plain_folder, written,
};
use super::{Fetch, Game, Lost, OFF, failed, key, once_each, options, path_of, store};
use crate::Result;
use crate::count::{Does, count};

/// How many names are tried for a mod that is turned off.
const OFF_NAMES: u32 = 9;

/// What the file of a modpack has for a player.
pub(super) struct Own {
    /// The file of the pack, in the store.
    file: PathBuf,
    sha512: Sha512,
    title: String,
    /// The manager sends it itself.
    from_host: bool,
    /// `false` for a file that is no pack that is read: nothing of it is laid,
    /// and it is not noted as laid.
    pub(super) read: bool,
    /// What it holds and what Modrinth gives of its settings and the like, as
    /// far as nothing is at its place. Laid once for a version of the pack.
    inside: Vec<Inside>,
    downloads: Vec<PackFile>,
    /// The mods that only it brings, which are the server's as those of the
    /// list are.
    mods: Vec<PackMod>,
}

/// A mod that the modpack brings, by its place. Its file is in the store, or is
/// fetched there.
struct PackMod {
    at: String,
    sha512: Sha512,
    size: u64,
    optional: bool,
    /// Where Modrinth has it, for one that the pack does not hold itself.
    url: Option<String>,
}

/// Whether the game only reads what is at this place, so that it can be the
/// very file of the store: a jar or a zip right in a folder of the list.
fn is_only_read(at: &str) -> bool {
    let folders = [Place::Mod, Place::ResourcePack, Place::Shader].map(folder_of);
    let ending = |name: &str| {
        let ending = name.len().checked_sub(4).and_then(|at| name.get(at..));
        ending.is_some_and(|it| it.eq_ignore_ascii_case(".jar") || it.eq_ignore_ascii_case(".zip"))
    };
    at.split_once('/').is_some_and(|(above, name)| {
        let of_list = folders.iter().any(|folder| key(folder) == key(above));
        of_list && !name.contains('/') && ending(name)
    })
}

/// Tries whether the file of the store can be in this folder under a second name. The
/// drives are asked: by their letters it cannot be told.
fn links_go(file: &Path, folder: &Path) -> std::io::Result<()> {
    count(Does::Links, folder);
    let mut probe = tempfile::Builder::new();
    let linked = probe
        .prefix(".link-")
        .make_in(folder, |name| std::fs::hard_link(file, name));
    linked.map(drop)
}

/// Whether no file goes from the one drive to the other by a link, as this says of one:
/// they are two, or the drive has no links. Anything else, as that a file has all the
/// names it can have, is of that file alone.
fn is_of_drives(error: &std::io::Error) -> bool {
    let codes = [
        ERROR_NOT_SAME_DEVICE,
        ERROR_NOT_SUPPORTED,
        // What a drive with FAT says.
        ERROR_INVALID_FUNCTION,
    ];
    let code = error.raw_os_error();
    code.is_some_and(|code| codes.contains(&(code as u32)))
}

/// The room that these files of the store take in this folder, as no link goes there.
fn unlinked(files: impl Iterator<Item = (PathBuf, u64)>, folder: &Path) -> u64 {
    // One store is on one drive: what a file of it says of the drives holds for all.
    let mut all_go: Option<bool> = None;
    let unlinked = files.filter(|(file, _)| {
        let goes = all_go.unwrap_or_else(|| {
            let tried = links_go(file, folder);
            if tried.as_ref().err().is_none_or(is_of_drives) {
                all_go = Some(tried.is_ok());
            }
            tried.is_ok()
        });
        !goes
    });
    unlinked.map(|(_, size)| size).sum()
}

/// Reads what the modpack has for a player's game beside the files of the list.
/// Its settings count only for a version of the pack that is `new`, and as far
/// as nothing is at their places: what is there is the friend's by now. The
/// mods it holds itself are taken into the store. `None` while its file is not
/// in the store, as one the friend is to download.
pub(super) fn own(
    game: &Game,
    wanted: &Wanted,
    modpack: &Modpack,
    new: bool,
    cancel: &CancellationToken,
) -> Result<Option<Own>> {
    let sha512 = Sha512(modpack.sha512);
    if !store::has(&game.store, &sha512, modpack.size) {
        return Ok(None);
    }
    store::checked(&game.store, &sha512, &modpack.title)?;
    let (mut own, mods) = read(game, wanted, modpack, new)?;
    if mods.is_empty() {
        return Ok(Some(own));
    }
    // Those it holds itself: each is a file of the store from here on. What it has
    // fetched comes there too.
    let fetched = own.fetches(&game.store);
    let fetched: u64 = fetched.iter().map(|one| one.size).sum();
    let held: u64 = mods.iter().map(|one| one.size).sum();
    super::has_room(game, &game.store, held.saturating_add(fetched))?;
    let unwritten = failed(&game.store);
    let work = tempfile::tempdir_in(&game.store).map_err(unwritten)?;
    unpack_for_players(&own.file, &mods, work.path(), cancel)?;
    for one in mods {
        let (sha512, size) = store::keep(&game.store, &path_of(work.path(), &one.at))?;
        own.mods.push(PackMod {
            at: still_laid(&one.at).unwrap_or(one.at),
            sha512,
            size,
            optional: false,
            url: None,
        });
    }
    Ok(Some(own))
}

/// The same as far as it is known before anything is unpacked, for the plan. `None` where
/// that cannot be told now.
pub(super) fn known(game: &Game, wanted: &Wanted, looked: &Looked) -> Option<Own> {
    let modpack = looked.pack.as_ref()?;
    if !store::has(&game.store, &Sha512(modpack.sha512), modpack.size) {
        return None;
    }
    let (own, _) = read(game, wanted, modpack, looked.pack_is_new).ok()?;
    Some(own)
}

/// Reads the file of a modpack that is in the store: what it has for a player, and the
/// mods it holds itself.
fn read(game: &Game, wanted: &Wanted, modpack: &Modpack, new: bool) -> Result<(Own, Vec<Inside>)> {
    let sha512 = Sha512(modpack.sha512);
    let file = store::path(&game.store, &sha512);
    let mut own = Own {
        file,
        sha512,
        title: modpack.title.clone(),
        from_host: modpack.from == Source::Host,
        read: false,
        inside: Vec::new(),
        downloads: Vec::new(),
        mods: Vec::new(),
    };
    let read = match for_players(&own.file) {
        Ok(read) => read,
        // Nothing of such a file is laid, but all else is. Who asked for the fit
        // is told.
        Err(CoreError::BadPack) => {
            tracing::warn!("the modpack of a server is none that is read for a player");
            return Ok((own, Vec::new()));
        }
        Err(error) => return Err(error.into()),
    };
    own.read = true;
    let (mods, inside): (Vec<Inside>, Vec<Inside>) = read
        .inside
        .into_iter()
        .partition(|one| still_laid(&one.at).is_some());
    let (listed, downloads): (Vec<PackFile>, Vec<PackFile>) = read
        .downloads
        .into_iter()
        .partition(|one| still_laid(&one.at).is_some());
    // What the list names comes by the list, also what is turned off there.
    let free = |at: &str| !wanted.listed.contains(&key(at)) && is_free(&game.folder, at);
    // Settings that are too long to be read are none that are used.
    let usable = |at: &str, size: u64| key(at) != key(options::FILE) || size <= options::MAX;
    let inside = inside.into_iter().filter(|one| usable(&one.at, one.size));
    let downloads = downloads
        .into_iter()
        .filter(|one| usable(&one.at, one.size));
    if new {
        own.inside = inside.filter(|one| free(&one.at)).collect();
        own.downloads = downloads.filter(|one| free(&one.at)).collect();
    }
    own.mods = listed
        .into_iter()
        .map(|one| PackMod {
            at: still_laid(&one.at).unwrap_or(one.at),
            sha512: one.sha512,
            size: one.size,
            optional: one.optional,
            url: Some(one.url),
        })
        .collect();
    Ok((own, mods))
}

impl Own {
    /// What Modrinth is to give of it.
    pub(super) fn fetches(&self, store: &Path) -> Vec<Fetch> {
        let settings = self.downloads.iter();
        let settings =
            settings.map(|one| (&one.at, one.sha512, one.size, Some(&one.url), one.optional));
        let mods = self.mods.iter();
        let mods = mods.map(|one| {
            (
                &one.at,
                one.sha512,
                one.size,
                one.url.as_ref(),
                one.optional,
            )
        });
        let all = settings.chain(mods);
        // Also by one that the pack holds itself.
        let needed = all.clone().filter(|(.., optional)| !optional);
        let needed: HashSet<Sha512> = needed.map(|(_, sha512, ..)| sha512).collect();
        let lacking = all.filter_map(|(at, sha512, size, url, _)| {
            let lacks = !store::has(store, &sha512, size);
            lacks.then_some(of_index(at, sha512, size, url?, needed.contains(&sha512)))
        });
        once_each(lacking)
    }

    /// The mods it brings by itself, as they are noted: with what each calls
    /// itself, as far as its file is in the store.
    fn brought(&self, store: &Path) -> Brought {
        let mut mods: Vec<BroughtMod> = self
            .mods
            .iter()
            .map(|one| BroughtMod {
                at: one.at.clone(),
                sha512: one.sha512.hex(),
                size: one.size,
                mod_id: match store::has(store, &one.sha512, one.size) {
                    true => mod_id(&store::path(store, &one.sha512)),
                    false => None,
                },
            })
            .collect();
        mods.sort_by(|a, b| a.at.cmp(&b.at));
        Brought {
            of: self.sha512.hex(),
            mods,
        }
    }
}

/// What an index of a pack names, to be fetched.
pub(super) fn of_index(at: &str, sha512: Sha512, size: u64, url: &str, must: bool) -> Fetch {
    Fetch {
        name: last(at).to_string(),
        sha512,
        size,
        part: 0,
        // Read as one of Modrinth's own host, over https.
        from: Source::Modrinth {
            url: url.to_string(),
            project: String::new(),
            version: String::new(),
        },
        also: Vec::new(),
        must,
    }
}

/// The last name of a place.
fn last(at: &str) -> &str {
    at.rsplit('/').next().unwrap_or(at)
}

/// Whether nothing is at the place `at` of the folder, and no link or file on
/// the way to it.
pub(super) fn is_free(root: &Path, at: &str) -> bool {
    spot(root, at).is_ok_and(|place| !place.is_there)
}

/// A file of the list that is in the store, and is laid.
struct Comes {
    lay: Lay,
    file: PathBuf,
    mod_id: Option<String>,
}

/// A mod of the friend's that is turned off or on: where it is, and where it
/// goes.
struct Turn {
    there: String,
    to: String,
    sha512: Sha512,
    /// Whether a file of the server comes to where it is.
    taken: bool,
    /// The file of the server's that goes from where it comes to.
    over: Option<String>,
}

/// What is put beside for an exchange.
#[derive(Default)]
struct Prepared {
    units: Vec<Unit>,
    /// The hash of each file that goes, by its place.
    goes: HashMap<String, Sha512>,
    /// The places where something new comes, as Windows compares names.
    new: HashSet<String>,
    /// A place where nothing is and something comes.
    sign: Option<String>,
}

impl Prepared {
    /// Something comes from `at` beside to the same place in the folder, where
    /// nothing is. Into a folder that is not there it comes with that folder.
    fn comes(&mut self, root: &Path, at: &str) -> Result<()> {
        let place = spot(root, at)?;
        if place.is_there {
            return Err(CoreError::Exists { name: place.at }.into());
        }
        let depth = place.at.split('/').count();
        let comes: Vec<&str> = at.split('/').take(depth).collect();
        if self.new.insert(key(&place.at)) {
            self.sign.get_or_insert_with(|| place.at.clone());
            let unit = Unit::new(place.at, false, Some(&comes.join("/")));
            self.units.push(unit);
        }
        Ok(())
    }

    /// The file at `there` goes, which has this hash.
    fn goes(&mut self, there: &str, sha512: Sha512, comes: Option<&str>) {
        self.units.push(Unit::new(there, true, comes));
        self.goes.insert(key(there), sha512);
    }
}

/// The places that are settled for what is put beside: no two are one.
#[derive(Default)]
struct Places(HashSet<String>);

impl Places {
    fn take(&mut self, at: &str) -> Result<()> {
        match self.0.insert(key(at)) {
            true => Ok(()),
            false => Err(CoreError::Exists {
                name: at.to_string(),
            }
            .into()),
        }
    }
}

fn is_jar(name: &str) -> bool {
    let ending = name.len().checked_sub(4).and_then(|at| name.get(at..));
    ending.is_some_and(|ending| ending.eq_ignore_ascii_case(".jar"))
}

/// Makes the folder of the game, if it is not there.
fn make(folder: &Path) -> Result<()> {
    if plain_folder(folder)? {
        return Ok(());
    }
    std::fs::create_dir_all(folder).map_err(failed(folder))?;
    plain_folder(folder).map(drop)
}

/// The mods of the friend's that are turned off, as the server has them once
/// all is done, by its `ids`; those that are turned on again; and those that
/// stay off.
fn turns(
    game: &Game,
    wanted: &Wanted,
    looked: &Looked,
    comes: &[Comes],
    ids: &HashSet<String>,
) -> Result<(Vec<Turn>, Vec<Turn>, Vec<Turned>)> {
    // What the mods that the pack brings call themselves.
    let hex = wanted
        .modpack
        .as_ref()
        .map(|pack| Sha512(pack.sha512).hex());
    let brought = wanted.brought.as_ref().or(looked.record.brought.as_ref());
    let brought = brought.filter(|brought| Some(&brought.of) == hex.as_ref());
    let brought = brought.iter().flat_map(|brought| &brought.mods);
    let of_pack: HashSet<&String> = brought.filter_map(|one| one.mod_id.as_ref()).collect();
    let root = &game.folder;
    let mods = &looked.folders[&Place::Mod];
    let folder = folder_of(Place::Mod);
    // The places that are the server's once all is done.
    let wants = wanted.files.iter();
    let mut servers: HashSet<String> = wants.map(|want| key(&want.at)).collect();
    servers.extend(looked.kept.iter().map(|ours| key(&ours.at)));
    servers.extend(comes.iter().map(|one| key(&one.lay.at)));
    // And those of what goes: the server's still, and free then.
    let going: HashMap<String, &Gone> = looked
        .gone
        .iter()
        .map(|gone| (key(&gone.there), gone))
        .collect();

    let mut taken: HashSet<String> = HashSet::new();
    let mut off_name = |there: &str| {
        let names = (1..=OFF_NAMES).map(|number| match number {
            1 => format!("{there}{OFF}"),
            _ => format!("{there}.{number}{OFF}"),
        });
        let free =
            |name: &String| !mods.contains_key(&key(last(name))) && !taken.contains(&key(name));
        let name = names.into_iter().find(free);
        let name = name.ok_or_else(|| CoreError::Exists {
            name: there.to_string(),
        })?;
        taken.insert(key(&name));
        Ok::<String, crate::Error>(name)
    };

    let mut off = Vec::new();
    // Those under the very name of a mod of the server's.
    for one in comes {
        if let Over::Friends { there, sha512 } = &one.lay.over {
            off.push(Turn {
                there: there.clone(),
                to: off_name(there)?,
                sha512: *sha512,
                taken: true,
                over: None,
            });
        }
    }
    // And those that call themselves as one of the server's does.
    let theirs = |entry: &&Entry| entry.is_file() && is_jar(&entry.name);
    for entry in mods.values().filter(theirs) {
        let there = format!("{folder}/{}", entry.name);
        if servers.contains(&key(&there)) || going.contains_key(&key(&there)) {
            continue;
        }
        let id = mod_id(&path_of(root, &there));
        if id.is_some_and(|id| ids.contains(&id)) {
            off.push(Turn {
                sha512: hash_of(root, &there)?,
                to: off_name(&there)?,
                there,
                taken: false,
                over: None,
            });
        }
    }

    let (mut on, mut stays) = (Vec::new(), Vec::new());
    // One comes on at a place: of those that wait for it, the newest.
    let mut coming_on = HashSet::new();
    for turned in looked.record.turned_off.iter().rev() {
        let entry = entry_of(mods, &turned.now).filter(|entry| entry.is_file());
        // Gone or another thing: the friend has seen to it.
        let Some(entry) = entry else {
            continue;
        };
        let there = format!("{folder}/{}", entry.name);
        let id = mod_id(&path_of(root, &there));
        // Also one of the pack's that the friend turned off holds it off: the
        // server has that mod, and which of the two is on is the friend's.
        let has = |id: String| ids.contains(&id) || of_pack.contains(&id);
        if id.is_some_and(has) || servers.contains(&key(&turned.was)) {
            stays.push(turned.clone());
            continue;
        }
        let over = match (entry_of(mods, &turned.was), going.get(&key(&turned.was))) {
            // The server's goes from its place in this very exchange.
            (_, Some(gone)) => Some(gone.there.clone()),
            (None, None) => None,
            // Something else has its place for now: it comes on once that is
            // free, so the note stays.
            (Some(_), None) => {
                stays.push(turned.clone());
                continue;
            }
        };
        if !coming_on.insert(key(&turned.was)) {
            stays.push(turned.clone());
            continue;
        }
        on.push(Turn {
            sha512: hash_of(root, &there)?,
            there,
            to: turned.was.clone(),
            taken: false,
            over,
        });
    }
    stays.reverse();
    Ok((off, on, stays))
}

/// What the folder of the mods has at the place `at`.
fn entry_of<'a>(mods: &'a Listing, at: &str) -> Option<&'a Entry> {
    mods.get(&key(last(at)))
}

/// What the folder is where nothing comes and nothing is turned.
fn as_it_is(wanted: &Wanted, looked: &Looked, turned_off: Vec<Turned>) -> State {
    State {
        ours: looked.kept.clone(),
        turned_off,
        agreed: looked.record.agreed.clone(),
        pack: looked.record.pack.clone(),
        brought: wanted.brought.clone().or(looked.record.brought.clone()),
        left: looked.record.left.clone(),
    }
}

/// Whether [`lay`] would leave the folder and what is noted of it as they are.
pub(super) fn is_settled(game: &Game, wanted: &Wanted, looked: &Looked) -> Result<bool> {
    let lays = looked.pack.is_some() || !looked.lay.is_empty() || !looked.left.is_empty();
    if looked.first || lays || !looked.gone.is_empty() {
        return Ok(false);
    }
    let ids = looked.kept.iter().filter_map(|ours| ours.mod_id.clone());
    let (off, on, stays) = turns(game, wanted, looked, &[], &ids.collect())?;
    let same = as_it_is(wanted, looked, stays) == looked.record;
    Ok(off.is_empty() && on.is_empty() && same)
}

/// Lays what the game lacks and takes away what the server has no longer, all at
/// once, and notes what the folder is then. Tells whether anything is other than it was.
pub(super) fn lay(
    game: &Game,
    wanted: &Wanted,
    own: Option<Own>,
    agreed: &[[u8; 64]],
    lost: &[Lost],
    cancel: &CancellationToken,
) -> Result<bool> {
    let root = &game.folder;
    // The files can have been long in coming.
    super::is_its_own(game)?;
    make(root)?;
    let store = &game.store;
    // The mods of a pack that was read go the way of those of the list.
    let mut wanted = wanted.clone();
    let read = own.as_ref().filter(|own| own.read);
    wanted.brought = read.map(|own| own.brought(store));
    let wanted = &wanted;
    let mut looked = look(game, wanted)?;

    let mut comes = Vec::new();
    for lay in std::mem::take(&mut looked.lay) {
        let sha512 = Sha512(lay.file.sha512);
        if !store::has(store, &sha512, lay.file.size) {
            // One the friend is to download, and the game can be without.
            if matches!(lay.file.from, Source::Web { .. }) {
                continue;
            }
            // Gone from Modrinth. What the server had there before goes, too: it would
            // be taken for the friend's.
            if !lay.file.must && lost.iter().any(|one| one.sha512 == lay.file.sha512) {
                if let Over::Ours(sha512) = lay.over {
                    let there = lay.at;
                    looked.gone.push(Gone { there, sha512 });
                }
                continue;
            }
            let file = lay.file.name.clone();
            return Err(CoreError::HashMismatch { file }.into());
        }
        let file = store::checked(store, &sha512, &lay.file.name)?;
        let mod_id = (lay.file.place == Place::Mod)
            .then(|| mod_id(&file))
            .flatten();
        comes.push(Comes { lay, file, mod_id });
    }
    let kept_ids = looked.kept.iter().filter_map(|ours| ours.mod_id.clone());
    let ids: HashSet<String> = kept_ids
        .chain(comes.iter().filter_map(|one| one.mod_id.clone()))
        .collect();
    // The friend agreed to the very bytes of what is laid now of the manager's
    // own: what is there may be other than when it was looked at first.
    let unseen = |sha512: &[u8; 64]| {
        !agreed.contains(sha512) && !looked.record.agreed.contains(&Sha512(*sha512).hex())
    };
    let of_host = comes.iter().map(|one| &one.lay.file);
    let of_host = of_host.filter(|file| file.from == Source::Host);
    let asked = of_host.map(|file| (&file.name, file.sha512));
    let pack = own.as_ref().filter(|own| own.from_host);
    let pack = pack.map(|own| (&own.title, own.sha512.0));
    if let Some((name, _)) = asked.chain(pack).find(|(_, sha512)| unseen(sha512)) {
        let name = name.clone();
        return Err(CoreError::Changed { name }.into());
    }
    let (off, on, stays) = turns(game, wanted, &looked, &comes, &ids)?;

    // What the folder is once all is done.
    let mut next = as_it_is(wanted, &looked, stays);
    let from_host = |one: &&Comes| one.lay.file.from == Source::Host;
    let agreed = comes.iter().filter(from_host);
    let agreed = agreed.map(|one| Sha512(one.lay.file.sha512).hex());
    // The friend agreed to the pack's file, whatever it turned out to be.
    next.agreeing(agreed.chain(own.as_ref().map(|own| own.sha512.hex())));
    next.ours.extend(comes.iter().map(|one| Ours {
        at: one.lay.at.clone(),
        of: one.lay.of.clone(),
        sha512: Sha512(one.lay.file.sha512).hex(),
        size: one.lay.file.size,
        written: 0,
        mod_id: one.mod_id.clone(),
        of_pack: one.lay.of_pack,
    }));
    let turned = off.iter().map(|turn| Turned {
        was: turn.there.clone(),
        now: turn.to.clone(),
    });
    next.turned_off.extend(turned);
    next.pack = read.map(|own| own.sha512.hex()).or(next.pack);

    // Every place is settled before anything is put beside.
    let mut places = Places::default();
    for one in &comes {
        places.take(&one.lay.at)?;
    }
    for turn in off.iter().chain(&on) {
        places.take(&turn.to)?;
    }
    let free = |places: &Places, at: &str| !places.0.contains(&key(at)) && is_free(root, at);
    let (mut inside, mut downloads) = (Vec::new(), Vec::new());
    for one in read.iter().flat_map(|own| &own.inside) {
        if free(&places, &one.at) && places.take(&one.at).is_ok() {
            inside.push(one.clone());
        }
    }
    let of_index = read.iter().flat_map(|own| &own.downloads);
    for one in of_index.chain(&looked.left) {
        // What could not be fetched is asked for again another time.
        let had = store::has(store, &one.sha512, one.size);
        if had && free(&places, &one.at) && places.take(&one.at).is_ok() {
            downloads.push(one);
        }
    }
    match read.filter(|_| looked.pack_is_new) {
        Some(own) => {
            let lacking = own.downloads.iter();
            let lacking = lacking.filter(|one| !store::has(store, &one.sha512, one.size));
            next.left = lacking.map(LeftOut::of).collect();
        }
        None => {
            let is_laid = |one: &LeftOut| downloads.iter().any(|laid| laid.at == one.at);
            next.left.retain(|one| !is_laid(one));
        }
    }
    let brought = places.0.contains(&key(options::FILE));
    let settings = looked.first && (brought || is_free(root, options::FILE));

    let changes = !comes.is_empty() || !looked.gone.is_empty() || !off.is_empty() || !on.is_empty();
    if !changes && inside.is_empty() && downloads.is_empty() && !settings {
        return note(game, next, &looked);
    }
    super::is_its_own(game)?;
    if cancel.is_cancelled() {
        return Err(CoreError::Cancelled.into());
    }

    // What is not in the store by a second name takes room of its own: also what
    // no link goes to, as onto another drive.
    let listed = comes
        .iter()
        .map(|one| (one.file.clone(), one.lay.file.size));
    let (only_read, others): (Vec<&PackFile>, Vec<&PackFile>) = downloads
        .iter()
        .copied()
        .partition(|one| is_only_read(&one.at));
    let only_read = only_read
        .into_iter()
        .map(|one| (store::path(store, &one.sha512), one.size));
    let others: u64 = others.iter().map(|one| one.size).sum();
    let copied = others.saturating_add(unlinked(listed.chain(only_read), root));
    // A mod that is turned off or on is there twice until all is exchanged.
    let turned = off.iter().chain(&on).map(|turn| {
        let found = std::fs::symlink_metadata(path_of(root, &turn.there));
        found.map_or(0, |found| found.len())
    });
    let turned: u64 = turned.sum();
    let held: u64 = inside.iter().map(|one| one.size).sum();
    super::has_room(
        game,
        root,
        held.saturating_add(copied).saturating_add(turned),
    )?;

    let begun = record::swap(game).new_folder(Purpose::Content)?;
    let new = begun.folder().to_path_buf();
    let prepare = || -> Result<Prepared> {
        let mut prepared = Prepared::default();
        for one in &comes {
            let Lay { file, at, over, .. } = &one.lay;
            store::lay(&one.file, &path_of(&new, at), &Sha512(file.sha512), true)?;
            match over {
                Over::Nothing => prepared.comes(root, at)?,
                Over::Ours(now) => prepared.goes(at, *now, Some(at)),
                Over::Friends { there, sha512 } => prepared.goes(there, *sha512, Some(at)),
            }
        }
        // Turned as the server manager turns a mod: the file under its other
        // name is a copy of it, of the same time, and then the one goes.
        let mut over = HashMap::new();
        for turn in off.iter().chain(&on) {
            let (from, to) = (path_of(root, &turn.there), path_of(&new, &turn.to));
            store::copy_new(&from, &to, &turn.sha512)?;
            match &turn.over {
                Some(gone) => drop(over.insert(key(gone), &turn.to)),
                None => prepared.comes(root, &turn.to)?,
            }
            if !turn.taken {
                prepared.goes(&turn.there, turn.sha512, None);
            }
        }
        for Gone { there, sha512 } in &looked.gone {
            // The friend's comes back to where the server's goes from.
            let comes = over.get(&key(there)).map(|to| to.as_str());
            prepared.goes(there, *sha512, comes);
        }
        if let Some(own) = read {
            unpack_for_players(&own.file, &inside, &new, cancel)?;
            for one in &inside {
                prepared.comes(root, &one.at)?;
            }
        }
        for one in &downloads {
            let file = store::checked(store, &one.sha512, last(&one.at))?;
            let to = path_of(&new, &one.at);
            store::lay(&file, &to, &one.sha512, is_only_read(&one.at))?;
            prepared.comes(root, &one.at)?;
        }
        if settings {
            // Those the modpack brought, if it did: a file of this game's own,
            // which is made anew of them.
            let staged = path_of(&new, options::FILE);
            let of_pack = read_up_to(&staged, options::MAX).ok();
            if of_pack.is_some() {
                std::fs::remove_file(&staged).map_err(failed(&staged))?;
            }
            let made = options::made(
                of_pack.as_deref(),
                game.minecraft.as_deref(),
                game.base.as_ref(),
                game.language.as_deref(),
            );
            let mut file = std::fs::OpenOptions::new();
            let file = file.write(true).create_new(true).open(&staged);
            let written = file.and_then(|mut file| std::io::Write::write_all(&mut file, &made));
            written.map_err(failed(&staged))?;
            prepared.comes(root, options::FILE)?;
        }
        Ok(prepared)
    };
    let prepared = match prepare() {
        Ok(prepared) if !prepared.units.is_empty() => prepared,
        // Nothing of the game was touched.
        Ok(_) => {
            begun.discard();
            return note(game, next, &looked);
        }
        Err(error) => {
            begun.discard();
            return Err(error);
        }
    };
    let Prepared {
        units, goes, sign, ..
    } = prepared;
    let coming = Coming {
        state: next.clone(),
        sign,
    };
    if let Err(error) = record::write(game, looked.record.clone(), Some(coming)) {
        begun.discard();
        return Err(error);
    }

    // Nothing goes but the very file that was looked at.
    let may_go = |from: &Path, at: &str| {
        let file = path_of(from, at);
        let is_it = goes
            .get(&key(at))
            .is_some_and(|sha512| sha512_of(&file).is_ok_and(|found| found == *sha512));
        match is_it {
            true => Ok(()),
            false => Err(CoreError::ChangedOnDisk(file)),
        }
    };
    // Nor is it done before all that was laid is there.
    let laid: Vec<(PathBuf, u64)> = comes
        .iter()
        .map(|one| (path_of(root, &one.lay.at), one.lay.file.size))
        .collect();
    let check = || {
        let lacking = laid.iter().find(|(file, size)| {
            let found = std::fs::symlink_metadata(file);
            !found.is_ok_and(|found| found.is_file() && found.len() == *size)
        });
        match lacking {
            Some((file, _)) => Err(CoreError::ChangedOnDisk(file.clone())),
            None => Ok(()),
        }
    };
    let exchanged = begun
        .checking(check)
        .run(units, Vec::new(), &may_go, &|_| {});
    match exchanged {
        Ok(()) => {}
        // The folder may be between the two: the next look settles it by what
        // was written down.
        Err(error @ CoreError::RestoreUnfinished(_)) => return Err(error.into()),
        Err(error) => {
            // It is as it was.
            if record::write(game, looked.record, None).is_err() {
                tracing::warn!("cannot note that a game folder is as it was");
            }
            return Err(error.into());
        }
    }
    // As the files are now, so that they are not read again while they stay so.
    for ours in &mut next.ours {
        if let (0, Ok(found)) = (
            ours.written,
            std::fs::symlink_metadata(path_of(root, &ours.at)),
        ) {
            ours.written = written(&found);
        }
    }
    record::write(game, next, None)?;
    Ok(true)
}

/// Notes what a folder is of which nothing was changed, if that is not noted.
fn note(game: &Game, next: State, looked: &Looked) -> Result<bool> {
    let is_new = looked.first || next != looked.record;
    if is_new {
        record::write(game, next, None)?;
    }
    Ok(is_new)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_of_the_list_is_known_however_its_name_is_written() {
        for at in ["ResourcePacks/a.zip", "SHADERPACKS/a.zip", "Mods/a.jar"] {
            assert!(is_only_read(at), "{at}");
        }
    }

    #[test]
    fn only_what_is_said_of_the_drives_holds_for_every_file() {
        // ERROR_FILE_NOT_FOUND, ERROR_ACCESS_DENIED, ERROR_SHARING_VIOLATION and
        // ERROR_TOO_MANY_LINKS are of the file.
        for (code, is_of) in [
            (17, true),
            (50, true),
            (1, true),
            (2, false),
            (5, false),
            (32, false),
            (1142, false),
        ] {
            let error = std::io::Error::from_raw_os_error(code);
            assert_eq!(is_of_drives(&error), is_of, "{code}");
        }
    }

    #[test]
    fn a_file_that_has_all_its_links_is_the_only_one_that_takes_room() {
        let temp = tempfile::tempdir().unwrap();
        let folder = |name: &str| {
            let folder = temp.path().join(name);
            std::fs::create_dir(&folder).unwrap();
            folder
        };
        let (store, links, game) = (folder("store"), folder("links"), folder("game"));
        let files = ["full", "other", "third"].map(|name| store.join(name));
        for file in &files {
            std::fs::write(file, "").unwrap();
        }
        // Windows gives a file 1024 names.
        let mut names = 0..2000;
        let more = |name: i32| std::fs::hard_link(&files[0], links.join(name.to_string()));
        assert!(names.any(|name| more(name).is_err()), "it never has enough");

        let sizes = [1, 10, 100];
        assert_eq!(unlinked(files.into_iter().zip(sizes), &game), 1);
        assert_eq!(std::fs::read_dir(&game).unwrap().count(), 0);
    }
}
