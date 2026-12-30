//! Looking at the automatic backups once more after they were made.
//!
//! A drive can say that it has written what it has not, or something else. So a new
//! backup counts as a reason to let an older one go only once what is new in it was
//! read from the drive again, and is what its names say. That takes as long as the
//! writing did, so it goes on behind the backup, after all else that wants the drive.
//! Only where what is on the server is about to go for something else is it waited for:
//! then all of the backup is read, and what goes on behind rests meanwhile.
//!
//! Which backups were looked at is noted beside their folders. A note that is lost has
//! them looked at again. One holds only as long as no piece of its backup is found
//! damaged or is written again.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs::OpenOptions;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use serde::{Deserialize, Serialize};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use super::auto::{Head, List, Readable, THREADS, from_millis, locked, moment_of, order};
use super::past;
use super::pieces::{self, OnDrive, PIECE, PieceId};
use super::place::Home;
use super::service::{Backups, Work, blocking};
use super::{Auto, Cause};
use crate::files::handles::failed;
use crate::store::write_atomic;
use crate::together::{each, quietly};
use crate::{Error, Result, exchange};

/// Beside the folders of the lists and of the pieces, so that versions that know
/// nothing of it do not take it for a list they cannot read.
pub(super) const NOTES: &str = "looked.json";
/// Where lists go that are damaged, beside them for the same reason.
const ASIDE: &str = "aside";
const SCHEMA: u32 = 1;
/// More than the notes of all backups a server can have.
const MAX_NOTES: u64 = 16 << 20;
/// How long whoever needs the folder waits for the looking to let go of it.
const LET_GO: Duration = Duration::from_secs(5);

/// What was found of the backups, each by its id with the hash of the very list.
#[derive(Default, Serialize, Deserialize)]
pub(super) struct Notes {
    schema: u32,
    /// Those that are whole.
    lists: BTreeMap<String, String>,
    /// Those with a damaged piece. They were told.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    bad: BTreeMap<String, String>,
    /// By the id of a backup that was made in the place of a damaged one, that one,
    /// which goes once the new one is found whole.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    instead: BTreeMap<String, (String, String)>,
    /// Pieces that lists use are being written again. If that was broken off nobody
    /// knows which, and none of `lists` holds.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    in_doubt: bool,
}

impl Notes {
    pub(super) fn has(&self, head: &Head) -> bool {
        self.lists.get(&head.id) == Some(&head.hash)
    }
}

/// What came of looking at one backup.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Found {
    Whole,
    /// It is not there any more, or another one is in its place. Or it is of a version
    /// of the app that this one does not know.
    Gone,
    /// These of its pieces are not what they are to be.
    Bad(HashSet<PieceId>),
    /// Its list is not.
    BadList,
}

/// One that was not looked at yet.
pub(super) struct Unlooked {
    pub(super) id: String,
    /// `None` while its list could not be read.
    hash: Option<String>,
    pub(super) cause: Cause,
    pub(super) clean: bool,
    /// No other was made after it.
    is_newest: bool,
}

impl Unlooked {
    /// The backup that was made just now.
    pub(super) fn just_made(id: &str) -> Unlooked {
        Unlooked {
            id: id.to_string(),
            hash: None,
            cause: Cause::Manual,
            clean: true,
            is_newest: true,
        }
    }
}

/// What is still to be looked at of one server.
pub(super) struct Looking {
    /// The pieces that were read for a backup that is noted.
    sure: HashSet<PieceId>,
    /// The one made last at the end.
    pub(super) left: Vec<Unlooked>,
}

/// How it is looked.
pub(super) struct Way<'a> {
    pub(super) threads: usize,
    pub(super) cancel: &'a CancellationToken,
    pub(super) on: &'a (dyn Fn(u64, u64) + Sync),
    /// After how long a drive that said that it cannot read something is asked again.
    pub(super) once_more: Duration,
    /// Called before each piece by who goes behind all else, to let others go first.
    pub(super) behind: Option<&'a (dyn Fn() + Sync)>,
}

impl Way<'_> {
    fn check(&self) -> Result<()> {
        match self.cancel.is_cancelled() {
            true => Err(Error::Cancelled),
            false => Ok(()),
        }
    }

    /// Waits until a drive is asked again.
    fn rest(&self) -> Result<()> {
        let end = Instant::now() + self.once_more;
        while Instant::now() < end {
            self.check()?;
            let left = end.saturating_duration_since(Instant::now());
            std::thread::sleep(left.min(super::live::POLL));
        }
        self.check()
    }
}

impl Looking {
    /// Reads the list of `one` and those of its pieces that are not sure from the drive,
    /// and notes the backup if all is as it is to be. Its pieces are sure from then on.
    pub(super) fn look_at(&mut self, home: &Home, one: &Unlooked, way: &Way) -> Result<Found> {
        home.look_at(one, &mut self.sure, way)
    }
}

impl Home {
    fn notes_path(&self) -> PathBuf {
        self.auto().join(NOTES)
    }

    pub(super) fn looked(&self) -> Notes {
        let bytes = pieces::read_within(&self.notes_path(), MAX_NOTES);
        let notes = bytes.ok().and_then(|bytes| {
            let notes: Notes = serde_json::from_slice(&bytes).ok()?;
            (notes.schema == SCHEMA).then_some(notes)
        });
        let mut notes = notes.unwrap_or_default();
        if notes.in_doubt {
            notes.lists.clear();
        }
        notes
    }

    /// Reads back from the drive what is new in all automatic backups that were not
    /// looked at yet. Tells how many are bad. While one cannot be read it fails.
    pub fn look_at_all(&self) -> Result<usize> {
        let way = Way {
            threads: THREADS,
            cancel: &CancellationToken::new(),
            on: &|_, _| {},
            once_more: Duration::ZERO,
            behind: None,
        };
        let mut looking = self.looking()?;
        let mut bad = 0;
        while let Some(next) = looking.left.pop() {
            let found = looking.look_at(self, &next, &way)?;
            bad += usize::from(matches!(found, Found::Bad(_) | Found::BadList));
        }
        Ok(bad)
    }

    pub(super) fn looking(&self) -> Result<Looking> {
        let notes = self.looked();
        let mut sure = HashSet::new();
        // Each with what it is sorted by, and whether it is to be looked at.
        let mut all = Vec::new();
        let lists = self.scan(|head, list| {
            let is_whole = notes.has(head);
            if is_whole {
                sure.extend(list.pieces());
            }
            let one = Unlooked {
                id: head.id.clone(),
                hash: Some(head.hash.clone()),
                cause: head.cause.clone(),
                clean: !head.unclean,
                is_newest: false,
            };
            let is_bad = notes.bad.get(&head.id) == Some(&head.hash);
            all.push(((head.number, head.at), one, (is_whole, is_bad)));
        })?;
        // Of one that cannot be read only its name says when it was made. It passes for
        // the last one if none was made later, and the cause of that one for its own.
        all.sort_by(|(a, one, _), (b, other, _)| (a, order(&one.id)).cmp(&(b, order(&other.id))));
        let latest = all.iter().map(|((_, at), ..)| *at).max();
        let cause = all.last().map(|(_, one, _)| one.cause.clone());
        for id in lists.unread {
            let at = moment_of(&id).unwrap_or(0);
            let is_last = latest.is_none_or(|latest| at > latest);
            let one = Unlooked {
                hash: None,
                cause: cause.clone().unwrap_or(Cause::Manual),
                ..Unlooked::just_made(&id)
            };
            let number = is_last.then_some(u64::MAX);
            all.push(((number, at), one, (false, false)));
        }
        all.sort_by(|(a, one, _), (b, other, _)| (a, order(&one.id)).cmp(&(b, order(&other.id))));
        let count = all.len();
        let left = all
            .into_iter()
            .enumerate()
            .filter_map(|(at, (_, one, state))| {
                let is_newest = at + 1 == count;
                let (is_whole, is_bad) = state;
                // A damaged one stays what it is until a piece of it is written again.
                let is_left = !is_whole && (!is_bad || is_newest);
                is_left.then_some(Unlooked { is_newest, ..one })
            });
        Ok(Looking {
            sure,
            left: left.collect(),
        })
    }

    /// What the drive has of the list at `path`. `None` if it says that it cannot read it.
    fn list_on_drive(path: &Path) -> Result<Option<Readable>> {
        match past::read_within(path, super::auto::MAX_LIST) {
            Ok(bytes) => Ok(Some(List::read(&bytes))),
            Err(error) if error.kind() == ErrorKind::FileTooLarge => Ok(Some(Readable::Damaged)),
            Err(error) if is_broken(&error) => Ok(None),
            Err(error) => Err(failed(path, error)),
        }
    }

    /// [`Looking::look_at`], of all pieces that are not `sure`.
    pub(super) fn look_at(
        &self,
        one: &Unlooked,
        sure: &mut HashSet<PieceId>,
        way: &Way,
    ) -> Result<Found> {
        let path = match self.existing(&one.id) {
            Err(Error::UnknownBackup(_)) => return Ok(Found::Gone),
            path => path?,
        };
        // It may be of a backup that failed just because this did.
        let settled = OpenOptions::new().write(true).open(&path);
        let settled = settled.and_then(|file| file.sync_all());
        settled.map_err(|error| failed(&path, error))?;
        let list = match Self::list_on_drive(&path)? {
            Some(list) => list,
            None => {
                way.rest()?;
                match Self::list_on_drive(&path)? {
                    Some(list) => list,
                    None if self.is_there() => Readable::Damaged,
                    None => return Err(failed(&path, ErrorKind::NotFound.into())),
                }
            }
        };
        let list = match list {
            Readable::Whole(list) => list,
            Readable::Unknown => return Ok(Found::Gone),
            Readable::Damaged => return Ok(Found::BadList),
        };
        if one.hash.as_ref().is_some_and(|hash| *hash != list.hash) {
            return Ok(Found::Gone);
        }
        // Those of one folder together.
        let new: BTreeSet<PieceId> = list.pieces().filter(|id| !sure.contains(id)).collect();
        let new: Vec<PieceId> = new.into_iter().collect();
        let (done, total) = (AtomicU64::new(0), (new.len() * PIECE) as u64);
        let dir = self.pieces_dir();
        let ask = |id: &PieceId| {
            if let Some(behind) = way.behind {
                behind();
            }
            way.check()?;
            let found = match way.behind {
                Some(_) => quietly(|| pieces::on_drive(&dir, *id)),
                None => pieces::on_drive(&dir, *id),
            }?;
            let done = done.fetch_add(PIECE as u64, Ordering::Relaxed) + PIECE as u64;
            (way.on)(done, total);
            Ok(found)
        };
        let found = each(&new, way.threads, ask)?;
        let of = |what: OnDrive| {
            let found = new.iter().zip(&found);
            found.filter(move |(_, is)| **is == what).map(|(id, _)| *id)
        };
        let mut bad: HashSet<PieceId> = of(OnDrive::Bad).collect();
        let doubtful: Vec<PieceId> = of(OnDrive::Doubtful).collect();
        if !doubtful.is_empty() {
            way.rest()?;
            for id in doubtful {
                match pieces::on_drive(&dir, id)? {
                    OnDrive::Whole => {}
                    // The drive is there, and says it again.
                    _ if self.is_there() => _ = bad.insert(id),
                    OnDrive::Bad | OnDrive::Doubtful => {
                        return Err(failed(&dir, ErrorKind::NotFound.into()));
                    }
                }
            }
        }
        if !bad.is_empty() {
            // Whatever else uses them is not whole either.
            self.forget_those_with(&bad)?;
            return Ok(match self.existing(&one.id) {
                Err(Error::UnknownBackup(_)) => Found::Gone,
                _ => Found::Bad(bad),
            });
        }
        if !self.note(&one.id, &list.hash)? {
            return Ok(Found::Gone);
        }
        sure.extend(list.pieces());
        Ok(Found::Whole)
    }

    /// Whether the drive with the backups can be asked.
    fn is_there(&self) -> bool {
        std::fs::read_dir(self.pieces_dir()).is_ok() && std::fs::read_dir(self.dir()).is_ok()
    }

    /// Has `change` change the notes. The caller keeps the backups as they are.
    fn change_notes(&self, change: impl FnOnce(&mut Notes)) -> Result<()> {
        let mut notes = self.looked();
        notes.schema = SCHEMA;
        notes.in_doubt = false;
        change(&mut notes);
        let path = self.notes_path();
        let bytes = serde_json::to_vec(&notes).map_err(|source| Error::Json {
            path: path.clone(),
            source,
        })?;
        write_atomic(&path, &bytes)
    }

    /// Notes that this very list was looked at, if it is still there. What is noted of
    /// those that are gone goes.
    pub(super) fn note(&self, id: &str, hash: &str) -> Result<bool> {
        let _changing = self.change();
        let _held = self.hold_auto()?;
        let ids: HashSet<String> = self.ids()?.into_iter().collect();
        if !ids.contains(id) {
            return Ok(false);
        }
        self.change_notes(|notes| {
            notes.lists.retain(|id, _| ids.contains(id));
            notes.bad.retain(|of, _| ids.contains(of) && of != id);
            notes.instead.retain(|id, _| ids.contains(id));
            notes.lists.insert(id.to_string(), hash.to_string());
        })?;
        Ok(true)
    }

    /// Notes that pieces that lists use are written again from now on. The caller
    /// makes a backup, and tells with [`Home::rewritten`] which they were.
    pub(super) fn doubt(&self) -> Result<()> {
        self.change_notes(|notes| notes.in_doubt = true)
    }

    /// These pieces were written again: no backup that uses one counts as looked at any
    /// more, nor as damaged.
    pub(super) fn rewritten(&self, pieces: &HashSet<PieceId>) -> Result<()> {
        let mut with = HashSet::new();
        self.scan(|head, list| {
            if list.pieces().any(|id| pieces.contains(&id)) {
                with.insert(head.id.clone());
            }
        })?;
        // What was in doubt was so only for these.
        let bytes = pieces::read_within(&self.notes_path(), MAX_NOTES);
        let before = bytes.ok().and_then(|bytes| {
            let notes: Notes = serde_json::from_slice(&bytes).ok()?;
            (notes.schema == SCHEMA).then_some(notes.lists)
        });
        self.change_notes(|notes| {
            notes.lists = before.unwrap_or_default();
            notes.lists.retain(|id, _| !with.contains(id));
            notes.bad.retain(|id, _| !with.contains(id));
        })
    }

    /// No backup that uses one of these pieces counts as looked at any more.
    fn forget_those_with(&self, pieces: &HashSet<PieceId>) -> Result<()> {
        let _changing = self.change();
        let _held = self.hold_auto()?;
        let mut with = HashSet::new();
        self.scan(|head, list| {
            if list.pieces().any(|id| pieces.contains(&id)) {
                with.insert(head.id.clone());
            }
        })?;
        self.change_notes(|notes| notes.lists.retain(|id, _| !with.contains(id)))
    }

    /// Notes that this backup is damaged. Tells whether that was not known yet.
    fn note_bad(&self, one: &Unlooked) -> Result<bool> {
        let hash = one.hash.clone().unwrap_or_default();
        let _changing = self.change();
        let _held = self.hold_auto()?;
        if self.looked().bad.get(&one.id) == Some(&hash) {
            return Ok(false);
        }
        self.change_notes(|notes| _ = notes.bad.insert(one.id.clone(), hash))?;
        Ok(true)
    }

    /// Notes that the backup `new` was made in the place of `one`.
    fn note_instead(&self, new: &str, one: &Unlooked) -> Result<()> {
        let Some(hash) = one.hash.clone() else {
            return Ok(());
        };
        let _changing = self.change();
        let _held = self.hold_auto()?;
        self.change_notes(|notes| {
            let of = (one.id.clone(), hash);
            notes.instead.insert(new.to_string(), of);
        })
    }

    /// Deletes the damaged backups in whose place `new` was made, which was found
    /// whole. One that the user keeps stays.
    fn delete_those_before(&self, new: &str) -> Result<()> {
        let mut new = new.to_string();
        loop {
            let notes = self.looked();
            let Some((id, hash)) = notes.instead.get(&new).cloned() else {
                return Ok(());
            };
            match self.delete_auto_read(&id, &hash) {
                Ok(()) | Err(Error::UnknownBackup(_) | Error::BackupKept) => {}
                Err(error) => return Err(error),
            }
            let _changing = self.change();
            let _held = self.hold_auto()?;
            self.change_notes(|notes| _ = notes.instead.remove(&new))?;
            new = id;
        }
    }

    /// Puts a list that is damaged aside, where it is in the way of nothing.
    fn set_aside(&self, id: &str) -> Result<()> {
        let _changing = self.change();
        let _held = self.hold_auto()?;
        let path = self.existing(id)?;
        let aside = self.auto().join(ASIDE);
        pieces::make_folder(&aside)?;
        let to = aside.join(format!("{id}.json"));
        std::fs::rename(&path, &to).map_err(|error| failed(&path, error))
    }

    /// Whether pieces may be wanted that no list names: those of a list that was put
    /// aside, until a backup that was made after it was found whole. Then that list
    /// goes. The caller keeps the backups as they are.
    pub(super) fn waits_for_a_good_one(&self, heads: &[&Head]) -> Result<bool> {
        let mut waits = false;
        let notes = self.looked();
        for (path, _) in pieces::entries(&self.auto().join(ASIDE))? {
            let id = path.file_stem().unwrap_or_default().to_string_lossy();
            let written = || std::fs::metadata(&path).and_then(|meta| meta.modified());
            let at = match moment_of(&id) {
                Some(at) => from_millis(at),
                None => written().unwrap_or_else(|_| SystemTime::now()),
            };
            let is_good = |head: &Head| notes.has(head) && from_millis(head.at) > at;
            let has_good = heads.iter().any(|head| is_good(head));
            waits |= !has_good || std::fs::remove_file(&path).is_err();
        }
        Ok(waits)
    }

    /// Has this folder say of the backups what `other` says, from which all of them
    /// were copied here and read back.
    pub(super) fn take_notes_of(&self, other: &Home) -> Result<()> {
        let _changing = self.change();
        let of_other = other.looked();
        if of_other.lists.is_empty() && of_other.bad.is_empty() {
            return Ok(());
        }
        self.change_notes(|notes| {
            notes.lists.extend(of_other.lists);
            notes.bad.extend(of_other.bad);
            notes.instead.extend(of_other.instead);
        })
    }
}

/// What comes of `work`, unless it is cancelled before that: whoever stops the looking
/// may have the turn that it waits for.
async fn until<T>(cancel: &CancellationToken, work: impl Future<Output = T>) -> Result<T> {
    let done = cancel.run_until_cancelled(work).await;
    done.ok_or(Error::Cancelled)
}

/// Whether a drive says that it cannot read what it has.
pub(super) fn is_broken(error: &std::io::Error) -> bool {
    // `ERROR_CRC`, `ERROR_SECTOR_NOT_FOUND`, `ERROR_READ_FAULT`, `ERROR_IO_DEVICE`,
    // `ERROR_FILE_CORRUPT` and `ERROR_DISK_CORRUPT`.
    matches!(
        error.raw_os_error(),
        Some(23 | 27 | 30 | 1117 | 1392 | 1393)
    )
}

/// The servers whose backups are still to be looked at, one after the other.
#[derive(Default)]
pub(super) struct Looks {
    state: Mutex<State>,
    /// Whether something is still to be looked at.
    is_busy: watch::Sender<bool>,
    /// How many wait for a look of their own, during which all others rest.
    waited: AtomicUsize,
}

#[derive(Default)]
struct State {
    waiting: BTreeSet<String>,
    is_on: bool,
    /// The one that is looked at, and what stops that.
    now: Option<(String, CancellationToken)>,
    /// The backups for which another was made, or was to be, and those that were made
    /// so. If such a one is bad too, it is no use to make another until the app starts
    /// again.
    made_anew: HashSet<String>,
    /// Of the servers of which something could not be read, how often it was tried
    /// again.
    failing: HashMap<String, usize>,
}

/// While this is there nothing is looked at behind.
pub(super) struct First<'a>(&'a Looks);

impl Drop for First<'_> {
    fn drop(&mut self) {
        self.0.waited.fetch_sub(1, Ordering::AcqRel);
    }
}

impl Looks {
    /// Lets whoever has this go before all that is looked at behind.
    pub(super) fn first(&self) -> First<'_> {
        self.waited.fetch_add(1, Ordering::AcqRel);
        First(self)
    }

    /// Waits while somebody goes first.
    fn give_way(&self, cancel: &CancellationToken) {
        while self.waited.load(Ordering::Acquire) > 0 && !cancel.is_cancelled() {
            std::thread::sleep(super::live::POLL);
        }
    }
}

impl Backups {
    /// Looks at the backups of all servers that were not looked at yet, behind all
    /// else: once when the app starts, after [`Self::recover`].
    pub async fn look_again(self: &Arc<Self>) {
        locked(&self.looks.state).made_anew.clear();
        for id in self.ctx.store.ids() {
            self.look_behind(&id);
        }
    }

    /// Returns once nothing is left to be looked at, and what may go for that is gone.
    /// What could not be read and is tried again later is not waited for.
    pub async fn all_looked_at(&self) {
        let mut is_busy = self.looks.is_busy.subscribe();
        // The sender is ours, so it does not go away.
        let _ = is_busy.wait_for(|is_busy| !is_busy).await;
    }

    /// Whether something of this server could not be read when it was looked at.
    pub(super) fn is_to_look_again(&self, id: &str) -> bool {
        locked(&self.looks.state).failing.contains_key(id)
    }

    /// Has the backups of this server looked at that were not yet, and then deletes
    /// those that are too old or too many. It is not waited for.
    pub(super) fn look_behind(self: &Arc<Self>, id: &str) {
        locked(&self.looks.state).failing.remove(id);
        self.look_on(id);
    }

    fn look_on(self: &Arc<Self>, id: &str) {
        let mut state = locked(&self.looks.state);
        state.waiting.insert(id.to_string());
        if std::mem::replace(&mut state.is_on, true) {
            return;
        }
        self.looks.is_busy.send_replace(true);
        drop(state);
        let this = self.clone();
        tokio::spawn(async move {
            while let Some((id, cancel)) = this.next_to_look_at() {
                // The thread that reads ends too when this is let go of.
                let _stops = cancel.clone().drop_guard();
                let has_all = match this.look_over(&id, &cancel).await {
                    Ok(has_all) => has_all,
                    Err(Error::Cancelled) => true,
                    Err(_) => false,
                };
                locked(&this.looks.state).now = None;
                match has_all {
                    true => _ = locked(&this.looks.state).failing.remove(&id),
                    false => this.look_later(&id),
                }
            }
        });
    }

    /// Has them looked at again after a while, each time after a longer one.
    fn look_later(self: &Arc<Self>, id: &str) {
        tracing::warn!(server = %id, "cannot look at all backups now");
        let tried = {
            let mut state = locked(&self.looks.state);
            let tried = state.failing.entry(id.to_string()).or_default();
            *tried += 1;
            *tried
        };
        let Some(after) = self.options.look_after.get(tried - 1).copied() else {
            return;
        };
        let (this, id) = (Arc::downgrade(self), id.to_string());
        tokio::spawn(async move {
            tokio::time::sleep(after).await;
            // Not if they were looked at since.
            if let Some(this) = this.upgrade()
                && locked(&this.looks.state).failing.get(&id) == Some(&tried)
            {
                this.look_on(&id);
            }
        });
    }

    fn next_to_look_at(&self) -> Option<(String, CancellationToken)> {
        let mut state = locked(&self.looks.state);
        let Some(id) = state.waiting.pop_first() else {
            state.is_on = false;
            self.looks.is_busy.send_replace(false);
            return None;
        };
        let cancel = CancellationToken::new();
        state.now = Some((id.clone(), cancel.clone()));
        Some((id, cancel))
    }

    /// Stops looking at the backups of this server and waits until their folder is let
    /// go of.
    pub(super) fn stop_looking(&self, id: &str) {
        let end = Instant::now() + LET_GO;
        loop {
            {
                let mut state = locked(&self.looks.state);
                state.waiting.remove(id);
                match &state.now {
                    Some((now, cancel)) if now == id => cancel.cancel(),
                    _ => return,
                }
            }
            if Instant::now() >= end {
                return;
            }
            std::thread::sleep(super::live::POLL);
        }
    }

    /// Tells whether nothing is left that could not be read.
    async fn look_over(self: &Arc<Self>, id: &str, cancel: &CancellationToken) -> Result<bool> {
        let Some(dir) = self.ctx.plans.get(id)?.backup.dir else {
            return Ok(true);
        };
        let (this, server) = (self.clone(), id.to_string());
        let (home, mut looking) = blocking(move || {
            let home = this.open(&server, &dir)?;
            let looking = home.looking()?;
            Ok((home, looking))
        })
        .await?;
        let (mut is_tidy, mut has_all) = (true, true);
        let mut anew = None;
        while let Some(next) = looking.left.pop() {
            let (done, came) = tokio::sync::oneshot::channel();
            let (this, of, stop) = (self.clone(), home.clone(), cancel.clone());
            // Not one of the threads that are waited for when the app ends.
            let thread = std::thread::Builder::new().name("look at a backup".to_string());
            let thread = thread.spawn(move || {
                let way = Way {
                    threads: 1,
                    cancel: &stop,
                    on: &|_, _| {},
                    once_more: this.options.once_more,
                    behind: Some(&|| this.looks.give_way(&stop)),
                };
                let found = looking.look_at(&of, &next, &way);
                // Whoever waits for this one may want the folder at once.
                drop(of);
                let _ = done.send((found, looking, next));
            });
            thread.map_err(|error| failed(home.dir(), error))?;
            let (found, back, one) = came.await.map_err(|_| Error::Cancelled)?;
            looking = back;
            let is_newest = one.is_newest;
            match found {
                Err(Error::Cancelled) => return Err(Error::Cancelled),
                // The others are looked at all the same.
                Err(_) => has_all = false,
                Ok(Found::Whole) => {
                    if home.looked().instead.contains_key(&one.id) {
                        let new = one.id;
                        let gone = self.edit(id, move |home| home.delete_those_before(&new));
                        until(cancel, gone).await??;
                    }
                    // The older ones can be many, and what may go now is not to wait.
                    match is_newest {
                        true => until(cancel, self.tidy_behind(id)).await?,
                        false => is_tidy = false,
                    }
                }
                Ok(Found::Gone) => {}
                Ok(Found::Bad(bad)) => {
                    if home.note_bad(&one)? {
                        self.tell_damaged(id, &one);
                    }
                    if is_newest {
                        anew = Some((one, bad));
                    }
                }
                Ok(Found::BadList) => {
                    match home.set_aside(&one.id) {
                        Ok(()) => self.tell_damaged(id, &one),
                        Err(_) => {
                            has_all = false;
                            continue;
                        }
                    }
                    is_tidy = false;
                    if is_newest {
                        anew = Some((one, HashSet::new()));
                    }
                }
            }
        }
        drop(home);
        if !is_tidy {
            until(cancel, self.tidy_behind(id)).await?;
        }
        if let Some((one, bad)) = anew
            && until(cancel, self.make_anew(id, one, bad)).await??
        {
            self.look_behind(id);
        }
        Ok(has_all)
    }

    /// Tells that a backup is damaged. That of an older one is only written into the
    /// log: there is one after it.
    fn tell_damaged(&self, id: &str, one: &Unlooked) {
        match one.is_newest {
            true => self.tell_failed(id, &one.cause, &Error::BackupDamaged(one.id.clone())),
            false => tracing::warn!(server = %id, "an older backup is damaged"),
        }
    }

    /// Deletes what may go by now, once nothing else is done with the server.
    async fn tidy_behind(self: &Arc<Self>, id: &str) {
        let turn = self.turn(id).await;
        let (this, server) = (self.clone(), id.to_string());
        let tidied = blocking(move || {
            let _turn = turn;
            let Some(dir) = this.ctx.store.dir(&server) else {
                return Ok(());
            };
            // What was there may be only in a backup then.
            let state = &this.ctx.paths.state;
            if exchange::is_open(state, &server) || exchange::is_unfinished(state, &server, &dir) {
                return Ok(());
            }
            let tidied = this
                .home(&server)
                .and_then(|home| this.tidy(&server, &home));
            this.has_changed();
            tidied
        });
        if tidied.await.is_err() {
            tracing::warn!(server = %id, "cannot tidy the backups");
        }
        self.tidy_all().await;
    }

    /// Makes another backup in the place of `one`, with the pieces that are `bad` written
    /// again. The bad one goes when that was looked at and is whole. Tells whether there
    /// is one.
    async fn make_anew(
        self: &Arc<Self>,
        id: &str,
        one: Unlooked,
        bad: HashSet<PieceId>,
    ) -> Result<bool> {
        if !locked(&self.looks.state).made_anew.insert(one.id.clone()) {
            return Ok(false);
        }
        let (server, cause) = (id.to_string(), one.cause.clone());
        let made = self.run(id, Work::Auto, move |this, job| {
            job.made_for(cause.clone());
            this.auto_anew(job, &server, cause, one.clean, bad)
        });
        let Auto::Made(made) = made.await? else {
            return Ok(false);
        };
        locked(&self.looks.state).made_anew.insert(made.id.clone());
        self.edit(id, move |home| home.note_instead(&made.id, &one))
            .await?;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Progress, world};
    use super::*;

    /// A server with 64 small files in its world, and its backup folder.
    fn many(root: &Path) -> (crate::model::Server, Home) {
        let server = crate::backup::auto::a_server(root);
        for number in 0..64 {
            let path = server.dir.join(format!("world/{number}"));
            std::fs::write(path, format!("the file {number} in {}", root.display())).unwrap();
        }
        let home = Home::create(&root.join("backups"), &server).unwrap();
        (server, home)
    }

    fn back_up(server: &crate::model::Server, home: &Home) -> String {
        let worlds = world::find(&server.dir, "world").unwrap();
        let progress = Progress {
            on: &|_, _| {},
            cancel: &CancellationToken::new(),
        };
        let made = home.back_up(server, &worlds, Cause::Manual, SystemTime::now(), &progress);
        made.unwrap().info.id
    }

    fn pieces_of(home: &Home, id: &str) -> Vec<(PieceId, PathBuf)> {
        let list = List::from_bytes(&std::fs::read(home.existing(id).unwrap()).unwrap());
        let ids: BTreeSet<PieceId> = list.unwrap().pieces().collect();
        let path = |id: PieceId| {
            let name = id.to_string();
            home.pieces_dir().join(&name[..2]).join(name)
        };
        ids.into_iter().map(|id| (id, path(id))).collect()
    }

    fn way<'a>(cancel: &'a CancellationToken, on: &'a (dyn Fn(u64, u64) + Sync)) -> Way<'a> {
        Way {
            threads: 1,
            cancel,
            on,
            once_more: Duration::ZERO,
            behind: None,
        }
    }

    /// What was read before it was broken off can be damaged since.
    #[test]
    fn a_look_that_was_broken_off_begins_anew() {
        let dir = tempfile::tempdir().unwrap();
        let (server, home) = many(dir.path());
        let id = back_up(&server, &home);
        let one = home.looking().unwrap().left.pop().unwrap();

        // Another list has its name by now.
        let other = Unlooked {
            hash: Some("another".to_string()),
            ..Unlooked::just_made(&id)
        };
        let cancel = CancellationToken::new();
        let found = home.looking().unwrap();
        let found = { found }.look_at(&home, &other, &way(&cancel, &|_, _| {}));
        assert_eq!(found.unwrap(), Found::Gone);

        let stop = |done, _| {
            if done >= 40 * PIECE as u64 {
                cancel.cancel();
            }
        };
        let ended = home.looking().unwrap();
        let ended = { ended }.look_at(&home, &one, &way(&cancel, &stop));
        assert!(matches!(ended, Err(Error::Cancelled)), "{ended:?}");
        assert!(!home.looked().lists.contains_key(&one.id));

        let (first, path) = pieces_of(&home, &id).remove(0);
        std::fs::write(&path, b"\0another").unwrap();
        let read = AtomicU64::new(0);
        let on = |_, of| read.store(of, Ordering::Relaxed);
        let cancel = CancellationToken::new();
        let found = home.looking().unwrap();
        let found = { found }.look_at(&home, &one, &way(&cancel, &on));
        assert_eq!(found.unwrap(), Found::Bad([first].into()));
        assert_eq!(read.into_inner() / PIECE as u64, 65);
    }

    #[test]
    fn a_backup_is_not_whole_any_more_once_a_piece_of_it_is_damaged_or_written_again() {
        let dir = tempfile::tempdir().unwrap();
        let (server, home) = many(dir.path());
        let first = back_up(&server, &home);
        std::fs::remove_file(server.dir.join("world/0")).unwrap();
        let second = back_up(&server, &home);
        assert_eq!(home.look_at_all().unwrap(), 0);
        let whole = || -> Vec<bool> {
            let notes = home.looked();
            let is_in = |id: &String| notes.lists.contains_key(id);
            [&first, &second].map(is_in).to_vec()
        };
        assert_eq!(whole(), [true, true]);
        let of_second = pieces_of(&home, &second);
        let mut only = pieces_of(&home, &first);
        only.retain(|piece| !of_second.contains(piece));

        // It is gone, and what it was of is there again.
        let path = &only[0].1;
        std::fs::remove_file(path).unwrap();
        let text = format!("the file 0 in {}", dir.path().display());
        std::fs::write(server.dir.join("world/0"), text).unwrap();
        let third = back_up(&server, &home);
        assert!(path.exists());
        assert_eq!(whole(), [false, true]);
        assert!(!home.looked().in_doubt);
        assert_eq!(home.look_at_all().unwrap(), 0);
        assert_eq!(whole(), [true, true]);

        // One that all have, found when a new one is looked at as a whole.
        std::fs::write(&of_second[0].1, b"\0another").unwrap();
        let cancel = CancellationToken::new();
        let one = Unlooked::just_made(&third);
        let found = home.look_at(&one, &mut HashSet::new(), &way(&cancel, &|_, _| {}));
        assert_eq!(found.unwrap(), Found::Bad([of_second[0].0].into()));
        assert_eq!(whole(), [false, false]);

        // While pieces are written again nobody knows of which.
        assert_eq!(home.looked().lists.len(), 0);
        home.note(&second, "it").unwrap();
        assert_eq!(home.looked().lists.len(), 1);
        home.doubt().unwrap();
        assert_eq!(home.looked().lists.len(), 0);
    }

    /// `ERROR_IO_DEVICE` may be of a cable.
    #[test]
    fn what_a_drive_cannot_read_is_bad_only_if_it_says_so_twice() {
        for (code, times, expected) in [(1117, 1, 0), (1117, 2, 1), (23, 2, 1)] {
            let dir = tempfile::tempdir().unwrap();
            let (server, home) = many(dir.path());
            let id = back_up(&server, &home);
            let name = pieces_of(&home, &id)[3].0.to_string();
            past::tests::fail(&name, code, times);
            assert_eq!(home.look_at_all().unwrap(), expected, "{code} {times}");
            assert_eq!(home.looked().lists.len(), 1 - expected);
            // Whether it is damaged is told of the list in the same way.
            past::tests::fail(&format!("{id}.json"), code, times);
            home.change_notes(|notes| notes.lists.clear()).unwrap();
            assert_eq!(home.look_at_all().unwrap(), expected, "{code} {times}");
        }
        // Anything else says nothing of the piece.
        let dir = tempfile::tempdir().unwrap();
        let (server, home) = many(dir.path());
        let id = back_up(&server, &home);
        past::tests::fail(&pieces_of(&home, &id)[3].0.to_string(), 32, 1);
        assert!(home.look_at_all().is_err());
        assert_eq!(home.look_at_all().unwrap(), 0);
    }

    #[test]
    fn what_is_looked_at_behind_rests_while_somebody_waits() {
        let looks = Looks::default();
        let cancel = CancellationToken::new();
        looks.give_way(&cancel);
        let first = looks.first();
        std::thread::scope(|scope| {
            let behind = scope.spawn(|| looks.give_way(&cancel));
            std::thread::sleep(Duration::from_millis(300));
            assert!(!behind.is_finished());
            drop(first);
        });
        // Nor does it keep the app or a move.
        let _first = looks.first();
        cancel.cancel();
        looks.give_way(&cancel);
    }
}
