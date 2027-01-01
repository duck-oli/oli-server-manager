//! Updating the modpack of a server as a whole, and taking that back.
//!
//! The new pack is had first, all of it, beside the servers, while the server
//! may run: its file is read as when a server is made of it, every download is
//! checked, and the core is made ready if the pack names another. Only then
//! the server is stopped and kept off, all of it is backed up, and the files of
//! the old pack are exchanged for those of the new one in one go, with the
//! core, see [`crate::exchange`] and [`crate::core_change`]: whenever the
//! program ends, the folder has the old pack or the new one, and what is noted
//! of its contents is of that one. Taking it back is putting that backup back.
//!
//! What the user changed, put in or took out themselves is theirs. A file of
//! theirs that a file of the pack takes the place of is kept in the folder of
//! the server, in `kept-files`, and named: it comes there with the same
//! exchange. In doubt a file is the user's.

mod jars;
mod kept;

use sha2::Digest as _;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs::OpenOptions;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::SystemTime;

use futures_util::StreamExt;
use tokio_util::sync::CancellationToken;

use super::archive::{Zip, check_place, hold, open_file};
use super::make::{
    AT_ONCE, CORE, PACK_NAME, check_drives, check_free, check_looked, copy_in, said_in,
    sha512_of as sha512_in,
};
use super::players::{Coming, curseforge_mods, players_dir, players_note, room_for_copy};
use super::read::{allowed, is_refused, is_settings, read_zip, unpack_from};
use super::{Pack, PackFile, PackNote, Read, Source};
use crate::backup::moment::{Moment, reached};
use crate::backup::restore::{
    held_in, mark_of, recover_one, refuse_running, stopped, swap_in, told, unchanged,
};
use crate::backup::service::{Job, PATIENT, Shows, blocking, whole_bytes};
use crate::backup::world::{path_of, resolved};
use crate::backup::{Backups, Cause, MayStop, Stage, Work};
use crate::config::{self, Properties, level_name, world_path};
use crate::content::facts::facts_of;
use crate::content::modrinth::{Channel, Version};
use crate::content::{ChangeId, Kind, Record, Sha512, fit};
use crate::core_change::{
    Concern, CoreWish, Had, PackPending, PackSide, can_start, copy_core, fetched, forget_pending,
    is_whole, note_pack_pending, pack_undone, planned, refuse_folders, rewritten, same_drive,
    settle, way_back,
};
use crate::cores::{CoreList, is_core};
use crate::exchange::{
    MAX_SETTINGS, PROPERTIES_FILE, Purpose, Rewritten, SwapStep, Unit, is_unfinished, read_whole,
    spot, unwritten,
};
use crate::files::handles::{failed, is_link, open_plain};
use crate::install::{CoreWant, Stage as Folder, Tools, launch_files, noted_core};
use crate::java::windows_name;
use crate::model::{ArclightLoader, JavaChoice, Server, ServerConfig, ServerKind};
use crate::paths::dir_name;
use crate::{CoreCtx, Error, Result};

use jars::{JARS, Jar, jar_slot, jars_in};
pub(crate) use kept::is_kept_name;
pub use kept::{KEPT_DIR, forget_kept_settings, kept_dir, kept_settings};
use kept::{copy_checked, numbered, sha512_of};

/// The setting that names the world, which an update never changes.
const LEVEL_NAME: &str = "level-name";

/// What an update of a modpack did with what was the user's own. Each place is
/// one below the server folder, with `/` between the names.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PackChanged {
    /// Files that the user had changed and the pack changed too: the new ones
    /// of the pack are there, and the user's are kept, see [`kept_settings`].
    pub settings_kept: Vec<String>,
    /// Mods and plugins of the user's own that the new pack brings itself: the
    /// pack's are there, and the user's are kept in the same way.
    pub mods_kept: Vec<String>,
    /// Mods of the user's own that are for another loader than the server has
    /// now, and are turned off so that it starts.
    pub mods_off: Vec<String>,
}

/// What the user gives leave to with a change of the modpack, a backup that is
/// put back, or a change of the core that is taken back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Leave {
    pub may_stop: MayStop,
    /// The change of the contents that waits for the next start and goes with
    /// the files there are, as [`Contents::waiting_as`] named it when that was
    /// asked: if something else waits by then nothing is done, and it is
    /// [`Error::ContentWaits`]. It is given up right before the first file is
    /// moved, and waits again if the exchange fails.
    ///
    /// [`Contents::waiting_as`]: crate::content::Contents::waiting_as
    pub gives_up: Option<ChangeId>,
}

impl From<MayStop> for Leave {
    fn from(may_stop: MayStop) -> Leave {
        Leave {
            may_stop,
            gives_up: None,
        }
    }
}

impl From<bool> for Leave {
    fn from(may: bool) -> Leave {
        MayStop::from(may).into()
    }
}

/// Whether the modpack of a server can be updated as it is wished.
#[derive(Debug)]
pub enum CanUpdate {
    Yes {
        /// What the user should know first, as with a change of the core:
        /// the version is older than the one there is, or the Java that
        /// the user chose is not the one the core of the new pack runs with.
        concerns: Vec<Concern>,
        /// The backup that is made first is likely to take more than the
        /// backups may.
        may_exceed: bool,
    },
    No(Error),
}

/// The modpack a server had before its last update, which it can go back to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackUndo {
    pub name: String,
    /// Its version, as the pack or Modrinth names it.
    pub number: Option<String>,
    /// The whole backup that was made before the update.
    pub backup: String,
    pub at: SystemTime,
    /// Whether that backup can be read now.
    pub reachable: bool,
}

/// What becomes of one file at an update.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Decision {
    /// The file of the new pack comes.
    Take,
    /// What the user has stays.
    Keep,
    /// The file of the new pack comes, and the user's is kept beside.
    TakeAndKeepMine,
    /// The file goes: it is the old pack's, and the new one has none.
    Remove,
    Nothing,
}

/// What becomes of a file: by the hash that was `noted` when the pack came, the
/// one the file `has` now, and the one of the `new` pack. `None` is no file.
pub(crate) fn decide(noted: Option<Sha512>, has: Option<Sha512>, new: Option<Sha512>) -> Decision {
    let Some(new) = new else {
        return match (noted, has) {
            (Some(noted), Some(has)) if noted == has => Decision::Remove,
            // Changed by the user, so theirs by now.
            (Some(_), Some(_)) => Decision::Keep,
            // Never the pack's, or gone already.
            _ => Decision::Nothing,
        };
    };
    match (noted, has) {
        (_, Some(has)) if has == new => Decision::Nothing,
        (None, None) => Decision::Take,
        // The user took it out: it comes again only if the pack changed it.
        (Some(noted), None) if noted == new => Decision::Nothing,
        (Some(_), None) => Decision::Take,
        // Nobody knows whose it is.
        (None, Some(_)) => Decision::TakeAndKeepMine,
        (Some(noted), Some(has)) if has == noted => Decision::Take,
        (Some(noted), Some(_)) if noted == new => Decision::Keep,
        (Some(_), Some(_)) => Decision::TakeAndKeepMine,
    }
}

impl Backups {
    /// The newest version of the modpack of the server that is newer than the
    /// one it has, for the mod loader it has and no older game: `None` if there
    /// is none, or the pack was not taken from Modrinth. A release, or any if
    /// the one it has is none. Asks Modrinth, and changes nothing.
    pub async fn newer_pack(self: &Arc<Self>, id: &str) -> Result<Option<Version>> {
        let (this, server) = (self.clone(), id.to_string());
        let looked = blocking(move || {
            let record = this.ctx.contents.record_now(&server);
            let config = this
                .ctx
                .store
                .with_server(&server, |server| Ok(server.config.clone()));
            Ok((pack_of(&record), config?))
        });
        let (note, config) = looked.await?;
        let (Some(project), Some(has)) =
            note.map_or((None, None), |note| (note.project, note.version))
        else {
            return Ok(None);
        };
        let contents = &self.ctx.contents;
        // The loader of the server itself, and no other whose mods it also
        // loads: a pack for another one would give the server another core.
        let loaders = fit(config.kind, config.loader, &config.game, Kind::Mod);
        let Some(own) = loaders.and_then(|fit| fit.loaders.first().copied()) else {
            return Ok(None);
        };
        // What the answer holds is not taken for what was asked for.
        let is_ours = |version: &Version| version.project == project;
        let all = contents.pack_versions(&project, vec![own]).await?;
        let all: Vec<Version> = all.into_iter().filter(is_ours).collect();
        let now = match all.iter().find(|version| version.id == has) {
            Some(now) => Some(now.clone()),
            // It is for other loaders than the server has by now, or gone.
            None => {
                let found = contents.versions_by_id(std::slice::from_ref(&has)).await?;
                let mut found = found.into_iter();
                found.find(|version| version.id == has && is_ours(version))
            }
        };
        let Some(now) = now else {
            return Ok(None);
        };
        // The newest first, read once.
        let games = self.ctx.catalog.versions(ServerKind::Vanilla, None).items;
        let place = |game: &str| games.iter().position(|version| version.id == game);
        let has_game = place(&config.game);
        let is_older = |game: &String| matches!((has_game, place(game)), (Some(has), Some(game)) if has < game);
        let newer = all.into_iter().find(|version| {
            version.published > now.published
                && version.loaders.iter().any(|loader| loader == own)
                && (version.channel == Channel::Release || now.channel != Channel::Release)
                && version.environment.as_deref() != Some("client_only")
                && version.main_file().is_some()
                // What cannot be told is not held against it.
                && !(!version.games.is_empty() && version.games.iter().all(is_older))
        });
        Ok(newer)
    }

    /// Whether the modpack of a server can be updated to the version `to` of
    /// it, and what is to be said first. The file of the pack is had for
    /// it, which tells the core it is for; nothing else is downloaded, and
    /// nothing is changed or stopped. `gives_up` is as in [`Leave`].
    pub async fn can_update_pack(
        self: &Arc<Self>,
        id: &str,
        to: &Source,
        gives_up: Option<&ChangeId>,
    ) -> CanUpdate {
        let (this, server, goes) = (self.clone(), id.to_string(), gives_up.cloned());
        let looked = match blocking(move || this.look_at_pack(&server, goes.as_ref())).await {
            Ok(looked) => looked,
            Err(error) => return CanUpdate::No(error),
        };
        let cancel = CancellationToken::new();
        let opened = match opened(self, &looked, to, &cancel).await {
            Ok(opened) => opened,
            Err(error) => return CanUpdate::No(error),
        };
        let (config, wish) = (&looked.config, &opened.wish);
        let build = opened.pack.build.as_ref();
        let dir = &looked.dir;
        let concerns = concerns_of(self, config, dir, wish, build, opened.names_other).await;
        // What cannot be told is not warned of.
        let may_exceed = self.manual_would_exceed(id).await.unwrap_or(false);
        CanUpdate::Yes {
            concerns,
            may_exceed,
        }
    }

    /// Exchanges the modpack of a server for the version `to` of it: the mods
    /// and files of the new pack come, those of the old one that the new one
    /// lacks go, and the core is changed with them if the pack names another
    /// kind, version or build. The world, what the user put in themselves and
    /// what they changed of the pack's files stay; where the new pack brings a
    /// file in the place of one of theirs, theirs is kept and named in what
    /// this gives.
    ///
    /// All of the new pack is had and checked first, which can be stopped and
    /// changes nothing. Then a server that runs is stopped, all of it is
    /// backed up, and the files are exchanged, as with
    /// [`Self::change_core`]: whatever goes wrong, the folder is as it was, or
    /// else [`Error::RestoreUnfinished`] says that it is not. It is not
    /// started afterwards.
    ///
    /// [`Error::ContentWaits`] if something waits to be done with the contents
    /// at the next start that is not what the `leave` gives up: that goes with
    /// the old pack, and only once nothing is in the way of the new one. Unless
    /// the `leave` says that it may stop the server, one that is on when its turn comes is left on:
    /// that is [`Error::AlreadyRunning`], and nothing is changed. With leave to
    /// stop one run, another one is left on too: that is [`Error::RunSince`].
    /// [`Error::Changing`] if the server has another pack or core by the time
    /// its turn comes.
    ///
    /// `agreed` is what [`Self::can_update_pack`] told as its concerns and
    /// the user agreed to. If there is another to be said of the pack once it
    /// is read, nothing is downloaded, stopped or changed, and it is
    /// [`Error::Changing`]. A pack for another mod loader than the server
    /// has is told as [`Concern::ContentStops`]; unless that was agreed to,
    /// and for a file of another project or mod loader than the version of
    /// Modrinth's that was chosen, it is [`Error::PackOfAnother`]. [`Error::PackUnsettled`] if the pack is there and
    /// what is noted of it could not be written: that is done before anything
    /// else is changed in the server, and nothing was lost.
    pub async fn update_pack(
        self: &Arc<Self>,
        id: &str,
        to: Source,
        agreed: &[Concern],
        leave: impl Into<Leave>,
    ) -> Result<PackChanged> {
        let leave = leave.into();
        let agreed = agreed.to_vec();
        let (this, server, goes) = (self.clone(), id.to_string(), leave.gives_up.clone());
        // Before anything is asked of anyone.
        let looked = blocking(move || this.look_at_pack(&server, goes.as_ref())).await?;
        let (this, server) = (self.clone(), id.to_string());
        self.run_after(
            id,
            Work::Pack,
            |cancel, shows| fetch(this, looked, to, agreed, cancel, shows),
            move |this, job, had| updated(this, job, &server, had, &leave),
        )
        .await
    }

    /// The modpack that the server had before its last update, if that can be
    /// taken back: until it is, the backup that was made then is gone, or the
    /// core of the server is changed. Reads the disk.
    pub fn undo_of_pack(&self, id: &str) -> Option<PackUndo> {
        let back = self.way_back_of(id, true)?;
        let (name, number) = back.pack?;
        Some(PackUndo {
            name,
            number,
            backup: back.backup,
            at: back.at,
            reachable: back.reachable,
        })
    }

    /// Takes the last update of the modpack back: the backup that was made
    /// before it is put back, all of it, as [`Self::restore`] does, and what
    /// is noted of the contents is of the old pack again. What the server is
    /// now is backed up first. It is not started afterwards.
    ///
    /// `undo` is what [`Self::undo_of_pack`] told and the user agreed to. If
    /// that is not what can be taken back when its turn comes, nothing is
    /// done and it is [`Error::Changing`], as while the server is copied.
    /// [`Error::ContentWaits`], before anything is stopped, if something
    /// waits to be done with the contents at the next start that is not what
    /// the `leave` gives up: that is of the new pack. [`Error::PackUnsettled`] as with [`Self::update_pack`].
    pub async fn undo_pack(
        self: &Arc<Self>,
        id: &str,
        undo: &PackUndo,
        leave: impl Into<Leave>,
    ) -> Result<()> {
        self.undo_pack_by(id, undo, None, leave.into()).await
    }

    /// [`Self::undo_pack`] by a backup that was chosen in the list, which has to be
    /// the one of this `stamp` still.
    pub(crate) async fn undo_pack_by(
        self: &Arc<Self>,
        id: &str,
        undo: &PackUndo,
        stamp: Option<String>,
        leave: Leave,
    ) -> Result<()> {
        if self.is_copied(id) {
            return Err(Error::Changing(id.to_string()));
        }
        // Not over what waits for the next start, which is of the new pack.
        let (this, server, goes) = (self.clone(), id.to_string(), leave.gives_up.clone());
        blocking(move || {
            let contents = &this.ctx.contents;
            contents.refuse_waiting(&server, goes.as_ref()).map(drop)
        })
        .await?;
        let (server, backup, at) = (id.to_string(), undo.backup.clone(), undo.at);
        self.run(id, Work::Restore, move |this, job| {
            let stamp = stamp.as_deref();
            pack_undone(this, job, &server, (&backup, at), stamp, &leave)
        })
        .await
    }

    /// What is in the way of updating the modpack of a server, and else how
    /// the server is.
    fn look_at_pack(&self, id: &str, gives_up: Option<&ChangeId>) -> Result<Looked> {
        // Something else is done with it, which may take long.
        if self.busy(id) {
            return Err(Error::Changing(id.to_string()));
        }
        // What the last change left to be noted is seen to first.
        let turn = self.turn_soon(id, PATIENT);
        let turn = turn.ok_or_else(|| Error::Changing(id.to_string()))?;
        settle(self, id)?;
        drop(turn);
        let state = &self.ctx.paths.state;
        let contents = &self.ctx.contents;
        // Not over what waits for the next start.
        drop(contents.refuse_waiting(id, gives_up)?);
        let looked = self.ctx.store.with_server(id, |server| {
            if is_unfinished(state, id, &server.dir) {
                return Err(Error::RestoreUnfinished(id.to_string()));
            }
            let note = pack_of(&contents.record_now(id)).ok_or(Error::BadValue {
                key: "pack".to_string(),
                reason: "the server was not made of a modpack",
            })?;
            Ok(Looked {
                config: server.config.clone(),
                note,
                beside: server.dir.parent().map(Path::to_path_buf),
                servers: self.ctx.store.settings().servers_dir,
                dir: server.dir.clone(),
            })
        })?;
        // All of the server is backed up before its pack is exchanged: nothing
        // is fetched or stopped if that takes rights.
        self.ask_for_backup_folder(id)?;
        Ok(looked)
    }
}

/// The record without what its modpack no longer has in the folder `dir` as
/// the pack brought it, on or off: after a whole backup that carried nothing
/// of what was noted, what is on the disk is the user's in doubt.
pub(crate) fn claiming_what_is_there(mut record: Record, dir: &Path) -> Record {
    // Nor is a folder there the one of the kept files by what was noted of
    // another moment.
    record.later.remove(kept::NOTED);
    let Some(mut note) = pack_of(&record) else {
        return record;
    };
    let is_there = |at: &str, sha512: &Sha512| {
        let turned = jar_slot(at).map(|(folder, name, on)| match on {
            true => format!("{folder}/{name}{}", jars::OFF),
            false => format!("{folder}/{name}"),
        });
        let places = [Some(at.to_string()), turned];
        check_place(at).is_ok()
            && places
                .iter()
                .flatten()
                .any(|place| sha512_of(&path_of(dir, place)).is_ok_and(|has| has == *sha512))
    };
    note.files.retain(|at, sha512| is_there(at, sha512));
    note.projects.retain(|at, _| note.files.contains_key(at));
    record.pack = serde_json::to_value(&note).ok();
    record
}

/// Whether what `record` says of a modpack is what this app writes: every
/// file at a place below the server folder that is none of the app's own,
/// and a project only of a file of the pack.
pub(crate) fn claims_soundly(record: &Record) -> bool {
    let Some(pack) = &record.pack else {
        return true;
    };
    let Ok(note) = serde_json::from_value::<PackNote>(pack.clone()) else {
        return false;
    };
    let is_place = |at: &String| check_place(at).is_ok() && !crate::exchange::is_own(at);
    note.files.keys().chain(&note.of_core).all(is_place)
        && note.projects.keys().all(|at| note.files.contains_key(at))
}

/// The modpack that is noted of a server.
fn pack_of(record: &Record) -> Option<PackNote> {
    serde_json::from_value(record.pack.clone()?).ok()
}

/// How a server was when it was asked to update its modpack.
struct Looked {
    config: ServerConfig,
    note: PackNote,
    /// The folder in which the new pack is put together: the one the server's
    /// own is in, so that it is on the same drive.
    beside: Option<PathBuf>,
    /// Where it is put together if it cannot be there.
    servers: PathBuf,
    dir: PathBuf,
}

/// The core a server is to have.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Wish {
    kind: ServerKind,
    loader: Option<ArclightLoader>,
    game: String,
}

/// A new pack that is had: all that a server gets of it is in a folder beside
/// the servers, each file at its place.
struct Fetched {
    looked: Looked,
    /// With every file of the pack but those of the places of the core.
    stage: Arc<Folder>,
    /// The core that comes with it, if the pack names another.
    core: Option<Had>,
    wish: Wish,
    /// As it is noted once it has come, without its files.
    note: PackNote,
    /// Every file in the stage, by its place as the pack spells it, but for
    /// the settings.
    files: BTreeMap<String, Sha512>,
    /// The project of Modrinth's that a downloaded file is of, by its place.
    projects: HashMap<String, String>,
    /// What the pack says of `server.properties`, as far as a pack may.
    said: BTreeMap<String, String>,
    /// What the pack holds that a server does not get: what is there stays.
    left_out: Vec<String>,
    /// How much the pack takes in the folder of the server.
    bytes: u64,
    /// Until this is dropped the copy for friends is not tidied up. By then what is
    /// noted of the exchange names it, or it is not needed.
    _coming: Coming,
}

/// Tells how many bytes of a pack are had. What is told never goes back.
struct Count {
    shows: Shows,
    total: u64,
    done: AtomicU64,
}

impl Count {
    /// Takes how far one file of `size` bytes is.
    fn of_one(self: &Arc<Self>, size: u64) -> impl Fn(u64, Option<u64>) + Send + Sync + use<> {
        let (count, seen) = (self.clone(), AtomicU64::new(0));
        move |done, _| {
            let done = done.min(size);
            let before = seen.fetch_max(done, Ordering::Relaxed);
            let more = done.saturating_sub(before);
            let all = count.done.fetch_add(more, Ordering::Relaxed) + more;
            (count.shows)(all.min(count.total), count.total);
        }
    }
}

/// A new pack that is read: its file is held open, and it is known which
/// core it is for.
struct Opened {
    pack: Pack,
    zip: Zip,
    wish: Wish,
    /// Whether that is another core than the server has.
    names_other: bool,
}

/// Has the file of the new pack and reads it. Nothing else is downloaded, and
/// nothing of the server is touched. A server that could not be started with
/// the core it names, or whose world cannot go along, is refused.
async fn opened(
    this: &Arc<Backups>,
    looked: &Looked,
    to: &Source,
    cancel: &CancellationToken,
) -> Result<Opened> {
    let contents = this.ctx.contents.clone();
    let free = this.options.free_disk.clone();
    let id = looked.config.id.clone();
    let cancel = cancel.clone();

    // The file of the pack: the user's, or Modrinth's in the cache.
    let (file, cached) = match &to {
        Source::File(file) | Source::Looked { file, .. } => (file.clone(), None),
        Source::Modrinth { version, .. } => {
            let file = version.main_file().ok_or(Error::BadPack)?;
            // Only from where Modrinth has its files.
            if !contents.is_of_modrinth(&file.url) {
                return Err(Error::BadPack);
            }
            let cache = contents.cache_dir()?;
            let (room, size) = (free.clone(), file.size);
            blocking(move || {
                std::fs::create_dir_all(&cache).map_err(|error| failed(&cache, error))?;
                check_free(&*room, &cache, size)
            })
            .await?;
            let kept = contents
                .cached(
                    &file.url,
                    PACK_NAME,
                    file.sha512,
                    file.size,
                    &|_, _| {},
                    &cancel,
                )
                .await?;
            // In the cache it is named by its hash.
            (kept, Some((file.name.clone(), file.sha512, file.size)))
        }
    };
    let seen = match to {
        Source::Looked { sha512, .. } => Some(*sha512),
        _ => None,
    };
    // From here to the end of the unpacking it is the one open file: nobody
    // writes to it, puts another in its place or deletes it meanwhile.
    let read = blocking({
        let cancel = cancel.clone();
        move || {
            let mut held = hold(&file)?;
            if let Some(seen) = seen {
                check_looked(&mut held, &file, seen, &cancel)?;
            }
            let (name, mrpack) = match cached {
                None => {
                    let ending = file.extension();
                    let mrpack = ending.is_some_and(|ending| ending.eq_ignore_ascii_case("mrpack"));
                    (file.clone(), mrpack)
                }
                Some((name, sha512, size)) => {
                    // The cache is a folder that others can write to: what
                    // counts is the hash of the file that is held.
                    let length = held.metadata().map_err(|error| failed(&file, error))?;
                    if length.len() != size || sha512_in(&mut held, &file, &cancel)? != sha512 {
                        return Err(Error::HashMismatch {
                            file: PACK_NAME.to_string(),
                        });
                    }
                    (PathBuf::from(name), true)
                }
            };
            let mut zip = open_file(held, &file)?;
            let stem = name.file_stem().unwrap_or_default().to_string_lossy();
            let found = read_zip(&mut zip, &stem, mrpack)?;
            Ok((found, zip))
        }
    });
    let (found, zip) = read.await?;
    let config = &looked.config;
    let pack = match found {
        Read::Pack(pack) => pack,
        // What it is for was said when the server was made of it.
        Read::AskKind(pack) => Pack {
            kind: config.kind,
            game: config.game.clone(),
            build: None,
            ..pack
        },
        Read::NoMods => return Err(Error::PackWithoutMods),
    };
    let wish = Wish {
        kind: pack.kind,
        loader: config.loader.filter(|_| pack.kind == config.kind),
        game: pack.game.clone(),
    };
    // The file is what was chosen: of that project, and the version is
    // listed for the very mod loader and game that the file names, whatever
    // else that loader runs.
    if let Source::Modrinth { project, version } = to {
        let fit = fit(wish.kind, wish.loader, &wish.game, Kind::Mod);
        let own = fit.and_then(|fit| fit.loaders.first().copied());
        let is_listed = own.is_none_or(|own| version.loaders.iter().any(|loader| loader == own))
            && version.games.contains(&wish.game);
        if version.project != *project || !is_listed {
            return Err(Error::PackOfAnother);
        }
    }
    // Which mods Arclight loads is the user's to say, and was said for the
    // server: no pack tells it.
    if wish.kind == ServerKind::Arclight && wish.loader.is_none() {
        return Err(Error::MissingLoader);
    }
    let names_other = (wish.kind, &wish.game) != (config.kind, &config.game)
        || pack
            .build
            .as_ref()
            .is_some_and(|build| *build != config.build);
    // Before anything is downloaded: a server that could not be started with
    // it, or whose world cannot go along, is not given it.
    if names_other {
        let (backups, server, kind) = (this.clone(), id.clone(), wish.kind);
        blocking(move || {
            let store = &backups.ctx.store;
            store.with_server(&server, |server| {
                backups.moves_for(server, kind, false).map(drop)
            })
        })
        .await?;
    }
    Ok(Opened {
        pack,
        zip,
        wish,
        names_other,
    })
}

/// What the user should know before the modpack of a server is updated to
/// one for the core that is wished, as before a change of the core: the
/// version is older than the one there is, or the Java that the user chose
/// is not the one the new core runs with. What cannot be told is not warned
/// of.
async fn concerns_of(
    this: &Arc<Backups>,
    config: &ServerConfig,
    dir: &Path,
    wish: &Wish,
    build: Option<&String>,
    names_other: bool,
) -> Vec<Concern> {
    let mut concerns = Vec::new();
    if !names_other {
        return concerns;
    }
    // For another mod loader: the mods of the user's own stop, and it is
    // another pack than a look at the list may have told.
    if wish.kind != config.kind {
        concerns.push(Concern::ContentStops);
    }
    if crate::backup::is_newer(&config.game, &wish.game, &this.ctx.catalog) {
        concerns.push(Concern::OlderVersion);
    }
    let core = CoreWish {
        kind: wish.kind,
        loader: wish.loader,
        game: wish.game.clone(),
        build: build.cloned(),
    };
    if let JavaChoice::Custom { path } = &config.java
        && !this.java_fits(path, dir, &core).await
    {
        concerns.push(Concern::JavaDoesNotFit);
    }
    concerns
}

/// Has the new pack, all of it, and the core it names if that is another.
/// Nothing of the server is touched.
async fn fetch(
    this: Arc<Backups>,
    looked: Looked,
    to: Source,
    agreed: Vec<Concern>,
    cancel: CancellationToken,
    shows: Shows,
) -> Result<Fetched> {
    let tools = Tools::from(&this.ctx);
    tools.paths.present()?;
    let contents = this.ctx.contents.clone();
    let id = looked.config.id.clone();

    let opened = opened(&this, &looked, &to, &cancel).await?;
    let Opened {
        pack,
        mut zip,
        wish,
        names_other,
    } = opened;
    let config = &looked.config;
    // What is to be said of it first was said, or nothing is done: before
    // anything is downloaded, and long before the server is stopped.
    let build = pack.build.as_ref();
    let concerns = concerns_of(&this, config, &looked.dir, &wish, build, names_other).await;
    let is_agreed = |concern: &Concern| agreed.contains(concern);
    if concerns.contains(&Concern::ContentStops) && !is_agreed(&Concern::ContentStops) {
        return Err(Error::PackOfAnother);
    }
    if !concerns.iter().all(is_agreed) {
        return Err(Error::Changing(id.clone()));
    }

    let places = [looked.beside.clone(), Some(looked.servers.clone())];
    let mut stage = Err(Error::FolderNotWritable(PathBuf::new()));
    for place in places.iter().flatten() {
        // What is left of it goes whatever its files are called.
        stage = Folder::for_copy(&tools.paths, &tools.store, place);
        if stage.is_ok() {
            break;
        }
    }
    // Shared with the threads that write into it: it goes once the last of
    // them is over, however this ends.
    let stage = Arc::new(stage?);
    check_room_for(&this, &looked, &stage, (&pack, &to), names_other).await?;

    let core = match names_other {
        false => None,
        true => {
            let want = CoreWant {
                kind: wish.kind,
                loader: wish.loader,
                game: wish.game.clone(),
                build: pack.build.clone(),
                java: config.java.clone(),
            };
            let had = fetched(tools.clone(), places, want, cancel.clone()).await;
            Some(had.map_err(|error| match error {
                // No other build is taken in the place of the one a pack names.
                Error::UnknownVersion(_) | Error::UnknownBuild { .. } | Error::NoBuild(_)
                    if pack.build.is_some() =>
                {
                    Error::BuildGone
                }
                other => other,
            })?)
        }
    };

    // The places of a core are the core's, whatever it has there.
    let list = core.as_ref().map(|had| had.ready.list.clone());
    let list = list.or_else(|| noted_core(&tools.paths.state, &id));
    let launch = match &core {
        Some(had) => &had.ready.launch,
        None => &config.launch,
    };
    let listed = list
        .iter()
        .flat_map(|list| &list.files)
        .map(|file| &file.path);
    let taken: HashSet<PathBuf> = listed
        .chain(launch_files(launch))
        .map(|path| windows_name(Path::new(&path.replace('\\', "/"))))
        .collect();
    let kind = pack.kind;
    let is_cores = |at: &str| is_core(kind, at) || taken.contains(&windows_name(Path::new(at)));
    let all = pack.downloads.iter().map(|one| &one.at);
    let all = all.chain(pack.inside.iter().map(|one| &one.at));
    let of_core: Vec<String> = all.filter(|at| is_cores(at)).cloned().collect();
    let downloads: Vec<_> = pack
        .downloads
        .iter()
        .filter(|one| !is_cores(&one.at))
        .collect();
    let inside = Pack {
        inside: pack
            .inside
            .iter()
            .filter(|one| !is_cores(&one.at))
            .cloned()
            .collect(),
        ..pack.clone()
    };
    let sizes = downloads.iter().map(|one| one.size);
    let sizes = sizes.chain(inside.inside.iter().map(|one| one.size));
    let count = Arc::new(Count {
        shows,
        total: sizes.fold(0, u64::saturating_add),
        done: AtomicU64::new(0),
    });

    let mut files = BTreeMap::new();
    let mut projects = HashMap::new();
    let stop = cancel.child_token();
    let mut broke = None;
    {
        // Each is its own: a task that is sent elsewhere borrows nothing of
        // the list.
        let each: Vec<_> = downloads.iter().map(|one| (*one).clone()).collect();
        let coming = each.into_iter().map(|one| {
            files.insert(one.at.clone(), one.sha512);
            if let Some(project) = project_in(&one.url) {
                projects.insert(one.at.clone(), project);
            }
            let (contents, stage) = (contents.clone(), stage.clone());
            let (count, stop) = (count.clone(), stop.clone());
            async move {
                if stop.is_cancelled() {
                    return Err(Error::Cancelled);
                }
                // The pack need not be as it was read.
                check_place(&one.at)?;
                if is_refused(&one.at) || is_settings(&one.at) {
                    return Err(Error::BadPack);
                }
                let url = allowed(&one.url).ok_or(Error::BadPack)?;
                let url = match contents.test_host() {
                    Some(host) => format!("{host}{}", url.trim_start_matches("https://")),
                    None => url,
                };
                let name = one.at.rsplit('/').next().unwrap_or_default().to_string();
                let on = count.of_one(one.size);
                let kept = contents
                    .cached(&url, &name, one.sha512, one.size, &on, &stop)
                    .await?;
                // What the cache had was not counted.
                on(one.size, None);
                let (at, sha512, size) = (one.at.clone(), one.sha512, one.size);
                blocking(move || {
                    let to = path_of(stage.dir(), &at);
                    copy_in(&kept, &to, &name, &sha512, size, &stop)
                })
                .await
            }
        });
        let mut coming = futures_util::stream::iter(coming).buffer_unordered(AT_ONCE);
        // Every one of them is waited for, also after one has failed.
        while let Some(came) = coming.next().await {
            if let Err(error) = came
                && broke.is_none()
            {
                broke = Some(error);
                stop.cancel();
            }
        }
    }
    if let Some(error) = broke {
        return Err(error);
    }

    let unpacked = blocking({
        let (stage, cancel, on) = (stage.clone(), cancel.clone(), count.of_one(u64::MAX));
        move || {
            unpack_from(&mut zip, &inside, stage.dir(), Arc::new(on), &cancel)?;
            // All of it is had: the file of the pack is let go.
            drop(zip);
            let mut hashes = BTreeMap::new();
            let mut said = BTreeMap::new();
            for one in &inside.inside {
                if cancel.is_cancelled() {
                    return Err(Error::Cancelled);
                }
                let written = path_of(stage.dir(), &one.at);
                if is_settings(&one.at) {
                    // As they were unpacked: only what a pack may say.
                    let bytes = std::fs::read(&written).map_err(|error| failed(&written, error))?;
                    said = said_in(&Properties::parse(&bytes));
                    continue;
                }
                let sha512 = sha512_of(&written).map_err(|error| failed(&written, error))?;
                hashes.insert(one.at.clone(), sha512);
            }
            Ok((hashes, said))
        }
    });
    let (hashes, said) = unpacked.await?;
    files.extend(hashes);

    let (project, version, number) = match &to {
        Source::Modrinth { project, version } => (
            Some(project.clone()),
            Some(version.id.clone()),
            Some(version.number.clone()),
        ),
        Source::File(_) | Source::Looked { .. } => (None, None, pack.version.clone()),
    };
    let (players, curseforge, coming) = blocking({
        let (pack, to, id) = (pack.clone(), to.clone(), id.clone());
        let state = this.ctx.paths.state.clone();
        let (files, before) = (files.clone(), looked.note.curseforge.clone());
        move || {
            let curseforge = curseforge_mods(&pack, &to, &files, before);
            let coming = Coming::into(players_dir(&state, &id));
            let players = players_note(&pack, &to, &state, &id, &files);
            Ok((players, curseforge, coming))
        }
    })
    .await?;
    let note = PackNote {
        slug: looked
            .note
            .slug
            .clone()
            .filter(|_| project == looked.note.project),
        project,
        name: pack.name.clone(),
        version,
        number,
        files: BTreeMap::new(),
        of_core,
        settings: None,
        projects: BTreeMap::new(),
        players,
        sided: true,
        curseforge,
    };
    Ok(Fetched {
        looked,
        stage,
        core,
        wish,
        note,
        files,
        projects,
        said,
        left_out: pack.left_out.clone(),
        bytes: pack.bytes,
        _coming: coming,
    })
}

/// The project of Modrinth's that the file at this address is of, as Modrinth
/// names where its files are.
pub(super) fn project_in(url: &str) -> Option<String> {
    let rest = url.strip_prefix("https://cdn.modrinth.com/data/")?;
    let (project, rest) = rest.split_once('/')?;
    (rest.starts_with("versions/") && !project.is_empty()).then(|| project.to_string())
}

/// The projects of the files a pack has downloaded, by their places.
pub(super) fn projects_of(pack: &Pack) -> BTreeMap<String, String> {
    let told = |one: &PackFile| project_in(&one.url).map(|project| (one.at.clone(), project));
    pack.downloads.iter().filter_map(told).collect()
}

/// Whether there is the room for what is downloaded into the cache, for the
/// pack beside the servers, for the pack in the folder of the server, and for what
/// is kept of it for friends.
/// Nothing is written.
async fn check_room_for(
    this: &Arc<Backups>,
    looked: &Looked,
    stage: &Arc<Folder>,
    (pack, source): (&Pack, &Source),
    with_core: bool,
) -> Result<()> {
    let cache = this.ctx.contents.cache_dir()?;
    let free = this.options.free_disk.clone();
    let (stage, dir, downloads) = (stage.clone(), looked.dir.clone(), pack.downloads.clone());
    let core = if with_core { CORE } else { 0 };
    let of_pack = pack.bytes.saturating_add(core);
    let state = this.ctx.paths.state.clone();
    let (pack, source) = (pack.clone(), source.clone());
    blocking(move || {
        std::fs::create_dir_all(&cache).map_err(|error| failed(&cache, error))?;
        // What the cache has already is only copied.
        let lacking = downloads.iter().filter(|one| {
            let kept = std::fs::symlink_metadata(cache.join(one.sha512.hex()));
            !kept.is_ok_and(|kept| kept.is_file() && kept.len() == one.size)
        });
        let into_cache = lacking.fold(0u64, |sum, one| sum.saturating_add(one.size));
        let mut needs = vec![
            (cache, into_cache),
            (stage.dir().to_path_buf(), of_pack),
            (dir, of_pack),
        ];
        let for_friends = room_for_copy(&pack, &source);
        if for_friends > 0 {
            needs.push((state, for_friends));
        }
        check_drives(&*free, needs)
    })
    .await
}

/// The rest of an update, with the pack that is had: the caller has the turn
/// of the server and that of copying.
fn updated(
    this: &Backups,
    job: &Job,
    id: &str,
    had: Fetched,
    leave: &Leave,
) -> Result<PackChanged> {
    let state = &this.ctx.paths.state;
    let contents = &this.ctx.contents;
    let gives_up = leave.gives_up.as_ref();
    // Not over what the last change left to be noted.
    settle(this, id)?;
    let ready = had.core.as_ref().map(|had| &had.ready);
    // All that can be known to be in the way, before the server is stopped
    // for it.
    this.ctx.store.with_server(id, |server| {
        // It has another core or pack by now than the one this was had for.
        let core = |config: &ServerConfig| {
            let core = (config.kind, config.loader, config.game.clone());
            let java = config.java.clone();
            (core, config.build.clone(), config.launch.clone(), java)
        };
        let record = contents.record_now(id);
        if core(&server.config) != core(&had.looked.config)
            || pack_of(&record).as_ref() != Some(&had.looked.note)
        {
            return Err(Error::Changing(id.to_string()));
        }
        this.moves_for(server, had.wish.kind, false)?;
        if let Some(ready) = ready {
            refuse_folders(&resolved(&server.dir)?, &ready.list)?;
            can_start(server, &ready.launch)?;
        }
        // Nothing of the user's may be where a file of the new pack goes.
        let root = resolved(&server.dir)?;
        let worlds = worlds_of(&root, server, &had)?;
        let is_left = |at: &str| is_in(&worlds, at) || is_settings(at) || is_refused(at);
        turns(&root, &had, &worlds, is_left, job)?;
        check_rooms(this, server, &had, kept_room(server, &had))
    })?;
    drop(contents.refuse_waiting(id, gives_up)?);
    job.check()?;
    let _kept = stopped(this, job, id, leave.may_stop)?;
    job.stage(Stage::Waiting);
    // From before it is looked at what goes until all is over nobody writes
    // into the folder for the user, and nothing is asked of its contents.
    let _alone = this.ctx.store.reserve_exchange(id, || job.check())?;
    let _unchanged = contents.hold_for_exchange(id, gives_up)?;
    // Not over an exchange that was broken off: what that put aside would be
    // lost.
    let (_, kept) = recover_one(this, id).map_err(|error| {
        tracing::warn!(server = %id, kind = error.kind(), "cannot take back what was broken off");
        Error::RestoreUnfinished(id.to_string())
    })?;
    if !kept.is_empty() {
        tracing::info!(server = %id, "took back what was broken off before the modpack is updated");
    }
    settle(this, id)?;
    contents.end_begun(this, id)?;
    // What was noted just now can be of files of the pack.
    if pack_of(&contents.record_now(id)).as_ref() != Some(&had.looked.note) {
        return Err(Error::Changing(id.to_string()));
    }
    let noted = noted_core(state, id);
    let done = this
        .ctx
        .store
        .with_server(id, |server| exchanged(this, job, server, &had, noted));
    // The folders in which the pack and the core were put together have
    // served.
    drop(had);
    // Whatever came of it: the notes say so before the turn is given up. If
    // they cannot, that is seen to before anything else of the kind begins.
    let settled = settle(this, id);
    let changed = done?;
    // The pack is there, and what is noted of the contents is still of the
    // old one: that is told, and seen to before anything else is done.
    if settled.is_err() {
        return Err(Error::PackUnsettled(id.to_string()));
    }
    tracing::info!(server = %id, "the modpack is updated");
    Ok(changed)
}

/// Whether the place `at` is below one of these folders, which are named in
/// small letters.
fn is_in(folders: &[String], at: &str) -> bool {
    let at = at.to_lowercase();
    let below = |folder: &String| {
        at.strip_prefix(folder.as_str())
            .is_some_and(|rest| rest.starts_with('/'))
    };
    folders.iter().any(below)
}

/// The folders of the worlds of the server, in small letters: nothing in them
/// is touched, and none gives way. The one the settings name, with the Nether
/// and the End beside it, what either pack names as its world, and every
/// folder that holds a world right in the server folder or on the way to a
/// file of either pack.
fn worlds_of(root: &Path, server: &Server, had: &Fetched) -> Result<Vec<String>> {
    let settings = config::load(&server.dir)?;
    let said = |pack: Option<&BTreeMap<String, String>>| pack?.get(LEVEL_NAME).cloned();
    let named = [
        Some(level_name(&settings).to_string()),
        said(had.looked.note.settings.as_ref()),
        said(Some(&had.said)),
    ];
    let mut worlds = Vec::new();
    for world in named
        .into_iter()
        .flatten()
        .filter_map(|name| world_path(&name))
    {
        let world = world.to_lowercase();
        worlds.extend([format!("{world}_nether"), format!("{world}_the_end")]);
        worlds.push(world);
    }
    let unread = |error| failed(root, error);
    for entry in std::fs::read_dir(root).map_err(unread)? {
        let entry = entry.map_err(unread)?;
        let holds = holds_world(&entry.path())?;
        if let Ok(name) = entry.file_name().into_string()
            && holds
        {
            worlds.push(name.to_lowercase());
        }
    }
    // A world that a pack brought can lie deeper down.
    let of_packs = had.looked.note.files.keys().chain(had.files.keys());
    let mut above = BTreeSet::new();
    for mut at in of_packs.map(String::as_str) {
        while let Some((folder, _)) = at.rsplit_once('/') {
            if !above.insert(folder) {
                break;
            }
            at = folder;
        }
    }
    for folder in above {
        if holds_world(&path_of(root, folder))? {
            worlds.push(folder.to_lowercase());
        }
    }
    Ok(worlds)
}

/// Whether the folder at `folder` holds a world. Fails where nobody can tell:
/// nothing is done over that.
fn holds_world(folder: &Path) -> Result<bool> {
    for name in ["level.dat", "level.dat_old"] {
        let marker = folder.join(name);
        match std::fs::symlink_metadata(&marker) {
            Ok(_) => return Ok(true),
            Err(error)
                if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {}
            Err(error) => return Err(failed(&marker, error)),
        }
    }
    Ok(false)
}

/// Where the new pack has a folder at the place of a file, or a file at that of
/// a folder, and all that gives way is as the old pack brought it: the two
/// change places. By that place in small letters: how the disk spells it, and
/// a file of the new pack that comes there. [`Error::PackBlocked`] where
/// something of the user's is in the way of a file of the new pack.
fn turns(
    root: &Path,
    had: &Fetched,
    worlds: &[String],
    is_left: impl Fn(&str) -> bool,
    job: &Job,
) -> Result<BTreeMap<String, (String, String)>> {
    let noted: HashMap<String, Sha512> = had
        .looked
        .note
        .files
        .iter()
        .map(|(at, sha512)| (at.to_lowercase(), *sha512))
        .collect();
    let mut turns = BTreeMap::new();
    for (at, sha512) in &had.files {
        if is_left(at) || check_place(at).is_err() {
            continue;
        }
        // A file that the pack has as it had it is not missed where the user
        // put something else: they took it out. A jar is loaded from its
        // folder, which is looked at all the same.
        if noted.get(&at.to_lowercase()) == Some(sha512) && jar_slot(at).is_none() {
            continue;
        }
        job.check()?;
        if let Some(place) = in_the_way(root, at, &noted, worlds)? {
            let turn = turns.entry(place.to_lowercase());
            turn.or_insert((place, at.clone()));
        }
    }
    Ok(turns)
}

/// What is there of another kind than the way to `at` needs: a file where a
/// folder goes, or a folder where the file goes. It is given by its place if
/// all of it is as the old pack brought it, which `noted` says by places in
/// small letters; else it is [`Error::PackBlocked`], as a link is. So is a
/// folder that is one of the `worlds` or has one in it, whoever brought that.
fn in_the_way(
    root: &Path,
    at: &str,
    noted: &HashMap<String, Sha512>,
    worlds: &[String],
) -> Result<Option<String>> {
    let names: Vec<&str> = at.split('/').collect();
    for depth in 1..=names.len() {
        let found = spot(root, &names[..depth].join("/"))?;
        if !found.is_there {
            break;
        }
        let path = path_of(root, &found.at);
        let thing = std::fs::symlink_metadata(&path).map_err(|error| failed(&path, error))?;
        let is_last = depth == names.len();
        let fits = !is_link(&thing) && thing.is_dir() != is_last;
        if fits {
            continue;
        }
        let place = found.at.to_lowercase();
        let holds = |world: &String| {
            let rest = world.strip_prefix(place.as_str());
            rest.is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
        };
        let gives = !is_link(&thing) && !(thing.is_dir() && worlds.iter().any(holds));
        return match gives && is_as_noted(root, &found.at, noted)? {
            true => Ok(Some(found.at)),
            false => Err(Error::PackBlocked { name: found.at }),
        };
    }
    Ok(None)
}

/// Whether all that is at `at` is as the old pack brought it: a file that is
/// noted with what it holds, or a folder with only such files. A folder that
/// is empty holds nothing of anyone.
fn is_as_noted(root: &Path, at: &str, noted: &HashMap<String, Sha512>) -> Result<bool> {
    let mut left = vec![at.to_string()];
    while let Some(at) = left.pop() {
        let path = path_of(root, &at);
        let unread = |error| failed(&path, error);
        let thing = std::fs::symlink_metadata(&path).map_err(unread)?;
        if is_link(&thing) {
            return Ok(false);
        }
        if thing.is_dir() {
            for entry in std::fs::read_dir(&path).map_err(unread)? {
                let Ok(name) = entry.map_err(unread)?.file_name().into_string() else {
                    return Ok(false);
                };
                left.push(format!("{at}/{name}"));
            }
            continue;
        }
        let Some(was) = noted.get(&at.to_lowercase()) else {
            return Ok(false);
        };
        if sha512_of(&path).map_err(unread)? != *was {
            return Ok(false);
        }
    }
    Ok(true)
}

/// How much the files of the user's own take at most that the new pack may
/// take the place of, which are kept in the folder of the server: every file
/// that is kept by the table of [`decide`] as it is now, and every mod and
/// plugin that is not as the old pack brought it. Those are counted once
/// more where the pack comes with another core: they may be copied to be
/// turned off.
fn kept_room(server: &Server, had: &Fetched) -> u64 {
    let root = &server.dir;
    let size_at = |file: &Path| {
        let found = std::fs::symlink_metadata(file).ok();
        found
            .filter(|found| found.is_file())
            .map_or(0, |found| found.len())
    };
    let old = &had.looked.note.files;
    let noted: HashMap<String, Sha512> = old
        .iter()
        .map(|(at, sha512)| (at.to_lowercase(), *sha512))
        .collect();
    let mut files = 0u64;
    for (at, new) in had.files.iter().filter(|(at, _)| jar_slot(at).is_none()) {
        let file = path_of(root, at);
        // What cannot be read here is looked at again once it is stopped.
        let Ok(has) = sha512_of(&file) else {
            continue;
        };
        let was = noted.get(&at.to_lowercase()).copied();
        if decide(was, Some(has), Some(*new)) == Decision::TakeAndKeepMine {
            files = files.saturating_add(size_at(&file));
        }
    }
    // The pack's own by what it holds, on or off: a jar that the user put in
    // the place of one is theirs.
    let key = |folder: &str, name: &str| format!("{folder}/{name}").to_lowercase();
    let mut of_pack: HashMap<String, Vec<Sha512>> = HashMap::new();
    for (at, sha512) in old {
        if let Some((folder, name, _)) = jar_slot(at) {
            of_pack.entry(key(folder, name)).or_default().push(*sha512);
        }
    }
    let mut own = 0u64;
    for folder in JARS {
        for entry in std::fs::read_dir(root.join(folder))
            .into_iter()
            .flatten()
            .flatten()
        {
            let name = entry.file_name().to_string_lossy().into_owned();
            let at = format!("{folder}/{name}");
            let Some((folder, name, _)) = jar_slot(&at) else {
                continue;
            };
            let noted = of_pack.get(&key(folder, name));
            let is_packs = noted.is_some_and(|noted| {
                sha512_of(&entry.path()).is_ok_and(|has| noted.contains(&has))
            });
            if !is_packs {
                own = own.saturating_add(size_at(&entry.path()));
            }
        }
    }
    let copies = if had.core.is_some() { own } else { 0 };
    files.saturating_add(own).saturating_add(copies)
}

/// Fails unless there is room for the backup, and for the new pack and core
/// and what is `kept` of the user's files in the folder of the server: one
/// sum for each drive. What is put aside takes none: it is only renamed.
fn check_rooms(this: &Backups, server: &Server, had: &Fetched, kept: u64) -> Result<()> {
    let core = had.core.iter().flat_map(|had| &had.ready.list.files);
    let comes = core.fold(had.bytes, |sum, file| sum.saturating_add(file.size));
    let comes = comes.saturating_add(kept);
    let whole = whole_bytes(server)?;
    let home = this.home(&server.config.id)?;
    let root = resolved(&server.dir)?;
    if same_drive(&root, home.dir()) {
        return this.check_room(home.dir(), whole.saturating_add(comes));
    }
    this.check_room(home.dir(), whole)?;
    this.check_room(&root, comes)
}

/// Backs the server up and exchanges its pack, and its core if another comes
/// with it. The server is off and kept so. What is noted of it is left for
/// [`settle`].
fn exchanged(
    this: &Backups,
    job: &Job,
    server: &Server,
    had: &Fetched,
    noted: Option<CoreList>,
) -> Result<PackChanged> {
    refuse_running(this, server)?;
    let id = &server.config.id;
    let state = &this.ctx.paths.state;
    let root = resolved(&server.dir)?;
    let ready = had.core.as_ref().map(|had| &had.ready);
    // Once more, now that nothing writes to its world.
    let moves = this.moves_for(server, had.wish.kind, true)?;
    if let Some(ready) = ready {
        can_start(server, &ready.launch)?;
    }
    let home = this.home(id)?;
    let (made, marked) = this.whole_now(job, id, Cause::BeforePack, "")?;
    let (held, mark) = {
        let contents = home.full_contents(&made.info.id)?;
        (held_in(&*contents, &marked), mark_of(&*contents))
    };
    // The way back is this very backup: it has to hold what starts the server.
    way_back(server, Some(&held))?;
    job.check()?;

    let begun = swap_in(this, id, &root).new_folder(Purpose::Pack)?;
    let prepared = || {
        job.stage(Stage::Copying);
        let mut files = Vec::new();
        let (mut units, stays) = match &had.core {
            Some(core) => {
                let ready = &core.ready;
                copy_core(core.folder.dir(), begun.folder(), &ready.list.files, job)?;
                let plan = planned(&root, server, &ready.list, noted.as_ref(), &moves)?;
                files.push(rewritten(server, &root, ready)?);
                (plan.units, plan.stays)
            }
            None => (Vec::new(), HashSet::new()),
        };
        let laying = Laying {
            this,
            job,
            server,
            root: &root,
            new: begun.folder(),
            had,
            core: &units,
            kept: kept::kept_name(&root, &this.ctx.contents.record_now(&server.config.id))?,
        };
        let laid = laying.lay()?;
        units.extend(laid.units);
        files.extend(laid.settings);
        // What goes is deleted in the end: all of it has to be in that backup
        // as it is.
        for unit in units.iter().filter(|unit| unit.was_there) {
            unchanged(&root, &root, &unit.at, &held, this.options.held_limit)?;
        }
        // Since it was stopped another program may have started it, which
        // nothing here prevents.
        refuse_running(this, server)?;
        // Before the first file is moved: a server that has the new pack has
        // its way back, and what is noted of it, whenever the program ends.
        let pending = PackPending {
            backup: &made.info.id,
            mark: mark.clone(),
            at: made.info.at,
            core: noted.clone(),
            comes: ready.map(|ready| ready.list.clone()),
            exchange: begun.mark(),
            pack: PackSide {
                name: had.looked.note.name.clone(),
                number: had.looked.note.number.clone(),
                before: laid.before,
                after: laid.after,
            },
        };
        note_pack_pending(state, server, pending)?;
        reached(Moment::Unrecorded);
        Ok((units, stays, files, laid.came, laid.changed))
    };
    let (units, stays, files, came, changed) = match prepared() {
        Ok(prepared) => prepared,
        Err(error) => {
            // Nothing of the server was touched.
            begun.discard();
            forget_pending(state, id);
            return Err(error);
        }
    };
    // Nothing goes that is not as the backup of just now has it.
    let may_go = |from: &Path, at: &str| unchanged(from, &root, at, &held, this.options.held_limit);
    let on_step = |step| match step {
        SwapStep::Tidying => job.stage(Stage::Tidying),
        step => told(this, step),
    };
    // Nor is it done before all that came is what was had, where it lies now.
    let check = || {
        if let Some(ready) = ready {
            is_whole(&root, &ready.list, &stays)?;
        }
        for (at, sha512) in &came {
            let file = path_of(&root, at);
            if !sha512_of(&file).is_ok_and(|found| found == *sha512) {
                return Err(Error::ChangedOnDisk(file));
            }
        }
        Ok(())
    };
    // What waits of the old pack goes with it.
    let begun = begun.checking(check).with_list();
    let begun = begun.unless(|| job.last_look());
    let done = begun.run(units, files, &may_go, &on_step);
    this.ctx.contents.look_anew(id);
    done.map(|()| changed)
}

/// What is put together for the exchange of a pack.
struct Laid {
    units: Vec<Unit>,
    /// The settings, where the pack changed some that the user left alone.
    settings: Option<Rewritten>,
    /// Each file of the pack that comes, by its place, with its hash.
    came: Vec<(String, Sha512)>,
    /// What is noted of the contents now, and once the pack is there.
    before: Record,
    after: Record,
    changed: PackChanged,
}

/// What a place of the server folder is exchanged for, by the place in small
/// letters.
#[derive(Default)]
struct Places {
    /// The place as the disk spells it, whether something is there that goes,
    /// and where in the folder of what comes its new file is.
    units: BTreeMap<String, (String, bool, Option<String>)>,
}

impl Places {
    /// What is at `at`, spelled as the disk has it, goes.
    fn goes(&mut self, at: &str) {
        let unit = self.units.entry(at.to_lowercase());
        unit.or_insert((at.to_string(), false, None)).1 = true;
    }

    /// The folder or file at `at` goes, with all that is in it, and the file or
    /// folder of the way to `comes` takes its place.
    fn turns(&mut self, at: &str, comes: &str) {
        let place = at.to_lowercase();
        let below = format!("{place}/");
        self.units
            .retain(|unit, _| *unit != place && !unit.starts_with(&below));
        self.goes(at);
        self.comes(at, comes);
    }

    /// The file at `comes` in the folder of what comes goes to `at`, which
    /// ends where the disk has nothing more: with the first folder that is
    /// missing, all that comes in it comes as one.
    fn comes(&mut self, at: &str, comes: &str) {
        let depth = at.split('/').count();
        let comes: Vec<&str> = comes.split('/').take(depth).collect();
        let unit = self.units.entry(at.to_lowercase());
        unit.or_insert((at.to_string(), false, None)).2 = Some(comes.join("/"));
    }
}

/// Puts the files of the new pack that come beside the server, and tells
/// what is exchanged for them.
struct Laying<'a> {
    this: &'a Backups,
    job: &'a Job,
    server: &'a Server,
    root: &'a Path,
    /// The folder of what comes.
    new: &'a Path,
    had: &'a Fetched,
    /// What is exchanged for the core, which goes first.
    core: &'a [Unit],
    /// The folder in which files of the user's own are kept.
    kept: String,
}

impl Laying<'_> {
    fn lay(&self) -> Result<Laid> {
        let (root, had) = (self.root, self.had);
        let id = &self.server.config.id;
        let before = self.this.ctx.contents.record_now(id);
        let mut after = before.clone();
        let old = &had.looked.note;
        let worlds = worlds_of(root, self.server, had)?;
        // A place of the core that comes, or in one, is the core's.
        let cores: Vec<String> = self
            .core
            .iter()
            .map(|unit| unit.at.to_lowercase())
            .collect();
        let in_core = |at: &str| {
            let at = at.to_lowercase();
            cores
                .iter()
                .any(|core| at == *core || at.starts_with(&format!("{core}/")))
        };
        let left_out: HashSet<String> = had.left_out.iter().map(|at| at.to_lowercase()).collect();
        let is_left_out = |at: &str| left_out.contains(&at.to_lowercase());
        let is_left = |at: &str| {
            is_in(&worlds, at)
                || in_core(at)
                || is_settings(at)
                || is_refused(at)
                || is_left_out(at)
        };
        let turns = turns(root, had, &worlds, is_left, self.job)?;
        let is_turned = |at: &str| {
            let at = at.to_lowercase();
            let is_it = |turn: &String| {
                let rest = at.strip_prefix(turn.as_str());
                rest.is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
            };
            turns.keys().any(is_it)
        };

        let mut places = Places::default();
        let mut changed = PackChanged::default();
        let mut came = Vec::new();
        // The files of the new pack, by their places there, that the user has
        // of their own with the very bytes: they are not noted as the pack's.
        let mut users: HashSet<String> = HashSet::new();

        // Mods and plugins: those of the pack are exchanged for those of the
        // new one, and what is the user's own stays unless the pack brings it.
        let mut disk = jars_in(self.root, &before, self.job)?;
        // What is in a world or a place of the core is left, as what comes.
        disk.retain(|jar| !is_left(&jar.place(true)));
        // By the place while it is on and whether the pack had it on: a pack
        // can bring a jar off, and one of a name both on and off.
        let slot = |jar: &Jar, on: bool| (jar.key(), on);
        let noted: HashMap<(String, bool), Sha512> = old
            .files
            .iter()
            .filter_map(|(at, sha512)| {
                let (folder, name, on) = jar_slot(at)?;
                Some(((format!("{folder}/{name}").to_lowercase(), on), *sha512))
            })
            .collect();
        // How the old pack had the jar, if it is the pack's: as it is now, or
        // as it was before the user turned it.
        let noted_as = |jar: &Jar| {
            let ways = [jar.on, !jar.on].into_iter();
            ways.into_iter()
                .find(|on| noted.get(&slot(jar, *on)) == Some(&jar.sha512))
        };
        for jar in &mut disk {
            // What the old pack said of its own file.
            if let Some(on) = noted_as(jar).filter(|_| jar.project.is_none()) {
                let is_it = |at: &str| {
                    jar_slot(at).is_some_and(|(folder, name, was_on)| {
                        was_on == on && format!("{folder}/{name}").to_lowercase() == jar.key()
                    })
                };
                let mut said = old.projects.iter();
                let said = said.find(|(at, _)| is_it(at));
                jar.project = said.map(|(_, project)| project.clone());
            }
        }
        let is_packs = |jar: &Jar| noted_as(jar).is_some();
        let mut new_jars: Vec<(String, Jar)> = Vec::new();
        for (at, sha512) in &had.files {
            let Some((folder, name, on)) = jar_slot(at).filter(|_| !is_left(at)) else {
                continue;
            };
            let said = facts_of(&path_of(had.stage.dir(), at)).unwrap_or_default();
            let jar = Jar {
                folder,
                name: name.to_string(),
                on,
                sha512: *sha512,
                id: said.id,
                loaders: said.loaders,
                project: had.projects.get(at).cloned(),
            };
            new_jars.push((at.clone(), jar));
        }
        // Those of the old pack that are as the new one has them stay where
        // they are: the same bytes, and on or off as the user turned them, or
        // else as the new pack has it.
        let stays = |jar: &Jar| {
            let Some(was_on) = noted_as(jar) else {
                return false;
            };
            new_jars.iter().any(|(_, new)| {
                let is_it = new.key() == jar.key() && new.sha512 == jar.sha512;
                is_it && (was_on != jar.on || new.on == jar.on)
            })
        };
        let mut gone: HashSet<usize> = HashSet::new();
        let mut packs_gone: Vec<usize> = Vec::new();
        for (at, jar) in disk.iter().enumerate() {
            if is_packs(jar) && !stays(jar) {
                places.goes(&self.spelled(&jar.place(jar.on))?);
                after.forget_jar(&jar.place(true), &jar.sha512);
                gone.insert(at);
                packs_gone.push(at);
            }
        }
        // Each file that is there is the one of one file of the new pack.
        let mut taken: HashSet<usize> = HashSet::new();
        for (from, new) in &new_jars {
            let there = disk.iter().enumerate().filter(|(at, jar)| {
                let is_it = jar.key() == new.key() && jar.sha512 == new.sha512;
                is_it && !gone.contains(at) && !taken.contains(at)
            });
            // Of two alike, the one that is on or off as this one is.
            let there = there.min_by_key(|(_, jar)| jar.on != new.on);
            if let Some((at, jar)) = there {
                // The very file under its name, on or off as it is. One that
                // the user put there stays theirs: it is not the pack's
                // because the pack has the same.
                if !is_packs(jar) {
                    users.insert(from.clone());
                }
                taken.insert(at);
                continue;
            }
            // The very file of the old pack that the user took out: it stays
            // out, and is still the pack's. A folder that is not looked into,
            // as a link, tells nothing of that.
            let was_packs = noted.iter().any(|((key, _), sha512)| {
                let of_folder = key.split('/').next() == Some(new.folder);
                of_folder && *sha512 == new.sha512
            });
            let is_there = |jar: &Jar| jar.sha512 == new.sha512 || jar.is_same(new);
            let is_empty = |at: &str| spot(root, at).is_ok_and(|found| !found.is_there);
            if was_packs && !disk.iter().any(is_there) && is_empty(&new.place(new.on)) {
                continue;
            }
            // Those of the old pack it comes for. Where the pack had a name
            // both on and off, the one it had the same way.
            let of_old = packs_gone.iter().map(|at| &disk[*at]);
            let before: Vec<&Jar> = of_old.filter(|jar| jar.is_same(new)).collect();
            let twin = |jar: &&Jar| jar.key() == new.key() && noted_as(jar) == Some(new.on);
            let twins: Vec<&Jar> = before.iter().copied().filter(twin).collect();
            let before = if twins.is_empty() { before } else { twins };
            // What the user turned stays as they have it, whichever version
            // of it comes. All else is as the new pack has it.
            let mut turned = before.iter().filter(|jar| noted_as(jar) != Some(jar.on));
            let mut on = match turned.next() {
                Some(first) => first.on && turned.all(|jar| jar.on),
                None => new.on,
            };
            for (at, jar) in disk.iter().enumerate() {
                // Not the one that is the file of another of the new pack.
                let is_left = is_packs(jar) || gone.contains(&at) || taken.contains(&at);
                if is_left || !jar.is_same(new) {
                    continue;
                }
                // The user's own, which the pack brings itself by now.
                let place = self.spelled(&jar.place(jar.on))?;
                self.keep(&mut places, &mut came, &place)?;
                changed.mods_kept.push(place.clone());
                places.goes(&place);
                after.forget_jar(&jar.place(true), &jar.sha512);
                gone.insert(at);
                on &= jar.on;
            }
            let comes_to = |places: &Places, to: &str| {
                let unit = places.units.get(&to.to_lowercase());
                unit.is_some_and(|(_, _, comes)| comes.is_some())
            };
            // Another file of the pack has that place: then it is as the pack
            // has it.
            if comes_to(&places, &new.place(on)) {
                on = new.on;
            }
            let to = new.place(on);
            // Where a folder or a file changes places, it comes with that.
            let found = match is_turned(&to) {
                true => None,
                false => Some(spot(root, &to)?),
            };
            if let Some(found) = &found {
                let is_free = !found.is_there
                    || places
                        .units
                        .get(&found.at.to_lowercase())
                        .is_some_and(|(_, goes, comes)| *goes && comes.is_none());
                if !is_free {
                    // Something that is no jar of anyone's is in its place.
                    let name = found.at.clone();
                    return Err(Error::PackBlocked { name });
                }
            }
            self.bring(&mut came, from, &to, &new.sha512)?;
            if let Some(found) = found {
                places.comes(&found.at, &to);
            }
            // Noted as the list names it: by its place while it is on, or by
            // its own where the pack has one of that name on as well.
            let has_twin = new_jars
                .iter()
                .any(|(at, other)| at != from && other.key() == new.key() && other.on != new.on);
            let id = new.place(on || !has_twin);
            after.know_jar(&id, &path_of(self.new, &to), new.sha512);
        }
        // Mods of the user's own for another loader than the server has now
        // would keep it from starting.
        let config = &self.server.config;
        let now = fit(config.kind, config.loader, &config.game, Kind::Mod);
        let then = fit(had.wish.kind, had.wish.loader, &had.wish.game, Kind::Mod);
        if let Some(then) = then.filter(|then| now.is_none_or(|now| now.loaders != then.loaders)) {
            for (at, jar) in disk.iter().enumerate() {
                let is_for = jar
                    .loaders
                    .iter()
                    .any(|loader| then.loaders.contains(loader));
                let stops = jar.folder == "mods" && jar.on && !jar.loaders.is_empty() && !is_for;
                if !stops || is_packs(jar) || gone.contains(&at) {
                    continue;
                }
                let (place, off) = (self.spelled(&jar.place(true))?, jar.place(false));
                if spot(root, &off)?.is_there {
                    // Another of that name is off already: this one is left.
                    continue;
                }
                // Under another name it is a copy of it, of the same time.
                let (from, to) = (path_of(root, &place), path_of(self.new, &off));
                let written = std::fs::metadata(&from).and_then(|found| found.modified());
                let written = written.map_err(|error| failed(&from, error))?;
                copy_checked(&from, &to, &jar.sha512)?;
                let copy = OpenOptions::new().write(true).open(&to);
                let dated = copy.and_then(|copy| copy.set_modified(written));
                dated.map_err(|error| unwritten(&to, error))?;
                came.push((off.clone(), jar.sha512));
                places.goes(&place);
                places.comes(&spot(root, &off)?.at, &off);
                after.forget_jar(&jar.place(true), &jar.sha512);
                after.know_jar(&jar.place(true), &to, jar.sha512);
                changed.mods_off.push(place);
            }
        }

        // All else, file by file.
        let noted: HashMap<String, (&String, Sha512)> = old
            .files
            .iter()
            .map(|(at, sha512)| (at.to_lowercase(), (at, *sha512)))
            .collect();
        let comes: HashMap<String, (&String, Sha512)> = had
            .files
            .iter()
            .map(|(at, sha512)| (at.to_lowercase(), (at, *sha512)))
            .collect();
        let all: BTreeSet<&String> = noted.keys().chain(comes.keys()).collect();
        for key in all {
            let (was, new) = (noted.get(key), comes.get(key));
            // As the new pack spells it, else as it was noted.
            let at = new.or(was).map_or(key, |(at, _)| *at);
            if jar_slot(at).is_some() || is_left(at) || check_place(at).is_err() {
                continue;
            }
            self.job.check()?;
            // What changes places with a folder or a file comes with that.
            if is_turned(at) {
                if let Some((_, sha512)) = new {
                    self.bring(&mut came, at, at, sha512)?;
                }
                continue;
            }
            // What the user put in the way of a file that the pack did not
            // change, or has no more, is theirs and stays.
            let is_new = new.is_some_and(|(_, new)| was.is_none_or(|(_, was)| was != new));
            let found = match spot(root, at) {
                Ok(found) => found,
                Err(Error::Exists { .. } | Error::Link { .. }) if !is_new => continue,
                Err(error) => return Err(error),
            };
            let has = match found.is_there {
                false => None,
                true => {
                    let file = path_of(root, &found.at);
                    let plain = std::fs::symlink_metadata(&file)
                        .is_ok_and(|found| found.is_file() && !is_link(&found));
                    if !plain && is_new {
                        let name = found.at;
                        return Err(Error::PackBlocked { name });
                    }
                    if !plain {
                        continue;
                    }
                    Some(sha512_of(&file).map_err(|error| failed(&file, error))?)
                }
            };
            let (was, new) = (
                was.map(|(_, sha512)| *sha512),
                new.map(|(_, sha512)| *sha512),
            );
            match decide(was, has, new) {
                // A file of the user's that is as the pack brings it stays
                // theirs.
                Decision::Nothing if was.is_none() && has.is_some() && new.is_some() => {
                    users.insert(at.clone());
                }
                Decision::Keep | Decision::Nothing => {}
                Decision::Remove => places.goes(&found.at),
                decision => {
                    if decision == Decision::TakeAndKeepMine {
                        self.keep(&mut places, &mut came, &found.at)?;
                        changed.settings_kept.push(found.at.clone());
                    }
                    if found.is_there {
                        places.goes(&found.at);
                    }
                    if let Some(sha512) = new {
                        self.bring(&mut came, at, at, &sha512)?;
                    }
                    places.comes(&found.at, at);
                }
            }
        }

        let settings = self.settings()?;
        let mut note = had.note.clone();
        // What the pack says from now on, whatever the user has of it: by
        // that the next update tells what the user changed.
        note.files = had
            .files
            .iter()
            .filter(|(at, _)| !in_core(at) && !users.contains(*at))
            .map(|(at, sha512)| (at.clone(), *sha512))
            .collect();
        // Where a file of the new pack is left out for what it says, the one of
        // the old pack stays, and stays the pack's.
        let stay = old.files.iter();
        let stay = stay.filter(|(at, _)| is_left_out(at) && !is_refused(at) && !is_settings(at));
        note.files
            .extend(stay.map(|(at, sha512)| (at.clone(), *sha512)));
        let in_cores = had.files.keys().filter(|at| in_core(at)).cloned();
        note.of_core.extend(in_cores);
        note.settings = Some(had.said.clone());
        note.projects = had
            .projects
            .iter()
            .filter(|(at, _)| note.files.contains_key(*at))
            .map(|(at, project)| (at.clone(), project.clone()))
            .collect();
        after.pack = serde_json::to_value(&note).ok();
        // Which folder the kept files are in, from the first of them on.
        if came
            .iter()
            .any(|(to, _)| to.starts_with(&format!("{}/", self.kept)))
        {
            kept::note_kept(&mut after, &self.kept);
        }
        // The way back of the server is the one of the pack from now on.
        after.last_change = None;
        for (place, comes) in turns.values() {
            places.turns(place, comes);
        }
        let units = places.units.into_values();
        let units = units.map(|(at, was_there, comes)| Unit::new(at, was_there, comes.as_deref()));
        Ok(Laid {
            units: units.collect(),
            settings,
            came,
            before,
            after,
            changed,
        })
    }

    /// Copies the file that the new pack has at `from` to the folder of what
    /// comes, at `to`, and notes that it comes.
    fn bring(
        &self,
        came: &mut Vec<(String, Sha512)>,
        from: &str,
        to: &str,
        sha512: &Sha512,
    ) -> Result<()> {
        self.job.check()?;
        let from = path_of(self.had.stage.dir(), from);
        copy_checked(&from, &path_of(self.new, to), sha512)?;
        came.push((to.to_string(), *sha512));
        Ok(())
    }

    /// Copies the file of the user's own at `at` of the server folder to
    /// where it is kept, in the folder of what comes: under the pack that is
    /// left, at the place it has, by a name that nothing has there. It comes
    /// with the pack, by the same exchange.
    fn keep(&self, places: &mut Places, came: &mut Vec<(String, Sha512)>, at: &str) -> Result<()> {
        self.job.check()?;
        let from = path_of(self.root, at);
        let sha512 = sha512_of(&from).map_err(|error| failed(&from, error))?;
        let left = &self.had.looked.note;
        let pack = dir_name(left.number.as_deref().unwrap_or(&left.name), &|_| false);
        let mut nth = 1;
        let (to, found) = loop {
            let to = format!("{}/{pack}/{}", self.kept, numbered(at, nth));
            let found = spot(self.root, &to)?;
            let comes = std::fs::symlink_metadata(path_of(self.new, &to)).is_ok();
            if !found.is_there && !comes {
                break (to, found);
            }
            nth += 1;
        };
        copy_checked(&from, &path_of(self.new, &to), &sha512)?;
        came.push((to.clone(), sha512));
        places.comes(&found.at, &to);
        Ok(())
    }

    /// The place `at` as the disk spells it.
    fn spelled(&self, at: &str) -> Result<String> {
        Ok(spot(self.root, at)?.at)
    }

    /// The settings of the server with what the new pack says of them, as far
    /// as the pack changed it since its last version and the user left it as
    /// the pack had it. `None` if nothing of them changes: also for a server
    /// of which it was not noted what its pack said.
    fn settings(&self) -> Result<Option<Rewritten>> {
        let Some(was_said) = &self.had.looked.note.settings else {
            return Ok(None);
        };
        let before = read_whole(&self.root.join(PROPERTIES_FILE), MAX_SETTINGS)?;
        let mut settings = Properties::parse(before.as_deref().unwrap_or_default());
        let goes_on = || self.job.check().is_ok();
        let Some(changes) = lay_changed(&mut settings, was_said, &self.had.said, goes_on) else {
            self.job.check()?;
            return Err(Error::Cancelled);
        };
        Ok(changes.then(|| Rewritten {
            name: PROPERTIES_FILE.to_string(),
            before,
            after: settings.to_bytes(),
        }))
    }
}

/// Sets in `settings` what the pack `says` now of every key that it changed
/// since it `was_said` and that the user left as the pack had it. Goes through
/// each of them once, however many keys they have. Whether any was set, or
/// `None` once `goes_on` says no.
fn lay_changed(
    settings: &mut Properties,
    was_said: &BTreeMap<String, String>,
    says: &BTreeMap<String, String>,
    goes_on: impl Fn() -> bool,
) -> Option<bool> {
    let has = settings.said();
    let mut over = says.clone();
    over.retain(|key, value| {
        let was = was_said.get(key);
        // The world stays the one it is.
        key != LEVEL_NAME && was != Some(&*value) && has.get(key) == was
    });
    let laid = settings.lay_over(&Properties::of(&over), |_, _| true, goes_on);
    laid.then_some(!over.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_file_is_decided_by_what_was_noted_what_is_there_and_what_comes() {
        use Decision::{Keep, Nothing, Remove, Take, TakeAndKeepMine};
        let (a, b, c) = (
            Some(Sha512([1; 64])),
            Some(Sha512([2; 64])),
            Some(Sha512([3; 64])),
        );
        // What was noted, what is there, what the new pack has.
        let table = [
            // The design's table: who changed it.
            (a, a, b, Take),
            (a, b, a, Keep),
            (a, b, c, TakeAndKeepMine),
            (a, a, a, Nothing),
            // The user made the very change the pack makes.
            (a, b, b, Nothing),
            // The new pack has none.
            (a, a, None, Remove),
            (a, b, None, Keep),
            (a, None, None, Nothing),
            (None, a, None, Nothing),
            (None, None, None, Nothing),
            // The user took it out.
            (a, None, a, Nothing),
            (a, None, b, Take),
            // New with this pack.
            (None, None, a, Take),
            (None, a, a, Nothing),
            (None, a, b, TakeAndKeepMine),
        ];
        for (noted, has, new, decision) in table {
            assert_eq!(
                decide(noted, has, new),
                decision,
                "{noted:?} {has:?} {new:?}"
            );
        }
    }

    #[test]
    fn the_project_of_a_file_is_read_where_modrinth_has_its_files() {
        let of = |url: &str| project_in(url);
        assert_eq!(
            of("https://cdn.modrinth.com/data/AANobbMI/versions/x/sodium.jar").as_deref(),
            Some("AANobbMI")
        );
        assert_eq!(of("https://github.com/data/a/versions/x/a.jar"), None);
        assert_eq!(of("https://cdn.modrinth.com/data/a/a.jar"), None);
    }

    #[test]
    fn many_settings_are_laid_in_one_go_and_a_cancel_stops_it() {
        let many = |value: &str| -> BTreeMap<String, String> {
            let keys = (0..60_000).map(|number| format!("key-{number}"));
            keys.map(|key| (key, value.to_string())).collect()
        };
        let (was, says) = (many("one"), many("two"));
        let mut text = Vec::new();
        for (key, value) in &was {
            text.extend_from_slice(format!("{key}={value}\n").as_bytes());
        }
        let mut settings = Properties::parse(&text);
        let started = std::time::Instant::now();

        assert_eq!(lay_changed(&mut settings, &was, &says, || true), Some(true));

        assert!(started.elapsed() < std::time::Duration::from_secs(20));
        assert_eq!(settings.said(), says);
        assert_eq!(lay_changed(&mut settings, &says, &was, || false), None);
        // Nothing of it changed since, or the user changed it.
        assert_eq!(
            lay_changed(&mut settings, &says, &says, || true),
            Some(false)
        );
        assert_eq!(
            lay_changed(&mut settings, &was, &many("three"), || true),
            Some(false)
        );
        assert_eq!(settings.said(), says);
    }
}
