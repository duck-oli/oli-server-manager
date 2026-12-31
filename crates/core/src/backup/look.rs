//! Looking at the automatic backups once more after they were made.
//!
//! A drive can say that it has written what it has not, or something else. So a new
//! backup counts as a reason to let an older one go only once what is new in it was
//! read from the drive again, and is what its names say. That takes as long as the
//! writing did, so it goes on behind the backup, after all else that wants the drive.
//! Only where what is on the server is about to go for something else is it waited for:
//! then all of the backup is read, and what goes on behind rests meanwhile.
//!
//! Three things are noted beside the folders of the backups.
//!
//! The store has a number, which goes up before a piece that is damaged is told and
//! before one is written again. That a backup is whole was found under a number, and
//! holds only as long as that is the one of the store.
//!
//! Which backups were found damaged, by the hash of the list, so that each is told and
//! looked at only once.
//!
//! What is in doubt: a damaged backup, with the names of all that were there when it was
//! found. Until one that is not among these is whole, nothing of any backup goes.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs::OpenOptions;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use super::auto::{Head, List, MAX_LIST, Readable, THREADS, locked, moment_of, order};
use super::past;
use super::pieces::{self, OnDrive, PIECE, PieceId};
use super::place::Home;
use super::service::{Backups, Work, blocking};
use super::{Auto, Cause};
use crate::files::handles::failed;
use crate::http::hex;
use crate::store::write_atomic;
use crate::together::{each, quietly};
use crate::{Error, Result, exchange};

/// Beside the folders of the lists and of the pieces, so that versions that know
/// nothing of it do not take it for a list they cannot read.
pub(super) const NOTES: &str = "looked.json";
const SCHEMA: u32 = 1;
/// More than the notes of all backups a server can have.
const MAX_NOTES: u64 = 16 << 20;
/// How long whoever needs the folder waits for the looking to let go of it.
const LET_GO: Duration = Duration::from_secs(5);

/// What is noted of the backups in a folder.
#[derive(Default, Serialize, Deserialize)]
pub(super) struct Notes {
    schema: u32,
    /// The number of the store.
    number: u64,
    /// Those that are whole, by their ids: the hash of the list and the number of the
    /// store when the look at it began.
    lists: BTreeMap<String, (String, u64)>,
    /// Those that are damaged, with the hash of what their lists were.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    told: BTreeMap<String, String>,
    /// Those of them that are still in doubt, with the ids of all that were there.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(super) doubts: BTreeMap<String, BTreeSet<String>>,
}

impl Notes {
    /// Whether this very list was found whole, and nothing speaks against it since.
    pub(super) fn has(&self, head: &Head) -> bool {
        let looked = self.lists.get(&head.id);
        looked.is_some_and(|(hash, number)| *hash == head.hash && *number == self.number)
    }

    /// Whether this very list was found damaged. Of one that the drive could not read
    /// nobody knows what it was.
    pub(super) fn is_told(&self, id: &str, hash: &str) -> bool {
        let told = self.told.get(id);
        told.is_some_and(|told| told == hash || told.is_empty())
    }
}

/// What came of looking at one backup.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Found {
    Whole,
    /// It is not there any more, or another one is in its place. Or it is of a version
    /// of the app that this one does not know.
    Gone,
    /// It is not what it is to be, which is noted.
    Damaged,
    /// The drive says that it cannot read some of it. That may pass, so it is asked
    /// again later.
    Doubtful,
    /// The store has another number by now, so what was seen counts for nothing.
    Again,
}

/// One that was not looked at yet.
pub(super) struct Unlooked {
    pub(super) id: String,
    /// `None` while its list could not be read.
    hash: Option<String>,
    cause: Cause,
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
            is_newest: true,
        }
    }
}

/// How it is looked.
pub(super) struct Way<'a> {
    pub(super) threads: usize,
    pub(super) cancel: &'a CancellationToken,
    pub(super) on: &'a (dyn Fn(u64, u64) + Sync),
    /// After how long a drive that said that it cannot read something is believed, if it
    /// says so again.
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
    pub(super) fn rest(&self) -> Result<()> {
        let end = Instant::now() + self.once_more;
        while Instant::now() < end {
            self.check()?;
            let left = end.saturating_duration_since(Instant::now());
            std::thread::sleep(left.min(super::live::POLL));
        }
        self.check()
    }
}

/// What was seen of the pieces of one store while it had one number.
#[derive(Default)]
pub(super) struct Seen {
    number: Option<u64>,
    whole: HashSet<PieceId>,
    damaged: HashSet<PieceId>,
    /// What the drive could not read, by its name, and since when.
    doubted: HashMap<String, Instant>,
}

impl Seen {
    /// Forgets what was seen under another number: pieces were written again since, or
    /// were found damaged. Tells whether there was one.
    fn begin(&mut self, number: u64) -> bool {
        let before = self.number.replace(number);
        if before == Some(number) {
            return false;
        }
        self.whole.clear();
        self.damaged.clear();
        before.is_some()
    }

    /// Whether the drive has said long enough that it cannot read this.
    fn is_said_again(&mut self, name: String, way: &Way) -> bool {
        match self.doubted.get(&name) {
            Some(first) => first.elapsed() >= way.once_more,
            None => {
                self.doubted.insert(name, Instant::now());
                false
            }
        }
    }
}

impl Home {
    fn notes_path(&self) -> PathBuf {
        self.auto().join(NOTES)
    }

    /// What is noted. Notes that are lost have all looked at again. Fails if they cannot
    /// be read now.
    pub(super) fn notes(&self) -> Result<Notes> {
        let path = self.notes_path();
        let bytes = match pieces::read_within(&path, MAX_NOTES) {
            Ok(bytes) => bytes,
            Err(error) if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::FileTooLarge) => {
                return Ok(Notes::default());
            }
            Err(error) => return Err(failed(&path, error)),
        };
        let notes = serde_json::from_slice(&bytes).ok();
        let notes = notes.filter(|notes: &Notes| notes.schema == SCHEMA);
        Ok(notes.unwrap_or_default())
    }

    /// Has `change` change the notes. The caller keeps the backups as they are.
    fn change_notes(&self, change: impl FnOnce(&mut Notes)) -> Result<()> {
        let mut notes = self.notes()?;
        notes.schema = SCHEMA;
        change(&mut notes);
        let path = self.notes_path();
        let bytes = serde_json::to_vec(&notes).map_err(|source| Error::Json {
            path: path.clone(),
            source,
        })?;
        write_atomic(&path, &bytes)
    }

    /// Gives the store its next number: no backup counts as looked at any more. The
    /// caller keeps the backups as they are, and does so until all is done for which
    /// the number goes up.
    pub(super) fn raise(&self) -> Result<()> {
        self.change_notes(|notes| notes.number += 1)
    }

    /// The number of the store while no backup is made.
    fn number(&self) -> Result<u64> {
        let _changing = self.change();
        Ok(self.notes()?.number)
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
        let mut seen = Seen::default();
        let mut left = self.unlooked(&mut seen)?;
        let mut bad = 0;
        while let Some(next) = left.pop() {
            match self.look_at(&next, &mut seen, &way)? {
                Found::Whole | Found::Gone => continue,
                Found::Damaged => bad += 1,
                Found::Doubtful | Found::Again => {}
            }
            left = self.unlooked(&mut seen)?;
        }
        Ok(bad)
    }

    /// The backups that are still to be looked at, the one made last at the end. `seen`
    /// gets to know the pieces of those that were.
    fn unlooked(&self, seen: &mut Seen) -> Result<Vec<Unlooked>> {
        // Not held while the lists are read: whoever makes a backup may wait for it.
        let notes = {
            let _changing = self.change();
            self.notes()?
        };
        seen.begin(notes.number);
        // Each with what it is sorted by, and whether it is to be looked at.
        let mut all = Vec::new();
        let lists = self.scan(|head, list| {
            let is_whole = notes.has(head);
            if is_whole {
                seen.whole.extend(list.pieces());
            }
            let one = Unlooked {
                id: head.id.clone(),
                hash: Some(head.hash.clone()),
                cause: head.cause.clone(),
                is_newest: false,
            };
            let is_left = !is_whole && !notes.is_told(&head.id, &head.hash);
            all.push(((head.number, head.at), one, is_left));
        })?;
        // Of one that cannot be read only its name says when it was made. It passes for
        // the last one if none was made later, and the cause of that one for its own.
        all.sort_by(|(a, one, _), (b, other, _)| (a, order(&one.id)).cmp(&(b, order(&other.id))));
        let latest = all.iter().map(|((_, at), ..)| *at).max();
        let cause = all.last().map(|(_, one, _)| one.cause.clone());
        for unread in lists.unread {
            let at = moment_of(&unread.id).unwrap_or(0);
            let is_last = latest.is_none_or(|latest| at > latest);
            let is_left = !notes.doubts.contains_key(&unread.id);
            let one = Unlooked {
                cause: cause.clone().unwrap_or(Cause::Manual),
                is_newest: false,
                ..Unlooked::just_made(&unread.id)
            };
            all.push(((is_last.then_some(u64::MAX), at), one, is_left));
        }
        all.sort_by(|(a, one, _), (b, other, _)| (a, order(&one.id)).cmp(&(b, order(&other.id))));
        if let Some((_, last, _)) = all.last_mut() {
            last.is_newest = true;
        }
        let left = all.into_iter().filter(|(.., is_left)| *is_left);
        Ok(left.map(|(_, one, _)| one).collect())
    }

    /// Reads the list of `one` from the drive, and those of its pieces that were not
    /// `seen` whole. Notes what it is.
    pub(super) fn look_at(&self, one: &Unlooked, seen: &mut Seen, way: &Way) -> Result<Found> {
        if let Some(behind) = way.behind {
            behind();
        }
        way.check()?;
        if seen.begin(self.number()?) {
            return Ok(Found::Again);
        }
        let path = match self.existing(&one.id) {
            Err(Error::UnknownBackup(_)) => return Ok(Found::Gone),
            path => path?,
        };
        // It may be of a backup that failed just because this did.
        let settled = OpenOptions::new().write(true).open(&path);
        let settled = settled.and_then(|file| file.sync_all());
        settled.map_err(|error| failed(&path, error))?;
        let (list, hash) = match past::read_within(&path, MAX_LIST) {
            Ok(bytes) => (List::read(&bytes), hex(&Sha256::digest(&bytes))),
            Err(error) if error.kind() == ErrorKind::FileTooLarge => {
                (Readable::Damaged, String::new())
            }
            Err(error) if is_broken(&error) => {
                if !seen.is_said_again(one.id.clone(), way) || !self.is_there() {
                    return Ok(Found::Doubtful);
                }
                (Readable::Damaged, String::new())
            }
            Err(error) => return Err(failed(&path, error)),
        };
        let list = match list {
            Readable::Whole(list) => list,
            Readable::Unknown => return Ok(Found::Gone),
            Readable::Damaged => return self.note_damaged(&one.id, &hash, seen, false),
        };
        if one.hash.as_ref().is_some_and(|hash| *hash != list.hash) {
            return Ok(Found::Gone);
        }
        if list.pieces().any(|id| seen.damaged.contains(&id)) {
            return self.note_damaged(&one.id, &list.hash, seen, false);
        }
        // Those of one folder together.
        let new: BTreeSet<PieceId> = list
            .pieces()
            .filter(|id| !seen.whole.contains(id))
            .collect();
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
        let (mut damaged, mut is_doubtful) = (HashSet::new(), false);
        for (id, found) in new.iter().zip(found) {
            match found {
                OnDrive::Whole => _ = seen.doubted.remove(&id.to_string()),
                OnDrive::Bad => _ = damaged.insert(*id),
                OnDrive::Doubtful if seen.is_said_again(id.to_string(), way) => {
                    damaged.insert(*id);
                }
                OnDrive::Doubtful => is_doubtful = true,
            }
        }
        // With the drive away nothing is there.
        if !damaged.is_empty() && !self.is_there() {
            return Err(failed(&dir, ErrorKind::NotFound.into()));
        }
        if !damaged.is_empty() {
            seen.damaged.extend(damaged);
            return self.note_damaged(&one.id, &list.hash, seen, true);
        }
        if is_doubtful {
            return Ok(Found::Doubtful);
        }
        let noted = self.note_under(seen, |notes, ids| {
            notes.lists.retain(|id, _| ids.contains(id));
            notes.told.retain(|id, _| ids.contains(id));
            let looked = (list.hash.clone(), notes.number);
            notes.lists.insert(one.id.clone(), looked);
        })?;
        Ok(match noted {
            true => {
                seen.whole.extend(list.pieces());
                Found::Whole
            }
            false => Found::Again,
        })
    }

    /// Has `change` change the notes if the store has still the number under which this
    /// was `seen`. It is given the ids of all backups that are there.
    fn note_under(
        &self,
        seen: &Seen,
        change: impl FnOnce(&mut Notes, &HashSet<String>),
    ) -> Result<bool> {
        let _changing = self.change();
        let _held = self.hold_auto()?;
        if seen.number != Some(self.notes()?.number) {
            return Ok(false);
        }
        let ids: HashSet<String> = self.ids()?.into_iter().collect();
        self.change_notes(|notes| change(notes, &ids))?;
        Ok(true)
    }

    /// Notes that this backup is damaged and in doubt. The number goes up if it `is_new`
    /// that a piece is: whatever else uses that is not whole either.
    fn note_damaged(&self, id: &str, hash: &str, seen: &mut Seen, is_new: bool) -> Result<Found> {
        let noted = self.note_under(seen, |notes, ids| {
            notes.number += u64::from(is_new);
            notes.told.insert(id.to_string(), hash.to_string());
            let there = ids.iter().cloned().collect();
            notes.doubts.insert(id.to_string(), there);
        })?;
        if !noted {
            return Ok(Found::Again);
        }
        if is_new {
            // What is damaged stays so until another raises the number.
            seen.number = seen.number.map(|number| number + 1);
            seen.whole.clear();
        }
        Ok(Found::Damaged)
    }

    /// Notes that this very list was looked at, of a backup that is made up.
    #[cfg(test)]
    pub(super) fn note_whole(&self, id: &str, hash: &str) -> Result<()> {
        self.change_notes(|notes| {
            let looked = (hash.to_string(), notes.number);
            notes.lists.insert(id.to_string(), looked);
        })
    }

    /// Whether the drive with the backups can be asked.
    fn is_there(&self) -> bool {
        std::fs::read_dir(self.pieces_dir()).is_ok() && std::fs::read_dir(self.dir()).is_ok()
    }

    /// Ends the doubt about those that a whole backup came after, and tells whether some
    /// are still in doubt: then nothing of any backup is to go. Of a damaged list, of
    /// which nothing can be read, nothing is left then. The caller keeps the backups as
    /// they are.
    pub(super) fn settle_doubts(&self) -> Result<bool> {
        let notes = self.notes()?;
        if notes.doubts.is_empty() {
            return Ok(false);
        }
        let mut good = Vec::new();
        self.scan(|head, _| {
            if notes.has(head) {
                good.push(head.id.clone());
            }
        })?;
        let mut left = notes.doubts.clone();
        left.retain(|id, there| {
            let is_over = good.iter().any(|good| !there.contains(good));
            !is_over || self.delete_damaged(id).is_err()
        });
        let is_left = !left.is_empty();
        if left.len() < notes.doubts.len() {
            self.change_notes(|notes| notes.doubts = left)?;
        }
        Ok(is_left)
    }

    /// Deletes the list of this backup if it is damaged.
    fn delete_damaged(&self, id: &str) -> Result<()> {
        let path = match self.existing(id) {
            Err(Error::UnknownBackup(_)) => return Ok(()),
            path => path?,
        };
        let is_damaged = match pieces::read_within(&path, MAX_LIST) {
            Ok(bytes) => matches!(List::read(&bytes), Readable::Damaged),
            Err(error) if error.kind() == ErrorKind::FileTooLarge || is_broken(&error) => true,
            Err(error) => return Err(failed(&path, error)),
        };
        if !is_damaged {
            return Ok(());
        }
        std::fs::remove_file(&path).map_err(|error| failed(&path, error))?;
        if self.is_kept(id) {
            let _ = std::fs::remove_file(self.mark_path(id));
        }
        Ok(())
    }

    /// Forgets what is noted of a backup that the user deleted.
    pub(super) fn forget(&self, id: &str) -> Result<()> {
        let notes = self.notes()?;
        if !notes.told.contains_key(id) && !notes.doubts.contains_key(id) {
            return Ok(());
        }
        self.change_notes(|notes| {
            notes.told.remove(id);
            notes.doubts.remove(id);
        })
    }

    /// [`Self::settle_doubts`] for whoever does not keep the backups as they are.
    pub(super) fn settle(&self) -> Result<bool> {
        let _changing = self.change();
        let _held = self.hold_auto()?;
        self.settle_doubts()
    }

    /// Whether one of the backups is in doubt.
    pub(super) fn is_in_doubt(&self) -> Result<bool> {
        Ok(!self.notes()?.doubts.is_empty())
    }

    /// Takes over what `other` says, from which all of them were copied here. They are
    /// looked at again.
    pub(super) fn take_notes_of(&self, other: &Home) -> Result<()> {
        let _changing = self.change();
        let of_other = other.notes()?;
        self.change_notes(|notes| {
            notes.number = notes.number.max(of_other.number) + 1;
            notes.lists.clear();
            notes.told.extend(of_other.told);
            notes.doubts.extend(of_other.doubts);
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
    /// Each with whether another backup is to be made if one is in doubt.
    waiting: BTreeMap<String, bool>,
    is_on: bool,
    /// The one that is looked at, and what stops that.
    now: Option<(String, CancellationToken)>,
    /// Of the servers of which something could not be read or is in doubt, how often
    /// that was tried again later.
    tried: HashMap<String, usize>,
    /// What the drive of a server could not read, and since when.
    doubted: HashMap<String, HashMap<String, Instant>>,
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

/// What a pass over the backups of one server left.
#[derive(Default)]
struct Left {
    /// Something could not be read.
    unread: bool,
    /// The drive said that it cannot read something, and is asked again.
    doubtful: bool,
    /// A backup is in doubt.
    in_doubt: bool,
}

impl Backups {
    /// Looks at the backups of all servers that were not looked at yet, behind all
    /// else: once when the app starts, after [`Self::recover`].
    pub async fn look_again(self: &Arc<Self>) {
        for id in self.ctx.store.ids() {
            locked(&self.looks.state).tried.remove(&id);
            self.look_on(&id, true);
        }
    }

    /// Returns once nothing is left to be looked at, and what may go for that is gone.
    /// What could not be read and is tried again later is not waited for.
    pub async fn all_looked_at(&self) {
        let mut is_busy = self.looks.is_busy.subscribe();
        // The sender is ours, so it does not go away.
        let _ = is_busy.wait_for(|is_busy| !is_busy).await;
    }

    /// Whether something of this server is still open since it was looked at.
    pub(super) fn is_to_look_again(&self, id: &str) -> bool {
        locked(&self.looks.state).tried.contains_key(id)
    }

    /// Has the backups of this server looked at that were not yet, and then deletes
    /// those that are too old or too many. It is not waited for.
    pub(super) fn look_behind(self: &Arc<Self>, id: &str) {
        self.look_on(id, false);
    }

    fn look_on(self: &Arc<Self>, id: &str, makes: bool) {
        let mut state = locked(&self.looks.state);
        *state.waiting.entry(id.to_string()).or_default() |= makes;
        if std::mem::replace(&mut state.is_on, true) {
            return;
        }
        self.looks.is_busy.send_replace(true);
        drop(state);
        let this = self.clone();
        tokio::spawn(async move {
            while let Some((id, makes, cancel)) = this.next_to_look_at() {
                // The thread that reads ends too when this is let go of.
                let _stops = cancel.clone().drop_guard();
                let left = this.look_over(&id, &cancel).await;
                locked(&this.looks.state).now = None;
                match left {
                    Ok(left) => this.go_on(&id, left, makes).await,
                    // Whoever stopped it has it looked at anew.
                    Err(Error::Cancelled) => {}
                    Err(_) => this.look_later(&id),
                }
            }
        });
    }

    /// Does what is to be done for what a pass has `left`.
    async fn go_on(self: &Arc<Self>, id: &str, left: Left, makes: bool) {
        if left.doubtful {
            self.look_after(id, self.options.once_more, false);
        }
        if !left.unread && !left.in_doubt {
            locked(&self.looks.state).tried.remove(id);
            return;
        }
        let is_first = !self.is_to_look_again(id);
        if left.in_doubt && (makes || is_first) {
            locked(&self.looks.state)
                .tried
                .entry(id.to_string())
                .or_default();
            // It is looked at next. One that cannot be made now is tried again.
            if let Ok(Auto::Made(_)) = self.make_another(id).await {
                self.look_on(id, false);
                return;
            }
        }
        self.look_later(id);
    }

    /// Has them looked at again after a while, each time after a longer one.
    fn look_later(self: &Arc<Self>, id: &str) {
        tracing::warn!(server = %id, "not all backups could be looked at or are whole");
        let tried = {
            let mut state = locked(&self.looks.state);
            let tried = state.tried.entry(id.to_string()).or_default();
            *tried += 1;
            *tried
        };
        if let Some(after) = self.options.look_after.get(tried - 1) {
            self.look_after(id, *after, true);
        }
    }

    fn look_after(self: &Arc<Self>, id: &str, after: Duration, makes: bool) {
        let (this, id) = (Arc::downgrade(self), id.to_string());
        let tried = locked(&self.looks.state).tried.get(&id).copied();
        tokio::spawn(async move {
            tokio::time::sleep(after).await;
            let Some(this) = this.upgrade() else {
                return;
            };
            // Not if it was tried again since.
            if !makes || locked(&this.looks.state).tried.get(&id).copied() == tried {
                this.look_on(&id, makes);
            }
        });
    }

    fn next_to_look_at(&self) -> Option<(String, bool, CancellationToken)> {
        let mut state = locked(&self.looks.state);
        let Some((id, makes)) = state.waiting.pop_first() else {
            state.is_on = false;
            self.looks.is_busy.send_replace(false);
            return None;
        };
        let cancel = CancellationToken::new();
        state.now = Some((id.clone(), cancel.clone()));
        Some((id, makes, cancel))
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

    /// Looks at all backups of this server that were not looked at yet.
    async fn look_over(self: &Arc<Self>, id: &str, cancel: &CancellationToken) -> Result<Left> {
        let mut left = Left::default();
        let Some(dir) = self.ctx.plans.get(id)?.backup.dir else {
            return Ok(left);
        };
        let doubted = locked(&self.looks.state).doubted.remove(id);
        let mut seen = Seen {
            doubted: doubted.unwrap_or_default(),
            ..Seen::default()
        };
        let mut waiting: Option<Vec<Unlooked>> = None;
        // Those that could not be read are not asked for again in this pass.
        let mut passed = HashSet::new();
        let mut is_tidy = false;
        loop {
            let (this, dir, server) = (self.clone(), dir.clone(), id.to_string());
            let (stop, was) = (cancel.clone(), (seen, waiting, passed));
            let (done, came) = tokio::sync::oneshot::channel();
            // Not one of the threads that are waited for when the app ends.
            let thread = std::thread::Builder::new().name("look at a backup".to_string());
            let thread = thread.spawn(move || {
                let (mut seen, waiting, passed) = was;
                let looked = this.look_at_next(&server, &dir, (&mut seen, waiting, &passed), &stop);
                let _ = done.send((looked, seen, passed));
            });
            thread.map_err(|error| failed(self.ctx.paths.state.as_path(), error))?;
            let (looked, back, was_passed) = came.await.map_err(|_| Error::Cancelled)?;
            (seen, passed) = (back, was_passed);
            let Some((one, found, rest)) = looked? else {
                break;
            };
            waiting = Some(rest);
            match found {
                Err(Error::Cancelled) => return Err(Error::Cancelled),
                // The others are looked at all the same.
                Err(_) => {
                    left.unread = true;
                    passed.insert(one.id);
                }
                Ok(Found::Doubtful) => {
                    left.doubtful = true;
                    passed.insert(one.id);
                }
                Ok(Found::Whole) => {
                    // The older ones can be many, and what may go now is not to wait.
                    is_tidy = one.is_newest;
                    if is_tidy {
                        until(cancel, self.tidy_behind(id)).await?;
                    }
                }
                Ok(Found::Gone) => {}
                // What was looked at before is to be looked at again.
                Ok(Found::Again) => waiting = None,
                Ok(Found::Damaged) => {
                    self.tell_damaged(id, &one);
                    waiting = None;
                }
            }
        }
        if left.doubtful {
            let mut state = locked(&self.looks.state);
            state.doubted.insert(id.to_string(), seen.doubted);
        }
        if !is_tidy {
            until(cancel, self.tidy_behind(id)).await?;
        }
        let (this, server) = (self.clone(), id.to_string());
        left.in_doubt = blocking(move || this.open(&server, &dir)?.is_in_doubt()).await?;
        Ok(left)
    }

    /// Looks at the last of those that are `waiting`, or that are found to be. Gives it
    /// with what was found and those that are left, and `None` if there is none.
    #[expect(clippy::type_complexity, reason = "it is asked for in one place")]
    fn look_at_next(
        &self,
        id: &str,
        dir: &Path,
        (seen, waiting, passed): (&mut Seen, Option<Vec<Unlooked>>, &HashSet<String>),
        cancel: &CancellationToken,
    ) -> Result<Option<(Unlooked, Result<Found>, Vec<Unlooked>)>> {
        let home = self.open(id, dir)?;
        let mut waiting = match waiting {
            Some(waiting) => waiting,
            None => home.unlooked(seen)?,
        };
        waiting.retain(|one| !passed.contains(&one.id));
        let Some(next) = waiting.pop() else {
            return Ok(None);
        };
        let way = Way {
            threads: 1,
            cancel,
            on: &|_, _| {},
            once_more: self.options.once_more,
            behind: Some(&|| self.looks.give_way(cancel)),
        };
        let found = home.look_at(&next, seen, &way);
        Ok(Some((next, found, waiting)))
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

    /// Makes another backup because one is in doubt, for what the one made last was.
    async fn make_another(self: &Arc<Self>, id: &str) -> Result<Auto> {
        let server = id.to_string();
        self.run(id, Work::Auto, move |this, job| {
            this.auto_for_doubt(job, &server)
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use std::os::windows::fs::OpenOptionsExt;
    use std::time::SystemTime;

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

    /// Looks at one backup by what was `seen`.
    fn look(home: &Home, id: &str, seen: &mut Seen) -> Found {
        let (cancel, on) = (CancellationToken::new(), |_, _| {});
        let found = home.look_at(&Unlooked::just_made(id), seen, &way(&cancel, &on));
        found.unwrap()
    }

    /// Those of `ids` that count as looked at.
    fn whole(home: &Home, ids: &[&String]) -> Vec<bool> {
        let notes = home.notes().unwrap();
        let mut whole = HashSet::new();
        home.scan(|head, _| {
            if notes.has(head) {
                whole.insert(head.id.clone());
            }
        })
        .unwrap();
        ids.iter().map(|id| whole.contains(*id)).collect()
    }

    fn damage(path: &Path) {
        std::fs::write(path, b"\0another").unwrap();
    }

    /// What was read before it was broken off can be damaged since.
    #[test]
    fn a_look_that_was_broken_off_begins_anew() {
        let dir = tempfile::tempdir().unwrap();
        let (server, home) = many(dir.path());
        let id = back_up(&server, &home);

        // Another list has its name by now.
        let other = Unlooked {
            hash: Some("another".to_string()),
            ..Unlooked::just_made(&id)
        };
        let cancel = CancellationToken::new();
        let found = home.look_at(&other, &mut Seen::default(), &way(&cancel, &|_, _| {}));
        assert_eq!(found.unwrap(), Found::Gone);

        let stop = |done, _| {
            if done >= 40 * PIECE as u64 {
                cancel.cancel();
            }
        };
        let mut seen = Seen::default();
        let ended = home.look_at(&Unlooked::just_made(&id), &mut seen, &way(&cancel, &stop));
        assert!(matches!(ended, Err(Error::Cancelled)), "{ended:?}");
        assert_eq!(whole(&home, &[&id]), [false]);

        damage(&pieces_of(&home, &id)[0].1);
        assert_eq!(look(&home, &id, &mut seen), Found::Damaged);
        assert_eq!(whole(&home, &[&id]), [false]);
    }

    /// A pass knows a piece as whole, and somebody else finds it damaged meanwhile.
    #[test]
    fn what_was_seen_under_another_number_counts_for_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let (server, home) = many(dir.path());
        let first = back_up(&server, &home);
        let second = back_up(&server, &home);
        let other = back_up(&server, &home);
        let mut behind = Seen::default();
        assert_eq!(look(&home, &first, &mut behind), Found::Whole);
        damage(&pieces_of(&home, &first)[0].1);
        // One that something holds just then loses its note as well.
        let mut options = OpenOptions::new();
        let options = options.read(true).share_mode(0);
        let held = options.open(home.existing(&first).unwrap()).unwrap();
        assert_eq!(look(&home, &second, &mut Seen::default()), Found::Damaged);
        drop(held);
        assert_eq!(whole(&home, &[&first, &second]), [false, false]);
        // What the pass knew as whole is asked again.
        assert_eq!(look(&home, &other, &mut behind), Found::Again);
        assert_eq!(look(&home, &other, &mut behind), Found::Damaged);

        let third = back_up(&server, &home);
        assert_eq!(look(&home, &third, &mut behind), Found::Again);
        assert_eq!(whole(&home, &[&first, &second, &third]), [false; 3]);
        assert_eq!(look(&home, &third, &mut behind), Found::Whole);
        assert_eq!(
            whole(&home, &[&first, &second, &third]),
            [false, false, true]
        );
    }

    /// Windows may have in its memory what the drive has not.
    #[test]
    fn while_one_is_in_doubt_a_new_one_takes_over_only_what_the_drive_has() {
        let dir = tempfile::tempdir().unwrap();
        let (server, home) = many(dir.path());
        let first = back_up(&server, &home);
        damage(&pieces_of(&home, &first)[0].1);
        assert_eq!(look(&home, &first, &mut Seen::default()), Found::Damaged);
        let before = past::tests::asked_in(dir.path());
        back_up(&server, &home);
        assert!(past::tests::asked_in(dir.path()) >= before + 64);
    }

    /// Or the next backup there would take away what only the damaged one names.
    #[test]
    fn what_is_in_doubt_is_so_where_all_was_moved_to_too() {
        let dir = tempfile::tempdir().unwrap();
        let (server, home) = many(dir.path());
        let first = back_up(&server, &home);
        damage(&pieces_of(&home, &first)[0].1);
        assert_eq!(look(&home, &first, &mut Seen::default()), Found::Damaged);
        let other = Home::create(&dir.path().join("other"), &server).unwrap();
        std::fs::create_dir_all(other.pieces_dir()).unwrap();
        std::fs::create_dir_all(other.notes_path().with_file_name("lists")).unwrap();
        assert!(!other.is_in_doubt().unwrap());
        other.take_notes_of(&home).unwrap();
        assert!(other.is_in_doubt().unwrap() && other.settle().unwrap());
        assert_eq!(other.notes().unwrap().doubts, home.notes().unwrap().doubts);
    }

    /// Nor is a look worth anything during which that happened.
    #[test]
    fn a_look_that_ends_under_another_number_notes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let (server, home) = many(dir.path());
        let id = back_up(&server, &home);
        let raise = |done, _| {
            if done == PIECE as u64 {
                let _changing = home.change();
                home.raise().unwrap();
            }
        };
        let cancel = CancellationToken::new();
        let mut seen = Seen::default();
        let found = home.look_at(&Unlooked::just_made(&id), &mut seen, &way(&cancel, &raise));
        assert_eq!(found.unwrap(), Found::Again);
        assert_eq!(whole(&home, &[&id]), [false]);
    }

    /// The new one is judged by what the drive has now.
    #[test]
    fn a_piece_that_is_written_again_is_not_remembered_as_damaged() {
        let dir = tempfile::tempdir().unwrap();
        let (server, home) = many(dir.path());
        let first = back_up(&server, &home);
        let second = back_up(&server, &home);
        let (id, path) = pieces_of(&home, &first).remove(0);
        damage(&path);
        let mut behind = Seen::default();
        assert_eq!(look(&home, &second, &mut behind), Found::Damaged);
        // To the end of the pass it is, and the number goes up only once for it.
        let number = home.notes().unwrap().number;
        assert_eq!(look(&home, &first, &mut behind), Found::Damaged);
        assert_eq!(home.notes().unwrap().number, number);
        assert!(behind.damaged.contains(&id));

        let third = back_up(&server, &home);
        assert_eq!(look(&home, &third, &mut behind), Found::Again);
        assert_eq!(look(&home, &third, &mut behind), Found::Whole);
        // All of them are there still, and may go as any other from now on.
        assert!(!home.settle().unwrap());
        assert_eq!(home.ids().unwrap().len(), 3);
        let all = home.weigh_readable().unwrap();
        assert_eq!(all.iter().filter(|one| one.damaged).count(), 2);
        // Those that were told are not looked at again.
        assert_eq!(home.look_at_all().unwrap(), 0);
        assert_eq!(
            whole(&home, &[&first, &second, &third]),
            [false, false, true]
        );
    }

    /// `ERROR_IO_DEVICE` may be of a cable.
    #[test]
    fn what_a_drive_cannot_read_is_bad_only_if_it_says_so_twice() {
        for (code, times, expected) in [(1117, 1, 0), (1117, 2, 1), (23, 2, 1)] {
            for is_list in [false, true] {
                let dir = tempfile::tempdir().unwrap();
                let (server, home) = many(dir.path());
                let id = back_up(&server, &home);
                let name = match is_list {
                    true => format!("{id}.json"),
                    false => pieces_of(&home, &id)[3].0.to_string(),
                };
                past::tests::fail(&name, code, times);
                assert_eq!(home.look_at_all().unwrap(), expected, "{code} {times}");
                assert_eq!(whole(&home, &[&id]), [expected == 0]);
                assert_eq!(home.is_in_doubt().unwrap(), expected == 1);
            }
        }
        // Anything else says nothing of the piece.
        let dir = tempfile::tempdir().unwrap();
        let (server, home) = many(dir.path());
        let id = back_up(&server, &home);
        past::tests::fail(&pieces_of(&home, &id)[3].0.to_string(), 32, 1);
        assert!(home.look_at_all().is_err());
        assert_eq!(home.look_at_all().unwrap(), 0);
    }

    /// Those of other servers are looked at meanwhile.
    #[test]
    fn nobody_waits_until_a_drive_is_asked_again() {
        let dir = tempfile::tempdir().unwrap();
        let (server, home) = many(dir.path());
        let id = back_up(&server, &home);
        let name = pieces_of(&home, &id)[3].0.to_string();
        past::tests::fail(&name, 1117, 3);
        let cancel = CancellationToken::new();
        let way = Way {
            once_more: Duration::from_secs(3600),
            ..way(&cancel, &|_, _| {})
        };
        let mut seen = Seen::default();
        let begin = Instant::now();
        for _ in 0..2 {
            let found = home.look_at(&Unlooked::just_made(&id), &mut seen, &way);
            assert_eq!(found.unwrap(), Found::Doubtful);
        }
        assert!(begin.elapsed() < Duration::from_secs(60));
        let first = seen.doubted.get_mut(&name).unwrap();
        *first = first.checked_sub(way.once_more).unwrap();
        let found = home.look_at(&Unlooked::just_made(&id), &mut seen, &way);
        assert_eq!(found.unwrap(), Found::Damaged);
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
