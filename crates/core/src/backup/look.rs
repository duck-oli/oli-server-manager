//! Looking at the automatic backups once more after they were made.
//!
//! A drive can say that it has written what it has not, or something else. So a new
//! backup counts as a reason to let an older one go only once what is new in it was
//! read from the drive again, and is what its names say. That takes as long as the
//! writing did, so it goes on behind the backup, after all else that wants the drive.
//! Only where what is on the server is about to go for something else is it waited for.
//!
//! Which backups were looked at is noted beside their folders. A note that is lost has
//! them looked at again.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs::OpenOptions;
use std::io::ErrorKind;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use super::auto::{Head, List, locked, order};
use super::past;
use super::pieces::{self, PIECE, PieceId};
use super::place::Home;
use super::service::{Backups, Work, blocking};
use super::{Auto, Cause};
use crate::files::handles::{failed, is_sharing_violation};
use crate::store::write_atomic;
use crate::together::{each, quietly};
use crate::{Error, Result, exchange};

/// Beside the folders of the lists and of the pieces, so that versions that know
/// nothing of it do not take it for a list they cannot read.
pub(super) const NOTES: &str = "looked.json";
const SCHEMA: u32 = 1;
/// More than the notes of all backups a server can have.
const MAX_NOTES: u64 = 16 << 20;
/// How often it is noted how far a look has come.
const NOTE_EVERY: Duration = Duration::from_secs(20);
/// How long whoever needs the folder waits for the looking to let go of it.
const LET_GO: Duration = Duration::from_secs(5);

/// The backups that were looked at: of each the hash of the very list.
#[derive(Default, Serialize, Deserialize)]
pub(super) struct Notes {
    schema: u32,
    lists: BTreeMap<String, String>,
    /// How far the look at one more has come: a large one can take longer than the app
    /// is open.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    begun: Option<Begun>,
}

#[derive(Clone, Serialize, Deserialize)]
struct Begun {
    /// The backup, and the hash of its list.
    id: String,
    hash: String,
    /// All of its pieces up to this one are what they are to be.
    to: PieceId,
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
    /// It is not there any more, or another one is in its place.
    Gone,
    /// These of its pieces are not what they are to be.
    Bad(HashSet<PieceId>),
    /// Its list is not.
    BadList,
}

/// One that was not looked at yet.
pub(super) struct Unlooked {
    pub(super) id: String,
    hash: String,
    pub(super) cause: Cause,
    pub(super) clean: bool,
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
    note_every: Duration,
}

impl<'a> Way<'a> {
    pub(super) fn new(
        threads: usize,
        cancel: &'a CancellationToken,
        on: &'a (dyn Fn(u64, u64) + Sync),
    ) -> Way<'a> {
        Way {
            threads,
            cancel,
            on,
            note_every: NOTE_EVERY,
        }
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
    pub(super) fn looked(&self) -> Notes {
        let bytes = pieces::read_within(&self.auto().join(NOTES), MAX_NOTES);
        let notes = bytes.ok().and_then(|bytes| {
            let notes: Notes = serde_json::from_slice(&bytes).ok()?;
            (notes.schema == SCHEMA).then_some(notes)
        });
        notes.unwrap_or_default()
    }

    /// Reads back from the drive what is new in all automatic backups that were not
    /// looked at yet. Tells how many are bad. While one cannot be read it fails.
    pub fn look_at_all(&self) -> Result<usize> {
        let cancel = CancellationToken::new();
        let way = Way::new(super::auto::THREADS, &cancel, &|_, _| {});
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
        let mut left = Vec::new();
        self.scan(|head, list| {
            if notes.has(head) {
                sure.extend(list.pieces());
                return;
            }
            // Those that came after it have most of its pieces too.
            if let Some(begun) = &notes.begun
                && (&begun.id, &begun.hash) == (&head.id, &head.hash)
            {
                sure.extend(list.pieces().filter(|id| *id <= begun.to));
            }
            let one = Unlooked {
                id: head.id.clone(),
                hash: head.hash.clone(),
                cause: head.cause.clone(),
                clean: !head.unclean,
            };
            left.push(((head.number, head.at), one));
        })?;
        left.sort_by(|(a, one), (b, other)| (a, order(&one.id)).cmp(&(b, order(&other.id))));
        Ok(Looking {
            sure,
            left: left.into_iter().map(|(_, one)| one).collect(),
        })
    }

    /// [`Looking::look_at`].
    fn look_at(&self, one: &Unlooked, sure: &mut HashSet<PieceId>, way: &Way) -> Result<Found> {
        let path = match self.existing(&one.id) {
            Err(Error::UnknownBackup(_)) => return Ok(Found::Gone),
            path => path?,
        };
        let unread = |error| failed(&path, error);
        // It may be of a backup that failed just because this did.
        let settled = OpenOptions::new().write(true).open(&path);
        settled.and_then(|file| file.sync_all()).map_err(unread)?;
        let list = match past::read_within(&path, super::auto::MAX_LIST) {
            Ok(bytes) => List::from_bytes(&bytes),
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Found::Gone),
            Err(error) if is_bad(&error) => None,
            Err(error) => return Err(unread(error)),
        };
        let Some(list) = list else {
            return Ok(Found::BadList);
        };
        if list.hash != one.hash {
            return Ok(Found::Gone);
        }
        // Those of one folder together.
        let new: BTreeSet<PieceId> = list.pieces().filter(|id| !sure.contains(id)).collect();
        let new: Vec<PieceId> = new.into_iter().collect();
        let (done, total) = (AtomicU64::new(0), (new.len() * PIECE) as u64);
        let dir = self.pieces_dir();
        let is_whole = |id: &PieceId| {
            if way.cancel.is_cancelled() {
                return Err(Error::Cancelled);
            }
            let is_whole = pieces::is_on_drive(&dir, *id)?;
            let done = done.fetch_add(PIECE as u64, Ordering::Relaxed) + PIECE as u64;
            (way.on)(done, total);
            Ok(is_whole)
        };
        let mut bad = HashSet::new();
        let mut noted = Instant::now();
        for some in new.chunks(16 * way.threads.max(1)) {
            let are_whole = each(some, way.threads, is_whole)?;
            let found = some.iter().zip(&are_whole);
            bad.extend(found.filter(|(_, is_whole)| !**is_whole).map(|(id, _)| *id));
            if bad.is_empty()
                && noted.elapsed() >= way.note_every
                && let Some(to) = some.last()
            {
                self.note_begun(one, *to)?;
                noted = Instant::now();
            }
        }
        if !bad.is_empty() {
            return Ok(match self.existing(&one.id) {
                Err(Error::UnknownBackup(_)) => Found::Gone,
                _ => Found::Bad(bad),
            });
        }
        if !self.note(&one.id, &one.hash)? {
            return Ok(Found::Gone);
        }
        sure.extend(list.pieces());
        Ok(Found::Whole)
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
        let mut notes = self.looked();
        notes.schema = SCHEMA;
        notes.lists.retain(|id, _| ids.contains(id));
        notes.lists.insert(id.to_string(), hash.to_string());
        notes.begun = notes.begun.filter(|begun| begun.id != id);
        self.write_notes(&notes)?;
        Ok(true)
    }

    fn note_begun(&self, one: &Unlooked, to: PieceId) -> Result<()> {
        let _changing = self.change();
        let _held = self.hold_auto()?;
        let mut notes = self.looked();
        notes.schema = SCHEMA;
        notes.begun = Some(Begun {
            id: one.id.clone(),
            hash: one.hash.clone(),
            to,
        });
        self.write_notes(&notes)
    }

    /// Has this folder say of the backups what `other` says, from which all of them
    /// were copied here and read back.
    pub(super) fn take_notes_of(&self, other: &Home) -> Result<()> {
        let _changing = self.change();
        let mut notes = self.looked();
        let of_other = other.looked();
        if of_other.lists.is_empty() {
            return Ok(());
        }
        notes.schema = SCHEMA;
        notes.lists.extend(of_other.lists);
        self.write_notes(&notes)
    }

    fn write_notes(&self, notes: &Notes) -> Result<()> {
        let path = self.auto().join(NOTES);
        let bytes = serde_json::to_vec(notes).map_err(|source| Error::Json {
            path: path.clone(),
            source,
        })?;
        write_atomic(&path, &bytes)
    }
}

/// Whether what cannot be read is broken, and not only out of reach for now.
pub(super) fn is_bad(error: &std::io::Error) -> bool {
    // `ERROR_CRC`, `ERROR_SECTOR_NOT_FOUND`, `ERROR_READ_FAULT`, `ERROR_IO_DEVICE`,
    // `ERROR_FILE_CORRUPT` and `ERROR_DISK_CORRUPT`.
    let is_broken = matches!(
        error.raw_os_error(),
        Some(23 | 27 | 30 | 1117 | 1392 | 1393)
    );
    let is_other = matches!(
        error.kind(),
        ErrorKind::NotFound | ErrorKind::FileTooLarge | ErrorKind::InvalidData
    );
    (is_broken || is_other) && !is_sharing_violation(error)
}

/// The servers whose backups are still to be looked at, one after the other.
#[derive(Default)]
pub(super) struct Looks {
    state: Mutex<State>,
    /// Whether something is still to be looked at.
    is_busy: watch::Sender<bool>,
}

#[derive(Default)]
struct State {
    waiting: BTreeSet<String>,
    is_on: bool,
    /// The one that is looked at, and what stops that.
    now: Option<(String, CancellationToken)>,
    /// The backups that were made in the place of a bad one. If such a one is bad too,
    /// it is no use to make another.
    made_anew: HashSet<String>,
}

impl Backups {
    /// Looks at the backups of all servers that were not looked at yet, behind all
    /// else: once when the app starts, after [`Self::recover`].
    pub async fn look_again(self: &Arc<Self>) {
        for id in self.ctx.store.ids() {
            self.look_behind(&id);
        }
    }

    /// Returns once nothing is left to be looked at, and what may go for that is gone.
    pub async fn all_looked_at(&self) {
        let mut is_busy = self.looks.is_busy.subscribe();
        // The sender is ours, so it does not go away.
        let _ = is_busy.wait_for(|is_busy| !is_busy).await;
    }

    /// Has the backups of this server looked at that were not yet, and then deletes
    /// those that are too old or too many. It is not waited for.
    pub(super) fn look_behind(self: &Arc<Self>, id: &str) {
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
                if let Err(error) = this.look_over(&id, &cancel).await
                    && !matches!(error, Error::Cancelled)
                {
                    tracing::warn!(server = %id, "cannot look at the backups");
                }
                locked(&this.looks.state).now = None;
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
        let end = std::time::Instant::now() + LET_GO;
        loop {
            {
                let mut state = locked(&self.looks.state);
                state.waiting.remove(id);
                match &state.now {
                    Some((now, cancel)) if now == id => cancel.cancel(),
                    _ => return,
                }
            }
            if std::time::Instant::now() >= end {
                return;
            }
            std::thread::sleep(super::live::POLL);
        }
    }

    async fn look_over(self: &Arc<Self>, id: &str, cancel: &CancellationToken) -> Result<()> {
        let Some(dir) = self.ctx.plans.get(id)?.backup.dir else {
            return Ok(());
        };
        let (this, server) = (self.clone(), id.to_string());
        let (home, mut looking) = blocking(move || {
            let home = this.open(&server, &dir)?;
            let looking = home.looking()?;
            Ok((home, looking))
        })
        .await?;
        let mut is_newest = true;
        let mut is_tidy = true;
        while let Some(next) = looking.left.pop() {
            let (done, came) = tokio::sync::oneshot::channel();
            let (of, stop) = (home.clone(), cancel.clone());
            // Not one of the threads that are waited for when the app ends.
            let thread = std::thread::Builder::new().name("look at a backup".to_string());
            let thread = thread.spawn(move || {
                let way = Way::new(1, &stop, &|_, _| {});
                let found = quietly(|| looking.look_at(&of, &next, &way));
                drop(of);
                let _ = done.send((found, looking, next));
            });
            thread.map_err(|error| failed(home.dir(), error))?;
            let (found, back, one) = came.await.map_err(|_| Error::Cancelled)?;
            looking = back;
            match found? {
                // The older ones can be many, and what may go now is not to wait.
                Found::Whole if is_newest => self.tidy_behind(id).await,
                Found::Whole => is_tidy = false,
                Found::Gone => {}
                Found::Bad(bad) if is_newest => {
                    drop(home);
                    return self.make_anew(id, one, bad).await;
                }
                Found::BadList if is_newest => {
                    let of = home.clone();
                    let list = one.id.clone();
                    blocking(move || of.delete_auto(&list)).await?;
                    drop(home);
                    return self.make_anew(id, one, HashSet::new()).await;
                }
                Found::Bad(_) | Found::BadList => {
                    tracing::warn!(server = %id, "an older backup is damaged and is kept");
                }
            }
            is_newest = false;
        }
        drop(home);
        if !is_tidy {
            self.tidy_behind(id).await;
        }
        Ok(())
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

    /// Tells that the backup `one` failed, and makes another in its place with the
    /// pieces that are `bad` written again. The bad one goes when that is there.
    async fn make_anew(
        self: &Arc<Self>,
        id: &str,
        one: Unlooked,
        bad: HashSet<PieceId>,
    ) -> Result<()> {
        self.tell_failed(id, &one.cause, &Error::BackupDamaged(one.id.clone()));
        if locked(&self.looks.state).made_anew.remove(&one.id) {
            return Ok(());
        }
        let (server, cause) = (id.to_string(), one.cause.clone());
        let made = self.run(id, Work::Auto, move |this, job| {
            job.made_for(cause.clone());
            this.auto_anew(job, &server, cause, one.clean, bad)
        });
        let Auto::Made(made) = made.await? else {
            return Ok(());
        };
        locked(&self.looks.state).made_anew.insert(made.id);
        let bad_one = one.id;
        self.edit(id, move |home| match home.delete_auto(&bad_one) {
            // Its list was bad, or the user keeps it.
            Err(Error::UnknownBackup(_) | Error::BackupKept) => Ok(()),
            done => done,
        })
        .await?;
        self.look_behind(id);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::time::SystemTime;

    use super::super::{Progress, world};
    use super::*;

    /// A look that is broken off, as by the end of the app, goes on where it was. But
    /// what it found bad is found again.
    #[test]
    fn a_look_goes_on_where_it_was_broken_off() {
        for is_bad in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let server = crate::backup::auto::a_server(dir.path());
            for number in 0..64 {
                let path = server.dir.join(format!("world/{number}"));
                std::fs::write(path, format!("the file {number}")).unwrap();
            }
            let home = Home::create(&dir.path().join("backups"), &server).unwrap();
            let worlds = world::find(&server.dir, "world").unwrap();
            let progress = Progress {
                on: &|_, _| {},
                cancel: &CancellationToken::new(),
            };
            let now = SystemTime::now();
            let made = home.back_up(&server, &worlds, Cause::Manual, now, &progress);
            made.unwrap();
            let mut looking = home.looking().unwrap();
            let one = looking.left.pop().unwrap();
            let list = List::from_bytes(&std::fs::read(home.existing(&one.id).unwrap()).unwrap());
            let first = list.unwrap().pieces().min().unwrap();
            let first = home
                .pieces_dir()
                .join(first.to_string().split_at(2).0)
                .join(first.to_string());
            let break_it = || std::fs::write(&first, b"\0another").unwrap();
            if is_bad {
                break_it();
            }

            // Another list has its name by now.
            let other = Unlooked {
                hash: "another".to_string(),
                ..home.looking().unwrap().left.pop().unwrap()
            };
            let way = Way::new(1, progress.cancel, &|_, _| {});
            let found = home.looking().unwrap().look_at(&home, &other, &way);
            assert_eq!(found.unwrap(), Found::Gone);

            let cancel = CancellationToken::new();
            let on = |done, _| {
                if done >= 40 * PIECE as u64 {
                    cancel.cancel();
                }
            };
            let way = Way {
                note_every: Duration::ZERO,
                ..Way::new(1, &cancel, &on)
            };
            let ended = looking.look_at(&home, &one, &way);
            assert!(matches!(ended, Err(Error::Cancelled)), "{ended:?}");
            assert!(!home.looked().lists.contains_key(&one.id));

            // It is not read again, so nothing is seen of this.
            break_it();
            let total = AtomicU64::new(0);
            let on = |_, of| total.store(of, Ordering::Relaxed);
            let cancel = CancellationToken::new();
            let found = home.looking().unwrap();
            let found = { found }.look_at(&home, &one, &Way::new(1, &cancel, &on));
            let read = total.into_inner() / PIECE as u64;
            match (is_bad, found.unwrap()) {
                (true, Found::Bad(bad)) => assert_eq!((bad.len(), read), (1, 65)),
                (false, Found::Whole) => assert_eq!(read, 65 - 32),
                (_, other) => panic!("{other:?}"),
            }
        }
    }
}
