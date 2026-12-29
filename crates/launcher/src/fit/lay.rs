//! Changing the folder of a game, once all that comes is in the store: every
//! file is put beside first, and then all are exchanged at once, as the server
//! manager exchanges the contents of a server. Whenever the launcher ends, the
//! folder is as it was or as it was to be.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use mcsm_core::Error as CoreError;
use mcsm_core::content::facts::facts_of;
use mcsm_core::content::{Sha512, sha512_of};
use mcsm_core::exchange::{Purpose, Unit, spot};
use mcsm_core::packs::{ForPlayers, Inside, PackFile, for_players, unpack_for_players};
use mcsm_core::store::read_up_to;
use mcsm_link::{Modpack, Place, Source};
use tokio_util::sync::CancellationToken;

use super::check::{Wanted, folder_of};
use super::look::{Entry, Gone, Lay, Listing, Looked, Over, hash_of, look};
use super::record::{self, Coming, Ours, State, Turned, plain_folder, written};
use super::{Fetch, Game, OFF, failed, key, options, path_of, store};
use crate::Result;

/// How many names are tried for a mod that is turned off.
const OFF_NAMES: u32 = 9;

/// What the file of a modpack has for a player that is not in the folder yet.
pub(super) struct Own {
    /// The file of the pack, in the store.
    file: PathBuf,
    sha512: Sha512,
    inside: Vec<Inside>,
    downloads: Vec<PackFile>,
}

/// Reads what the modpack has for a player's game beside the files of the list,
/// as far as nothing is at its place: what is there is the friend's by now.
/// `None` while its file is not in the store, as one the friend is to download.
pub(super) fn own(game: &Game, wanted: &Wanted, modpack: &Modpack) -> Result<Option<Own>> {
    let sha512 = Sha512(modpack.sha512);
    if !store::has(&game.store, &sha512, modpack.size) {
        return Ok(None);
    }
    let file = store::checked(&game.store, &sha512, &modpack.title)?;
    let read = match for_players(&file) {
        Ok(read) => read,
        // Nothing of such a pack is laid, and the game is not kept from
        // starting over it: so is one of CurseForge's, which names its files
        // by numbers.
        Err(CoreError::BadPack) => {
            tracing::warn!("the modpack of a server has nothing that is read for a player");
            ForPlayers::default()
        }
        Err(error) => return Err(error.into()),
    };
    // What the list names comes by the list.
    let listed: HashSet<String> = wanted.files.iter().map(|want| key(&want.at)).collect();
    let free = |at: &str| !listed.contains(&key(at)) && is_free(&game.folder, at);
    let (mut inside, mut downloads) = (read.inside, read.downloads);
    inside.retain(|one| free(&one.at));
    downloads.retain(|one| free(&one.at));
    Ok(Some(Own {
        file,
        sha512,
        inside,
        downloads,
    }))
}

impl Own {
    /// What Modrinth is to give of it.
    pub(super) fn fetches(&self, store: &Path) -> Vec<Fetch> {
        let lacking = self
            .downloads
            .iter()
            .filter(|one| !store::has(store, &one.sha512, one.size));
        let fetch = |one: &PackFile| Fetch {
            name: one.at.rsplit('/').next().unwrap_or(&one.at).to_string(),
            sha512: one.sha512,
            size: one.size,
            part: 0,
            // Read as one of Modrinth's own host, over https.
            from: Source::Modrinth {
                url: one.url.clone(),
                project: String::new(),
                version: String::new(),
            },
        };
        lacking.map(fetch).collect()
    }
}

/// Whether nothing is at the place `at` of the folder, and no link or file on
/// the way to it.
fn is_free(root: &Path, at: &str) -> bool {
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
}

/// What is put beside for an exchange.
#[derive(Default)]
struct Prepared {
    units: Vec<Unit>,
    /// The hash of each file that goes, by its place.
    goes: HashMap<String, Sha512>,
    /// The places of all of them, as Windows compares names.
    places: HashSet<String>,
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
        if self.places.insert(key(&place.at)) {
            self.sign.get_or_insert_with(|| place.at.clone());
            let unit = Unit::new(place.at, false, Some(&comes.join("/")));
            self.units.push(unit);
        }
        Ok(())
    }

    /// The file at `there` goes, which has this hash.
    fn goes(&mut self, there: &str, sha512: Sha512, comes: Option<&str>) {
        self.units.push(Unit::new(there, true, comes));
        self.places.insert(key(there));
        self.goes.insert(key(there), sha512);
    }
}

/// What a mod calls itself, if its file says.
fn mod_id(file: &Path) -> Option<String> {
    facts_of(file).ok()?.id
}

fn is_jar(name: &str) -> bool {
    let ending = name.len().checked_sub(4).and_then(|at| name.get(at..));
    ending.is_some_and(|ending| ending.eq_ignore_ascii_case(".jar"))
}

/// A copy of the file at `from`, which has this hash, written when that was.
fn copy_as(from: &Path, to: &Path, sha512: &Sha512) -> Result<()> {
    if let Some(above) = to.parent() {
        std::fs::create_dir_all(above).map_err(failed(above))?;
    }
    std::fs::copy(from, to).map_err(failed(to))?;
    match sha512_of(to) {
        Ok(found) if found == *sha512 => Ok(()),
        _ => Err(CoreError::ChangedOnDisk(from.to_path_buf()).into()),
    }
}

/// Makes the folder of the game, if it is not there.
fn make(folder: &Path) -> Result<()> {
    if plain_folder(folder)? {
        return Ok(());
    }
    std::fs::create_dir_all(folder).map_err(failed(folder))?;
    plain_folder(folder).map(drop)
}

/// The mods of the friend's that are turned off, as the server has them now by
/// its `ids`, and those that are turned on again.
fn turns(
    game: &Game,
    wanted: &Wanted,
    looked: &Looked,
    comes: &[Comes],
    ids: &HashSet<String>,
) -> Result<(Vec<Turn>, Vec<Turn>, Vec<Turned>)> {
    let root = &game.folder;
    let mods = &looked.folders[&Place::Mod];
    let folder = folder_of(Place::Mod);
    // The places that are the server's, or about to be.
    let mut servers: HashSet<String> = wanted.files.iter().map(|want| key(&want.at)).collect();
    servers.extend(looked.kept.iter().map(|ours| key(&ours.at)));
    servers.extend(comes.iter().map(|one| key(&one.lay.at)));
    servers.extend(looked.gone.iter().map(|gone| key(&gone.there)));

    let mut taken: HashSet<String> = HashSet::new();
    let mut off_name = |there: &str| {
        let names = (1..=OFF_NAMES).map(|number| match number {
            1 => format!("{there}{OFF}"),
            _ => format!("{there}.{number}{OFF}"),
        });
        let free = |name: &String| {
            let last = name.rsplit('/').next().unwrap_or(name);
            !mods.contains_key(&key(last)) && !taken.contains(&key(name))
        };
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
            });
        }
    }
    // And those that call themselves as one of the server's does.
    let theirs = |entry: &&Entry| entry.is_file() && is_jar(&entry.name);
    for entry in mods.values().filter(theirs) {
        let there = format!("{folder}/{}", entry.name);
        if servers.contains(&key(&there)) {
            continue;
        }
        let id = mod_id(&path_of(root, &there));
        if id.is_some_and(|id| ids.contains(&id)) {
            off.push(Turn {
                sha512: hash_of(root, &there)?,
                to: off_name(&there)?,
                there,
                taken: false,
            });
        }
    }

    let (mut on, mut stays) = (Vec::new(), Vec::new());
    for turned in &looked.record.turned_off {
        let entry = entry_of(mods, &turned.now).filter(|entry| entry.is_file());
        // Gone or another thing: the friend has seen to it.
        let Some(entry) = entry else {
            continue;
        };
        let there = format!("{folder}/{}", entry.name);
        let id = mod_id(&path_of(root, &there));
        if id.is_some_and(|id| ids.contains(&id)) || servers.contains(&key(&turned.was)) {
            stays.push(turned.clone());
            continue;
        }
        // Something else has its name by now: it stays off, as the friend's.
        if entry_of(mods, &turned.was).is_some() {
            continue;
        }
        on.push(Turn {
            sha512: hash_of(root, &there)?,
            there,
            to: turned.was.clone(),
            taken: false,
        });
    }
    Ok((off, on, stays))
}

/// What the folder of the mods has at the place `at`.
fn entry_of<'a>(mods: &'a Listing, at: &str) -> Option<&'a Entry> {
    let name = at.rsplit('/').next().unwrap_or(at);
    mods.get(&key(name))
}

/// Lays what the game lacks and takes away what the server has no longer, all at
/// once, and notes what the folder is then.
pub(super) fn lay(
    game: &Game,
    wanted: &Wanted,
    own: Option<Own>,
    cancel: &CancellationToken,
) -> Result<()> {
    let root = &game.folder;
    make(root)?;
    let mut looked = look(game, wanted)?;
    let store = &game.store;

    let mut comes = Vec::new();
    for lay in std::mem::take(&mut looked.lay) {
        let sha512 = Sha512(lay.file.sha512);
        if !store::has(store, &sha512, lay.file.size) {
            // One the friend is to download is laid once they have.
            if matches!(lay.file.from, Source::Web { .. }) {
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
    let (off, on, stays) = turns(game, wanted, &looked, &comes, &ids)?;

    // What the folder is once all is done.
    let mut next = State {
        ours: looked.kept.clone(),
        turned_off: stays,
        agreed: looked.record.agreed.clone(),
        pack: looked.record.pack.clone(),
    };
    let from_host = |one: &&Comes| one.lay.file.from == Source::Host;
    let agreed = comes.iter().filter(from_host);
    let pack = own.as_ref().map(|own| own.sha512.hex());
    let agreed = agreed.map(|one| Sha512(one.lay.file.sha512).hex());
    next.agreeing(agreed.chain(pack.clone()));
    next.ours.extend(comes.iter().map(|one| Ours {
        at: one.lay.at.clone(),
        of: one.lay.of.clone(),
        sha512: Sha512(one.lay.file.sha512).hex(),
        size: one.lay.file.size,
        written: 0,
        mod_id: one.mod_id.clone(),
    }));
    let turned = off.iter().map(|turn| Turned {
        was: turn.there.clone(),
        now: turn.to.clone(),
    });
    next.turned_off.extend(turned);
    next.pack = pack.or(next.pack);

    let settings = looked.first && is_free(root, options::FILE);
    let changes = !comes.is_empty() || !looked.gone.is_empty() || !off.is_empty() || !on.is_empty();
    if !changes && own.is_none() && !settings {
        return record::write(game, next, None);
    }
    if cancel.is_cancelled() {
        return Err(CoreError::Cancelled.into());
    }

    let begun = record::swap(game).new_folder(Purpose::Content)?;
    let new = begun.folder().to_path_buf();
    let prepare = || -> Result<Prepared> {
        let mut prepared = Prepared::default();
        for one in &comes {
            let Lay { file, at, over, .. } = &one.lay;
            store::lay(
                &one.file,
                &path_of(&new, at),
                &Sha512(file.sha512),
                &file.name,
            )?;
            match over {
                Over::Nothing => prepared.comes(root, at)?,
                Over::Ours(now) => prepared.goes(at, *now, Some(at)),
                Over::Friends { there, sha512 } => prepared.goes(there, *sha512, Some(at)),
            }
        }
        for Gone { there, sha512 } in &looked.gone {
            prepared.goes(there, *sha512, None);
        }
        // Turned as the server manager turns a mod: the file under its other
        // name is a copy of it, of the same time, and then the one goes.
        for turn in off.iter().chain(&on) {
            copy_as(
                &path_of(root, &turn.there),
                &path_of(&new, &turn.to),
                &turn.sha512,
            )?;
            prepared.comes(root, &turn.to)?;
            if !turn.taken {
                prepared.goes(&turn.there, turn.sha512, None);
            }
        }
        if let Some(own) = &own {
            lay_own(root, &new, store, own, &ids, &mut prepared, cancel)?;
        }
        if settings {
            // Those the modpack brought, if it did.
            let staged = path_of(&new, options::FILE);
            let of_pack = read_up_to(&staged, options::MAX).ok();
            let made = options::made(of_pack.as_deref(), game.minecraft.as_deref());
            std::fs::write(&staged, made).map_err(failed(&staged))?;
            prepared.comes(root, options::FILE)?;
        }
        Ok(prepared)
    };
    let prepared = match prepare() {
        Ok(prepared) if !prepared.units.is_empty() => prepared,
        // Nothing of the game was touched.
        Ok(_) => {
            begun.discard();
            return record::write(game, next, None);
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
    record::write(game, next, None)
}

/// Puts beside what the modpack has for a player, where nothing is at its
/// place. It is laid once, and is the friend's from then on.
fn lay_own(
    root: &Path,
    new: &Path,
    store: &Path,
    own: &Own,
    ids: &HashSet<String>,
    prepared: &mut Prepared,
    cancel: &CancellationToken,
) -> Result<()> {
    // Not where a file of the list or a mod that was turned comes.
    let taken = prepared.places.clone();
    let free = |at: &str| !taken.contains(&key(at)) && is_free(root, at);
    let inside: Vec<Inside> = own
        .inside
        .iter()
        .filter(|one| free(&one.at))
        .cloned()
        .collect();
    unpack_for_players(&own.file, &inside, new, cancel)?;
    let folder = folder_of(Place::Mod);
    for one in &inside {
        let staged = path_of(new, &one.at);
        // A mod the server has is not there twice.
        let of_mods = one.at.split_once('/');
        let is_mod = of_mods
            .is_some_and(|(above, name)| above == folder && !name.contains('/') && is_jar(name));
        if is_mod && mod_id(&staged).is_some_and(|id| ids.contains(&id)) {
            std::fs::remove_file(&staged).map_err(failed(&staged))?;
            continue;
        }
        prepared.comes(root, &one.at)?;
    }
    for one in own.downloads.iter().filter(|one| free(&one.at)) {
        // What could not be fetched is not there, as with a pack that never
        // named it.
        if !store::has(store, &one.sha512, one.size) {
            continue;
        }
        let name = one.at.rsplit('/').next().unwrap_or(&one.at);
        let file = store::checked(store, &one.sha512, name)?;
        store::lay(&file, &path_of(new, &one.at), &one.sha512, name)?;
        prepared.comes(root, &one.at)?;
    }
    Ok(())
}
