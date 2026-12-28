//! Changing what a server has of mods, plugins and data packs: putting in,
//! turning off and on, taking out, and going back.
//!
//! What is asked for is first fetched and then written down, all of it at once,
//! in `state/content/<id>.next.json`. It is done right away if the server is
//! off, and else right before its next start, by the same way: what is on the
//! disk is compared with what was there when it was written down, what comes is
//! put beside, and all is exchanged as a backup that is put back is, so that
//! whenever the app ends all of it is done or none of it. What was written
//! down stays until all is done, and a start of the server does it first.
//!
//! No file of the user's is deleted. What another file takes the place of is
//! copied to `state/content/<id>/old` before, and what is taken out goes to
//! the Recycle Bin.

use std::collections::{HashMap, HashSet};
use std::fs::OpenOptions;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::choose::Put;
use super::list::{self, OFF, ends_in, seconds, sha512_of, without_off};
use super::{
    Contents, Held, ItemId, Kind, Known, OnBytes, Record, Sha512, Waiting, lock, tab, tabs,
};
use crate::backup::moment::{Moment, reached};
use crate::backup::restore::{recover_one, refuse_running, swap_in, told};
use crate::backup::world::{path_of, resolved};
use crate::backup::{Backups, Cause};
use crate::exchange::{Purpose, Unit, last, spot};
use crate::files::handles::{failed, is_link, open_plain};
use crate::files::{RelPath, runs_elsewhere};
use crate::http::{Artifact, Hash};
use crate::java::windows_name;
use crate::model::Server;
use crate::paths::is_file_name;
use crate::plans::Step as PlanStep;
use crate::store::{read_up_to, write_json};
use crate::{Error, Result, config, places};

const SCHEMA: u32 = 1;
/// How long a file that another took the place of is kept, and one of the
/// cache that nothing used.
const KEPT_FOR: Duration = Duration::from_secs(30 * 24 * 60 * 60);
/// More than what waits for any server takes.
const MAX_NEXT: u64 = 16 * 1024 * 1024;

/// Names one change, for taking it back.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ChangeId(String);

impl ChangeId {
    fn new() -> ChangeId {
        ChangeId(Uuid::new_v4().to_string())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// One thing that is asked to become of the contents of a server.
#[derive(Debug, Clone)]
#[expect(
    clippy::large_enum_variant,
    reason = "a handful are made at a time, and each is taken apart at once"
)]
pub enum Edit {
    /// A version of Modrinth's is put in.
    Put(Put),
    /// A file of this PC is put in under `name`, in the place of `over` if
    /// that names something. `page` is where it was downloaded from.
    PutFile {
        from: PathBuf,
        name: String,
        kind: Kind,
        page: Option<String>,
        over: Option<ItemId>,
    },
    On(ItemId),
    Off(ItemId),
    /// To the Recycle Bin.
    Out(ItemId),
    /// The file that was in its place before comes back.
    Back(ItemId),
}

/// When what was asked for is done.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Told {
    Now,
    /// The server is on: right before it is started the next time.
    AtNextStart,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Done {
    pub change: ChangeId,
    pub told: Told,
    /// With [`Told::Now`]: what was not done, as [`Applied::left`].
    pub left: Vec<Left>,
}

/// What came of doing what waited.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Applied {
    pub changed: usize,
    /// What was not done and is given up.
    pub left: Vec<Left>,
}

/// One thing that was not done, by the name the user knows it by.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Left {
    pub title: String,
    pub why: Why,
}

/// Why something was not done.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Why {
    /// The file is not as it was when this was asked for, or something is in
    /// the place it was to have.
    Changed,
    /// What was fetched for it is not there any more.
    NotHad,
    /// It does not work without something that was left.
    Needs,
    /// The drive has no Recycle Bin, and nothing is deleted for good unasked.
    NoRecycleBin,
    /// It could not be taken out.
    NotTakenOut,
}

/// Sends what is at this place of a server folder to the Recycle Bin.
pub type Bin = Arc<dyn Fn(&Server, &str) -> Result<()> + Send + Sync>;

/// What waits to be done with the contents of one server.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct Next {
    schema: u32,
    /// The last change that was asked for.
    change: ChangeId,
    /// It takes a change back: if the server does not start after it, it is
    /// not offered to be taken back.
    #[serde(default)]
    undo: bool,
    steps: Vec<Step>,
    /// What waited before the last change, which taking that one back
    /// leaves. `None` if nobody knows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    earlier: Option<Earlier>,
    #[serde(flatten)]
    later: Map<String, Value>,
}

/// What waited before the last change was asked for.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Earlier {
    /// `None` if nothing waited.
    change: Option<ChangeId>,
    #[serde(default)]
    undo: bool,
    steps: Vec<Step>,
}

/// What becomes of one file or folder. Nothing was there, or nothing is to be.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct Step {
    kind: Kind,
    /// By which the user is told of it.
    title: String,
    /// What was there when this was asked for.
    was: Option<Thing>,
    then: Option<Thing>,
    /// The places of what it does not work without, of this very list.
    #[serde(default)]
    needs: Vec<String>,
}

/// A file or folder at a place below the server folder.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct Thing {
    path: String,
    /// `None` of a folder.
    sha512: Option<Sha512>,
    /// What is noted of the file.
    #[serde(default)]
    known: Option<Box<Known>>,
    /// The number of its version, if it has one.
    #[serde(default)]
    number: Option<String>,
}

/// The file that was in the place of another before.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct Before {
    pub(crate) sha512: Sha512,
    /// Its name while it is on.
    pub(crate) file: String,
    pub(crate) number: Option<String>,
    known: Option<Box<Known>>,
}

/// The last change that was done, as it is noted in the record of a server.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct LastChange {
    id: ChangeId,
    /// In seconds since 1970.
    at: i64,
    /// The server was on since, or nobody need be told if it is not.
    ran: bool,
    /// What was done, with what was noted of each file that went.
    parts: Vec<Step>,
    #[serde(flatten)]
    later: Map<String, Value>,
}

/// What one edit asks for, by what is on the disk.
struct Draft {
    kind: Kind,
    title: String,
    /// What it is about, as it is now.
    was: Option<Thing>,
    op: Op,
    /// What comes takes the place of what is there, and is off or on as that
    /// is to be: its own place says nothing of it.
    over: bool,
    /// The project that the record knows what is there as.
    project: Option<String>,
}

enum Op {
    On,
    Off,
    Out,
    Become(Thing),
}

/// A file that is fetched before anything is written down.
enum Fetch {
    Download(Artifact, Sha512),
    Copy(PathBuf, Sha512),
}

/// How far one step is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Standing {
    Todo,
    Done,
    Left(Why),
}

/// What is at a place, measured by what was written down.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Found {
    Missing,
    /// The very thing.
    Is,
    Other,
}

/// A place as Windows compares it.
pub(super) fn key(path: &str) -> String {
    windows_name(Path::new(path)).to_string_lossy().into_owned()
}

fn is_same_bytes(a: &Thing, b: &Thing) -> bool {
    a.sha512.is_some() && a.sha512 == b.sha512
}

impl Step {
    /// Whether what is to be is what was.
    fn is_nothing(&self) -> bool {
        match (&self.was, &self.then) {
            (Some(was), Some(then)) => {
                key(&was.path) == key(&then.path) && was.sha512 == then.sha512
            }
            (None, None) => true,
            _ => false,
        }
    }

    fn is_in_place(&self) -> bool {
        let both = self.was.as_ref().zip(self.then.as_ref());
        both.is_some_and(|(was, then)| key(&was.path) == key(&then.path))
    }

    /// The file itself goes to another name.
    fn is_renamed(&self) -> bool {
        let both = self.was.as_ref().zip(self.then.as_ref());
        both.is_some_and(|(was, then)| is_same_bytes(was, then))
    }

    /// What it is shown as while it waits.
    fn waiting(&self) -> Waiting {
        match &self.then {
            None => Waiting::Out,
            Some(then) if self.is_renamed() || then.sha512.is_none() => match is_off(&then.path) {
                true => Waiting::Off,
                false => Waiting::On,
            },
            Some(then) => {
                let name = || last(&then.path).to_string();
                Waiting::Becomes(then.number.clone().unwrap_or_else(name))
            }
        }
    }
}

/// Whether what is at this place is off.
fn is_off(path: &str) -> bool {
    let (folder, name) = path.rsplit_once('/').unwrap_or(("", path));
    without_off(name).is_some() || ends_in(folder, "/datapacks-disabled")
}

/// The place of a thing while it is off or on.
fn turned(path: &str, folder: bool, on: bool) -> String {
    let (parent, name) = path.rsplit_once('/').unwrap_or(("", path));
    if folder {
        let base = parent.strip_suffix("-disabled").unwrap_or(parent);
        return match on {
            true => format!("{base}/{name}"),
            false => format!("{base}-disabled/{name}"),
        };
    }
    let name = without_off(name).unwrap_or(name);
    // A file among the folders that are off is on beside those that are on.
    let parent = parent.strip_suffix("-disabled").unwrap_or(parent);
    match on {
        true => format!("{parent}/{name}"),
        false => format!("{parent}/{name}{OFF}"),
    }
}

impl Contents {
    /// Fetches what `edits` ask for and writes all of it down, or nothing if
    /// one of them cannot be had. A server that is off is changed at once; one
    /// that is on is changed right before its next start. Where an edit names
    /// something that waits already, the last one counts, and what is asked
    /// back to how it is waits no more. A new file under the name of one that
    /// waits to be taken out takes its place; nothing else comes to a place
    /// that something has, which is [`Error::Exists`].
    ///
    /// If a server that is off cannot be changed, as with a file that a
    /// program holds, the error is returned and nothing of it stays waiting.
    /// [`Error::Changing`] while a backup is put back into the server, it gets
    /// another core or is copied.
    pub async fn change(
        self: &Arc<Self>,
        backups: &Arc<Backups>,
        id: &str,
        edits: Vec<Edit>,
        on: OnBytes,
        cancel: CancellationToken,
    ) -> Result<Done> {
        self.refuse_exchanged(backups, id).await?;
        let of = id.to_string();
        let (drafts, fetches) = self
            .blocking(move |contents| contents.drafts(&of, edits))
            .await?;
        self.fetch(fetches, &on, &cancel).await?;
        self.note_and_do(backups, id, drafts, false).await
    }

    /// Does what waits for the server, which is off. Nothing but a look for
    /// one file if nothing waits. The internet is not asked.
    ///
    /// `Err` leaves what waits as it is, and the server as it was: it is not
    /// to be started then, and the next start tries again. So it is when the
    /// exchange fails, as with a file that a program holds or a full disk,
    /// and when the folder of the cache cannot be reached;
    /// [`Contents::drop_waiting`] is the way out. What cannot be done for
    /// what is on the disk is given up and named with the reason, and does
    /// not keep the rest from being done. If the
    /// server makes automatic backups, its worlds are backed up first, and
    /// nothing is done if that fails.
    pub async fn apply(self: &Arc<Self>, backups: &Arc<Backups>, id: &str) -> Result<Applied> {
        let waits = self.next_file(id).is_some_and(|file| file.exists());
        if !waits {
            return Ok(Applied::default());
        }
        self.apply_what_waits(backups, id).await
    }

    /// Takes a change back: what it put in goes, and what it took away comes
    /// again, by the same way as any change. A file that was changed since is
    /// left alone, and so is a part whose old place something else has by now.
    /// A change that still waits is given up, and what waited before it waits
    /// again as it did.
    ///
    /// [`Error::NoSuchChange`] unless it is the last one of the server, and
    /// for one that waits if nobody knows what waited before it.
    pub async fn take_back(
        self: &Arc<Self>,
        backups: &Arc<Backups>,
        id: &str,
        change: ChangeId,
    ) -> Result<Told> {
        self.refuse_exchanged(backups, id).await?;
        let held = self.held(id);
        let (of, kept, asked) = (id.to_string(), held.clone(), change.clone());
        let waits = async {
            let _changing = held.changing.lock().await;
            self.blocking(move |contents| {
                let next = contents.read_next_anew(&of, &kept)?;
                let Some(next) = next.filter(|next| next.change == asked) else {
                    return Ok(false);
                };
                // Not all that waits is given up for the one that is asked for.
                let earlier = next.earlier.ok_or(Error::NoSuchChange)?;
                let before = earlier.change.map(|change| Next {
                    schema: SCHEMA,
                    change,
                    undo: earlier.undo,
                    steps: earlier.steps,
                    earlier: None,
                    later: next.later,
                });
                let before = before.filter(|before| !before.steps.is_empty());
                contents.write_next(&of, &kept, before.as_ref())?;
                Ok::<bool, Error>(true)
            })
            .await
        };
        if waits.await? {
            self.tell();
            return Ok(Told::Now);
        }
        let of = id.to_string();
        let drafts = self
            .blocking(move |contents| contents.drafts_back(&of, &change))
            .await?;
        let done = self.note_and_do(backups, id, drafts, true).await?;
        Ok(done.told)
    }

    /// How many things wait for the next start of the server.
    pub fn waiting(&self, id: &str) -> usize {
        let held = self.held(id);
        self.read_next(id, &held).map_or(0, |next| next.steps.len())
    }

    /// The last change of the server, if it was not on since: asked when a
    /// run of it ends without having come to be on.
    pub fn failed_after(&self, id: &str) -> Option<ChangeId> {
        let held = self.held(id);
        let mut memory = lock(&held.memory);
        let last = last_change(self.record(id, &mut memory))?;
        (!last.ran).then_some(last.id)
    }

    /// The server is on: its last change did not keep it from that.
    pub fn ran(&self, id: &str) {
        let held = self.held(id);
        {
            let mut memory = lock(&held.memory);
            let record = self.record(id, &mut memory);
            let Some(mut last) = last_change(record).filter(|last| !last.ran) else {
                return;
            };
            last.ran = true;
            record.last_change = serde_json::to_value(last).ok();
        }
        self.save(id, &held);
    }

    /// Gives up what waits for the server, so that it starts as it is.
    pub fn drop_waiting(&self, id: &str) -> Result<()> {
        let held = self.held(id);
        self.write_next(id, &held, None)?;
        self.tell();
        Ok(())
    }

    /// Removes what was kept for thirty days: the files that others took the
    /// place of, and what the cache has that nothing used. Once when the app
    /// starts.
    pub fn expire(&self) {
        let now = SystemTime::now();
        let is_old = |file: &Path| {
            let written = std::fs::metadata(file).and_then(|meta| meta.modified());
            written.is_ok_and(|at| now.duration_since(at).is_ok_and(|age| age > KEPT_FOR))
        };
        // What waits is not taken away from under it.
        let mut needed = HashSet::new();
        for id in self.store.ids() {
            let held = self.held(&id);
            let Some(next) = self.read_next(&id, &held) else {
                continue;
            };
            let earlier = next.earlier.iter().flat_map(|earlier| &earlier.steps);
            let steps = next.steps.iter().chain(earlier);
            let things = steps.filter_map(|step| step.then.as_ref());
            needed.extend(things.filter_map(|then| then.sha512).map(|sha| sha.hex()));
        }
        for id in self.store.ids() {
            let Some(old) = self.old_dir(&id) else {
                continue;
            };
            for file in files_in(&old) {
                let name = file.file_name().unwrap_or_default().to_string_lossy();
                if is_old(&file) && !needed.contains(&*name) {
                    let _ = std::fs::remove_file(&file);
                }
            }
            self.forget_gone(&id, &old, now);
        }
        // Nothing of a cache that is away.
        let cache = self.cache_dir().ok();
        for file in cache.iter().flat_map(|cache| files_in(cache)) {
            let name = file.file_name().unwrap_or_default().to_string_lossy();
            if is_old(&file) && !needed.contains(&*name) {
                let _ = std::fs::remove_file(&file);
            }
        }
    }

    /// Has `bin` take what is taken out, in place of the Recycle Bin.
    #[doc(hidden)]
    pub fn trash_with(&self, bin: Bin) {
        *lock(&self.bin) = Some(bin);
    }

    /// What waits for each thing of the server, by its place as Windows
    /// compares it.
    pub(super) fn waiting_at(&self, id: &str) -> HashMap<String, Waiting> {
        let held = self.held(id);
        let steps = self.read_next(id, &held).map(|next| next.steps);
        let steps = steps.iter().flatten();
        steps
            .filter_map(|step| Some((key(&step.was.as_ref()?.path), step.waiting())))
            .collect()
    }

    /// Removes what waits for a server that is no longer listed, and what was
    /// kept of it.
    pub(super) fn forget_changes(&self, id: &str) {
        if let Some(file) = self.next_file(id) {
            let _ = std::fs::remove_file(file);
        }
        if let Some(folder) = self.old_dir(id).as_deref().and_then(Path::parent) {
            let _ = std::fs::remove_dir_all(folder);
        }
    }

    /// Notes of the records that what was kept is gone, and drops a last
    /// change that is too old to be taken back.
    fn forget_gone(&self, id: &str, old: &Path, now: SystemTime) {
        let held = self.held(id);
        let mut changed = false;
        {
            let mut memory = lock(&held.memory);
            let record = self.record(id, &mut memory);
            for known in record.files.values_mut() {
                let is_gone = |before: &Before| !old.join(before.sha512.hex()).exists();
                if known.before.as_ref().is_some_and(is_gone) {
                    known.before = None;
                    changed = true;
                }
            }
            let limit = seconds(now) - KEPT_FOR.as_secs() as i64;
            if last_change(record).is_some_and(|last| last.at < limit) {
                record.last_change = None;
                changed = true;
            }
        }
        if changed {
            self.save(id, &held);
        }
    }

    /// Fails while something else is exchanged in the folder of the server,
    /// or was when the app ended.
    async fn refuse_exchanged(self: &Arc<Self>, backups: &Arc<Backups>, id: &str) -> Result<()> {
        let (backups, of) = (backups.clone(), id.to_string());
        let unfinished =
            self.blocking(move |_| backups.exchanges(&of) || backups.restore_unfinished(&of));
        match unfinished.await {
            true => Err(Error::Changing(id.to_string())),
            false => Ok(()),
        }
    }

    /// Writes the drafts down with what waits, and does it if the server is
    /// off.
    async fn note_and_do(
        self: &Arc<Self>,
        backups: &Arc<Backups>,
        id: &str,
        drafts: Vec<Draft>,
        undo: bool,
    ) -> Result<Done> {
        let held = self.held(id);
        let change = ChangeId::new();
        let noted = {
            let _changing = held.changing.lock().await;
            let (of, kept, change) = (id.to_string(), held.clone(), change.clone());
            self.blocking(move |contents| contents.note(&of, &kept, drafts, change, undo))
                .await?
        };
        self.tell();
        let done = |told, left| Done {
            change: change.clone(),
            told,
            left,
        };
        if noted.waits == 0 {
            return Ok(done(Told::Now, Vec::new()));
        }
        let (keeper, of) = (backups.clone(), id.to_string());
        let off = self.blocking(move |contents| {
            let off = |server: &Server| {
                Ok(!keeper.supervisor.in_use(server) && !runs_elsewhere(&server.dir))
            };
            contents.store.with_server(&of, off).unwrap_or(false)
        });
        if !off.await {
            return Ok(done(Told::AtNextStart, Vec::new()));
        }
        match self.apply_what_waits(backups, id).await {
            Ok(applied) => Ok(done(Told::Now, applied.left)),
            // It was started just now, and is changed before the next start.
            Err(Error::AlreadyRunning(_) | Error::RunsElsewhere(_)) => {
                Ok(done(Told::AtNextStart, Vec::new()))
            }
            Err(error) => {
                // The folder is as it was, and the user is told why: nothing
                // of what was asked for stays to be tried at a start.
                let _changing = held.changing.lock().await;
                let (of, kept) = (id.to_string(), held.clone());
                let before = noted.before;
                let put_back =
                    self.blocking(move |contents| contents.write_next(&of, &kept, before.as_ref()));
                if put_back.await.is_err() {
                    tracing::warn!(
                        server = id,
                        "what waited before a change could not be put back"
                    );
                }
                self.tell();
                Err(error)
            }
        }
    }

    async fn apply_what_waits(
        self: &Arc<Self>,
        backups: &Arc<Backups>,
        id: &str,
    ) -> Result<Applied> {
        let held = self.held(id);
        let _changing = held.changing.lock().await;
        // One that was broken off is taken back first, once it is the turn
        // of the server.
        if backups.exchanges(id) {
            return Err(Error::Changing(id.to_string()));
        }
        let (of, kept) = (id.to_string(), held.clone());
        let next = self
            .blocking(move |contents| contents.read_next_anew(&of, &kept))
            .await?;
        if next.is_none_or(|next| next.steps.is_empty()) {
            let (of, kept) = (id.to_string(), held.clone());
            self.blocking(move |contents| contents.write_next(&of, &kept, None))
                .await?;
            return Ok(Applied::default());
        }
        // A new mod can change the world, which taking the mod back does not
        // take back.
        if self.backs_up(backups, id).await {
            match backups.auto(id, Cause::BeforeContent).await {
                // A server that was never on has none to lose.
                Ok(_) | Err(Error::NoWorld) => {}
                Err(error) => return Err(error),
            }
        }
        let (contents, of, kept) = (self.clone(), id.to_string(), held.clone());
        let applied = backups
            .in_turn(id, move |backups| {
                contents.apply_in_turn(backups, &of, &kept)
            })
            .await;
        self.tell();
        applied
    }

    /// Whether the server makes automatic backups.
    async fn backs_up(self: &Arc<Self>, backups: &Arc<Backups>, id: &str) -> bool {
        let (plans, of) = (backups.ctx.plans.clone(), id.to_string());
        self.blocking(move |_| {
            // A plan that cannot be read keeps no server from starting.
            plans.get(&of).is_ok_and(|plans| {
                let by_time =
                    |one: &crate::plans::Schedule| one.on && one.steps.contains(&PlanStep::Backup);
                plans.backup.on_stop || plans.schedules.iter().any(by_time)
            })
        })
        .await
    }

    /// The rest of `apply`, for whoever has the turn of the server.
    fn apply_in_turn(&self, backups: &Backups, id: &str, held: &Arc<Held>) -> Result<Applied> {
        // Not over what a change of the core left to be noted.
        crate::core_change::settle(backups, id)?;
        // Neither started nor removed while its folder is changed.
        let kept = self.store.reserve_mending(id)?;
        if kept.running {
            return Err(Error::AlreadyRunning(id.to_string()));
        }
        let _alone = self.store.reserve_exchange(id, || Ok(()))?;
        // Not over an exchange that was broken off: what that put aside would
        // be lost.
        recover_one(backups, id).map_err(|error| {
            tracing::warn!(server = %id, kind = error.kind(), "cannot take back what was broken off");
            Error::RestoreUnfinished(id.to_string())
        })?;
        self.store.with_server(id, |server| {
            refuse_running(backups, server)?;
            self.apply_to(backups, id, held, server)
        })
    }

    fn apply_to(
        &self,
        backups: &Backups,
        id: &str,
        held: &Arc<Held>,
        server: &Server,
    ) -> Result<Applied> {
        let Some(next) = self.read_next_anew(id, held)? else {
            return Ok(Applied::default());
        };
        let root = resolved(&server.dir)?;
        let old = self
            .old_dir(id)
            .ok_or_else(|| Error::BadName(id.to_string()))?;
        let (cache, mut away) = match self.cache_dir() {
            Ok(cache) => (Some(cache), None),
            Err(error) => (None, Some(error)),
        };
        // Where the bytes of what comes are, if they are had.
        let source = |sha: &Sha512| {
            let cached = cache.as_ref().map(|cache| cache.join(sha.hex()));
            let had = cached.into_iter().chain([old.join(sha.hex())]);
            had.into_iter()
                .find(|file| sha512_of(file).is_ok_and(|found| found == *sha))
        };

        let mut standing: Vec<Standing> = Vec::new();
        for step in &next.steps {
            standing.push(stand(&root, step));
        }
        // Which thing each file was, before any of them is moved.
        let ids = ids_in(server);
        // What goes is kept first, and what comes has to be had.
        for (step, standing) in next.steps.iter().zip(&mut standing) {
            if *standing != Standing::Todo {
                continue;
            }
            let comes = step.then.as_ref().filter(|_| !step.is_renamed());
            let lacks = comes
                .and_then(|then| then.sha512)
                .is_some_and(|sha| source(&sha).is_none());
            if lacks {
                // Not given up while the drive of the cache is away: all of
                // it waits for a start that has it.
                if let Some(error) = away.take() {
                    tracing::warn!(server = %id, kind = error.kind(), "the cache cannot be reached");
                    return Err(error);
                }
                *standing = Standing::Left(Why::NotHad);
                continue;
            }
            let goes = step.was.as_ref().filter(|_| !step.is_renamed());
            match goes.map_or(Ok(()), |was| keep(&root, was, &old)) {
                Ok(()) => {}
                // It was changed since it was looked at.
                Err(Error::HashMismatch { .. }) => *standing = Standing::Left(Why::Changed),
                Err(error) => return Err(error),
            }
        }
        leave_what_needs(&next.steps, &mut standing);

        let todo = |standing: &[Standing]| -> Vec<&Step> {
            let steps = next.steps.iter().zip(standing);
            steps
                .filter(|(_, at)| **at == Standing::Todo)
                .map(|(step, _)| step)
                .collect()
        };
        let exchanged = todo(&standing);
        let has_units = exchanged.iter().any(|step| step.then.is_some());
        if has_units {
            // Nothing is given up if it fails, with the folder as it was or
            // not whole: all of it waits, the server is not started, and the
            // user is told why.
            exchange(backups, id, &root, &exchanged, &source).inspect_err(|error| {
                tracing::warn!(server = %id, kind = error.kind(), "the contents were not changed");
            })?;
        }
        reached(Moment::ContentSwapped);
        for (step, standing) in next.steps.iter().zip(&mut standing) {
            if let (Standing::Todo, Some(was), None) = (*standing, &step.was, &step.then)
                && let Err(error) = self.trash(server, &was.path)
            {
                // The folder is whole, and the thing is where it was: this
                // keeps the server from nothing.
                tracing::warn!(server = %id, kind = error.kind(), "cannot take something out");
                *standing = Standing::Left(match error {
                    Error::NoRecycleBin { .. } => Why::NoRecycleBin,
                    _ => Why::NotTakenOut,
                });
            }
        }

        let done: Vec<&Step> = next
            .steps
            .iter()
            .zip(&standing)
            .filter(|(_, at)| !matches!(at, Standing::Left(_)))
            .map(|(step, _)| step)
            .collect();
        let left = next.steps.iter().zip(&standing);
        let left: Vec<Left> = left
            .filter_map(|(step, at)| match at {
                Standing::Left(why) => Some(Left {
                    title: step.title.clone(),
                    why: *why,
                }),
                _ => None,
            })
            .collect();
        if !done.is_empty() {
            self.note_done(id, held, server, &next, &done, &ids, &old);
        }
        reached(Moment::ContentNoted);
        self.write_next(id, held, None)?;
        tracing::info!(server = %id, changed = done.len(), left = left.len(), "the contents are changed");
        Ok(Applied {
            changed: done.len(),
            left,
        })
    }

    /// Notes in the record what was done: what is known of the files that
    /// came, the file that each took the place of, and the change as a whole.
    #[expect(
        clippy::too_many_arguments,
        reason = "all of it is of one moment of one change"
    )]
    fn note_done(
        &self,
        id: &str,
        held: &Arc<Held>,
        server: &Server,
        next: &Next,
        done: &[&Step],
        ids: &HashMap<String, String>,
        old: &Path,
    ) {
        let now = ids_and_stamps(server);
        let mut memory = lock(&held.memory);
        let record = self.record(id, &mut memory);
        // Done and noted before the app ended, and only still written down.
        if last_change(record).is_some_and(|last| last.id == next.change) {
            return;
        }
        let mut parts = Vec::new();
        for step in done {
            let mut part = (*step).clone();
            part.needs.clear();
            let had = step.was.as_ref().and_then(|was| {
                let sha512 = was.sha512?;
                let is_it = |known: &Known| known.sha512 == sha512;
                let noted = match ids.get(&key(&was.path)) {
                    Some(at) => record.files.remove(at),
                    // The app ended after the exchange, and the folder was
                    // looked at with the file at its new place: it was noted
                    // by its place while on, or by its own.
                    None => {
                        let places = [turned(&was.path, false, true), was.path.clone()];
                        let at = places
                            .into_iter()
                            .find(|at| record.files.get(at).is_some_and(is_it));
                        at.and_then(|at| record.files.remove(&at))
                    }
                };
                // Only of this very file: one that was put there by hand
                // since is not what the record knows.
                noted.filter(is_it)
            });
            if let Some(was) = &mut part.was {
                was.known = had.clone().map(Box::new);
            }
            if let Some(then) = step.then.as_ref()
                && let Some(sha512) = then.sha512
                && let Some((at, size, modified)) = now.get(&key(&then.path))
            {
                let mut known = match step.is_renamed() {
                    true => had.clone(),
                    false => then.known.clone().map(|known| *known),
                }
                .unwrap_or_else(|| Known::new(*size, *modified, sha512));
                (known.size, known.modified, known.sha512) = (*size, *modified, sha512);
                if !step.is_renamed() {
                    let gone = step
                        .was
                        .as_ref()
                        .zip(step.was.as_ref().and_then(|was| was.sha512));
                    known.before = gone.map(|(was, sha512)| {
                        let name = last(&was.path);
                        let mut noted = had.clone();
                        if let Some(noted) = &mut noted {
                            noted.before = None;
                        }
                        Before {
                            sha512,
                            file: without_off(name).unwrap_or(name).to_string(),
                            number: noted.as_ref().and_then(|noted| noted.number.clone()),
                            known: noted.map(Box::new),
                        }
                    });
                }
                record.files.insert(at.clone(), known);
            }
            parts.push(part);
        }
        let last = LastChange {
            id: next.change.clone(),
            at: seconds(SystemTime::now()),
            ran: next.undo,
            parts,
            later: Map::new(),
        };
        // Only the one file before each, and what the last change took away.
        let mut kept: HashSet<String> = record
            .files
            .values()
            .filter_map(|known| Some(known.before.as_ref()?.sha512.hex()))
            .collect();
        let gone = last
            .parts
            .iter()
            .filter_map(|part| part.was.as_ref()?.sha512);
        kept.extend(gone.map(|sha| sha.hex()));
        record.last_change = serde_json::to_value(last).ok();
        let whole = !memory.unread;
        drop(memory);
        // Nothing that was kept goes before the record that names it is
        // written, nor by a record that was begun anew: that one names none.
        if !self.save(id, held) || !whole {
            return;
        }
        for file in files_in(old) {
            let name = file.file_name().unwrap_or_default().to_string_lossy();
            if !kept.contains(&*name) {
                let _ = std::fs::remove_file(&file);
            }
        }
    }

    fn trash(&self, server: &Server, at: &str) -> Result<()> {
        let bin = lock(&self.bin).clone();
        match bin {
            Some(bin) => bin(server, at),
            None => {
                let files = self.store.files(server, false);
                files.trash(&[RelPath::parse(at)?], true).map(drop)
            }
        }
    }

    /// What the edits ask for, by what is in the folders now, and the files
    /// that have to be fetched for it. Nothing is changed.
    fn drafts(&self, id: &str, edits: Vec<Edit>) -> Result<(Vec<Draft>, Vec<Fetch>)> {
        let held = self.held(id);
        self.store.with_server(id, |server| {
            let found = FoundIn::of(server);
            let mut drafts = Vec::new();
            let mut fetches = Vec::new();
            for edit in edits {
                let draft = match edit {
                    Edit::On(item) => found.draft(self, id, &held, &item, Op::On)?,
                    Edit::Off(item) => found.draft(self, id, &held, &item, Op::Off)?,
                    Edit::Out(item) => found.draft(self, id, &held, &item, Op::Out)?,
                    Edit::Back(item) => {
                        let (kind, entry) = found.entry(&item)?;
                        let before = {
                            let mut memory = lock(&held.memory);
                            let record = self.record(id, &mut memory);
                            list::known(record, &entry).and_then(|known| known.before.clone())
                        };
                        let before = before.ok_or(Error::NoSuchChange)?;
                        // A name out of the record names a file of the folder.
                        if !is_file_name(&before.file) || !ends_in(&before.file, ending(kind)) {
                            return Err(Error::NoSuchChange);
                        }
                        let has = self
                            .old_dir(id)
                            .is_some_and(|old| old.join(before.sha512.hex()).is_file());
                        if !has {
                            return Err(Error::NoSuchChange);
                        }
                        let (folder, _) = entry.path.rsplit_once('/').unwrap_or(("", &entry.path));
                        let off = if entry.on { "" } else { OFF };
                        let then = Thing {
                            path: format!("{folder}/{}{off}", before.file),
                            sha512: Some(before.sha512),
                            number: before.number.clone(),
                            known: before.known.clone(),
                        };
                        let mut draft = found.draft(self, id, &held, &item, Op::Become(then))?;
                        (draft.kind, draft.over) = (kind, true);
                        draft
                    }
                    Edit::Put(put) => {
                        let file = put.version.main_file();
                        let file = file.ok_or_else(|| Error::BadName(put.title.clone()))?;
                        if !self.modrinth.is_ours(&file.url) {
                            return Err(Error::Request(
                                "not an address of Modrinth's files".to_string(),
                            ));
                        }
                        let mut known = Known::new(file.size, 0, file.sha512);
                        known.take(&put.version);
                        known.slug = Some(put.slug.clone());
                        known.title = Some(put.title.clone());
                        known.icon = put.icon.clone();
                        let thing = Thing {
                            path: file.name.clone(),
                            sha512: Some(file.sha512),
                            number: Some(put.version.number.clone()),
                            known: Some(Box::new(known)),
                        };
                        fetches.push(Fetch::Download(
                            Artifact {
                                url: file.url.clone(),
                                file_name: file.name.clone(),
                                hash: Some(Hash::Sha512(file.sha512.hex())),
                                size: Some(file.size),
                            },
                            file.sha512,
                        ));
                        found.put(
                            self,
                            id,
                            &held,
                            server,
                            put.kind,
                            put.title,
                            thing,
                            put.over.as_ref(),
                        )?
                    }
                    Edit::PutFile {
                        from,
                        name,
                        kind,
                        page,
                        over,
                    } => {
                        let sha512 = sha512_of(&from).map_err(|error| failed(&from, error))?;
                        let mut known = Known::new(0, 0, sha512);
                        known.page = page;
                        let thing = Thing {
                            path: name.clone(),
                            sha512: Some(sha512),
                            number: None,
                            known: Some(Box::new(known)),
                        };
                        fetches.push(Fetch::Copy(from, sha512));
                        found.put(self, id, &held, server, kind, name, thing, over.as_ref())?
                    }
                };
                drafts.push(draft);
            }
            Ok((drafts, fetches))
        })
    }

    /// The opposite of the last change, if it is this one, by what is in the
    /// folders now: of each part only if what it left is still there as it
    /// was left.
    fn drafts_back(&self, id: &str, change: &ChangeId) -> Result<Vec<Draft>> {
        let held = self.held(id);
        let last = {
            let mut memory = lock(&held.memory);
            last_change(self.record(id, &mut memory))
        };
        let last = last
            .filter(|last| last.id == *change)
            .ok_or(Error::NoSuchChange)?;
        let old = self.old_dir(id).ok_or(Error::NoSuchChange)?;
        self.store.with_server(id, |server| {
            let root = resolved(&server.dir)?;
            let mut drafts = Vec::new();
            for part in last.parts.iter().rev() {
                let is_left = match &part.then {
                    Some(then) => find(&root, then) == Found::Is,
                    None => part
                        .was
                        .as_ref()
                        .is_none_or(|was| find(&root, was) == Found::Missing),
                };
                // A folder that went is in the Recycle Bin and nowhere else.
                let had = part.was.as_ref().is_none_or(|was| {
                    part.is_renamed()
                        || was.sha512.is_some_and(|sha| old.join(sha.hex()).is_file())
                        || (was.sha512.is_none() && part.then.is_some())
                });
                // Nor over what the user put where it was meanwhile.
                let taken = part.was.as_ref().filter(|_| !part.is_in_place());
                let taken = taken
                    .filter(|_| part.then.is_some())
                    .is_some_and(|was| spot(&root, &was.path).map_or(true, |found| found.is_there));
                if !is_left || !had || taken {
                    continue;
                }
                let mut was = part.then.clone();
                if let Some(was) = &mut was {
                    was.known = None;
                }
                let op = match part.was.clone() {
                    Some(then) => Op::Become(then),
                    None => Op::Out,
                };
                drafts.push(Draft {
                    kind: part.kind,
                    title: part.title.clone(),
                    was,
                    op,
                    over: false,
                    project: None,
                });
            }
            Ok(drafts)
        })
    }

    /// Has every file in the cache, under its hash, or fails.
    async fn fetch(
        self: &Arc<Self>,
        fetches: Vec<Fetch>,
        on: &OnBytes,
        cancel: &CancellationToken,
    ) -> Result<()> {
        if fetches.is_empty() {
            return Ok(());
        }
        let cache = self.cache_dir()?;
        let made = cache.clone();
        self.blocking(move |_| {
            std::fs::create_dir_all(&made).map_err(|error| failed(&made, error))
        })
        .await?;
        let total: u64 = fetches
            .iter()
            .map(|fetch| match fetch {
                Fetch::Download(artifact, _) => artifact.size.unwrap_or(0),
                Fetch::Copy(..) => 0,
            })
            .sum();
        let mut before = 0;
        for fetch in fetches {
            if cancel.is_cancelled() {
                return Err(Error::Cancelled);
            }
            let (sha, size) = match &fetch {
                Fetch::Download(artifact, sha) => (*sha, artifact.size.unwrap_or(0)),
                Fetch::Copy(_, sha) => (*sha, 0),
            };
            let dest = cache.join(sha.hex());
            let had = dest.clone();
            let has = self.blocking(move |_| {
                let is_it = sha512_of(&had).is_ok_and(|found| found == sha);
                if is_it {
                    // It is used, which is what keeps it.
                    touch(&had);
                } else {
                    // Half of one, or not what its name says.
                    let _ = std::fs::remove_file(&had);
                }
                is_it
            });
            match fetch {
                _ if has.await => {}
                Fetch::Download(artifact, _) => {
                    let (on, base) = (on.clone(), before);
                    let each = move |bytes: u64, _: Option<u64>| on(base + bytes, Some(total));
                    self.http.download(&artifact, &dest, &each, cancel).await?;
                }
                Fetch::Copy(from, _) => {
                    self.blocking(move |_| copy_checked(&from, &dest, &sha, None))
                        .await?;
                }
            }
            before += size;
        }
        on(total, Some(total));
        Ok(())
    }

    /// Writes down what the drafts ask for, with what waits already.
    fn note(
        &self,
        id: &str,
        held: &Arc<Held>,
        drafts: Vec<Draft>,
        change: ChangeId,
        undo: bool,
    ) -> Result<Noted> {
        let before = self.read_next_anew(id, held)?;
        let mut next = before.clone().unwrap_or_else(|| Next {
            schema: SCHEMA,
            change: change.clone(),
            undo,
            steps: Vec::new(),
            earlier: None,
            later: Map::new(),
        });
        // As it waited, for when this change is taken back.
        next.earlier = Some(Earlier {
            change: before.as_ref().map(|before| before.change.clone()),
            undo: before.as_ref().is_some_and(|before| before.undo),
            steps: before
                .as_ref()
                .map_or_else(Vec::new, |before| before.steps.clone()),
        });
        (next.change, next.undo) = (change, undo);
        let root = self.store.with_server(id, |server| resolved(&server.dir))?;
        let mut touched = Vec::new();
        // The project of what is only turned on or off, which carries none.
        let mut named: HashMap<usize, String> = HashMap::new();
        for draft in drafts {
            let project = draft.project.clone();
            let at = merge(&mut next.steps, draft)?;
            if let Some(project) = project {
                named.insert(at, project);
            }
            touched.push(at);
        }
        // What one of them does not work without, of this change.
        let projects: Vec<(Option<String>, String)> = touched
            .iter()
            .filter_map(|at| Some((at, next.steps[*at].then.as_ref()?)))
            .map(|(at, then)| {
                let project = then.known.as_ref().and_then(|known| known.project.clone());
                (project.or_else(|| named.get(at).cloned()), key(&then.path))
            })
            .collect();
        for at in &touched {
            let step = &mut next.steps[*at];
            let Some(known) = step.then.as_ref().and_then(|then| then.known.as_ref()) else {
                continue;
            };
            let own = known.project.clone();
            let needed = known
                .needs
                .iter()
                .filter(|need| need.how == super::modrinth::How::Required);
            let needs: Vec<String> = needed
                .filter_map(|need| need.project.as_ref())
                .filter(|project| Some(*project) != own.as_ref())
                .flat_map(|project| {
                    let of = projects
                        .iter()
                        .filter(move |(other, _)| other.as_ref() == Some(project));
                    of.map(|(_, place)| place.clone())
                })
                .collect();
            step.needs = needs;
        }
        // Nothing comes to a place that something has, or that two are to have.
        for at in &touched {
            let step = &next.steps[*at];
            let Some(then) = step.then.as_ref().filter(|_| !step.is_in_place()) else {
                continue;
            };
            let place = key(&then.path);
            let taken = |other: &Step| {
                other
                    .then
                    .as_ref()
                    .is_some_and(|then| key(&then.path) == place)
            };
            let twice = next.steps.iter().filter(|other| taken(other)).count() > 1;
            // Nor does what another step is to take away from there make
            // room: each step is done by what is on the disk before any of
            // them, and would take the other's file for its own.
            let is_there = spot(&root, &then.path).map_or(true, |found| found.is_there);
            if twice || is_there {
                return Err(Error::Exists {
                    name: last(&then.path).to_string(),
                });
            }
        }
        next.steps.retain(|step| !step.is_nothing());
        let waits = next.steps.len();
        self.write_next(id, held, (waits > 0).then_some(&next))?;
        reached(Moment::ContentWaits);
        Ok(Noted { before, waits })
    }

    fn next_file(&self, id: &str) -> Option<PathBuf> {
        let name = format!("{id}.next.json");
        is_file_name(&name).then(|| self.state.join("content").join(name))
    }

    /// Where the files of a server are kept that others took the place of.
    fn old_dir(&self, id: &str) -> Option<PathBuf> {
        is_file_name(id).then(|| self.state.join("content").join(id).join("old"))
    }

    /// Where what was fetched is kept, in the cache as it is chosen now.
    /// Fails if the folder that the user chose for the cache is not there,
    /// such as while its drive is away.
    fn cache_dir(&self) -> Result<PathBuf> {
        places::at_present(&self.paths, |now| {
            now.kind_present(places::Kind::Cache)?;
            Ok(now.cache.join("content"))
        })
    }

    /// What waits, as it was read last. For whoever only shows it: what
    /// cannot be read now is nothing.
    fn read_next(&self, id: &str, held: &Held) -> Option<Next> {
        if let Some(read) = &*lock(&held.next) {
            return read.clone();
        }
        self.read_next_anew(id, held).ok().flatten()
    }

    /// What waits, as it is written down. What is no such list, of this
    /// version of the app, is moved aside, so that it keeps no server from
    /// starting, and is nothing. A file that cannot be read just now is an
    /// error: it is there, and says what nobody may guess.
    fn read_next_anew(&self, id: &str, held: &Held) -> Result<Option<Next>> {
        let Some(file) = self.next_file(id) else {
            return Ok(None);
        };
        let read = match read_up_to(&file, MAX_NEXT) {
            Ok(bytes) => Some(bytes),
            Err(error) if error.kind() == ErrorKind::NotFound => {
                *lock(&held.next) = Some(None);
                return Ok(None);
            }
            Err(error) if error.kind() == ErrorKind::FileTooLarge => None,
            Err(error) => return Err(failed(&file, error)),
        };
        let next: Option<Next> = read.and_then(|bytes| serde_json::from_slice(&bytes).ok());
        let next = next.filter(|next| {
            let earlier = next.earlier.iter().flat_map(|earlier| &earlier.steps);
            next.schema == SCHEMA && next.steps.iter().chain(earlier).all(is_sound)
        });
        if next.is_none() {
            tracing::warn!(
                server = id,
                "what waited for the contents cannot be read and is set aside"
            );
            let aside = file.with_extension("unread");
            let _ = std::fs::remove_file(&aside);
            std::fs::rename(&file, aside).map_err(|error| failed(&file, error))?;
        }
        *lock(&held.next) = Some(next.clone());
        Ok(next)
    }

    /// Writes down what waits, or that nothing does.
    fn write_next(&self, id: &str, held: &Held, next: Option<&Next>) -> Result<()> {
        let file = self
            .next_file(id)
            .ok_or_else(|| Error::BadName(id.to_string()))?;
        match next {
            Some(next) => {
                let folder = file.parent().unwrap_or(&file);
                std::fs::create_dir_all(folder).map_err(|error| failed(folder, error))?;
                write_json(&file, next)?;
            }
            None => match std::fs::remove_file(&file) {
                Err(error) if error.kind() != ErrorKind::NotFound => {
                    return Err(failed(&file, error));
                }
                _ => {}
            },
        }
        *lock(&held.next) = Some(next.cloned());
        Ok(())
    }
}

/// What writing a change down left.
struct Noted {
    /// What waited before.
    before: Option<Next>,
    /// How many things wait now.
    waits: usize,
}

/// The last change that the record notes, if this version of the app wrote it.
fn last_change(record: &Record) -> Option<LastChange> {
    let last: Option<LastChange> = serde_json::from_value(record.last_change.clone()?).ok();
    last.filter(|last| last.parts.iter().all(is_sound))
}

/// Whether every place of a step is one that contents of its kind have: by
/// what is written down nothing else of a server is ever moved or taken out.
fn is_sound(step: &Step) -> bool {
    let mut things = step.was.iter().chain(&step.then);
    things.all(|thing| is_content(step.kind, thing))
}

/// The end of the name of a file of this kind.
fn ending(kind: Kind) -> &'static str {
    match kind {
        Kind::Mod | Kind::Plugin => ".jar",
        Kind::DataPack => ".zip",
    }
}

/// Whether the thing is in the folder of its kind, below the server folder,
/// and is a file with the ending of the kind or a folder of data packs.
fn is_content(kind: Kind, thing: &Thing) -> bool {
    if RelPath::parse(&thing.path).is_err() || crate::exchange::is_own(&thing.path) {
        return false;
    }
    let Some((folder, name)) = thing.path.rsplit_once('/') else {
        return false;
    };
    let in_folder = match kind {
        Kind::Mod => folder.eq_ignore_ascii_case("mods"),
        Kind::Plugin => folder.eq_ignore_ascii_case("plugins"),
        Kind::DataPack => ends_in(folder, "/datapacks") || ends_in(folder, "/datapacks-disabled"),
    };
    let is_kind = match thing.sha512 {
        None => kind == Kind::DataPack,
        Some(_) => ends_in(without_off(name).unwrap_or(name), ending(kind)),
    };
    in_folder && is_kind
}

/// What is in the folders of a server, looked at once for all edits.
struct FoundIn {
    entries: Vec<(Kind, list::Entry)>,
    root: PathBuf,
}

impl FoundIn {
    fn of(server: &Server) -> FoundIn {
        let mut entries = Vec::new();
        for kind in [Kind::Mod, Kind::Plugin, Kind::DataPack] {
            if !tabs(server.config.kind).contains(&tab(kind)) {
                continue;
            }
            let found = list::scan(&server.dir, kind).unwrap_or_default();
            entries.extend(found.into_iter().map(|entry| (kind, entry)));
        }
        FoundIn {
            entries,
            root: server.dir.clone(),
        }
    }

    fn entry(&self, item: &ItemId) -> Result<(Kind, list::Entry)> {
        let found = self
            .entries
            .iter()
            .find(|(_, entry)| entry.at == item.as_str());
        found.cloned().ok_or_else(|| Error::Changed {
            name: last(item.as_str()).to_string(),
        })
    }

    /// The thing an item is now, with the hash of a file.
    fn thing(&self, entry: &list::Entry) -> Result<Thing> {
        let sha512 = match entry.folder {
            true => None,
            false => {
                let file = path_of(&self.root, &entry.path);
                Some(sha512_of(&file).map_err(|error| failed(&file, error))?)
            }
        };
        Ok(Thing {
            path: entry.path.clone(),
            sha512,
            known: None,
            number: None,
        })
    }

    fn draft(
        &self,
        contents: &Contents,
        id: &str,
        held: &Held,
        item: &ItemId,
        op: Op,
    ) -> Result<Draft> {
        let (kind, entry) = self.entry(item)?;
        let (title, project) = {
            let mut memory = lock(&held.memory);
            let record = contents.record(id, &mut memory);
            let known = list::known(record, &entry);
            let title = known.and_then(|known| known.title.clone());
            (title, known.and_then(|known| known.project.clone()))
        };
        Ok(Draft {
            kind,
            title: title.unwrap_or_else(|| entry.name_on().to_string()),
            was: Some(self.thing(&entry)?),
            op,
            over: false,
            project,
        })
    }

    /// A file that is put in under the name that `thing` has for a place, over
    /// `over` if that names something.
    #[expect(clippy::too_many_arguments, reason = "what one edit says")]
    fn put(
        &self,
        contents: &Contents,
        id: &str,
        held: &Held,
        server: &Server,
        kind: Kind,
        title: String,
        mut thing: Thing,
        over: Option<&ItemId>,
    ) -> Result<Draft> {
        let name = thing.path.clone();
        let bad = || Error::BadName(name.clone());
        // A name from outside names a file of the folder, and one that is
        // listed there afterwards.
        if !is_file_name(&name) || !ends_in(&name, ending(kind)) {
            return Err(bad());
        }
        if !tabs(server.config.kind).contains(&tab(kind)) {
            return Err(bad());
        }
        let folder = match kind {
            Kind::Mod => "mods".to_string(),
            Kind::Plugin => "plugins".to_string(),
            Kind::DataPack => {
                let world = config::world(&server.dir).ok_or_else(bad)?;
                format!("{world}/datapacks")
            }
        };
        thing.path = format!("{folder}/{name}");
        RelPath::parse(&thing.path)?;
        let Some(over) = over else {
            return Ok(Draft {
                kind,
                title,
                was: None,
                op: Op::Become(thing),
                over: false,
                project: None,
            });
        };
        let mut draft = self.draft(contents, id, held, over, Op::Out)?;
        let (_, entry) = self.entry(over)?;
        // A folder cannot be kept as a file is, so no file takes its place:
        // it is taken out first, to the Recycle Bin.
        if entry.folder {
            return Err(Error::Exists { name: entry.file });
        }
        // What is off stays off.
        if !entry.on {
            thing.path = turned(&thing.path, false, false);
        }
        (draft.kind, draft.title, draft.op) = (kind, title, Op::Become(thing));
        draft.over = true;
        Ok(draft)
    }
}

/// Takes a draft into the steps, and tells where it is.
fn merge(steps: &mut Vec<Step>, draft: Draft) -> Result<usize> {
    let place = draft.was.as_ref().map(|was| key(&was.path));
    let coming = match &draft.op {
        Op::Become(thing) => Some(key(&thing.path)),
        _ => None,
    };
    // Two files of one project are never both put in: what waits of it
    // already gives way, whatever this one is to take the place of.
    if let Op::Become(thing) = &draft.op
        && let Some(waiting) = waits_of(steps, draft.kind, thing)
    {
        let is_own = |step: &Step| {
            let was = step.was.as_ref().map(|was| key(&was.path));
            was.is_some() && was == place
        };
        let own = steps.iter().position(is_own);
        if steps[waiting].was.is_none() && place.is_some() && own != Some(waiting) {
            // It was to come as something new, and comes over what this
            // one names instead. As nothing, it is dropped in the end.
            steps[waiting].then = None;
        } else {
            let step = &mut steps[waiting];
            let mut thing = thing.clone();
            // Off or on as the one that gives way was to be.
            if let Some(then) = &step.then {
                thing.path = turned(&thing.path, false, !is_off(&then.path));
            }
            step.then = Some(thing);
            step.title = draft.title;
            step.needs.clear();
            return Ok(waiting);
        }
    }
    // A new file for the place of one that waits to go takes its place: one
    // exchange, in which the old one is kept.
    if let (Op::Become(thing), None) = (&draft.op, &place) {
        let goes = |step: &Step| {
            let file = step.was.as_ref().filter(|was| was.sha512.is_some());
            step.then.is_none() && file.map(|was| key(&was.path)) == coming
        };
        if let Some(at) = steps.iter().position(goes) {
            let step = &mut steps[at];
            (step.kind, step.then) = (draft.kind, Some(thing.clone()));
            step.title = draft.title;
            step.needs.clear();
            return Ok(at);
        }
    }
    let at = steps.iter().position(|step| match (&step.was, &place) {
        (Some(was), Some(place)) => key(&was.path) == *place,
        // Something new that waits for the same place.
        (None, None) => step.then.as_ref().map(|then| key(&then.path)) == coming,
        _ => false,
    });
    // A file of something else that waits under the same name stays the one
    // that waits.
    if let (Some(at), Op::Become(thing), None) = (at, &draft.op, &place) {
        let project_of =
            |thing: &Thing| thing.known.as_ref().and_then(|known| known.project.clone());
        if steps[at].then.as_ref().and_then(project_of) != project_of(thing) {
            return Err(Error::Exists {
                name: last(&thing.path).to_string(),
            });
        }
    }
    let at = at.unwrap_or_else(|| {
        steps.push(Step {
            kind: draft.kind,
            title: draft.title.clone(),
            was: draft.was.clone(),
            // As it is.
            then: draft.was.clone(),
            needs: Vec::new(),
        });
        steps.len() - 1
    });
    let step = &mut steps[at];
    // The file as it is now is what goes: it may have been changed by hand
    // since something was asked of it first.
    if let Some(was) = draft.was
        && step
            .was
            .as_ref()
            .is_some_and(|had| had.sha512 != was.sha512)
    {
        if step.is_renamed() {
            // It is the file itself that waits to go to another name.
            if let Some(then) = &mut step.then {
                then.sha512 = was.sha512;
            }
        }
        step.was = Some(was);
    }
    // What it would be without this: what waits, or what is there.
    let now = step.then.clone().or_else(|| step.was.clone());
    step.then = match draft.op {
        Op::Out => None,
        // What takes the place of something is off or on as that is to be.
        Op::Become(mut thing) if draft.over => {
            if let Some(now) = &now {
                thing.path = turned(&thing.path, false, !is_off(&now.path));
            }
            Some(thing)
        }
        Op::Become(thing) => Some(thing),
        Op::On | Op::Off => {
            let on = matches!(draft.op, Op::On);
            let mut thing = now.ok_or_else(|| Error::Changed {
                name: draft.title.clone(),
            })?;
            thing.path = turned(&thing.path, thing.sha512.is_none(), on);
            Some(thing)
        }
    };
    step.title = draft.title;
    step.needs.clear();
    Ok(at)
}

/// The step by which a file of the project of `thing` waits to be put in, of
/// the same kind.
fn waits_of(steps: &[Step], kind: Kind, thing: &Thing) -> Option<usize> {
    let project_of = |thing: &Thing| thing.known.as_ref().and_then(|known| known.project.clone());
    let project = project_of(thing)?;
    steps.iter().position(|step| {
        let waits = step.then.as_ref().and_then(project_of);
        step.kind == kind && waits.as_ref() == Some(&project)
    })
}

/// What is at the place of `thing` in the folder `root`.
fn find(root: &Path, thing: &Thing) -> Found {
    let Ok(found) = spot(root, &thing.path) else {
        return Found::Other;
    };
    if !found.is_there {
        return Found::Missing;
    }
    let path = path_of(root, &thing.path);
    let Ok(meta) = std::fs::symlink_metadata(&path) else {
        return Found::Other;
    };
    let is_it = match thing.sha512 {
        None => meta.is_dir() && !is_link(&meta),
        Some(sha512) => meta.is_file() && sha512_of(&path).is_ok_and(|found| found == sha512),
    };
    match is_it {
        true => Found::Is,
        false => Found::Other,
    }
}

/// How far a step is, by what is on the disk.
fn stand(root: &Path, step: &Step) -> Standing {
    use Found::{Is, Missing};
    match (&step.was, &step.then) {
        (None, None) => Standing::Done,
        (Some(was), Some(then)) if step.is_in_place() => {
            match (find(root, then), find(root, was)) {
                // Also what is to be there already.
                (Is, _) => Standing::Done,
                (_, Is) => Standing::Todo,
                _ => Standing::Left(Why::Changed),
            }
        }
        (Some(was), Some(then)) => match (find(root, was), find(root, then)) {
            (Missing, Is) => Standing::Done,
            (Is, Missing) => Standing::Todo,
            // Changed or gone, or something is in the place.
            _ => Standing::Left(Why::Changed),
        },
        (None, Some(then)) => match find(root, then) {
            Is => Standing::Done,
            Missing => Standing::Todo,
            Found::Other => Standing::Left(Why::Changed),
        },
        (Some(was), None) => match find(root, was) {
            Missing => Standing::Done,
            Is => Standing::Todo,
            Found::Other => Standing::Left(Why::Changed),
        },
    }
}

/// Leaves what does not work without something that is left.
fn leave_what_needs(steps: &[Step], standing: &mut [Standing]) {
    loop {
        let left: HashSet<String> = steps
            .iter()
            .zip(standing.iter())
            .filter(|(_, at)| matches!(at, Standing::Left(_)))
            .filter_map(|(step, _)| Some(key(&step.then.as_ref()?.path)))
            .collect();
        let mut changed = false;
        for (step, at) in steps.iter().zip(standing.iter_mut()) {
            if *at == Standing::Todo && step.needs.iter().any(|need| left.contains(need)) {
                *at = Standing::Left(Why::Needs);
                changed = true;
            }
        }
        if !changed {
            return;
        }
    }
}

/// Copies a file that goes to where it is kept, under its hash. A folder is
/// not kept: it is only ever moved, or sent to the Recycle Bin.
fn keep(root: &Path, was: &Thing, old: &Path) -> Result<()> {
    let Some(sha512) = was.sha512 else {
        return Ok(());
    };
    std::fs::create_dir_all(old).map_err(|error| failed(old, error))?;
    let kept = old.join(sha512.hex());
    if sha512_of(&kept).is_ok_and(|found| found == sha512) {
        touch(&kept);
        return Ok(());
    }
    let _ = std::fs::remove_file(&kept);
    copy_checked(&path_of(root, &was.path), &kept, &sha512, None)?;
    // Kept from now on, whenever the file itself was written.
    touch(&kept);
    Ok(())
}

/// Notes that a file was used now.
fn touch(file: &Path) {
    let opened = OpenOptions::new().write(true).open(file);
    if let Ok(opened) = opened {
        let _ = opened.set_modified(SystemTime::now());
    }
}

/// Copies a file that is no link to a new one, which is on the disk and has
/// this hash when this returns, or is not there. With `written`, it was last
/// written then.
fn copy_checked(
    from: &Path,
    to: &Path,
    sha512: &Sha512,
    written: Option<SystemTime>,
) -> Result<()> {
    let copied = (|| -> io::Result<()> {
        let mut source = open_plain(from)?;
        let meta = source.metadata()?;
        if is_link(&meta) || !meta.is_file() {
            return Err(ErrorKind::InvalidInput.into());
        }
        let mut made = OpenOptions::new().write(true).create_new(true).open(to)?;
        io::copy(&mut source, &mut made)?;
        if let Some(written) = written {
            made.set_modified(written)?;
        }
        made.sync_all()
    })();
    let checked = copied
        .map_err(|error| crate::exchange::unwritten(to, error))
        .and_then(|()| match sha512_of(to) {
            Ok(found) if found == *sha512 => Ok(()),
            Ok(_) => Err(Error::HashMismatch {
                file: crate::exchange::name_of(from),
            }),
            Err(error) => Err(failed(to, error)),
        });
    if checked.is_err() {
        let _ = std::fs::remove_file(to);
    }
    checked
}

/// The files in a folder, none if it cannot be read.
fn files_in(folder: &Path) -> Vec<PathBuf> {
    let entries = std::fs::read_dir(folder).into_iter().flatten().flatten();
    entries
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_file()))
        .map(|entry| entry.path())
        .collect()
}

/// The id of each thing of the server, by its place as Windows compares it.
fn ids_in(server: &Server) -> HashMap<String, String> {
    let found = ids_and_stamps(server).into_iter();
    found.map(|(place, (at, _, _))| (place, at)).collect()
}

/// The id of each thing of the server, with the size of a file and when it
/// was written.
fn ids_and_stamps(server: &Server) -> HashMap<String, (String, u64, i64)> {
    let found = FoundIn::of(server).entries.into_iter();
    found
        .map(|(_, entry)| (key(&entry.path), (entry.at, entry.size, entry.modified)))
        .collect()
}

/// What is put together for an exchange.
struct Prepared {
    units: Vec<Unit>,
    /// The hash of each file that goes, by its place as Windows compares it.
    goes: HashMap<String, Sha512>,
    /// Each file that comes, with its hash.
    came: Vec<(String, Sha512)>,
}

/// Exchanges what the steps name, all of it or nothing: what comes is put
/// beside first and checked, and what goes is known to be kept.
fn exchange(
    backups: &Backups,
    id: &str,
    root: &Path,
    steps: &[&Step],
    source: &dyn Fn(&Sha512) -> Option<PathBuf>,
) -> Result<()> {
    let begun = swap_in(backups, id, root).new_folder(Purpose::Content)?;
    let new = begun.folder().to_path_buf();
    let prepared = || -> Result<Prepared> {
        let mut units: Vec<Unit> = Vec::new();
        let mut goes = HashMap::new();
        let mut came = Vec::new();
        let mut folders = HashSet::new();
        for step in steps {
            let Some(then) = &step.then else {
                continue;
            };
            let was = step.was.as_ref();
            // As it is spelled in the folder.
            let there = was.map(|was| spot(root, &was.path)).transpose()?;
            let there = there.map(|found| found.at);
            let Some(sha512) = then.sha512 else {
                // A folder goes to its other place as it is.
                let from = there.ok_or_else(|| Error::BadName(then.path.clone()))?;
                units.push(Unit::moved(&from, &then.path));
                continue;
            };
            // The file itself under another name is a copy of it, of the
            // same time: so nothing but whole files is ever moved.
            let (from, written) = match was.filter(|_| step.is_renamed()) {
                Some(was) => {
                    let from = path_of(root, &was.path);
                    let written = std::fs::metadata(&from).and_then(|meta| meta.modified());
                    (
                        from,
                        Some(written.map_err(|error| failed(&path_of(root, &was.path), error))?),
                    )
                }
                None => {
                    let from = source(&sha512).ok_or_else(|| Error::HashMismatch {
                        file: last(&then.path).to_string(),
                    })?;
                    (from, None)
                }
            };
            let to = path_of(&new, &then.path);
            let folder = to.parent().unwrap_or(&new);
            std::fs::create_dir_all(folder).map_err(|error| failed(folder, error))?;
            copy_checked(&from, &to, &sha512, written)?;
            came.push((then.path.clone(), sha512));
            if let (Some(was), Some(there)) = (was, &there) {
                if let Some(gone) = was.sha512 {
                    goes.insert(key(there), gone);
                }
                if step.is_in_place() {
                    units.push(Unit::new(there.clone(), true, Some(&then.path)));
                    continue;
                }
                units.push(Unit::new(there.clone(), true, None));
            }
            // Into a folder that is not there it comes with that folder.
            let place = spot(root, &then.path)?;
            let depth = place.at.split('/').count();
            let comes: Vec<&str> = then.path.split('/').take(depth).collect();
            if folders.insert(key(&place.at)) {
                units.push(Unit::new(place.at, false, Some(&comes.join("/"))));
            }
        }
        Ok(Prepared { units, goes, came })
    };
    let Prepared { units, goes, came } = match prepared() {
        Ok(prepared) => prepared,
        Err(error) => {
            // Nothing of the server was touched.
            begun.discard();
            return Err(error);
        }
    };
    // Nothing goes but the very file that was kept or copied.
    let may_go = |from: &Path, at: &str| {
        let file = path_of(from, at);
        let is_it = goes
            .get(&key(at))
            .is_some_and(|sha512| sha512_of(&file).is_ok_and(|found| found == *sha512));
        match is_it {
            true => Ok(()),
            false => Err(Error::ChangedOnDisk(file)),
        }
    };
    // Nor is it done before all that came is what was fetched, where it lies.
    let check = || {
        for (at, sha512) in &came {
            let file = path_of(root, at);
            if !sha512_of(&file).is_ok_and(|found| found == *sha512) {
                return Err(Error::ChangedOnDisk(file));
            }
        }
        Ok(())
    };
    begun
        .checking(check)
        .run(units, Vec::new(), &may_go, &|step| told(backups, step))
}

/// Takes along to the copy `to` of the server `from` what is noted of its
/// contents and what waits for it. What was kept of files that went is not
/// copied, so nothing of the copy goes back to one.
pub(crate) fn copy_notes(state: &Path, from: &str, to: &str) {
    let file = |id: &str, ending: &str| {
        let name = format!("{id}{ending}");
        is_file_name(&name).then(|| state.join("content").join(name))
    };
    let record = file(from, ".json").zip(file(to, ".json"));
    if let Some((had, new)) = record
        && let Ok(Some(mut record)) = crate::store::read_json::<Record>(&had)
    {
        record.last_change = None;
        for known in record.files.values_mut() {
            known.before = None;
        }
        if write_json(&new, &record).is_err() {
            tracing::warn!(server = to, "cannot note the contents of a copy");
        }
    }
    let next = file(from, ".next.json").zip(file(to, ".next.json"));
    if let Some((had, new)) = next
        && had.exists()
        && std::fs::copy(&had, &new).is_err()
    {
        tracing::warn!(
            server = to,
            "cannot note what waits for the contents of a copy"
        );
    }
}
