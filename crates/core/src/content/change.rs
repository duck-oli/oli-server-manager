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

mod apply;
mod keep;
pub(super) mod later;
mod note;

use std::collections::HashMap;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use self::apply::Way;
use super::choose::Put;
use super::facts::{Facts, facts_of};
use super::list::{self, OFF, ends_in, sha512_of, without_off};
use super::modrinth::Version;
use super::own::id_of;
use super::{
    Contents, Held, ItemId, Kind, Known, OnBytes, Record, Sha512, Waiting, lock, tab, tabs,
};
use crate::backup::Backups;
use crate::backup::moment::{Moment, reached};
use crate::backup::world::{path_of, resolved};
use crate::exchange::{last, open_list, spot};
use crate::files::handles::{Identity, failed, is_link, locate_directory};
use crate::files::{RelPath, runs_elsewhere};
use crate::friends::Friends;
use crate::http::{Artifact, Hash};
use crate::java::windows_name;
use crate::model::Server;
use crate::packs::{PackNote, players_dir};
use crate::paths::is_file_name;
use crate::store::{read_up_to, write_json, write_through};
use crate::{Error, Result, config};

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

    /// One with a name of one's own, for what stands in for the contents.
    #[doc(hidden)]
    pub fn stand_in(name: &str) -> ChangeId {
        ChangeId(name.to_string())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// One thing that is asked to become of the contents of a server.
#[derive(Debug, Clone)]
pub enum Edit {
    /// A version of Modrinth's is put in.
    Put(Put),
    /// A file of this PC is put in under `name`, in the place of `over` if
    /// that names something. `page` and `curseforge` are what `look_at` told
    /// of where it was downloaded from.
    PutFile {
        from: PathBuf,
        name: String,
        kind: Kind,
        page: Option<String>,
        curseforge: bool,
        over: Option<ItemId>,
        /// What `look_at` found the files to be: if either is another by
        /// now, this is [`Error::Changed`].
        seen: Option<Box<Seen>>,
    },
    On(ItemId),
    Off(ItemId),
    /// To the Recycle Bin.
    Out(ItemId),
    /// The file that was in its place before comes back.
    Back(ItemId),
}

/// What a look found of a file of this PC, before anything was asked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Seen {
    pub sha512: Sha512,
    /// Of the file it is to take the place of.
    pub over: Option<Sha512>,
    /// The version of Modrinth's it is, if it is one.
    pub version: Option<Version>,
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
    /// Where each of those is, as [`Applied::left_at`].
    pub left_at: Vec<ItemId>,
}

/// What came of doing what waited.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Applied {
    pub changed: usize,
    /// What was not done and is given up.
    pub left: Vec<Left>,
    /// Which each of those is about, by the id it has while it is on.
    pub left_at: Vec<ItemId>,
}

/// One thing that was not done, by the name the user knows it by.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Left {
    pub title: String,
    pub why: Why,
}

/// Why something was not done.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Why {
    /// The file is not as it was when this was asked for, or something is in
    /// the place it was to have.
    Changed,
    /// What was fetched for it is not there any more.
    NotHad,
    /// It does not work without something that was left.
    Needs,
    /// It takes away what something else does not work without.
    Needed,
    /// The drive has no Recycle Bin, and nothing is deleted for good unasked.
    NoRecycleBin,
    /// It could not be taken out.
    NotTakenOut,
    /// Its place is none of the server's any more: the server has another
    /// world by now, or takes nothing of that kind since it got another core.
    Elsewhere,
}

/// Sends what is at this place of a server folder to the Recycle Bin.
pub type Bin = Arc<dyn Fn(&Server, &str) -> Result<()> + Send + Sync>;

/// What waits to be done with the contents of one server, and how far it is.
/// It waits; or it is begun, which is written before anything is moved, with
/// the steps that were to do then; or it is done and still to be noted in the
/// record. So the app knows what it did itself, and does not conclude it from
/// what lies in the folder: only a step that was to do when it was begun, and
/// is as it should be after a break, was done by the app.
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
    /// All of it is done as far as it is, and what was done is in the steps
    /// that say so: only the record is still to be written.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    noting: Option<Noting>,
    /// What waits on once that is written, of a change of which only a part was
    /// done. In one file with what was done: neither is ever there without the
    /// other.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    rest: Option<Rest>,
    #[serde(flatten)]
    later: Map<String, Value>,
}

/// What was not done of a change, and waits as one of its own: the record has
/// the other by its name.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Rest {
    change: ChangeId,
    steps: Vec<Step>,
}

/// What is known of a change that is done and not in the record yet.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
struct Noting {
    /// What was not done, for whoever was not told yet.
    #[serde(default)]
    left: Vec<Left>,
    /// The server was on since.
    #[serde(default)]
    ran: bool,
}

impl Next {
    /// Whether it is begun, or done and to be noted: nothing else is asked
    /// of the contents before that is brought to an end.
    fn is_underway(&self) -> bool {
        self.noting.is_some() || self.steps.iter().any(|step| step.begun)
    }

    /// What of it waits to be done: not what is only to be noted.
    fn waits(&self) -> Option<Next> {
        match &self.noting {
            Some(_) => self.after_noting(),
            None => Some(self.clone()),
        }
    }

    /// What waits once what was done is noted.
    fn after_noting(&self) -> Option<Next> {
        let rest = self.rest.clone()?;
        Some(Next {
            schema: SCHEMA,
            change: rest.change,
            undo: self.undo,
            steps: rest.steps,
            earlier: None,
            noting: None,
            rest: None,
            later: self.later.clone(),
        })
    }

    /// The change that whoever is asked about what waits is told.
    fn shown_as(&self) -> &ChangeId {
        self.rest.as_ref().map_or(&self.change, |rest| &rest.change)
    }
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
    /// The project that what is only turned off or on is known as. What
    /// comes carries its own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    project: Option<String>,
    /// It was to do when the change was begun.
    #[serde(default, skip_serializing_if = "is_false")]
    begun: bool,
    /// The app did it.
    #[serde(default, skip_serializing_if = "is_false")]
    done: bool,
    /// The projects that did not work without what this turns off or takes
    /// out, when that was asked for: the user was told of them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    told: Vec<String>,
}

fn is_false(value: &bool) -> bool {
    !value
}

/// A file or folder at a place below the server folder.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct Thing {
    path: String,
    /// `None` of a folder.
    sha512: Option<Sha512>,
    /// Which folder it is: a folder is known by itself, as a file is by its
    /// bytes. It stays the same where the folder is moved to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    id: Option<Identity>,
    /// What is noted of the file.
    #[serde(default)]
    known: Option<Box<Known>>,
    /// The number of its version, if it has one.
    #[serde(default)]
    number: Option<String>,
    /// What a mod or plugin that comes calls itself, as its jar says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    mod_id: Option<String>,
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
#[derive(Clone)]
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
    /// It takes a change back: it brings what was, as it was, and not what
    /// the user chooses now.
    back: bool,
}

#[derive(Clone)]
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
    /// By the app, before a break.
    Done,
    /// It is as it should be, and the app did not do it.
    Already,
    /// It is not done, and nobody is told: what waits is given up.
    GivenUp,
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
                Waiting::Becomes {
                    number: then.number.clone().unwrap_or_else(name),
                    on: !is_off(&then.path),
                }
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

/// How long an exchange of a whole folder waits for a change of the contents
/// that is being written down.
const EXCHANGE_WAIT: std::time::Duration = std::time::Duration::from_secs(2);

/// Held by whoever exchanges the folder of a server as a whole.
pub(crate) type Alone = tokio::sync::OwnedMutexGuard<()>;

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
        // What is asked for is asked of the contents as they are now.
        let since = self.held(id).exchanged.load(Ordering::SeqCst);
        let of = id.to_string();
        let (drafts, fetches) = self
            .blocking(move |contents| contents.drafts(&of, edits))
            .await?;
        self.ask_for_backup(backups, id, &drafts).await?;
        self.fetch(fetches, &on, &cancel).await?;
        let drafts = self
            .blocking(move |contents| contents.identify(drafts))
            .await;
        self.note_and_do(backups, id, drafts, since, false).await
    }

    /// Has each jar that comes say what it calls itself, by which two files
    /// of one mod are told apart from two mods.
    fn identify(&self, mut drafts: Vec<Draft>) -> Vec<Draft> {
        let Ok(cache) = self.cache_dir() else {
            return drafts;
        };
        for draft in &mut drafts {
            let kind = draft.kind;
            let Op::Become(thing) = &mut draft.op else {
                continue;
            };
            let sha512 = thing.sha512.filter(|_| kind != Kind::DataPack);
            let facts = sha512.and_then(|sha512| facts_of(&cache.join(sha512.hex())).ok());
            thing.mod_id = facts.and_then(|facts| id_of(kind, &facts).map(str::to_string));
        }
        drafts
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
        // What is taken back is a change of the contents as they are now.
        let since = held.exchanged.load(Ordering::SeqCst);
        // If it is this very change that was begun, the rest of it is not
        // done first: what the app did of it is noted, the rest is given
        // up, and only what was done is turned back.
        let (of, kept, asked) = (id.to_string(), held.clone(), change.clone());
        let begun = self.blocking(move |contents| {
            let next = contents.read_next_anew(&of, &kept)?;
            let next = next.filter(|next| next.change == asked);
            Ok::<bool, Error>(next.is_some_and(|next| next.is_underway() && next.noting.is_none()))
        });
        if begun.await? {
            self.apply_as(backups, id, Way::GiveUp).await?;
            // What was done of it is in the record before it is turned back.
            // While the record cannot be written this is refused, to be
            // tried again: nothing is told as taken back that is not.
            self.settle(backups, id).await?;
            let (of, kept, asked) = (id.to_string(), held.clone(), change.clone());
            let done = self.blocking(move |contents| {
                let mut memory = lock(&kept.memory);
                last_change(contents.record(&of, &mut memory)).is_some_and(|last| last.id == asked)
            });
            // Nothing of it was done, so nothing is to turn back.
            if !done.await {
                self.tell();
                return Ok(Told::Now);
            }
        } else {
            self.settle(backups, id).await?;
        }
        let (of, kept, asked) = (id.to_string(), held.clone(), change.clone());
        let waits = async {
            reached(Moment::ContentAsked);
            let _changing = held.changing.lock().await;
            // The folder was exchanged as a whole since this was asked: what
            // waits by now, if anything, is of other files.
            if since != held.exchanged.load(Ordering::SeqCst) {
                return Err(Error::Changing(id.to_string()));
            }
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
                    noting: None,
                    rest: None,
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
        self.ask_for_backup(backups, id, &drafts).await?;
        let done = self.note_and_do(backups, id, drafts, since, true).await?;
        Ok(done.told)
    }

    /// How many things wait for the next start of the server.
    pub fn waiting(&self, id: &str) -> usize {
        let held = self.held(id);
        let next = self.read_next(id, &held);
        // What is done and only to be noted waits no more.
        next.and_then(|next| next.waits())
            .map_or(0, |next| next.steps.len())
    }

    /// [`Contents::waiting`], with the change that was asked for last: by it
    /// a question about what waits knows it again.
    pub fn waiting_as(&self, id: &str) -> (usize, Option<ChangeId>) {
        let next = self.read_next(id, &self.held(id));
        let change = next.map(|next| next.shown_as().clone());
        (self.waiting(id), change)
    }

    /// The last change of the server, if it was not on since: asked when a
    /// run of it ends without having come to be on.
    pub fn failed_after(&self, id: &str) -> Option<ChangeId> {
        let held = self.held(id);
        // Also one that is done and could not be written into the record.
        self.note_if_free(id, &held);
        let mut memory = lock(&held.memory);
        let last = last_change(self.record(id, &mut memory))?;
        (!last.ran).then_some(last.id)
    }

    /// The server is on, in a run that began when `change` was its last
    /// change: that one did not keep it from starting. Of another change by
    /// now, this says nothing.
    pub fn ran(&self, id: &str, change: &ChangeId) {
        let held = self.held(id);
        self.note_if_free(id, &held);
        {
            let mut memory = lock(&held.memory);
            let record = self.record(id, &mut memory);
            let last = last_change(record).filter(|last| last.id == *change && !last.ran);
            let Some(mut last) = last else {
                return;
            };
            last.ran = true;
            record.last_change = serde_json::to_value(last).ok();
        }
        if self.save(id, &held) {
            return;
        }
        // The record cannot be written: it is said where the change is kept
        // until then.
        let Ok(_changing) = held.changing.try_lock() else {
            return;
        };
        let next = self.read_next_anew(id, &held).ok().flatten();
        if let Some(mut next) = next.filter(|next| next.change == *change)
            && let Some(noting) = &mut next.noting
        {
            noting.ran = true;
            let _ = self.write_next(id, &held, Some(&next));
        }
    }

    /// Gives up what waits for the server, so that it starts as it is. Of a
    /// change that was begun, what is done of it is noted first, and only
    /// the rest is given up: for that the server has to be off.
    pub async fn drop_waiting(self: &Arc<Self>, backups: &Arc<Backups>, id: &str) -> Result<()> {
        let held = self.held(id);
        let (of, kept) = (id.to_string(), held.clone());
        let underway = {
            let _changing = held.changing.lock().await;
            self.blocking(move |contents| {
                let next = contents.read_next_anew(&of, &kept)?;
                let underway = next.is_some_and(|next| next.is_underway());
                if !underway {
                    contents.write_next(&of, &kept, None)?;
                }
                Ok::<bool, Error>(underway)
            })
            .await?
        };
        if underway {
            self.apply_as(backups, id, Way::GiveUp).await?;
        }
        self.tell();
        Ok(())
    }

    /// Keeps the contents of the server from being changed until what this
    /// gives is let go of, for whoever exchanges its folder as a whole, and
    /// says that it is exchanged from now on: what was asked of its contents
    /// before, and is still being fetched or waits for this, was asked of
    /// other files and is not done. [`Error::Changing`] if they are still
    /// being changed after a while.
    pub(crate) fn alone_for_exchange(&self, id: &str) -> Result<Alone> {
        let alone = self.alone_in_time(id)?;
        self.is_exchanged(id);
        Ok(alone)
    }

    /// Says that the folder is exchanged from now on, see
    /// [`Self::alone_for_exchange`].
    pub(crate) fn is_exchanged(&self, id: &str) {
        self.held(id).exchanged.fetch_add(1, Ordering::SeqCst);
    }

    fn alone_in_time(&self, id: &str) -> Result<Alone> {
        let held = self.held(id);
        let end = std::time::Instant::now() + EXCHANGE_WAIT;
        loop {
            match held.changing.clone().try_lock_owned() {
                Ok(alone) => return Ok(alone),
                Err(_) if std::time::Instant::now() < end => {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                Err(_) => return Err(Error::Changing(id.to_string())),
            }
        }
    }

    /// Keeps the contents of the server from being changed for a backup that is
    /// put back, and tells whether what waits goes with that: it was asked of the
    /// folder there is. If only worlds are put back that is so only if data packs
    /// are of it. [`Error::ContentWaits`] unless it is the change `gives_up`, as
    /// with [`Self::hold_for_exchange`]; what is done and only to be noted goes
    /// unasked.
    pub(crate) fn hold_for_restore(
        &self,
        id: &str,
        only_worlds: bool,
        gives_up: Option<&ChangeId>,
    ) -> Result<(Alone, bool)> {
        let alone = self.alone_in_time(id)?;
        let next = self.read_next_anew(id, &self.held(id))?;
        let is_of_it = |next: &Next| {
            let waits = next.waits();
            let steps = &waits.as_ref().unwrap_or(next).steps;
            !only_worlds || steps.iter().any(|step| step.kind == Kind::DataPack)
        };
        match next.filter(is_of_it) {
            Some(next) if next.waits().is_some() && gives_up != Some(next.shown_as()) => {
                Err(Error::ContentWaits(id.to_string()))
            }
            next => Ok((alone, next.is_some())),
        }
    }

    /// [`Self::alone_for_exchange`] for an exchange that is not done over
    /// what waits for the next start: [`Error::ContentWaits`] if something
    /// waits to be done with the contents or is not brought to its end, unless
    /// that is the change `gives_up`, which goes with the exchange: see
    /// [`Begun::with_list`]. What cannot be read says neither, and fails.
    ///
    /// [`Begun::with_list`]: crate::exchange::Begun::with_list
    pub(crate) fn hold_for_exchange(&self, id: &str, gives_up: Option<&ChangeId>) -> Result<Alone> {
        let alone = self.refuse_waiting(id, gives_up)?;
        self.is_exchanged(id);
        Ok(alone)
    }

    /// Fails as [`Self::hold_for_exchange`] does, and says nothing of an
    /// exchange: for whoever only asks whether there could be one.
    pub(crate) fn refuse_waiting(&self, id: &str, gives_up: Option<&ChangeId>) -> Result<Alone> {
        let held = self.held(id);
        let alone = held.changing.clone().try_lock_owned();
        let alone = alone.map_err(|_| Error::Changing(id.to_string()))?;
        match self.read_next_anew(id, &held)? {
            Some(next) if gives_up != Some(next.shown_as()) => {
                Err(Error::ContentWaits(id.to_string()))
            }
            _ => Ok(alone),
        }
    }

    /// Notes what the app did of a change that was begun and broken off. The
    /// rest of it waits as if it had not been begun, to go with the exchange,
    /// or to stay if that fails. For whoever holds the contents for an
    /// exchange, with the server off and kept so.
    pub(crate) fn end_begun(&self, backups: &Backups, id: &str) -> Result<()> {
        let held = self.held(id);
        let begun = || Ok(self.read_next_anew(id, &held)?.filter(Next::is_underway));
        let Some(next) = begun()? else {
            return Ok(());
        };
        if next.noting.is_some() {
            self.note_again(id, &held, &next);
        } else {
            self.store.with_server(id, |server| {
                self.apply_to(backups, id, &held, server, Way::KeepRest)
            })?;
        }
        // It could not be noted: not over that.
        match begun()? {
            Some(_) => Err(Error::ContentWaits(id.to_string())),
            None => Ok(()),
        }
    }

    /// Has what waits read anew: the folder was exchanged, or was to be, and
    /// what waited may have gone with it.
    pub(crate) fn look_anew(&self, id: &str) {
        *lock(&self.held(id).next) = None;
        self.tell();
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
        // A look is a time to try again to note what is done.
        self.note_if_free(id, &held);
        let next = self.read_next(id, &held);
        let steps = next.and_then(|next| next.waits()).map(|next| next.steps);
        let steps = steps.iter().flatten();
        steps
            .filter_map(|step| Some((key(&step.was.as_ref()?.path), step.waiting())))
            .collect()
    }

    /// The steps that wait, not those that are only to be noted.
    pub(super) fn waiting_steps(&self, id: &str) -> Vec<Step> {
        let held = self.held(id);
        let next = self.read_next(id, &held);
        let next = next.and_then(|next| next.waits());
        next.map_or_else(Vec::new, |next| next.steps)
    }

    /// The projects of what waits to be put in of this kind.
    pub(crate) fn coming(&self, id: &str, kind: Kind) -> Vec<String> {
        let held = self.held(id);
        let next = self.read_next(id, &held);
        let steps = next.and_then(|next| next.waits()).map(|next| next.steps);
        let steps = steps.into_iter().flatten();
        steps
            .filter(|step| step.kind == kind)
            .filter_map(|step| step.then?.known?.project)
            .collect()
    }

    /// The title of what waits to be put in as one of these kinds and is of
    /// the same project or calls itself the same.
    pub(super) fn coming_as(
        &self,
        id: &str,
        kinds: &[Kind],
        facts: &Facts,
        project: Option<&str>,
    ) -> Option<String> {
        let held = self.held(id);
        let next = self.read_next(id, &held);
        let steps = next.and_then(|next| next.waits())?.steps;
        let found = steps.into_iter().find(|step| {
            // Not one that is only turned off or on.
            let Some(then) = step.then.as_ref().filter(|_| !step.is_renamed()) else {
                return false;
            };
            let of = then
                .known
                .as_ref()
                .and_then(|known| known.project.as_deref());
            let calls = then.mod_id.as_deref().zip(id_of(step.kind, facts));
            kinds.contains(&step.kind)
                && (project.is_some() && of == project
                    || calls.is_some_and(|(a, b)| a.eq_ignore_ascii_case(b)))
        });
        found.map(|step| step.title)
    }

    /// Removes what waits for a server that is no longer listed, and the
    /// files that the app kept of it.
    pub(super) fn forget_changes(&self, id: &str) {
        if let Some(file) = self.next_file(id) {
            let _ = std::fs::remove_file(file);
        }
        // Only the files the app put there, by the names it gives them, and
        // through no link: either folder goes if nothing else is in it.
        let old = self.old_dir(id);
        if let Some(old) = old.filter(|old| keep::is_plain(old, keep::OLD_DEPTH)) {
            for file in keep::own_files(&old, keep::Place::Kept) {
                let _ = std::fs::remove_file(file);
            }
            let _ = std::fs::remove_dir(&old);
            let _ = old.parent().map(std::fs::remove_dir);
        }
    }

    /// Fails while something else is exchanged in the folder of the server,
    /// or was when the app ended.
    async fn refuse_exchanged(self: &Arc<Self>, backups: &Arc<Backups>, id: &str) -> Result<()> {
        let (keeper, of) = (backups.clone(), id.to_string());
        let unfinished =
            self.blocking(move |_| keeper.exchanges(&of) || keeper.restore_unfinished(&of));
        if unfinished.await {
            return Err(Error::Changing(id.to_string()));
        }
        // Not by what is noted of another modpack than the folder has.
        let (keeper, of) = (backups.clone(), id.to_string());
        self.blocking(move |_| keeper.settle_pack(&of)).await
    }

    /// Brings to an end what was begun, or is done and only to be noted,
    /// before anything else is asked of the contents, and tells what was
    /// left of it. What only waits is not touched. A record that cannot be
    /// written is an error here, and so is a server that is on while a
    /// change of it was begun.
    async fn settle(self: &Arc<Self>, backups: &Arc<Backups>, id: &str) -> Result<Vec<Left>> {
        let held = self.held(id);
        let (of, kept) = (id.to_string(), held.clone());
        let next = self.blocking(move |contents| contents.read_next_anew(&of, &kept));
        let Some(next) = next.await?.filter(|next| next.is_underway()) else {
            return Ok(Vec::new());
        };
        if next.noting.is_some() {
            let _changing = held.changing.lock().await;
            let (of, kept) = (id.to_string(), held.clone());
            self.blocking(move |contents| contents.note_what_waits(&of, &kept))
                .await?;
            self.tell();
            return Ok(Vec::new());
        }
        let applied = self.apply_what_waits(backups, id).await?;
        Ok(applied.left)
    }

    /// Writes the drafts down with what waits, and does it if the server is
    /// off.
    async fn note_and_do(
        self: &Arc<Self>,
        backups: &Arc<Backups>,
        id: &str,
        drafts: Vec<Draft>,
        since: u64,
        undo: bool,
    ) -> Result<Done> {
        // What was begun before is brought to an end first.
        let mut left = self.settle(backups, id).await?;
        let held = self.held(id);
        let change = ChangeId::new();
        let noted = {
            let _changing = held.changing.lock().await;
            // The folder was exchanged as a whole since this was begun, as
            // by an update of its modpack: it was asked of other files.
            if since != held.exchanged.load(Ordering::SeqCst) {
                return Err(Error::Changing(id.to_string()));
            }
            let (of, kept, change) = (id.to_string(), held.clone(), change.clone());
            self.blocking(move |contents| contents.note(&of, &kept, drafts, change, undo))
                .await?
        };
        self.tell();
        let mut done = |told, applied: Applied| {
            left.extend(applied.left);
            Done {
                change: change.clone(),
                told,
                left: std::mem::take(&mut left),
                left_at: applied.left_at,
            }
        };
        if noted.waits == 0 {
            return Ok(done(Told::Now, Applied::default()));
        }
        let (keeper, of) = (backups.clone(), id.to_string());
        let off = self.blocking(move |contents| {
            let off = |server: &Server| {
                Ok(!keeper.supervisor.in_use(server) && !runs_elsewhere(&server.dir))
            };
            contents.store.with_server(&of, off).unwrap_or(false)
        });
        if !off.await {
            return Ok(done(Told::AtNextStart, Applied::default()));
        }
        match self.apply_what_waits(backups, id).await {
            Ok(applied) => Ok(done(Told::Now, applied)),
            // It was started just now, and is changed before the next start.
            Err(Error::AlreadyRunning(_) | Error::RunsElsewhere(_)) => {
                Ok(done(Told::AtNextStart, Applied::default()))
            }
            Err(error) => {
                // The folder is as it was, and the user is told why: nothing
                // of what was asked for stays to be tried at a start.
                let _changing = held.changing.lock().await;
                let (of, kept) = (id.to_string(), held.clone());
                let before = noted.before;
                let put_back = self.blocking(move |contents| {
                    // Not where something of it is done by now: that is
                    // known by what is written down, and stays.
                    let now = contents.read_next_anew(&of, &kept)?;
                    if now.is_some_and(|now| now.is_underway()) {
                        return Ok(());
                    }
                    contents.write_next(&of, &kept, before.as_ref())
                });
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
                            id: None,
                            number: before.number.clone(),
                            known: before.known.clone(),
                            mod_id: None,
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
                        if let Some(terrain) = put.terrain {
                            (known.terrain, known.terrain_told) = (terrain, true);
                        }
                        let thing = Thing {
                            path: file.name.clone(),
                            sha512: Some(file.sha512),
                            id: None,
                            number: Some(put.version.number.clone()),
                            known: Some(Box::new(known)),
                            mod_id: None,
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
                        curseforge,
                        over,
                        seen,
                    } => {
                        let sha512 = sha512_of(&from).map_err(|error| failed(&from, error))?;
                        // What goes in is the file that was looked at.
                        if seen.as_ref().is_some_and(|seen| seen.sha512 != sha512) {
                            return Err(Error::Changed { name });
                        }
                        let mut known = Known::new(0, 0, sha512);
                        let version = seen.as_ref().and_then(|seen| seen.version.as_ref());
                        if let Some(version) = version {
                            known.take(version);
                        }
                        let number = version.map(|version| version.number.clone());
                        known.page = page;
                        known.curseforge = curseforge;
                        let thing = Thing {
                            path: name.clone(),
                            sha512: Some(sha512),
                            id: None,
                            number,
                            known: Some(Box::new(known)),
                            mod_id: None,
                        };
                        fetches.push(Fetch::Copy(from, sha512));
                        let draft =
                            found.put(self, id, &held, server, kind, name, thing, over.as_ref())?;
                        // Nor does another give way than the one that was named.
                        let named = seen.and_then(|seen| seen.over);
                        let there = draft.was.as_ref().and_then(|was| was.sha512);
                        if let Some(was) = &draft.was
                            && named.is_some_and(|named| there != Some(named))
                        {
                            let name = last(&was.path).to_string();
                            return Err(Error::Changed { name });
                        }
                        draft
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
                    Some(then) => find(&root, then)? == Found::Is,
                    None => match &part.was {
                        Some(was) => find(&root, was)? == Found::Missing,
                        None => true,
                    },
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
                // What was only turned off or on is turned back, whatever
                // waits to become of it meanwhile.
                let turn = part.was.as_ref().zip(part.then.as_ref());
                let turn = turn.filter(|(was, then)| {
                    let on = !is_off(&was.path);
                    let back = turned(&then.path, then.sha512.is_none(), on);
                    part.is_renamed() && key(&back) == key(&was.path)
                });
                let op = match (turn, part.was.clone()) {
                    (Some((was, _)), _) if is_off(&was.path) => Op::Off,
                    (Some(_), _) => Op::On,
                    (None, Some(then)) => Op::Become(then),
                    (None, None) => Op::Out,
                };
                // What comes back is of the kind in whose folder it was.
                let kind = part.was.as_ref().and_then(kind_at);
                drafts.push(Draft {
                    kind: kind.unwrap_or(part.kind),
                    title: part.title.clone(),
                    was,
                    op,
                    over: false,
                    project: None,
                    back: true,
                });
            }
            Ok(drafts)
        })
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
        // Nothing is added to what is begun or done.
        if before.as_ref().is_some_and(|before| before.is_underway()) {
            return Err(Error::Changing(id.to_string()));
        }
        let mut next = before.clone().unwrap_or_else(|| Next {
            schema: SCHEMA,
            change: change.clone(),
            undo,
            steps: Vec::new(),
            earlier: None,
            noting: None,
            rest: None,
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
        let (root, now) = self.store.with_server(id, |server| {
            let root = resolved(&server.dir)?;
            Ok((root, self.there_now(id, held, server)))
        })?;
        // As the window showed it, when this was asked for.
        let shown = before.as_ref().map_or(&[][..], |before| &before.steps);
        let shown = later::after(&now, shown);
        let gone = |at: &str| is_gone(&root, at);
        let mut touched = Vec::new();
        // The steps that this very request makes.
        let mut made = Vec::new();
        for draft in drafts {
            touched.push(merge(&mut next.steps, draft, &gone, &mut made)?);
        }
        // What was asked is to have this very file there, which was chosen
        // first. Another is there by now: that is chosen anew.
        for at in &touched {
            let step = &next.steps[*at];
            if let Some(was) = step.was.as_ref().filter(|_| step.is_nothing())
                && was.sha512.is_some()
                && find(&root, was)? == Found::Other
            {
                let name = last(&was.path).to_string();
                return Err(Error::Changed { name });
            }
        }
        for at in &touched {
            let step = &mut next.steps[*at];
            if let Some((_, project)) = later::taken_away(step, &now) {
                for (needer, _) in later::needers(&shown, &project) {
                    if !step.told.iter().any(|told| told == needer) {
                        step.told.push(needer.to_string());
                    }
                }
            }
        }
        // Nothing is written down that would not be read again: all that
        // waits would be set aside with it.
        for at in &touched {
            let step = &next.steps[*at];
            if !step.is_nothing() && !is_sound(step) {
                let thing = step.then.as_ref().or(step.was.as_ref());
                let name = thing.map_or(step.title.as_str(), |thing| last(&thing.path));
                return Err(Error::BadName(name.to_string()));
            }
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
        // At most half of what is read again: it grows while it is done,
        // by what was begun, what was done and what was left, and has to be
        // written then.
        let size = serde_json::to_vec_pretty(&next).map_or(u64::MAX, |bytes| bytes.len() as u64);
        if waits > 0 && size > MAX_NEXT / 2 {
            let file = self.next_file(id);
            let file = file.ok_or_else(|| Error::BadName(id.to_string()))?;
            return Err(failed(&file, ErrorKind::FileTooLarge.into()));
        }
        self.write_next(id, held, (waits > 0).then_some(&next))?;
        reached(Moment::ContentWaits);
        Ok(Noted { before, waits })
    }

    /// Whether anything would wait with the drafts written down as `note`
    /// does it. Writes nothing. What cannot be told counts as waiting.
    fn leaves_waiting(&self, id: &str, held: &Held, drafts: Vec<Draft>) -> bool {
        let Ok(before) = self.read_next_anew(id, held) else {
            return true;
        };
        if before.as_ref().is_some_and(|before| before.is_underway()) {
            return true;
        }
        let Ok(root) = self.store.with_server(id, |server| resolved(&server.dir)) else {
            return true;
        };
        let mut steps = before.map_or_else(Vec::new, |before| before.steps);
        let gone = |at: &str| is_gone(&root, at);
        let mut made = Vec::new();
        for draft in drafts {
            if merge(&mut steps, draft, &gone, &mut made).is_err() {
                return true;
            }
        }
        steps.iter().any(|step| !step.is_nothing())
    }

    fn next_file(&self, id: &str) -> Option<PathBuf> {
        let name = format!("{id}.next.json");
        is_file_name(&name).then(|| self.state.join("content").join(name))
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
    /// error: it is there, and says what nobody may guess. What is aside for an
    /// exchange waits still until that is over, see [`open_list`].
    fn read_next_anew(&self, id: &str, held: &Held) -> Result<Option<Next>> {
        let Some(file) = self.next_file(id) else {
            return Ok(None);
        };
        let mut known = lock(&held.next);
        let mut read = read_up_to(&file, MAX_NEXT);
        let is_gone = |read: &std::io::Result<Vec<u8>>| matches!(read, Err(error) if error.kind() == ErrorKind::NotFound);
        if is_gone(&read)
            && let Some(aside) = open_list(&self.state, id)?
        {
            // Not kept: it is over at some moment of the exchange.
            *known = None;
            match read_up_to(&aside, MAX_NEXT) {
                Ok(bytes) => return Ok(serde_json::from_slice(&bytes).ok()),
                Err(error) if error.kind() == ErrorKind::NotFound => {}
                Err(error) => return Err(failed(&aside, error)),
            }
        }
        // It can have come back between the two looks.
        if is_gone(&read) {
            read = read_up_to(&file, MAX_NEXT);
        }
        let read = match read {
            Ok(bytes) => Some(bytes),
            Err(error) if error.kind() == ErrorKind::NotFound => {
                *known = Some(None);
                return Ok(None);
            }
            Err(error) if error.kind() == ErrorKind::FileTooLarge => None,
            Err(error) => return Err(failed(&file, error)),
        };
        let next: Option<Next> = read.and_then(|bytes| serde_json::from_slice(&bytes).ok());
        let next = next.filter(|next| {
            let earlier = next.earlier.iter().flat_map(|earlier| &earlier.steps);
            let rest = next.rest.iter().flat_map(|rest| &rest.steps);
            let all = next.steps.iter().chain(earlier).chain(rest);
            next.schema == SCHEMA && all.into_iter().all(is_sound)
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
        *known = Some(next.clone());
        Ok(next)
    }

    /// Writes down what waits, or that nothing does.
    fn write_next(&self, id: &str, held: &Held, next: Option<&Next>) -> Result<()> {
        let file = self
            .next_file(id)
            .ok_or_else(|| Error::BadName(id.to_string()))?;
        let mut known = lock(&held.next);
        // What is aside comes back, or goes, with the exchange it is aside for.
        if matches!(open_list(&self.state, id), Ok(Some(_))) {
            return Err(Error::RestoreUnfinished(id.to_string()));
        }
        match next {
            Some(next) => {
                let folder = file.parent().unwrap_or(&file);
                std::fs::create_dir_all(folder).map_err(|error| failed(folder, error))?;
                let bytes = serde_json::to_vec_pretty(next).map_err(|source| Error::Json {
                    path: file.clone(),
                    source,
                })?;
                // Never more than is read again: all that waits would be
                // set aside with it.
                if bytes.len() as u64 > MAX_NEXT {
                    return Err(failed(&file, ErrorKind::FileTooLarge.into()));
                }
                // Read anew if it cannot be told what is there.
                *known = None;
                write_through(&file, &bytes)?;
            }
            None => match std::fs::remove_file(&file) {
                Err(error) if error.kind() != ErrorKind::NotFound => {
                    return Err(failed(&file, error));
                }
                _ => {}
            },
        }
        *known = Some(next.cloned());
        Ok(())
    }
}

/// Whether nothing is at this place of the server folder `root` now. Not
/// where nobody can tell.
fn is_gone(root: &Path, at: &str) -> bool {
    spot(root, at).is_ok_and(|found| !found.is_there)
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

/// Whether every place of a step is one that contents have: by what is
/// written down nothing else of a server is ever moved or taken out. What is
/// to be is in the folder of the kind of the step. What was there may be in
/// that of another kind whose files end the same: a jar can be a mod and a
/// plugin, and one is put in over the other.
fn is_sound(step: &Step) -> bool {
    let was = step.was.as_ref().is_none_or(|was| {
        let kinds = [Kind::Mod, Kind::Plugin, Kind::DataPack].into_iter();
        let mut alike = kinds.filter(|kind| ending(*kind) == ending(step.kind));
        alike.any(|kind| is_content(kind, was))
    });
    let then = step.then.as_ref();
    was && then.is_none_or(|then| is_content(step.kind, then))
}

/// The kind in whose folder the thing is.
fn kind_at(thing: &Thing) -> Option<Kind> {
    let kinds = [Kind::Mod, Kind::Plugin, Kind::DataPack].into_iter();
    kinds.into_iter().find(|kind| is_content(*kind, thing))
}

/// Has a step that waited already go by the file as the user chose it now,
/// `chosen`, where the new choice names it. Where it names none, the file
/// that was chosen first stays the one that gives way, by its place and
/// hash: another that is there by now was not chosen by anyone. Only one
/// that `gone` says is there no more makes `was` nothing.
///
/// Never for a step that was made just now: that one keeps what the user
/// chose, whatever lies there since.
fn renew(step: &mut Step, chosen: Option<&Thing>, gone: &dyn Fn(&str) -> bool) {
    let Some(had) = step.was.as_ref().and_then(|was| was.sha512) else {
        return;
    };
    let now = match chosen {
        Some(chosen) => Some(chosen.sha512),
        None => {
            let gone = step.was.as_ref().is_some_and(|was| gone(&was.path));
            gone.then_some(None)
        }
    };
    let was_renamed = step.is_renamed();
    match now {
        Some(Some(now)) if now != had => {
            // It is the file itself that waits to go to another name.
            if was_renamed && let Some(then) = &mut step.then {
                then.sha512 = Some(now);
            }
            if let Some(was) = &mut step.was {
                (was.sha512, was.known) = (Some(now), None);
            }
        }
        Some(None) => {
            step.was = None;
            if was_renamed {
                step.then = None;
            }
        }
        _ => {}
    }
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
        // A folder is known by which folder it is.
        let id = match entry.folder {
            true => {
                let folder = path_of(&self.root, &entry.path);
                let found = locate_directory(&folder).map_err(|error| failed(&folder, error))?;
                Some(found.0)
            }
            false => None,
        };
        Ok(Thing {
            path: entry.path.clone(),
            sha512,
            id,
            known: None,
            number: None,
            mod_id: None,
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
            back: false,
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
                back: false,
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

/// Takes a draft into the steps, and tells where it is. A step that waits
/// for a file which `gone` says is there no more goes by that.
fn merge(
    steps: &mut Vec<Step>,
    draft: Draft,
    gone: &dyn Fn(&str) -> bool,
    made: &mut Vec<usize>,
) -> Result<usize> {
    let place = draft.was.as_ref().map(|was| key(&was.path));
    let coming = match &draft.op {
        Op::Become(thing) => Some(key(&thing.path)),
        _ => None,
    };
    // Two files of one mod or project are never both put in: what waits of
    // it already gives way, whatever this one is to take the place of.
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
            if !made.contains(&waiting) {
                renew(
                    step,
                    draft.was.as_ref().filter(|_| own == Some(waiting)),
                    gone,
                );
            }
            let mut thing = thing.clone();
            // What the user puts in is off or on as the one that gives way
            // was to be.
            if let Some(then) = step.then.as_ref().filter(|_| !draft.back) {
                thing.path = turned(&thing.path, false, !is_off(&then.path));
            }
            (step.kind, step.then) = (draft.kind, Some(thing));
            step.title = draft.title;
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
            // One that this request made itself keeps the file of the
            // moment of the choice.
            if !made.contains(&at) {
                renew(step, None, gone);
            }
            (step.kind, step.then) = (draft.kind, Some(thing.clone()));
            step.title = draft.title;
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
    let waited = at.is_some();
    let at = at.unwrap_or_else(|| {
        steps.push(Step {
            kind: draft.kind,
            title: draft.title.clone(),
            was: draft.was.clone(),
            // As it is.
            then: draft.was.clone(),
            project: None,
            begun: false,
            done: false,
            told: Vec::new(),
        });
        steps.len() - 1
    });
    let step = &mut steps[at];
    // One that was made just now, by this draft or an earlier one of the
    // same request, keeps the file as the user chose it.
    if !waited {
        made.push(at);
    } else if !made.contains(&at) {
        renew(step, draft.was.as_ref(), gone);
    }
    // What it would be without this: what waits, or what is there.
    let now = step.then.clone().or_else(|| step.was.clone());
    let comes = matches!(draft.op, Op::Become(_));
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
    // A file that comes is of the kind it is put in as.
    if comes {
        step.kind = draft.kind;
    }
    if draft.project.is_some() {
        step.project = draft.project;
    }
    step.title = draft.title;
    Ok(at)
}

/// The step by which a file of the same project as `thing`, or one that
/// calls itself the same, waits to be put in, of the same kind.
fn waits_of(steps: &[Step], kind: Kind, thing: &Thing) -> Option<usize> {
    steps.iter().position(|step| {
        let then = step.then.as_ref();
        step.kind == kind && then.is_some_and(|then| is_same_mod(then, thing))
    })
}

/// Whether a server takes the two for one: by the project of Modrinth's, or
/// by what each calls itself.
fn is_same_mod(a: &Thing, b: &Thing) -> bool {
    let project = |thing: &Thing| thing.known.as_ref().and_then(|known| known.project.clone());
    let same_project = project(a).is_some_and(|a| project(b) == Some(a));
    let names = a.mod_id.as_ref().zip(b.mod_id.as_ref());
    same_project || names.is_some_and(|(a, b)| a.eq_ignore_ascii_case(b))
}

/// What is at the place of `thing` in the folder `root`. What cannot be
/// looked at or read just now is an error: it may well be the very thing.
fn find(root: &Path, thing: &Thing) -> Result<Found> {
    let found = match spot(root, &thing.path) {
        Ok(found) => found,
        // A link, or a file, where a folder was.
        Err(Error::Link { .. } | Error::Exists { .. }) => return Ok(Found::Other),
        Err(error) => return Err(error),
    };
    if !found.is_there {
        return Ok(Found::Missing);
    }
    let path = path_of(root, &thing.path);
    let unread = |error: std::io::Error| match error.kind() {
        ErrorKind::NotFound => Ok(Found::Missing),
        _ => Err(failed(&path, error)),
    };
    let meta = match std::fs::symlink_metadata(&path) {
        Ok(meta) => meta,
        Err(error) => return unread(error),
    };
    if is_link(&meta) || meta.is_dir() != thing.sha512.is_none() {
        return Ok(Found::Other);
    }
    let is_it = match thing.sha512 {
        // The very folder, and not another of its name.
        None => match locate_directory(&path) {
            Ok(found) => thing.id == Some(found.0),
            Err(error) => return unread(error),
        },
        Some(sha512) => match sha512_of(&path) {
            Ok(found) => found == sha512,
            Err(error) => return unread(error),
        },
    };
    Ok(match is_it {
        true => Found::Is,
        false => Found::Other,
    })
}

/// Takes along to the copy of a server what is noted of its contents and
/// what waits for it, with the kept files that what waits is to bring back.
/// Nothing else that was kept is copied, so nothing else of the copy goes
/// back to a file of before.
///
/// A kept file that cannot be looked at or copied is an error, as with any
/// other file of the server; what is to come from the cache may be missing.
/// What waits for a folder is the copy's only as of its own folder: it is
/// taken along if the folder of the server is still the one that was chosen,
/// and names the folder of the copy then. A change that is begun or only to
/// be noted is the doing of the server it was begun in, and is not taken
/// along.
pub(crate) fn copy_notes(state: &Path, from: &Copied, to: &Copied) -> Result<()> {
    let content = state.join("content");
    let file = |id: &str, ending: &str| {
        let name = format!("{id}{ending}");
        is_file_name(&name).then(|| content.join(name))
    };
    let record = file(from.id, ".json").zip(file(to.id, ".json"));
    if let Some((had, new)) = record {
        match crate::store::read_json::<Record>(&had) {
            Ok(Some(mut record)) => {
                record.last_change = None;
                for known in record.files.values_mut() {
                    known.before = None;
                }
                copy_pack_file(state, &record, from.id, to.id);
                write_json(&new, &record)?;
            }
            Ok(None) => {}
            // What the server itself begins anew is nothing to take along.
            Err(Error::Json { .. }) => {}
            Err(error) => return Err(error),
        }
    }
    let files = file(from.id, ".next.json").zip(file(to.id, ".next.json"));
    let Some((had, new)) = files else {
        return Ok(());
    };
    let bytes = match read_up_to(&had, MAX_NEXT) {
        Ok(bytes) => bytes,
        Err(error) if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::FileTooLarge) => {
            return Ok(());
        }
        Err(error) => return Err(failed(&had, error)),
    };
    let next: Option<Next> = serde_json::from_slice(&bytes).ok();
    let next = next.filter(|next| next.schema == SCHEMA && !next.is_underway());
    let Some(mut next) = next else {
        return Ok(());
    };
    // A folder is known by which folder it is, and the copy has its own.
    let own_folder = |step: &mut Step| {
        let Some(was) = step.was.as_ref().filter(|was| was.sha512.is_none()) else {
            return true;
        };
        let at = |dir: &Path| locate_directory(&path_of(dir, &was.path)).ok();
        let (theirs, ours) = (at(from.dir), at(to.dir));
        let (Some(chosen), Some(theirs), Some(ours)) = (was.id, theirs, ours) else {
            return false;
        };
        if chosen != theirs.0 {
            return false;
        }
        let things = step.was.iter_mut().chain(step.then.iter_mut());
        for thing in things.filter(|thing| thing.sha512.is_none()) {
            thing.id = Some(ours.0);
        }
        true
    };
    next.steps.retain_mut(own_folder);
    if let Some(earlier) = &mut next.earlier {
        earlier.steps.retain_mut(own_folder);
    }
    if next.steps.is_empty() {
        return Ok(());
    }
    let earlier = next.earlier.iter().flat_map(|earlier| &earlier.steps);
    let comes = next.steps.iter().chain(earlier);
    let comes = comes.filter_map(|step| step.then.as_ref()?.sha512);
    let comes: std::collections::HashSet<Sha512> = comes.collect();
    let old = |id: &str| is_file_name(id).then(|| content.join(id).join("old"));
    if let Some((kept, takes)) = old(from.id).zip(old(to.id))
        && !comes.is_empty()
    {
        let link = |at: &Path| Error::Link {
            name: crate::exchange::name_of(at),
        };
        // Where nothing was ever kept, all of it comes from the cache.
        let is_there = match std::fs::symlink_metadata(&kept) {
            Ok(_) => true,
            Err(error) if error.kind() == ErrorKind::NotFound => false,
            Err(error) => return Err(failed(&kept, error)),
        };
        if is_there && !keep::is_plain(&kept, keep::OLD_DEPTH) {
            return Err(link(&kept));
        }
        for sha512 in comes.iter().filter(|_| is_there) {
            let had = kept.join(sha512.hex());
            match std::fs::symlink_metadata(&had) {
                Ok(meta) if meta.is_file() && !is_link(&meta) => {}
                Ok(_) => return Err(link(&had)),
                // Not kept: it is in the cache, or nowhere.
                Err(error) if error.kind() == ErrorKind::NotFound => continue,
                Err(error) => return Err(failed(&had, error)),
            }
            std::fs::create_dir_all(&takes).map_err(|error| failed(&takes, error))?;
            keep::copy_checked(&had, &takes.join(sha512.hex()), sha512, None)?;
        }
    }
    write_json(&new, &next)
}

/// Takes along the copy of the file of the server's modpack that is kept among
/// the records, if one is: friends of the copy are sent it too. It is the same
/// file by a second name, where the drive has those: nothing ever writes into
/// it, and it is there until the last name goes. Without it they only take no
/// settings from it.
fn copy_pack_file(state: &Path, record: &Record, from: &str, to: &str) {
    let pack = record.pack.clone();
    let pack: Option<PackNote> = pack.and_then(|pack| serde_json::from_value(pack).ok());
    let Some(sha512) = pack.and_then(|pack| pack.players?.sha512) else {
        return;
    };
    if !is_file_name(from) || !is_file_name(to) {
        return;
    }
    let had = players_dir(state, from).join(sha512.hex());
    let takes = players_dir(state, to);
    if std::fs::symlink_metadata(&had).is_ok_and(|meta| meta.is_file() && !is_link(&meta)) {
        let copied = std::fs::create_dir_all(&takes).and_then(|()| {
            let to = takes.join(sha512.hex());
            std::fs::hard_link(&had, &to).or_else(|_| std::fs::copy(&had, &to).map(drop))
        });
        if let Err(error) = copied {
            tracing::warn!("the copy of a modpack did not go along: {:?}", error.kind());
        }
    }
}

/// A server that is copied, or the copy of it before it is listed.
pub(crate) struct Copied<'a> {
    pub(crate) id: &'a str,
    /// Its folder, where it is now.
    pub(crate) dir: &'a Path,
}

/// Which folder is at `folder`, as it is written down for a data pack that
/// is one. For tests that write down what waits by hand.
#[doc(hidden)]
pub fn folder_id(folder: &Path) -> Option<(u32, u64, u64)> {
    locate_directory(folder).ok().map(|found| found.0)
}

/// Removes what was taken along for a copy that did not come to be.
pub(crate) fn drop_notes(state: &Path, of: &str) {
    if !is_file_name(of) {
        return;
    }
    let content = state.join("content");
    for ending in [".json", ".next.json"] {
        let _ = std::fs::remove_file(content.join(format!("{of}{ending}")));
    }
    let _ = std::fs::remove_dir_all(content.join(of));
    // With the copy of its modpack's file, if one was made.
    let _ = Friends::at(state).discard(of);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::content::modrinth::Modrinth;
    use crate::http::Http;
    use crate::paths::Paths;
    use crate::store::{Store, at_save};

    /// The list with what was done and what waits on, and the record: what is
    /// removed after them would be gone, and they not there yet.
    #[test]
    fn what_was_done_is_on_the_disk_before_anything_goes_by_it() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::with_roots(&dir.path().join("home"), &dir.path().join("local"));
        let http = Arc::new(Http::new(&paths).unwrap());
        let store = Arc::new(Store::open(&paths).unwrap());
        store
            .add(&paths.servers.join("a"), &crate::store::tests::config("a"))
            .unwrap();
        let modrinth = Modrinth::at(http.clone(), "http://127.0.0.1:1".into());
        let contents = Contents::new(&paths, store, http, modrinth);
        let held = contents.held("a");
        let next: Next = serde_json::from_value(serde_json::json!({
            "schema": 1, "change": "one", "steps": [], "noting": {},
            "rest": { "change": "two", "steps": [] },
        }))
        .unwrap();

        at_save::NO_FLUSH.set(Some("a.next.json"));
        assert!(contents.write_next("a", &held, Some(&next)).is_err());
        // It has its name, and is read as what is there.
        assert_eq!(contents.read_next("a", &held), Some(next.clone()));
        at_save::NO_FLUSH.set(None);
        contents.write_next("a", &held, Some(&next)).unwrap();

        contents.record("a", &mut lock(&held.memory));
        at_save::NO_FLUSH.set(Some("a.json"));
        assert!(contents.try_save("a", &held).is_err());
        at_save::NO_FLUSH.set(None);
        assert!(contents.try_save("a", &held).unwrap());
    }
}
