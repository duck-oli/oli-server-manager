//! What the host chose of what friends get, for each server: whether they see
//! it, the files that are for them only, and what is recommended to them. It is
//! in `state\friends\<id>.json`, with copies of those files in
//! `state\friends\<id>\`, named by their SHA-512. What a friend needs of a
//! server as a whole is put together by [`crate::content::Contents::for_friends`].

mod choose;
mod link;
mod pack;
mod way;

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};

use mcsm_link::{File, LoaderKind, MAX_SIZE, Place, Source, folded_name, shown_text};
use serde::{Deserialize, Serialize};
use sha2::Digest;
use tempfile::NamedTempFile;

pub use choose::{AskFirst, loaders_for, not_for_friends};
pub use link::{Asked, Keys, Noted, Waited};
pub(crate) use pack::{Listing, loader_kind};
pub use pack::{NotSent, OfWhat, Unsent, calls_server_only, options_not_sent, recommended_memory};
pub use way::{InTheWay, in_the_way};

use crate::content::facts::{Facts, facts_of};
use crate::content::modrinth::Version;
use crate::content::{Sha512, sha512_of, written};
use crate::files::handles::{failed, is_link, open_plain};
use crate::packs::reads_through;
use crate::paths::{Paths, is_file_name};
use crate::store::{is_unread, read_json, write_json};
use crate::web_files::origin;
use crate::{Error, Result};

/// Held while the choices for a server are read and written: there is more
/// than one [`Friends`] in the app.
static WRITING: Mutex<()> = Mutex::new(());

fn writing() -> MutexGuard<'static, ()> {
    WRITING.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Held while a file is put in or taken out, from its copy to the record:
/// else one could remove the copy that the other has just made. Taken before
/// [`WRITING`], which is not held while a file is copied.
static EDITING: Mutex<()> = Mutex::new(());

fn editing() -> MutexGuard<'static, ()> {
    EDITING.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The project of Modrinth's that a file of the host's was found to be of, when it was
/// looked at before it goes in: the putting itself asks nobody.
static FOUND: LazyLock<Mutex<HashMap<Sha512, String>>> = LazyLock::new(Mutex::default);

fn found() -> MutexGuard<'static, HashMap<Sha512, String>> {
    FOUND.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What the host adds for friends only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Own {
    /// A jar or zip of the host's, which stays where it is.
    File(PathBuf),
    /// A version of Modrinth's, which friends take from there.
    Modrinth { title: String, version: Version },
}

/// A file that is for friends only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Added {
    pub place: Place,
    pub name: String,
    pub title: String,
    pub number: Option<String>,
    pub size: u64,
    pub sha512: Sha512,
    /// Whether a friend's game may not be without it.
    pub must: bool,
    pub from: AddedFrom,
    /// What a mod calls itself, by which it is known again among the mods of
    /// the server.
    #[serde(default)]
    pub mod_id: Option<String>,
}

/// Where friends take a file from that was added for them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "at", rename_all = "lowercase")]
pub enum AddedFrom {
    /// From this PC: the copy that is kept, which was written then.
    Host { modified: i64 },
    /// From Modrinth.
    Modrinth {
        url: String,
        project: String,
        version: String,
    },
    /// The file came from CurseForge, so friends are told its page, if that is
    /// known.
    Web { page: Option<String> },
}

/// What is recommended to friends of one server.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Defaults {
    /// The version of the mod loader. `None` follows the server.
    pub loader: Option<String>,
    /// What that was chosen for: see [`Defaults::loader_of`]. `None` beside a
    /// version that was saved before this was noted.
    pub loader_for: Option<LoaderFor>,
    /// `None` for [`recommended_memory`].
    pub memory_mb: Option<u32>,
    /// Options for Java as the host typed them. Friends get those that
    /// [`mcsm_link::jvm_allowed`] lets through.
    pub jvm: String,
}

/// What a version of a mod loader was chosen for: it is one of no other.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoaderFor {
    pub kind: LoaderKind,
    pub game: String,
}

impl Defaults {
    /// The version that was chosen for this loader and version of the game.
    pub fn loader_of(&self, kind: LoaderKind, game: &str) -> Option<&str> {
        let of = self.loader_for.as_ref()?;
        let version = self.loader.as_deref()?;
        (of.kind == kind && of.game == game).then_some(version)
    }
}

/// What is kept of one server.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Chosen {
    schema: u32,
    shown: bool,
    pub(crate) own: Vec<Added>,
    /// The projects of Modrinth's that files of the host's are of, by their SHA-512.
    /// Also of what was taken out, as that can be brought back.
    projects: BTreeMap<String, String>,
    pub(crate) defaults: Defaults,
    /// The number of the last list that was made for friends, and a digest of
    /// what was in it.
    list: u64,
    listed: Option<String>,
}

impl Default for Chosen {
    fn default() -> Chosen {
        Chosen {
            schema: 1,
            shown: true,
            own: Vec::new(),
            projects: BTreeMap::new(),
            defaults: Defaults::default(),
            list: 0,
            listed: None,
        }
    }
}

/// The choices for the servers. A record that cannot be read is an error and is
/// never written over: what the host hid would be shown again.
pub struct Friends {
    folder: PathBuf,
}

/// See [`Friends::turn`]. The locks are let go in the other order.
pub(crate) struct Turn<'a> {
    friends: &'a Friends,
    _writing: MutexGuard<'static, ()>,
    _editing: MutexGuard<'static, ()>,
}

impl Turn<'_> {
    /// Removes what was chosen of a server, with the copies of the files.
    pub(crate) fn discard(&self, id: &str) -> Result<()> {
        self.friends.discard(id)
    }
}

impl Friends {
    pub fn open(paths: &Paths) -> Friends {
        Friends::at(&paths.state)
    }

    pub(crate) fn at(state: &Path) -> Friends {
        Friends {
            folder: state.join("friends"),
        }
    }

    /// Whether friends see the server. Not where that cannot be told.
    pub fn shown(&self, id: &str) -> bool {
        self.chosen(id).is_ok_and(|chosen| chosen.shown)
    }

    /// The same, and `None` where that could not be read just now.
    pub fn shown_if_read(&self, id: &str) -> Option<bool> {
        match self.chosen(id) {
            Err(error) if is_unread(&error) => None,
            chosen => Some(chosen.is_ok_and(|chosen| chosen.shown)),
        }
    }

    pub fn show(&self, id: &str, shown: bool) -> Result<()> {
        self.change(id, |chosen| {
            chosen.shown = shown;
            Ok(())
        })
    }

    pub fn own(&self, id: &str) -> Result<Vec<Added>> {
        Ok(self.chosen(id)?.own)
    }

    /// Adds a file for friends, in the place of one that is the same thing: of
    /// its name, its bytes, its project or its mod. Whether it must be there
    /// stays as it was chosen for that one, and it must if any of several did;
    /// new mods and resource packs must, shaders need not. Reads and writes the
    /// disk.
    ///
    /// [`Error::NotContent`] for what is no jar, or zip, as the place takes
    /// them, or cannot be read as one, and [`Error::BadName`] for a name no
    /// friend could be sent.
    pub fn put(&self, id: &str, place: Place, own: Own) -> Result<Added> {
        let _editing = editing();
        let (added, gone) = self.put_in(id, place, own)?;
        self.drop_copies(id, &gone);
        Ok(added)
    }

    /// [`Self::put`] that can be taken back with [`Self::unput`]: what it took the
    /// place of is given too, and its copies are kept while the app runs.
    pub fn put_over(&self, id: &str, place: Place, own: Own) -> Result<(Added, Vec<Added>)> {
        let _editing = editing();
        self.sweep_left(id);
        self.put_in(id, place, own)
    }

    /// Takes back a [`Self::put_over`]: `added` goes and what it replaced is
    /// there again.
    pub fn unput(&self, id: &str, added: &Added, replaced: &[Added]) -> Result<()> {
        self.unput_all(id, &[(added, replaced)])
    }

    /// Takes back several puts, the latest first, as one change: where the copy
    /// of one that is to be brought back is gone, nothing is changed.
    pub fn unput_all(&self, id: &str, puts: &[(&Added, &[Added])]) -> Result<()> {
        let _editing = editing();
        self.change(id, |chosen| {
            let before = chosen.own.clone();
            for (added, replaced) in puts.iter().rev() {
                // Only the very file that was added: one put since stays.
                chosen
                    .own
                    .retain(|one| (one.place, one.sha512) != (added.place, added.sha512));
                for old in *replaced {
                    put_among(chosen, old.clone());
                }
            }
            let back = chosen.own.iter().filter(|one| !before.contains(one));
            for one in back {
                self.still_there(id, one)?;
            }
            Ok(())
        })
    }

    /// [`Self::take_out`] that can be taken back with [`Self::put_back`]: the copy
    /// stays while the app runs.
    pub fn set_aside(&self, id: &str, place: Place, name: &str) -> Result<Added> {
        let _editing = editing();
        self.sweep_left(id);
        self.change(id, |chosen| {
            let at = position(chosen, place, name)?;
            Ok(chosen.own.remove(at))
        })
    }

    /// Puts back what was set aside, unless the same thing was put in since.
    pub fn put_back(&self, id: &str, gone: Added) -> Result<()> {
        let _editing = editing();
        self.still_there(id, &gone)?;
        self.change(id, |chosen| {
            put_among(chosen, gone);
            Ok(())
        })
    }

    fn put_in(&self, id: &str, place: Place, own: Own) -> Result<(Added, Vec<Added>)> {
        let added = match own {
            Own::File(file) => self.copied(id, place, &file)?,
            Own::Modrinth { title, version } => of_modrinth(place, title, &version)?,
        };
        self.change(id, |chosen| {
            let mut added = added;
            if let Some(project) = found().get(&added.sha512) {
                let sha512 = added.sha512.hex();
                chosen.projects.insert(sha512, project.clone());
            }
            let projects = &chosen.projects;
            let (gone, mut stay): (Vec<Added>, Vec<Added>) = std::mem::take(&mut chosen.own)
                .into_iter()
                .partition(|old| is_same_thing(old, &added, projects));
            if !gone.is_empty() {
                added.must = gone.iter().any(|old| old.must);
            }
            stay.push(added.clone());
            sort(&mut stay);
            chosen.own = stay;
            Ok((added, gone))
        })
    }

    /// Fails if the copy of one that is to be brought back is gone: it is not
    /// noted as there when it cannot be sent.
    fn still_there(&self, id: &str, added: &Added) -> Result<()> {
        let copy = self.copies(id).join(added.sha512.hex());
        match matches!(added.from, AddedFrom::Host { .. }) && !copy.is_file() {
            true => Err(failed(&copy, ErrorKind::NotFound.into())),
            false => Ok(()),
        }
    }

    /// Removes what an earlier run left, at the first change of a run that keeps
    /// copies. Not later: what was taken out since can be brought back, also
    /// while more is put in.
    fn sweep_left(&self, id: &str) {
        static SWEPT: Mutex<BTreeSet<PathBuf>> = Mutex::new(BTreeSet::new());
        let mut swept = SWEPT.lock().unwrap_or_else(PoisonError::into_inner);
        if swept.insert(self.copies(id)) {
            self.sweep_copies(id);
        }
    }

    /// Removes the copies that nothing added has.
    fn sweep_copies(&self, id: &str) {
        let _writing = writing();
        let (Ok(chosen), Ok(entries)) = (self.chosen(id), std::fs::read_dir(self.copies(id)))
        else {
            return;
        };
        for entry in entries.flatten() {
            let sha512 = entry.file_name().to_str().and_then(Sha512::from_hex);
            if sha512.is_some_and(|sha512| chosen.own.iter().all(|one| one.sha512 != sha512)) {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }

    /// Takes out the file of this name. [`Error::BadName`] if there is none.
    pub fn take_out(&self, id: &str, place: Place, name: &str) -> Result<()> {
        let _editing = editing();
        let gone = self.change(id, |chosen| {
            let at = position(chosen, place, name)?;
            Ok(chosen.own.remove(at))
        })?;
        self.drop_copies(id, &[gone]);
        Ok(())
    }

    /// Says whether a friend's game may be without the file. A shader always
    /// may.
    pub fn must(&self, id: &str, place: Place, name: &str, must: bool) -> Result<()> {
        self.change(id, |chosen| {
            let at = position(chosen, place, name)?;
            chosen.own[at].must = must && may_be_required(place);
            Ok(())
        })
    }

    pub fn defaults(&self, id: &str) -> Result<Defaults> {
        Ok(self.chosen(id)?.defaults)
    }

    pub fn set_defaults(&self, id: &str, defaults: Defaults) -> Result<()> {
        self.change(id, |chosen| {
            chosen.defaults = defaults;
            Ok(())
        })
    }

    /// Settles a choice of the loader that says not what it was for: it is one
    /// for `now` if it `fits` that, or else it is dropped.
    pub(crate) fn settle_loader(&self, id: &str, now: LoaderFor, fits: bool) -> Result<()> {
        let _writing = writing();
        let mut chosen = self.chosen(id)?;
        let defaults = &mut chosen.defaults;
        // Chosen anew or removed meanwhile.
        if defaults.loader.is_none() || defaults.loader_for.is_some() {
            return Ok(());
        }
        match fits {
            true => defaults.loader_for = Some(now),
            false => defaults.loader = None,
        }
        self.write(id, &chosen)
    }

    /// The number of the list with this digest: the last one's if that had the
    /// same, else the next. `listed` says whether the server still is.
    pub(crate) fn number(
        &self,
        id: &str,
        digest: &str,
        listed: impl FnOnce() -> bool,
    ) -> Result<u64> {
        let _writing = writing();
        // Nothing is kept of a server that was removed meanwhile.
        if !listed() {
            return Err(Error::UnknownServer(id.to_string()));
        }
        let mut chosen = self.chosen(id)?;
        if chosen.listed.as_deref() != Some(digest) {
            chosen.list += 1;
            chosen.listed = Some(digest.to_string());
            self.write(id, &chosen)?;
        }
        Ok(chosen.list)
    }

    /// Removes what was chosen of a server that is removed, with the copies of
    /// the files.
    pub(crate) fn forget(&self, id: &str) -> Result<()> {
        let turn = self.turn();
        // Who waits for a server that is gone waits for nothing. What cannot be
        // written is dropped after its time.
        if let Err(error) = self.forget_asked(id) {
            tracing::warn!(kind = error.kind(), "who came is not forgotten");
        }
        turn.discard(id)
    }

    /// The turn to remove what was chosen of a server, for who holds the list of
    /// the servers while they do: it has to be had before the list, which is
    /// asked for under it.
    pub(crate) fn turn(&self) -> Turn<'_> {
        Turn {
            friends: self,
            _editing: editing(),
            _writing: writing(),
        }
    }

    /// The same for a server that did not come to be. Nothing is waited for:
    /// nobody else knows its id, and this is done while the list of the servers
    /// is held, which others ask for while they hold what would be waited for.
    pub(crate) fn discard(&self, id: &str) -> Result<()> {
        let record = self.record(id)?;
        let removed = |done: std::io::Result<()>, path: &Path| match done {
            Err(error) if error.kind() != ErrorKind::NotFound => Err(failed(path, error)),
            _ => Ok(()),
        };
        removed(std::fs::remove_file(&record), &record)?;
        let copies = self.copies(id);
        removed(std::fs::remove_dir_all(&copies), &copies)
    }

    /// Where the copies of the files of a server are.
    pub(crate) fn copies(&self, id: &str) -> PathBuf {
        self.folder.join(id)
    }

    pub(crate) fn chosen(&self, id: &str) -> Result<Chosen> {
        let mut chosen: Chosen = read_json(&self.record(id)?)?.unwrap_or_default();
        // A shader is never required, whatever an earlier build wrote.
        for one in &mut chosen.own {
            one.must &= may_be_required(one.place);
        }
        Ok(chosen)
    }

    /// The id names a folder of copies too, which is removed with all in it:
    /// so it has to be a name by itself, not only with the ending of a record.
    fn record(&self, id: &str) -> Result<PathBuf> {
        let name = format!("{id}.json");
        match is_file_name(id) && is_file_name(&name) {
            true => Ok(self.folder.join(name)),
            false => Err(Error::BadName(id.to_string())),
        }
    }

    fn write(&self, id: &str, chosen: &Chosen) -> Result<()> {
        std::fs::create_dir_all(&self.folder).map_err(|error| failed(&self.folder, error))?;
        write_json(&self.record(id)?, chosen)
    }

    fn change<T>(&self, id: &str, change: impl FnOnce(&mut Chosen) -> Result<T>) -> Result<T> {
        let _writing = writing();
        let mut chosen = self.chosen(id)?;
        let done = change(&mut chosen)?;
        self.write(id, &chosen)?;
        Ok(done)
    }

    /// Removes the copies of files that were taken out, as far as nothing else
    /// that is added has their bytes.
    fn drop_copies(&self, id: &str, gone: &[Added]) {
        for one in gone {
            self.drop_unused(id, one.sha512);
        }
    }

    /// Removes the copy with this hash, if nothing that is added has it.
    fn drop_unused(&self, id: &str, sha512: Sha512) {
        let _writing = writing();
        let used = self
            .chosen(id)
            .map(|chosen| chosen.own.iter().any(|one| one.sha512 == sha512));
        if used.is_ok_and(|used| !used) {
            let _ = std::fs::remove_file(self.copies(id).join(sha512.hex()));
        }
    }

    /// Copies the host's file among the records, and tells what it is.
    fn copied(&self, id: &str, place: Place, file: &Path) -> Result<Added> {
        let name = file.file_name().and_then(|name| name.to_str());
        let name = name.ok_or_else(|| Error::BadName(file.display().to_string()))?;
        check_name(place, name)?;
        self.record(id)?;
        let kept = take_in(&self.copies(id), file)?;
        if !reads_through(&self.copies(id).join(kept.sha512.hex())) {
            self.drop_unused(id, kept.sha512);
            return Err(Error::NotContent);
        }
        let facts = match place {
            Place::Mod => facts_of(&self.copies(id).join(kept.sha512.hex()))?,
            Place::ResourcePack | Place::Shader => Default::default(),
        };
        // Read of the host's own file: a copy says nothing of where it is from.
        let origin = origin(file);
        let from = match origin.curseforge {
            true => AddedFrom::Web { page: origin.page },
            false => AddedFrom::Host {
                modified: kept.modified,
            },
        };
        Ok(Added {
            place,
            name: name.to_string(),
            title: facts.name.unwrap_or_else(|| name.to_string()),
            number: facts.version,
            size: kept.size,
            sha512: kept.sha512,
            must: may_be_required(place),
            from,
            mod_id: facts.id,
        })
    }
}

/// Puts it in, unless the same thing is there already.
fn put_among(chosen: &mut Chosen, added: Added) {
    let same = |one: &Added| is_same_thing(one, &added, &chosen.projects);
    if !chosen.own.iter().any(same) {
        chosen.own.push(added);
        sort(&mut chosen.own);
    }
}

/// The order in which they are listed.
fn sort(own: &mut [Added]) {
    own.sort_by_cached_key(|one| (order(one.place), folded_name(&one.name)));
}

fn of_modrinth(place: Place, title: String, version: &Version) -> Result<Added> {
    let file = version
        .main_file()
        .ok_or_else(|| Error::BadName(title.clone()))?;
    check_name(place, &file.name)?;
    let source = Source::Modrinth {
        url: file.url.clone(),
        project: version.project.clone(),
        version: version.id.clone(),
    };
    if !source.is_sendable() {
        return Err(Error::Request(
            "not an address of Modrinth's files".to_string(),
        ));
    }
    if file.size > MAX_SIZE {
        return Err(too_large(&file.name));
    }
    Ok(Added {
        place,
        name: file.name.clone(),
        title,
        number: Some(version.number.clone()),
        size: file.size,
        sha512: file.sha512,
        must: may_be_required(place),
        from: AddedFrom::Modrinth {
            url: file.url.clone(),
            project: version.project.clone(),
            version: version.id.clone(),
        },
        mod_id: None,
    })
}

/// A copy of a file among the records.
pub(crate) struct Kept {
    pub(crate) sha512: Sha512,
    pub(crate) size: u64,
    /// When the copy was written.
    pub(crate) modified: i64,
}

/// Copies `file`, no link, into `folder` under its SHA-512.
pub(crate) fn take_in(folder: &Path, file: &Path) -> Result<Kept> {
    let unread = |error| failed(file, error);
    let unwritten = |error| failed(folder, error);
    let mut source = open_plain(file).map_err(unread)?;
    let meta = source.metadata().map_err(unread)?;
    if is_link(&meta) || !meta.is_file() {
        return Err(Error::NotContent);
    }
    std::fs::create_dir_all(folder).map_err(unwritten)?;
    let mut copy = NamedTempFile::new_in(folder).map_err(unwritten)?;
    let mut digest = sha2::Sha512::new();
    let mut buffer = vec![0; 64 * 1024];
    let mut size = 0;
    loop {
        let read = source.read(&mut buffer).map_err(unread)?;
        if read == 0 {
            break;
        }
        size += read as u64;
        if size > MAX_SIZE {
            return Err(too_large(&file.display().to_string()));
        }
        digest.update(&buffer[..read]);
        copy.write_all(&buffer[..read]).map_err(unwritten)?;
    }
    let sha512 = Sha512(digest.finalize().into());
    let to = folder.join(sha512.hex());
    // One that is there already is left: a friend may be reading it.
    if !sha512_of(&to).is_ok_and(|found| found == sha512) {
        copy.persist(&to).map_err(|error| unwritten(error.error))?;
    }
    let meta = std::fs::symlink_metadata(&to).map_err(unwritten)?;
    Ok(Kept {
        sha512,
        size,
        modified: written(&meta),
    })
}

fn too_large(name: &str) -> Error {
    Error::BadValue {
        key: name.to_string(),
        reason: "larger than a friend can be sent",
    }
}

/// Fails unless a file of this name can be sent to friends for this place.
fn check_name(place: Place, name: &str) -> Result<()> {
    let ending = match place {
        Place::Mod => ".jar",
        Place::ResourcePack | Place::Shader => ".zip",
    };
    let at = name.len().checked_sub(ending.len());
    let ends = at.and_then(|at| name.get(at..));
    if !ends.is_some_and(|end| end.eq_ignore_ascii_case(ending)) {
        return Err(Error::NotContent);
    }
    // As the other side reads it, with a title that is in order.
    let probe = File {
        place,
        name: name.to_string(),
        title: shown_text(name),
        number: None,
        size: 0,
        sha512: [0; 64],
        must: false,
        from: Source::Host,
    };
    match probe.is_sendable() {
        true => Ok(()),
        false => Err(Error::BadName(name.to_string())),
    }
}

/// Whether a friend's game can be made to have what goes into `place`: it can
/// always be without a shader. Mods and resource packs are required at first.
pub(crate) fn may_be_required(place: Place) -> bool {
    place != Place::Shader
}

/// The order in which the places are listed.
fn order(place: Place) -> u8 {
    match place {
        Place::Mod => 0,
        Place::ResourcePack => 1,
        Place::Shader => 2,
    }
}

/// What of `chosen`, which knows the project of the file, a file of the host's gives way
/// to.
fn replaced_by(
    chosen: Chosen,
    place: Place,
    name: &str,
    sha512: Sha512,
    facts: &Facts,
) -> Vec<Added> {
    let file = Added {
        place,
        name: name.to_string(),
        title: facts.name.clone().unwrap_or_else(|| name.to_string()),
        number: None,
        size: 0,
        sha512,
        must: false,
        from: AddedFrom::Web { page: None },
        mod_id: facts.id.clone().filter(|_| place == Place::Mod),
    };
    let projects = &chosen.projects;
    let own = chosen.own.into_iter();
    own.filter(|old| is_same_thing(old, &file, projects))
        .collect()
}

/// Whether the two would be one thing twice in a friend's game. `projects` are those of
/// [`Chosen`].
fn is_same_thing(a: &Added, b: &Added, projects: &BTreeMap<String, String>) -> bool {
    let is_found = |one: &Added| matches!(one.from, AddedFrom::Modrinth { .. });
    let project = |one: &Added| match &one.from {
        AddedFrom::Modrinth { project, .. } => Some(project.clone()),
        _ => projects.get(&one.sha512.hex()).cloned(),
    };
    // A version of Modrinth's does not say what the mod calls itself, and two files
    // of one project need not be one mod: so a file is held against such a version by
    // its project, and by its title where Modrinth does not know the file.
    let same_project = match (project(a), project(b)) {
        (Some(a_is), Some(b_is)) => a_is == b_is && (is_found(a) || is_found(b)),
        _ => is_found(a) != is_found(b) && a.title.to_lowercase() == b.title.to_lowercase(),
    };
    a.place == b.place
        && (folded_name(&a.name) == folded_name(&b.name)
            || a.sha512 == b.sha512
            || (a.mod_id.is_some() && a.mod_id == b.mod_id)
            || same_project)
}

fn position(chosen: &Chosen, place: Place, name: &str) -> Result<usize> {
    let name_of = folded_name(name);
    let found = chosen
        .own
        .iter()
        .position(|one| one.place == place && folded_name(&one.name) == name_of);
    found.ok_or_else(|| Error::BadName(name.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_id_that_leads_elsewhere_removes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join("state");
        let other = state.join("other.json");
        std::fs::create_dir_all(state.join("friends")).unwrap();
        std::fs::write(&other, "{}").unwrap();
        let friends = Friends::at(&state);

        for id in ["..", ".", "", "a/..", "..\\a"] {
            let forgotten = friends.forget(id);
            assert!(matches!(forgotten, Err(Error::BadName(_))), "{id:?}");
            assert!(friends.show(id, false).is_err(), "{id:?}");
            assert!(other.exists(), "{id:?}");
        }
    }

    #[test]
    fn cleaning_up_under_the_lock_of_the_list_does_not_wait_for_what_asks_the_list() {
        use std::sync::Arc;
        use std::sync::mpsc::channel;
        use std::time::Duration;

        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join("state");
        // Stands for the list of the servers and its lock.
        let listed = Arc::new(Mutex::new(()));
        let (held, holds) = channel();
        let (asks, asked) = channel();
        let (done, ended) = channel();
        let (list, at) = (listed.clone(), state.clone());
        std::thread::spawn(move || {
            let _listing = list.lock().unwrap();
            held.send(()).unwrap();
            asked.recv().unwrap();
            // As the making of a server that did not come to be does it.
            crate::content::drop_notes(&at, "new");
            done.send(()).unwrap();
        });
        let ended_too = std::thread::spawn(move || {
            holds.recv().unwrap();
            let numbered = Friends::at(&state).number("a", "digest", || {
                asks.send(()).unwrap();
                drop(listed.lock().unwrap());
                true
            });
            numbered.is_ok()
        });

        let in_time = ended.recv_timeout(Duration::from_secs(10));

        assert!(in_time.is_ok(), "the two wait for each other");
        assert!(ended_too.join().unwrap());
    }
}
