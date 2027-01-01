//! Looking at the automatic backups once more after they were made.
//!
//! A drive can say that it has written what it has not, or something else. So a new
//! backup counts as a reason to let an older one go only once what is new in it was
//! read from the drive again, and is what its names say. That takes as long as the
//! writing did, so it goes on behind the backup, after all else that wants the drive.
//! Only where what is on the server is about to go for something else is it waited for:
//! then all of the backup is read, and what goes on behind rests meanwhile.
//!
//! What is known by that is kept in memory only, for this run of the app: something on
//! the disk could be older than what it tells of, after a power cut or another version
//! of the app. So the first look of a run reads all of the newest backup, and no older
//! one goes before that was found whole.
//!
//! The store has a number, which goes up when a piece is found damaged and whenever one
//! is written again. That a backup is whole was found under a number, and holds only as
//! long as that is the one of the store.
//!
//! A backup that was found bad is in doubt until one that was begun after that is whole.
//! Until then nothing of any backup goes. A list that is damaged is not removed before
//! that either, so it is found again in the next run.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs::OpenOptions;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use super::auto::{Head, List, MAX_LIST, Readable, THREADS, locked, moment_of, order};
use super::keep::Age;
use super::past;
use super::pieces::{self, OnDrive, PIECE, PieceId};
use super::place::Home;
use super::service::{Backups, Work, blocking};
use super::{Auto, Cause};
use crate::files::handles::failed;
use crate::together::{each, quietly};
use crate::{Error, Result, exchange};

/// How long whoever needs the folder waits for the looking to let go of it.
const LET_GO: Duration = Duration::from_secs(5);

/// What is known of the backups in a folder, in this run of the app.
#[derive(Default)]
pub(super) struct Notes {
    /// The number of the store: it goes up when a piece is written again or found bad.
    number: u64,
    /// How often lists or pieces went. Only looks under way ask for it: what they have seen
    /// of the pieces may be gone. What was found whole stays so, as only pieces go that
    /// no list names which can be read.
    gone: u64,
    /// Goes up with each backup that is begun and each that is found bad.
    order: u64,
    /// What is known of each backup. It is asked for only by [`Notes::about`] and written
    /// only by [`Notes::note`], with the hash of the list: a name says nothing, as another
    /// list can come in its place.
    known: HashMap<String, About>,
    /// Those whose list was in doubt, until they are found whole. What took the list may
    /// have taken pieces too, also such as another backup was found whole with: each is
    /// read from the drive.
    anew: HashSet<String>,
    /// Those that were found bad and are still in doubt.
    doubts: BTreeMap<String, Doubt>,
    /// The lists and pieces that the drive could not read, by their names.
    unread: HashMap<String, Unread>,
}

/// What is known of the backup with this very list.
#[derive(Default)]
struct About {
    /// The hash of its list.
    hash: String,
    /// When it was begun, by the order, if it was made in this run.
    begun: Option<u64>,
    /// Since it was found whole.
    whole: Option<Whole>,
    /// Whether some of its pieces were found bad.
    is_bad: bool,
}

/// Why nothing is to go.
#[derive(Clone)]
struct Doubt {
    /// When it was found, by the order.
    found: u64,
    bad: Bad,
}

/// What of a backup is bad.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Bad {
    /// Some of the pieces that the list with this hash names. Nothing is wrong with the
    /// list.
    Pieces(String),
    /// Its list: the bytes are not what was written, or the drive said twice that it has
    /// lost the place. Whether the list goes is asked anew. With what the bytes were, if
    /// there were any.
    List(Option<Bytes>),
}

/// The hash of the bytes of a damaged list, which tells it from another one that came in
/// its place.
type Bytes = [u8; 32];

/// Since when a drive cannot read something, and when it said so last.
struct Unread {
    /// The hash of the list, as Windows still had it. `None` if that could not be told, and
    /// for a piece.
    of: Option<String>,
    first: Instant,
    last: Instant,
}

/// A backup that was found whole.
struct Whole {
    /// The number of the store when the look at it began.
    number: u64,
    age: Age,
}

impl Notes {
    /// What is known of the backup with this very list.
    fn about(&self, id: &str, hash: &str) -> Option<&About> {
        self.known.get(id).filter(|about| about.hash == hash)
    }

    /// [`Self::about`] to be written to. What was known of another list with this name is
    /// forgotten.
    fn note(&mut self, id: &str, hash: &str) -> &mut About {
        let about = self.known.entry(id.to_string()).or_default();
        if about.hash != hash {
            *about = About {
                hash: hash.to_string(),
                ..About::default()
            };
        }
        about
    }

    /// Whether this very list was found whole, and nothing speaks against it since.
    pub(super) fn has(&self, head: &Head) -> bool {
        let whole = self.about(&head.id, &head.hash);
        let whole = whole.and_then(|about| about.whole.as_ref());
        whole.is_some_and(|whole| whole.number == self.number)
    }

    /// Whether this very list was found bad. What Windows has of one that is in doubt may
    /// be right.
    pub(super) fn is_told(&self, head: &Head) -> bool {
        let doubt = self.doubts.get(&head.id);
        doubt.is_some_and(|doubt| matches!(doubt.bad, Bad::List(_)))
            || self
                .about(&head.id, &head.hash)
                .is_some_and(|about| about.is_bad)
    }

    pub(super) fn is_in_doubt(&self) -> bool {
        !self.doubts.is_empty()
    }

    /// The list of this backup is in doubt from here on, and nothing speaks for the backup
    /// any more, also if that very list can be read again.
    fn doubt_list(&mut self, id: &str) {
        self.gone += 1;
        self.known.remove(id);
        self.anew.insert(id.to_string());
    }

    fn is_doubted(&self, id: &str) -> bool {
        self.doubts.contains_key(id)
    }

    /// Forgets all that is known of a backup whose list goes or is gone: if one comes back
    /// in its place, its pieces may be gone.
    pub(super) fn forget(&mut self, id: &str) {
        self.gone += 1;
        self.known.remove(id);
        self.unread.remove(id);
        self.doubts.remove(id);
        self.anew.remove(id);
    }

    /// Pieces go that none of the lists names that were `read` just now, each with its
    /// hash. What is known of any other list is forgotten: it may come back without its
    /// pieces. A doubt stays: a damaged list that was passed over is still there, and goes
    /// for the next good backup.
    pub(super) fn forget_others(&mut self, read: &HashMap<&str, &str>) {
        self.gone += 1;
        self.known
            .retain(|id, about| read.get(id.as_str()) == Some(&about.hash.as_str()));
        // Nor does an error of one that had this name say anything of the one that has it.
        self.unread.retain(|name, unread| {
            PieceId::parse(name).is_some()
                || read
                    .get(name.as_str())
                    .is_some_and(|hash| unread.of.as_deref() == Some(hash))
        });
    }

    /// The drive cannot read this now, the list with the hash `of` if that is known. Tells
    /// whether it says so for `once_more` already.
    fn is_unread_since(&mut self, name: &str, of: Option<&str>, once_more: Duration) -> bool {
        let now = Instant::now();
        // What cannot be told may be the same.
        self.unread
            .retain(|had, unread| had != name || of.is_none() || unread.of.as_deref() == of);
        let is_new = !self.unread.contains_key(name);
        let new = Unread {
            of: of.map(str::to_string),
            first: now,
            last: now,
        };
        let unread = self.unread.entry(name.to_string()).or_insert(new);
        unread.last = now;
        !is_new && unread.first.elapsed() >= once_more
    }

    /// This was read from the drive itself: an error of before has passed. What Windows
    /// still has in its memory says nothing of the drive.
    pub(super) fn was_read(&mut self, name: &str) {
        self.unread.remove(name);
    }

    /// Forgets the errors of what nobody asked for again since `begin`.
    fn forget_unasked(&mut self, begin: Instant) {
        self.unread.retain(|_, unread| unread.last >= begin);
    }

    fn under(&self) -> Under {
        Under {
            number: self.number,
            gone: self.gone,
        }
    }

    /// The place in the order of what happens now.
    pub(super) fn next(&mut self) -> u64 {
        self.order += 1;
        self.order
    }

    /// The backup with this list is there now, and was begun at that place in the order.
    pub(super) fn made(&mut self, id: &str, hash: &str, begun: u64) {
        self.note(id, hash).begun = Some(begun);
    }

    /// Those that are whole, the one made last first, with the hashes of their lists.
    fn newest_whole(&self) -> Vec<(Age, String, String)> {
        let known = self.known.iter();
        let whole = known.filter_map(|(id, about)| Some((id, about, about.whole.as_ref()?)));
        let mut whole: Vec<_> = whole
            .filter(|(.., whole)| whole.number == self.number)
            .map(|(id, about, whole)| (whole.age, id.clone(), about.hash.clone()))
            .collect();
        whole.sort_by(|a, b| b.cmp(a));
        whole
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
    /// The backup that was made just now, with the list that has this hash.
    pub(super) fn just_made(id: &str, hash: &str) -> Unlooked {
        Unlooked {
            hash: Some(hash.to_string()),
            ..Unlooked::named(id)
        }
    }

    /// The one that has this name, whatever its list is found to be.
    fn named(id: &str) -> Unlooked {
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

/// What was seen of the pieces of one store while nothing went and it had one number.
#[derive(Default)]
pub(super) struct Seen {
    under: Option<Under>,
    whole: HashSet<PieceId>,
    damaged: HashSet<PieceId>,
}

/// The number of a store, and how many lists went.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Under {
    number: u64,
    gone: u64,
}

impl Seen {
    /// Forgets what was seen under others: pieces were written again since, were found
    /// damaged or are gone. Tells whether there were some.
    fn begin(&mut self, under: Under) -> bool {
        let before = self.under.replace(under);
        if before == Some(under) {
            return false;
        }
        self.whole.clear();
        self.damaged.clear();
        before.is_some()
    }
}

impl Home {
    /// What is known of the backups. It is not to be held while the drive is asked.
    pub(super) fn noted(&self) -> MutexGuard<'_, Notes> {
        locked(&self.notes)
    }

    /// Gives the store its next number: no backup counts as looked at any more. The
    /// caller keeps the backups as they are.
    pub(super) fn raise(&self) {
        self.noted().number += 1;
    }

    /// What a look begins under, while no backup is made.
    fn under(&self) -> Under {
        let _changing = self.change();
        self.noted().under()
    }

    /// The age of the last one that is whole and still there.
    pub(super) fn proof(&self) -> Option<Age> {
        let whole = self.noted().newest_whole().into_iter();
        let mut there = whole.filter(|(_, id, hash)| self.is_the_list(id, hash));
        there.next().map(|(age, ..)| age)
    }

    /// Reads back from the drive what is new in the automatic backup made last, and the
    /// lists that cannot be read. Tells how many are bad. While that cannot be told it
    /// fails.
    pub fn look_at_all(&self) -> Result<usize> {
        let way = Way {
            threads: THREADS,
            cancel: &CancellationToken::new(),
            on: &|_, _| {},
            once_more: Duration::ZERO,
            behind: None,
        };
        let mut seen = Seen::default();
        let mut left = self.unlooked(&mut seen, true)?;
        let mut bad = 0;
        while let Some(next) = left.pop() {
            match self.look_at(&next, &mut seen, &way)? {
                Found::Whole | Found::Gone => continue,
                Found::Damaged => bad += 1,
                Found::Doubtful | Found::Again => {}
            }
            left = self.unlooked(&mut seen, true)?;
        }
        Ok(bad)
    }

    /// What is still to be looked at: the lists that cannot be read, and the backup made
    /// last, at the end, if one is to be `read`. `seen` gets to know the pieces of those
    /// that were.
    fn unlooked(&self, seen: &mut Seen, read: bool) -> Result<Vec<Unlooked>> {
        seen.begin(self.under());
        // Each with what it is sorted by, and whether it is to be looked at.
        let mut all = Vec::new();
        let lists = self.scan(|head, list| {
            let (is_whole, is_told) = {
                let notes = self.noted();
                (notes.has(head), notes.is_told(head))
            };
            if is_whole {
                seen.whole.extend(list.pieces());
            }
            let one = Unlooked {
                id: head.id.clone(),
                hash: Some(head.hash.clone()),
                cause: head.cause.clone(),
                is_newest: false,
            };
            all.push(((head.number, head.at), one, read && !is_whole && !is_told));
        })?;
        // Of one that cannot be read only its name says when it was made. It passes for
        // the last one if none was made later, and the cause of that one for its own.
        all.sort_by(|(a, one, _), (b, other, _)| (a, order(&one.id)).cmp(&(b, order(&other.id))));
        if let Some((_, older)) = all.split_last_mut() {
            older.iter_mut().for_each(|(.., is_left)| *is_left = false);
        }
        let latest = all.iter().map(|((_, at), ..)| *at).max();
        let cause = all.last().map(|(_, one, _)| one.cause.clone());
        for unread in lists.unread {
            let at = moment_of(&unread.id).unwrap_or(0);
            let is_last = latest.is_none_or(|latest| at > latest);
            let is_left = !self.noted().is_doubted(&unread.id);
            let one = Unlooked {
                cause: cause.clone().unwrap_or(Cause::Manual),
                is_newest: false,
                ..Unlooked::named(&unread.id)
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
        if seen.begin(self.under()) {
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
        let list = match list_on_drive(&path) {
            Ok((found, bytes)) => {
                self.noted().was_read(&one.id);
                (found, bytes)
            }
            Err(error) if is_lost(&error) => {
                let is_lost = {
                    let of = one.hash.as_deref();
                    self.noted().is_unread_since(&one.id, of, way.once_more)
                };
                if !is_lost || !self.is_there() {
                    return Ok(Found::Doubtful);
                }
                return Ok(self.note_bad(&one.id, seen, (Bad::List(None), false)));
            }
            Err(error) => return Err(failed(&path, error)),
        };
        let list = match list {
            (Readable::Whole(list), _) => list,
            (Readable::Unknown, _) => return Ok(Found::Gone),
            (Readable::Damaged, bytes) => {
                return Ok(self.note_bad(&one.id, seen, (Bad::List(bytes), false)));
            }
        };
        if one.hash.as_ref().is_some_and(|hash| *hash != list.hash) {
            return Ok(Found::Gone);
        }
        if list.pieces().any(|id| seen.damaged.contains(&id)) {
            return Ok(self.note_bad(&one.id, seen, (Bad::Pieces(list.hash), false)));
        }
        let is_anew = self.noted().anew.contains(&one.id);
        // Those of one folder together.
        let new: BTreeSet<PieceId> = list
            .pieces()
            .filter(|id| is_anew || !seen.whole.contains(id))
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
                OnDrive::Whole => self.noted().was_read(&id.to_string()),
                OnDrive::Bad => _ = damaged.insert(*id),
                OnDrive::Doubtful => {
                    let mut notes = self.noted();
                    match notes.is_unread_since(&id.to_string(), None, way.once_more) {
                        true => _ = damaged.insert(*id),
                        false => is_doubtful = true,
                    }
                }
            }
        }
        // With the drive away nothing is there.
        if !damaged.is_empty() && !self.is_there() {
            return Err(failed(&dir, ErrorKind::NotFound.into()));
        }
        if !damaged.is_empty() {
            seen.damaged.extend(damaged);
            return Ok(self.note_bad(&one.id, seen, (Bad::Pieces(list.hash), true)));
        }
        if is_doubtful {
            return Ok(Found::Doubtful);
        }
        let is_noted = self.note_under(seen, |notes| {
            let whole = Whole {
                number: notes.number,
                age: list.age(),
            };
            notes.note(&one.id, &list.hash).whole = Some(whole);
            notes.anew.remove(&one.id);
        });
        Ok(match is_noted {
            true => {
                seen.whole.extend(list.pieces());
                Found::Whole
            }
            false => Found::Again,
        })
    }

    /// Has `change` change the notes if the store is still what this was `seen` under. Not
    /// while whoever makes or deletes a backup goes by them.
    fn note_under(&self, seen: &Seen, change: impl FnOnce(&mut Notes)) -> bool {
        let _changing = self.change();
        let mut notes = self.noted();
        let is_same = seen.under == Some(notes.under());
        if is_same {
            change(&mut notes);
        }
        is_same
    }

    /// Notes what is bad of this backup, which is in doubt then. The number goes up if it
    /// `is_new` that a piece is: whatever else uses that is not whole either.
    fn note_bad(&self, id: &str, seen: &mut Seen, (bad, is_new): (Bad, bool)) -> Found {
        let is_list = matches!(bad, Bad::List(_));
        let is_noted = self.note_under(seen, |notes| {
            notes.number += u64::from(is_new);
            match &bad {
                Bad::Pieces(hash) => notes.note(id, hash).is_bad = true,
                Bad::List(_) => notes.doubt_list(id),
            }
            let found = notes.next();
            notes.doubts.insert(id.to_string(), Doubt { found, bad });
        });
        if !is_noted {
            return Found::Again;
        }
        if let (true, Some(under)) = (is_new, &mut seen.under) {
            // What is damaged stays so until another raises the number.
            under.number += 1;
            seen.whole.clear();
        }
        if let (true, Some(under)) = (is_list, &mut seen.under) {
            under.gone += 1;
            seen.whole.clear();
        }
        Found::Damaged
    }

    /// Whether the drive with the backups can be asked.
    fn is_there(&self) -> bool {
        let folders = [
            self.dir().to_path_buf(),
            self.lists_dir(),
            self.pieces_dir(),
        ];
        folders.iter().all(|dir| std::fs::read_dir(dir).is_ok())
    }

    /// When the last one was begun that is whole, by the order, and the hashes of the
    /// lists that can be read, by their names.
    fn last_good(&self) -> Result<(Option<u64>, HashMap<String, String>)> {
        let (mut good, mut there) = (None, HashMap::new());
        self.scan(|head, _| {
            there.insert(head.id.clone(), head.hash.clone());
            let notes = self.noted();
            let is_in_doubt = notes.doubts.get(&head.id);
            let is_in_doubt = is_in_doubt.is_some_and(|doubt| matches!(doubt.bad, Bad::List(_)));
            if notes.has(head) && !is_in_doubt {
                let about = notes.about(&head.id, &head.hash);
                good = good.max(about.and_then(|about| about.begun));
            }
        })?;
        Ok((good, there))
    }

    /// Whether another backup is to be made: one is in doubt and none was begun after it
    /// that is whole. The doubt can stay longer than that.
    pub(super) fn needs_another(&self) -> Result<bool> {
        if !self.is_in_doubt() {
            return Ok(false);
        }
        let (good, _) = self.last_good()?;
        let notes = self.noted();
        let mut doubts = notes.doubts.values();
        Ok(doubts.any(|doubt| good.is_none_or(|begun| begun <= doubt.found)))
    }

    /// Ends the doubts that are over and tells whether some are still there: then nothing of
    /// any backup is to go. One about pieces is over once a backup is whole that was begun
    /// after it, or the list is not there any more that names them. A list is asked for anew each time: with one that can be read, or is gone,
    /// the doubt about it is over. A damaged one, of which nothing can be read, is deleted
    /// for such a backup. The caller keeps the backups as they are.
    pub(super) fn settle_doubts(&self) -> Result<bool> {
        if !self.is_in_doubt() {
            return Ok(false);
        }
        let (good, there) = self.last_good()?;
        let doubts = self.noted().doubts.clone();
        for (id, doubt) in doubts {
            let has_good = good.is_some_and(|begun| begun > doubt.found);
            let is_over = match &doubt.bad {
                Bad::Pieces(_) if has_good => true,
                Bad::Pieces(hash) => {
                    let is_gone = match there.get(&id) {
                        Some(now) => now != hash,
                        None => self.is_gone(&id),
                    };
                    if is_gone {
                        self.noted().forget(&id);
                    }
                    is_gone
                }
                Bad::List(_) => self.is_list_settled(&id, &doubt, has_good).unwrap_or(false),
            };
            if is_over {
                self.noted().doubts.remove(&id);
            }
        }
        Ok(self.is_in_doubt())
    }

    /// Whether it is sure that there is no list with this name. With the drive away nothing
    /// is there.
    fn is_gone(&self, id: &str) -> bool {
        matches!(self.existing(id), Err(Error::UnknownBackup(_))) && self.is_there()
    }

    /// Whether the list of this backup is no longer in doubt, as it can be read or is gone.
    /// If it is damaged now and there is a good backup after it, it is deleted. With other
    /// bytes than it had it is another one, and in doubt from here on.
    fn is_list_settled(&self, id: &str, doubt: &Doubt, has_good: bool) -> Result<bool> {
        let path = match self.existing(id) {
            Err(Error::UnknownBackup(_)) => {
                let is_gone = self.is_gone(id);
                if is_gone {
                    self.noted().forget(id);
                }
                return Ok(is_gone);
            }
            path => path?,
        };
        let Some(now) = self.damage_of_list(&path, id)? else {
            return Ok(true);
        };
        if let (Bad::List(before), Some(_)) = (&doubt.bad, &now)
            && *before != now
        {
            let mut notes = self.noted();
            let is_other = before.is_some();
            let found = if is_other { notes.next() } else { doubt.found };
            let bad = Bad::List(now);
            notes.doubts.insert(id.to_string(), Doubt { found, bad });
            if is_other {
                return Ok(false);
            }
        }
        if !has_good {
            return Ok(false);
        }
        std::fs::remove_file(&path).map_err(|error| failed(&path, error))?;
        self.noted().forget(id);
        if self.is_kept(id) {
            let _ = std::fs::remove_file(self.mark_path(id));
        }
        Ok(true)
    }

    /// What the list at `path` is if it is damaged as it is now: read twice from the drive
    /// itself, its bytes are wrong. They are told if they were the same both times. Nothing
    /// that was found before counts. It cannot be told with any error, of one that is too
    /// long to be read whole, nor where a drive can only be read through the memory of
    /// Windows.
    fn damage_of_list(&self, path: &Path, id: &str) -> Result<Option<Option<Bytes>>> {
        let (list, _) = list_on_drive(path).map_err(|error| failed(path, error))?;
        self.noted().was_read(id);
        if !matches!(list, Readable::Damaged) {
            return Ok(None);
        }
        let mut read = [None; 2];
        for read in &mut read {
            let bytes = past::read_within_or_fail(path, MAX_LIST);
            let bytes = bytes.map_err(|error| failed(path, error))?;
            if !matches!(List::read(&bytes), Readable::Damaged) {
                return Ok(None);
            }
            *read = Some(Sha256::digest(&bytes).into());
        }
        Ok(Some(read[0].filter(|_| read[0] == read[1])))
    }

    /// Whether nothing of this backup can be put back, as its list is damaged now.
    pub(super) fn is_known_damaged(&self, id: &str) -> bool {
        let path = self.existing(id);
        path.and_then(|path| self.damage_of_list(&path, id))
            .is_ok_and(|damage| damage.is_some())
    }

    /// [`Self::settle_doubts`] for whoever does not keep the backups as they are.
    pub(super) fn settle(&self) -> Result<bool> {
        let _changing = self.change();
        let _held = self.hold_auto()?;
        self.settle_doubts()
    }

    /// Whether one of the backups is in doubt.
    pub(super) fn is_in_doubt(&self) -> bool {
        self.noted().is_in_doubt()
    }

    /// Notes that this very list was looked at, of a backup that is made up.
    #[cfg(test)]
    pub(super) fn note_whole(&self, id: &str, hash: &str, age: Age) {
        let mut notes = self.noted();
        let whole = Whole {
            number: notes.number,
            age,
        };
        notes.note(id, hash).whole = Some(whole);
    }

    /// As if all were still to be looked at.
    #[cfg(test)]
    pub(super) fn forget_whole(&self) {
        let mut notes = self.noted();
        notes
            .known
            .values_mut()
            .for_each(|about| about.whole = None);
    }
}

/// What the drive has as a list, and the bytes of a damaged one. Only what is wrong twice
/// is.
fn list_on_drive(path: &Path) -> io::Result<(Readable, Option<Bytes>)> {
    let read = || match past::read_within(path, MAX_LIST) {
        Ok(bytes) => Ok(match List::read(&bytes) {
            Readable::Damaged => (Readable::Damaged, Some(Sha256::digest(&bytes).into())),
            found => (found, None),
        }),
        Err(error) if error.kind() == ErrorKind::FileTooLarge => Ok((Readable::Damaged, None)),
        Err(error) => Err(error),
    };
    match read()? {
        (Readable::Damaged, _) => read(),
        found => Ok(found),
    }
}

/// Whether a drive says that what it has there is lost, as it does each time it is asked:
/// `ERROR_CRC` and `ERROR_FILE_CORRUPT`. All else can pass.
fn is_lost(error: &io::Error) -> bool {
    matches!(error.raw_os_error(), Some(23 | 1392))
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
    waiting: BTreeMap<String, Pass>,
    is_on: bool,
    /// The one that is looked at, and what stops that.
    now: Option<(String, CancellationToken)>,
    /// Of the servers of which something could not be read or is in doubt, how often
    /// that was tried again later.
    tried: HashMap<String, usize>,
    /// The servers whose newest backup was read for the limit of all servers.
    asked: HashSet<String>,
}

/// How the backups of a server are to be looked at.
#[derive(Clone, Copy, Default)]
struct Pass {
    /// Whether another backup is to be made if one is in doubt.
    makes: bool,
    /// Whether the newest backup is to be read, and not only the lists.
    reads: bool,
}

/// For what may go after a backup.
const READS: Pass = Pass {
    makes: false,
    reads: true,
};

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

/// The backup folder that a server had when a pass over its backups began.
#[derive(Debug, Clone)]
struct Place {
    dir: PathBuf,
    /// [`PlanStore::moves`](crate::plans::PlanStore::moves) at that time.
    moves: u64,
}

/// What a pass over the backups of one server left.
#[derive(Default)]
struct Left {
    /// Something could not be read.
    unread: bool,
    /// The drive said that it cannot read something, and is asked again.
    doubtful: bool,
    /// A backup is in doubt, and there is no good one after it: the folder it is in.
    needs_another: Option<Place>,
}

impl Backups {
    /// Looks at the lists of the backups of all servers, behind all else: once when the
    /// app starts, after [`Self::recover`]. What the backups hold is read only once
    /// something is to go for the newest of them.
    pub async fn look_again(self: &Arc<Self>) {
        let pass = Pass {
            makes: true,
            reads: false,
        };
        for id in self.ctx.store.ids() {
            locked(&self.looks.state).tried.remove(&id);
            self.look_on(&id, pass);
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
        self.look_on(id, READS);
    }

    /// [`Self::look_behind`] of a server that has more than the limit of all servers
    /// leaves it, of which nothing was read yet in this run of the app.
    pub(super) fn look_for_limit(self: &Arc<Self>, id: &str) {
        if locked(&self.looks.state).asked.insert(id.to_string()) {
            self.look_on(id, READS);
        }
    }

    fn look_on(self: &Arc<Self>, id: &str, pass: Pass) {
        let mut state = locked(&self.looks.state);
        let waiting = state.waiting.entry(id.to_string()).or_default();
        waiting.makes |= pass.makes;
        waiting.reads |= pass.reads;
        if std::mem::replace(&mut state.is_on, true) {
            return;
        }
        self.looks.is_busy.send_replace(true);
        drop(state);
        let this = self.clone();
        tokio::spawn(async move {
            while let Some((id, pass, cancel)) = this.next_to_look_at() {
                // The thread that reads ends too when this is let go of.
                let _stops = cancel.clone().drop_guard();
                let left = this.look_over(&id, pass.reads, &cancel).await;
                locked(&this.looks.state).now = None;
                match left {
                    Ok(left) => this.go_on(&id, left, pass).await,
                    // Whoever stopped it has it looked at anew.
                    Err(Error::Cancelled) => {}
                    Err(_) => this.look_later(&id, pass.reads),
                }
            }
        });
    }

    /// Does what is to be done for what a pass has `left`.
    async fn go_on(self: &Arc<Self>, id: &str, left: Left, pass: Pass) {
        if left.doubtful {
            let pass = Pass {
                makes: false,
                ..pass
            };
            self.look_after(id, self.options.once_more, pass);
        }
        if !left.unread && left.needs_another.is_none() {
            locked(&self.looks.state).tried.remove(id);
            return;
        }
        let is_first = !self.is_to_look_again(id);
        if let Some(place) = left.needs_another
            && (pass.makes || is_first)
        {
            locked(&self.looks.state)
                .tried
                .entry(id.to_string())
                .or_default();
            // It is looked at next. One that cannot be made now is tried again.
            match self.make_another(id, place).await {
                Ok(Some(Auto::Made(_))) => {
                    self.look_on(id, READS);
                    return;
                }
                // Whoever gave the server another folder has that one looked at.
                Ok(None) => {
                    locked(&self.looks.state).tried.remove(id);
                    return;
                }
                _ => {}
            }
        }
        self.look_later(id, pass.reads);
    }

    /// Has them looked at again after a while, each time after a longer one.
    fn look_later(self: &Arc<Self>, id: &str, reads: bool) {
        tracing::warn!(server = %id, "not all backups could be looked at or are whole");
        let tried = {
            let mut state = locked(&self.looks.state);
            let tried = state.tried.entry(id.to_string()).or_default();
            *tried += 1;
            *tried
        };
        if let Some(after) = self.options.look_after.get(tried - 1) {
            self.look_after(id, *after, Pass { makes: true, reads });
        }
    }

    fn look_after(self: &Arc<Self>, id: &str, after: Duration, pass: Pass) {
        let (this, id) = (Arc::downgrade(self), id.to_string());
        let tried = locked(&self.looks.state).tried.get(&id).copied();
        tokio::spawn(async move {
            tokio::time::sleep(after).await;
            let Some(this) = this.upgrade() else {
                return;
            };
            // Not if it was tried again since.
            if !pass.makes || locked(&this.looks.state).tried.get(&id).copied() == tried {
                this.look_on(&id, pass);
            }
        });
    }

    fn next_to_look_at(&self) -> Option<(String, Pass, CancellationToken)> {
        let mut state = locked(&self.looks.state);
        let Some((id, pass)) = state.waiting.pop_first() else {
            state.is_on = false;
            self.looks.is_busy.send_replace(false);
            return None;
        };
        let cancel = CancellationToken::new();
        state.now = Some((id.clone(), cancel.clone()));
        Some((id, pass, cancel))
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

    /// Looks at the lists of this server that cannot be read, and if it `reads` at the
    /// newest backup too.
    async fn look_over(
        self: &Arc<Self>,
        id: &str,
        reads: bool,
        cancel: &CancellationToken,
    ) -> Result<Left> {
        let mut left = Left::default();
        // Asked before the folder: one that is given since ends this pass.
        let moves = self.ctx.plans.moves(id);
        let Some(dir) = self.ctx.plans.get(id)?.backup.dir else {
            return Ok(left);
        };
        let place = Place { dir, moves };
        // Once in a pass: a list that can be read again is looked at in this one.
        if self.has_doubts(id) {
            until(cancel, self.tidy_behind(id, reads)).await?;
        }
        let begin = Instant::now();
        let mut seen = Seen::default();
        let mut waiting: Option<Vec<Unlooked>> = None;
        // Those that could not be read are not asked for again in this pass.
        let mut passed = HashSet::new();
        let mut is_tidy = false;
        loop {
            let (this, place, server) = (self.clone(), place.clone(), id.to_string());
            let (stop, was) = (cancel.clone(), (seen, waiting, passed));
            let (done, came) = tokio::sync::oneshot::channel();
            // Not one of the threads that are waited for when the app ends.
            let thread = std::thread::Builder::new().name("look at a backup".to_string());
            let thread = thread.spawn(move || {
                let (mut seen, waiting, passed) = was;
                let was = (&mut seen, waiting, &passed);
                let looked = this.look_at_next(&server, &place, was, reads, &stop);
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
                    // What may go now is not to wait for the others.
                    is_tidy = one.is_newest;
                    if is_tidy {
                        until(cancel, self.tidy_behind(id, reads)).await?;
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
        if !is_tidy {
            until(cancel, self.tidy_behind(id, reads)).await?;
        }
        let (this, server) = (self.clone(), id.to_string());
        let needs_another = move || this.needs_another_in(&server, &place, begin);
        left.needs_another = blocking(needs_another).await?;
        // It may have been stopped while the drive was asked.
        match cancel.is_cancelled() {
            true => Err(Error::Cancelled),
            false => Ok(left),
        }
    }

    /// Fails if the server was given another backup folder since it had that `place`, also
    /// if it has the same one again. Whoever gives it one has that looked at.
    fn stays_in(&self, id: &str, place: &Place) -> Result<()> {
        let plans = &self.ctx.plans;
        let is_there = plans.get(id)?.backup.dir.as_ref() == Some(&place.dir);
        match is_there && plans.moves(id) == place.moves {
            true => Ok(()),
            false => Err(Error::Cancelled),
        }
    }

    /// The `place` at the end of a pass that began at `begin`, if another backup is to be
    /// made for what is in it.
    fn needs_another_in(&self, id: &str, place: &Place, begin: Instant) -> Result<Option<Place>> {
        self.stays_in(id, place)?;
        let home = self.open(id, &place.dir)?;
        home.noted().forget_unasked(begin);
        Ok(home.needs_another()?.then(|| place.clone()))
    }

    /// Looks at the last of those that are `waiting`, or that are found to be. Gives it
    /// with what was found and those that are left, and `None` if there is none.
    #[expect(clippy::type_complexity, reason = "it is asked for in one place")]
    fn look_at_next(
        &self,
        id: &str,
        place: &Place,
        (seen, waiting, passed): (&mut Seen, Option<Vec<Unlooked>>, &HashSet<String>),
        reads: bool,
        cancel: &CancellationToken,
    ) -> Result<Option<(Unlooked, Result<Found>, Vec<Unlooked>)>> {
        self.stays_in(id, place)?;
        let home = self.open(id, &place.dir)?;
        let mut waiting = match waiting {
            Some(waiting) => waiting,
            None => home.unlooked(seen, reads)?,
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
    async fn tidy_behind(self: &Arc<Self>, id: &str, reads: bool) {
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
        self.tidy_all(reads).await;
    }

    /// Makes another backup because one in that `place` is in doubt, for what the one made
    /// last was. `None` if the server was given another folder once it is its turn.
    async fn make_another(self: &Arc<Self>, id: &str, place: Place) -> Result<Option<Auto>> {
        let server = id.to_string();
        self.run(id, Work::Auto, move |this, job| {
            // Nobody changes the folder while this has the turn.
            if let Err(error) = this.stays_in(&server, &place) {
                job.forget();
                return Ok(match error {
                    Error::Cancelled => None,
                    // Nobody knows the folder now: the doubt is asked for again later.
                    _ => Some(Auto::Nobody),
                });
            }
            this.auto_for_doubt(job, &server).map(Some)
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use std::os::windows::fs::OpenOptionsExt;
    use std::time::SystemTime;

    use super::super::auto::Known;
    use super::super::{BackupInfo, Progress, world};
    use super::*;
    use crate::http::hex;

    /// A server with 64 small files in its world, and its backup folder.
    fn many(root: &Path) -> (crate::model::Server, Home) {
        let server = crate::backup::auto::a_server(root);
        // No piece has the name of one in another test: what a drive is said to fail with
        // goes by the names.
        let level = format!("level in {}", root.display());
        std::fs::write(server.dir.join("world/level.dat"), level).unwrap();
        for number in 0..64 {
            let path = server.dir.join(format!("world/{number}"));
            std::fs::write(path, format!("the file {number} in {}", root.display())).unwrap();
        }
        let home = Home::create(&root.join("backups"), &server).unwrap();
        (server, home)
    }

    fn back_up(server: &crate::model::Server, home: &Home) -> String {
        back_up_for(server, home, Cause::Manual)
    }

    fn back_up_for(server: &crate::model::Server, home: &Home, cause: Cause) -> String {
        let worlds = world::find(&server.dir, "world").unwrap();
        let progress = Progress {
            on: &|_, _| {},
            cancel: &CancellationToken::new(),
        };
        let made = home.back_up(server, &worlds, cause, SystemTime::now(), &progress);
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
        let found = home.look_at(&Unlooked::named(id), seen, &way(&cancel, &on));
        found.unwrap()
    }

    /// Those of `ids` that count as looked at.
    fn whole(home: &Home, ids: &[&String]) -> Vec<bool> {
        let mut whole = HashSet::new();
        home.scan(|head, _| {
            if home.noted().has(head) {
                whole.insert(head.id.clone());
            }
        })
        .unwrap();
        ids.iter().map(|id| whole.contains(*id)).collect()
    }

    /// Has the drive fail with this when it is asked for the list or piece of this name.
    fn fail(home: &Home, name: &str, code: i32, times: usize) {
        past::tests::fail(&home.dir().join(name), code, times);
    }

    /// `ERROR_FILE_TOO_LARGE`, as if the file was longer than it may be.
    const TOO_LONG: i32 = 223;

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
            ..Unlooked::named(&id)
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
        let ended = home.look_at(&Unlooked::named(&id), &mut seen, &way(&cancel, &stop));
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

    /// The home of another run of the app.
    fn next_run(home: Home) -> Home {
        let (dir, server) = (home.dir().to_path_buf(), home.server.clone());
        drop(home);
        Home::open(&dir, &server).unwrap()
    }

    /// Whatever went on between two runs of the app: a power cut, another version of it.
    #[test]
    fn what_one_run_found_says_nothing_to_the_next() {
        let dir = tempfile::tempdir().unwrap();
        let (server, home) = many(dir.path());
        let first = back_up(&server, &home);
        let second = back_up(&server, &home);
        assert_eq!(home.look_at_all().unwrap(), 0);
        assert_eq!(whole(&home, &[&first, &second]), [false, true]);
        damage(&pieces_of(&home, &second)[0].1);
        // Only what is on the disk is known.
        let home = next_run(home);
        assert_eq!(whole(&home, &[&first, &second]), [false, false]);
        let mut known = home.know().unwrap();
        let refused = home.delete_auto_known(&mut known, &first);
        assert!(matches!(refused, Err(Error::BackupKept)), "{refused:?}");
        assert_eq!(home.look_at_all().unwrap(), 1);
        assert!(home.is_in_doubt());

        // One that was begun before that is no reason to forget it.
        let home = next_run(home);
        let third = back_up(&server, &home);
        assert_eq!(home.look_at_all().unwrap(), 1);
        assert!(home.settle().unwrap());
        let fourth = back_up(&server, &home);
        assert_eq!(home.look_at_all().unwrap(), 0);
        assert!(!home.settle().unwrap());
        assert_eq!(whole(&home, &[&third, &fourth]), [false, true]);
    }

    /// A list with other bytes than were written goes for a new backup. One on a place that
    /// the drive has lost is told as damaged too, and stays. Nothing else that happens to it
    /// says that it is damaged.
    #[test]
    fn a_list_goes_only_for_wrong_bytes() {
        for (code, is_bad) in [
            (0, true),
            (23, true),
            (1392, true),
            (1117, false),
            (5, false),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let (server, home) = many(dir.path());
            let first = back_up(&server, &home);
            let list = home.existing(&first).unwrap();
            let name = format!("{first}.json");
            match code {
                0 => std::fs::write(&list, "{").unwrap(),
                code => fail(&home, &name, code, 2),
            }
            let (cancel, on) = (CancellationToken::new(), |_, _| {});
            let mut seen = Seen::default();
            let mut found = Vec::new();
            for _ in 0..2 {
                let one = Unlooked::named(&first);
                found.push(home.look_at(&one, &mut seen, &way(&cancel, &on)).ok());
            }
            let expected = match (code, is_bad) {
                (0, _) => [Some(Found::Damaged), Some(Found::Damaged)],
                (_, true) => [Some(Found::Doubtful), Some(Found::Damaged)],
                _ => [None, None],
            };
            assert_eq!(found, expected, "{code}");
            assert_eq!(home.is_in_doubt(), is_bad, "{code}");
            if !is_bad {
                continue;
            }
            // Asked once more right before: what the drive cannot say now stays, and so
            // does what it has after all.
            back_up(&server, &home);
            assert_eq!(home.look_at_all().unwrap(), 0);
            fail(&home, &name, 1117, 1);
            assert!(home.settle().unwrap());
            assert!(list.exists());
            if code != 0 {
                fail(&home, &name, code, 1);
                assert!(home.settle().unwrap());
                assert!(list.exists());
            }
            assert!(!home.settle().unwrap());
            assert_eq!(list.exists(), code != 0);
        }
    }

    /// Wrong bytes that come only once are of the reading, not of the drive.
    #[test]
    fn a_list_that_is_right_the_second_time_is_whole() {
        let dir = tempfile::tempdir().unwrap();
        let (server, home) = many(dir.path());
        let id = back_up(&server, &home);
        let list = home.existing(&id).unwrap();
        std::fs::write(list.with_extension("wrong"), "{").unwrap();
        for (times, expected) in [(1, Found::Whole), (2, Found::Damaged)] {
            fail(&home, &format!("{id}.json"), 0, times);
            assert_eq!(look(&home, &id, &mut Seen::default()), expected);
        }
    }

    /// Only a backup that is still there lets an older one go.
    #[test]
    fn a_list_that_is_gone_or_another_proves_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let (server, home) = many(dir.path());
        let first = back_up(&server, &home);
        assert_eq!(look(&home, &first, &mut Seen::default()), Found::Whole);
        let of_first = home.proof().unwrap();
        let second = back_up(&server, &home);
        assert_eq!(look(&home, &second, &mut Seen::default()), Found::Whole);
        assert!(home.proof().unwrap() > of_first);
        let list = |id| home.existing(id).unwrap();
        std::fs::copy(list(&first), list(&second)).unwrap();
        assert_eq!(home.proof(), Some(of_first));
        std::fs::remove_file(list(&second)).unwrap();
        assert_eq!(home.proof(), Some(of_first));
        std::fs::remove_file(list(&first)).unwrap();
        assert_eq!(home.proof(), None);
    }

    /// Whether there is a piece that holds this.
    fn has(home: &Home, text: &str) -> bool {
        path_of(home, text).exists()
    }

    fn path_of(home: &Home, text: &str) -> PathBuf {
        let name = PieceId::of(text.as_bytes()).to_string();
        home.pieces_dir().join(&name[..2]).join(name)
    }

    /// A backup for each of these, which a file holds then.
    fn each_with<const N: usize>(
        server: &crate::model::Server,
        home: &Home,
        texts: [&str; N],
    ) -> [String; N] {
        texts.map(|text| {
            std::fs::write(server.dir.join("world/own"), text).unwrap();
            back_up(server, home)
        })
    }

    /// Nobody else can open the file while this is there.
    fn hold_alone(path: &Path) -> std::fs::File {
        use std::os::windows::fs::OpenOptionsExt;
        let mut options = OpenOptions::new();
        options.read(true).share_mode(0).open(path).unwrap()
    }

    /// One that is stopped just before its list is written, with this in a file.
    fn stop_one(server: &crate::model::Server, home: &Home, text: &str) {
        std::fs::write(server.dir.join("world/own"), text).unwrap();
        let cancel = CancellationToken::new();
        let stop = |done, total| {
            if done == total {
                cancel.cancel();
            }
        };
        let progress = Progress {
            on: &stop,
            cancel: &cancel,
        };
        let worlds = world::find(&server.dir, "world").unwrap();
        let now = SystemTime::now();
        let stopped = home.back_up(server, &worlds, Cause::Manual, now, &progress);
        assert!(matches!(stopped, Err(Error::Cancelled)));
    }

    /// A piece of it was bad and is mended by now, which nobody has seen yet. Something
    /// holds its list while the user deletes another one.
    #[test]
    fn by_hand_nothing_goes_that_a_held_list_may_name() {
        let dir = tempfile::tempdir().unwrap();
        let (server, home) = many(dir.path());
        let [first, second] = each_with(&server, &home, ["shared", "shared"]);
        let shared = PieceId::of(b"shared");
        let pieces = pieces_of(&home, &first);
        let (_, bad) = pieces.iter().find(|(id, _)| *id != shared).unwrap();
        damage(bad);
        assert_eq!(look(&home, &first, &mut Seen::default()), Found::Damaged);
        each_with(&server, &home, ["later"]);
        let held = hold_alone(&home.existing(&first).unwrap());
        home.delete_for_user(&second).unwrap();
        assert!(has(&home, "shared"));
        drop(held);
        assert_eq!(look(&home, &first, &mut Seen::default()), Found::Whole);
    }

    /// Whatever nobody can need any more goes: also what a stopped backup left, and what
    /// could not be removed the time before.
    #[test]
    fn by_hand_goes_all_that_no_readable_list_names() {
        let dir = tempfile::tempdir().unwrap();
        let (server, home) = many(dir.path());
        let ids = each_with(&server, &home, ["zero", "one", "two", "three"]);
        std::fs::write(home.existing(&ids[2]).unwrap(), "{").unwrap();
        assert_eq!(look(&home, &ids[2], &mut Seen::default()), Found::Damaged);
        stop_one(&server, &home, "four");
        assert!(has(&home, "four"));

        let held = [
            hold_alone(&path_of(&home, "four")),
            hold_alone(&path_of(&home, "zero")),
        ];
        home.delete_for_user(&ids[0]).unwrap();
        assert!(has(&home, "zero") && has(&home, "four") && has(&home, "one"));
        drop(held);
        home.delete_for_user(&ids[1]).unwrap();
        for text in ["zero", "one", "two", "four"] {
            assert!(!has(&home, text), "{text}");
        }
        assert_eq!(look(&home, &ids[3], &mut Seen::default()), Found::Whole);
    }

    /// Only a list that is known now to be damaged is passed over.
    #[test]
    fn by_hand_a_list_is_passed_over_only_for_what_it_is_now() {
        for (what, is_passed) in [
            ("wrong bytes", true),
            ("held", false),
            ("another version", false),
            ("a strange file", false),
            ("one error", false),
            ("the same error for long", false),
            ("wrong bytes before, one error now", false),
            ("longer than any list", false),
            ("a drive that is read only through Windows", false),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let (server, home) = many(dir.path());
            let [first, second] = each_with(&server, &home, ["one", "two"]);
            let list = home.existing(&second).unwrap();
            let name = format!("{second}.json");
            let mut held = None;
            match what {
                "held" => held = Some(hold_alone(&list)),
                "another version" => {
                    let body = r#"{"schema":9}"#;
                    let hash = hex(&Sha256::digest(body));
                    let text = format!(r#"{{"sha256":"{hash}","list":{body}}}"#);
                    std::fs::write(&list, text).unwrap();
                }
                "a strange file" => {
                    std::fs::write(list.with_extension("txt"), "strange").unwrap();
                }
                _ => std::fs::write(&list, "{").unwrap(),
            }
            let look = |seen: &mut Seen| look(&home, &second, seen);
            match what {
                "one error" => fail(&home, &name, 23, 1),
                "longer than any list" => fail(&home, &name, TOO_LONG, 50),
                "a drive that is read only through Windows" => fail(&home, &name, 50, 50),
                "the same error for long" => {
                    fail(&home, &name, 23, 4);
                    let mut seen = Seen::default();
                    assert_eq!(look(&mut seen), Found::Doubtful);
                    assert_eq!(look(&mut seen), Found::Damaged);
                }
                // Both the settling and the sweep ask for it.
                "wrong bytes before, one error now" => {
                    assert_eq!(look(&mut Seen::default()), Found::Damaged);
                    fail(&home, &name, 23, 2);
                }
                _ => {}
            }
            home.delete_for_user(&first).unwrap();
            assert_eq!(has(&home, "one"), !is_passed, "{what}");
            drop(held);
        }
    }

    /// There is nothing wrong with its list, which one error of the drive does not change.
    #[test]
    fn a_backup_with_a_bad_piece_never_loses_its_list_for_that() {
        for is_kept in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let (server, home) = many(dir.path());
            let first = back_up(&server, &home);
            home.keep_auto(&first, is_kept).unwrap();
            let list = home.existing(&first).unwrap();
            damage(&pieces_of(&home, &first)[0].1);
            assert_eq!(look(&home, &first, &mut Seen::default()), Found::Damaged);
            let second = back_up(&server, &home);
            assert_eq!(look(&home, &second, &mut Seen::default()), Found::Whole);
            fail(&home, &format!("{first}.json"), 23, 1);
            assert!(!home.settle().unwrap());
            assert!(list.exists());
            assert_eq!(home.is_kept(&first), is_kept);
            // Nobody has asked for it, so the error is still to come.
            assert_eq!(look(&home, &first, &mut Seen::default()), Found::Doubtful);
            // Nor if the list is bad too by then: that is another doubt.
            damage(&pieces_of(&home, &first)[0].1);
            assert_eq!(look(&home, &first, &mut Seen::default()), Found::Damaged);
            let third = back_up(&server, &home);
            assert_eq!(look(&home, &third, &mut Seen::default()), Found::Whole);
            std::fs::write(&list, "{").unwrap();
            assert!(!home.settle().unwrap());
            assert!(list.exists());
        }
    }

    /// Nor does one whose bytes were wrong go for errors, however often the drive gives
    /// them: what it waits for stays, until it is read so once more.
    #[test]
    fn errors_at_the_end_of_a_doubt_let_nothing_go() {
        let dir = tempfile::tempdir().unwrap();
        let (server, home) = many(dir.path());
        let first = back_up(&server, &home);
        let list = home.existing(&first).unwrap();
        let name = format!("{first}.json");
        std::fs::write(&list, "{").unwrap();
        assert_eq!(look(&home, &first, &mut Seen::default()), Found::Damaged);
        let next = back_up(&server, &home);
        assert_eq!(look(&home, &next, &mut Seen::default()), Found::Whole);
        for code in [23, 1392, 23, 23] {
            fail(&home, &name, code, 1);
            assert!(home.settle().unwrap());
            assert!(list.exists());
        }
        assert!(!home.settle().unwrap());
        assert!(!list.exists());
    }

    /// Has each of these readings of a list get its bytes, and an error when it asks once
    /// more.
    fn wrong_and_then_an_error(path: PathBuf, times: usize) {
        let (again, next) = (path.clone(), path.clone());
        past::tests::meanwhile(&path, move || {
            past::tests::fail(&again, 23, 1);
            if times > 1 {
                past::tests::meanwhile(&again, move || wrong_and_then_an_error(next, times - 1));
            }
        });
    }

    /// A list that the drive said twice to have lost, and then an error in the middle of
    /// what decides over it. Neither the app nor the user's own deletion goes by what was
    /// before.
    #[test]
    fn what_a_drive_said_before_lets_no_list_go() {
        for by_user in [true, false] {
            for is_read_meanwhile in [true, false] {
                let dir = tempfile::tempdir().unwrap();
                let (server, home) = many(dir.path());
                let ids = each_with(&server, &home, ["shared", "shared", "later"]);
                let list = home.existing(&ids[0]).unwrap();
                let name = format!("{}.json", ids[0]);
                let look = |id: &str| look(&home, id, &mut Seen::default());
                fail(&home, &name, 23, 2);
                assert_eq!(look(&ids[0]), Found::Doubtful);
                assert_eq!(look(&ids[0]), Found::Damaged);
                let next = back_up(&server, &home);
                assert_eq!(look(&next), Found::Whole);

                std::fs::write(&list, "{").unwrap();
                let (notes, id) = (home.notes.clone(), ids[0].clone());
                let path = home.dir().join(&name);
                // Both the settling and the sweep of the user's deletion ask for it.
                let times = if by_user { 2 } else { 1 };
                match is_read_meanwhile {
                    // A look has read it well just when this gets its error.
                    true => {
                        fail(&home, &name, 23, times);
                        past::tests::meanwhile(&path, move || locked(&notes).was_read(&id));
                    }
                    false => wrong_and_then_an_error(path, times),
                }
                match by_user {
                    true => home.delete_for_user(&ids[1]).unwrap(),
                    false => assert!(home.settle().unwrap()),
                }
                assert!(list.exists(), "{by_user} {is_read_meanwhile}");
                assert!(has(&home, "shared"), "{by_user} {is_read_meanwhile}");
            }
        }
    }

    /// Windows has it in its memory, and the drive does not give it any more.
    #[test]
    fn a_list_the_drive_never_gives_again_is_found_once_and_stays() {
        let dir = tempfile::tempdir().unwrap();
        let (server, home) = many(dir.path());
        let ids = each_with(&server, &home, ["shared", "shared"]);
        let list = home.existing(&ids[1]).unwrap();
        let name = format!("{}.json", ids[1]);
        fail(&home, &name, 23, 50);
        assert_eq!(home.look_at_all().unwrap(), 1);
        assert_eq!(home.look_at_all().unwrap(), 0);
        let next = each_with(&server, &home, ["later"]);
        assert_eq!(home.look_at_all().unwrap(), 0);
        assert_eq!(whole(&home, &[&next[0]]), [true]);
        for _ in 0..2 {
            assert!(home.settle().unwrap());
        }
        let mut known = home.know().unwrap();
        let refused = home.delete_auto_known(&mut known, &ids[0]);
        assert!(matches!(refused, Err(Error::BackupKept)), "{refused:?}");
        // As the memory of Windows has it no more, and the user deletes another one.
        let held = hold_alone(&list);
        home.delete_for_user(&ids[0]).unwrap();
        drop(held);
        assert!(list.exists() && has(&home, "shared"));

        past::tests::mend(&home.dir().join(&name));
        assert!(!home.settle().unwrap());
        assert!(list.exists());
        let found = home.look_at(
            &Unlooked::named(&ids[1]),
            &mut Seen::default(),
            &way(&CancellationToken::new(), &|_, _| {}),
        );
        assert_eq!(found.unwrap(), Found::Whole);
    }

    /// Waits until nothing is looked at any more, and nothing begins anew.
    async fn at_rest(backups: &Arc<Backups>) {
        for _ in 0..10 {
            tokio::time::sleep(Duration::from_millis(50)).await;
            let looked = backups.all_looked_at();
            let looked = tokio::time::timeout(Duration::from_secs(60), looked);
            looked.await.unwrap();
        }
    }

    const EVERY: Cause = Cause::Every { minutes: 180 };

    /// The user hears of it once and gets one new backup. After that the server can be
    /// idle, and all is as ever once the list can be read again, without another backup.
    #[tokio::test]
    async fn a_list_that_nothing_can_be_told_of_brings_one_new_backup() {
        for what in [
            "an error",
            "wrong bytes, then an error",
            "too long",
            "no such reading",
        ] {
            let dir = tempfile::tempdir().unwrap();
            let backups = super::super::service::tests::one_server_quick(dir.path());
            backups.auto("a", EVERY).await.unwrap();
            at_rest(&backups).await;
            let Ok(Auto::Made(last)) = backups.auto("a", EVERY).await else {
                panic!("nothing was made");
            };
            at_rest(&backups).await;
            let place = backups.ctx.plans.get("a").unwrap().backup.dir.unwrap();
            let list = place.join(format!("auto/lists/{}.json", last.id));
            let bytes = std::fs::read(&list).unwrap();
            let home = backups.open("a", &place).unwrap();
            // As if it was still to be looked at.
            home.forget_whole();
            match what {
                "an error" => past::tests::fail(&list, 23, 500),
                "wrong bytes, then an error" => {
                    std::fs::write(&list, "{").unwrap();
                    // Once for each of the two readings of the look.
                    let path = list.clone();
                    past::tests::meanwhile(&list, move || {
                        let again = path.clone();
                        past::tests::meanwhile(&path, move || past::tests::fail(&again, 23, 500));
                    });
                }
                "too long" => past::tests::fail(&list, TOO_LONG, 500),
                _ => {
                    std::fs::write(&list, "{").unwrap();
                    past::tests::fail(&list, 50, 500);
                }
            }
            backups.look_behind("a");
            at_rest(&backups).await;
            let count = || {
                let lists = std::fs::read_dir(list.parent().unwrap()).unwrap();
                lists.count()
            };
            assert_eq!(count(), 3, "{what}");
            assert_eq!(backups.take_failed().len(), 1, "{what}");
            assert!(home.is_in_doubt() && list.exists(), "{what}");

            super::super::service::tests::say_nobody_comes(&backups);
            for _ in 0..2 {
                assert_eq!(backups.auto("a", EVERY).await.unwrap(), Auto::Nobody);
                let asked = past::tests::asked_in(dir.path());
                at_rest(&backups).await;
                assert!(past::tests::asked_in(dir.path()) < asked + 20, "{what}");
            }
            assert_eq!(count(), 3, "{what}");
            assert!(backups.take_failed().is_empty(), "{what}");
            assert!(home.is_in_doubt() && list.exists(), "{what}");

            past::tests::mend(&list);
            std::fs::write(&list, bytes).unwrap();
            assert_eq!(backups.auto("a", EVERY).await.unwrap(), Auto::Nobody);
            at_rest(&backups).await;
            assert!(!home.is_in_doubt(), "{what}");
            assert_eq!(count(), 3, "{what}");
        }
    }

    /// The folder is changed while its backups are looked at, and somebody works with
    /// the new one: that is not taken from them by whoever still knows only the old one.
    #[tokio::test]
    async fn a_look_at_the_folder_of_before_is_in_the_way_of_nobody() {
        let dir = tempfile::tempdir().unwrap();
        let backups = super::super::service::tests::one_server_quick(dir.path());
        let Ok(Auto::Made(made)) = backups.auto("a", EVERY).await else {
            panic!("nothing was made");
        };
        at_rest(&backups).await;
        let plan = backups.ctx.plans.get("a").unwrap().backup;
        let place = plan.dir.clone().unwrap();
        let other = dir.path().join("other");
        let moved = crate::plans::BackupPlan {
            dir: Some(other.clone()),
            ..plan
        };
        // As if it was still to be looked at, which takes a while.
        backups.open("a", &place).unwrap().forget_whole();
        let list = place.join(format!("auto/lists/{}.json", made.id));
        let (is_read, reads) = std::sync::mpsc::channel();
        let is_done = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let done = is_done.clone();
        past::tests::meanwhile(&list, move || {
            is_read.send(()).unwrap();
            std::thread::sleep(Duration::from_millis(500));
            done.store(true, Ordering::SeqCst);
        });
        backups.look_behind("a");
        let begun = tokio::task::spawn_blocking(move || {
            reads.recv_timeout(Duration::from_secs(60)).unwrap();
        });
        begun.await.unwrap();
        backups.set_plan("a", moved, false).await.unwrap();
        assert!(is_done.load(Ordering::SeqCst), "it is still looked at");
        at_rest(&backups).await;

        let used = backups.open("a", &other).unwrap();
        let old = backups.open("a", &place).unwrap();
        assert!(Arc::ptr_eq(&backups.open("a", &other).unwrap(), &used));
        drop(old);
    }

    /// A look goes on in a thread of its own once the app that began it is gone. Whoever
    /// opens the folder next waits for a moment only, and then is told that it is in use:
    /// what opens it anew, as tests do with a child, first lets the look come to its end.
    #[test]
    fn who_opens_the_folder_while_it_is_still_looked_at_is_told_that_it_is_in_use() {
        const LONG: Duration = Duration::from_secs(60);
        for is_waited_for in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let runtime = tokio::runtime::Runtime::new().unwrap();
            let (backups, id) = runtime.block_on(async {
                let backups = super::super::service::tests::one_server_quick(dir.path());
                let Ok(Auto::Made(made)) = backups.auto("a", EVERY).await else {
                    panic!("nothing was made");
                };
                at_rest(&backups).await;
                (backups, made.id)
            });
            let level = backups.ctx.paths.servers.join("a/world/level.dat");
            let then = std::fs::read(&level).unwrap();
            std::fs::write(&level, b"since").unwrap();

            // Once more as right after the backup, and held where the folder is open.
            let place = dir.path().join("backups");
            backups.open("a", &place).unwrap().noted().whole.clear();
            let list = place.join(format!("auto/lists/{id}.json"));
            let (is_held, held) = std::sync::mpsc::channel();
            let (let_go, goes_on) = std::sync::mpsc::channel::<()>();
            past::tests::meanwhile(&list, move || {
                let by = std::thread::current().name().map(str::to_string);
                is_held.send(by).unwrap();
                let _ = goes_on.recv_timeout(2 * LONG);
            });
            runtime.block_on(async { backups.look_behind("a") });
            let by = held.recv_timeout(LONG).unwrap();
            assert_eq!(by.as_deref(), Some("look at a backup"));

            if is_waited_for {
                let looked = |limit| {
                    let looked = backups.all_looked_at();
                    runtime.block_on(async { tokio::time::timeout(limit, looked).await })
                };
                assert!(looked(Duration::from_millis(300)).is_err(), "it is held");
                let_go.send(()).unwrap();
                looked(LONG).unwrap();
            }
            drop(backups);
            drop(runtime);

            let runtime = tokio::runtime::Runtime::new().unwrap();
            let next =
                runtime.block_on(async { super::super::service::tests::opened_anew(dir.path()) });
            let restore = || {
                let (tab, what) = (super::super::Tab::Auto, super::super::What::World);
                runtime.block_on(next.restore("a", tab, id.as_str(), what, true))
            };
            if !is_waited_for {
                let refused = restore();
                assert!(
                    matches!(&refused, Err(Error::InUse { name }) if name == "backup.json"),
                    "{refused:?}"
                );
                assert_eq!(std::fs::read(&level).unwrap(), b"since");
                let_go.send(()).unwrap();
            }
            restore().unwrap();
            assert_eq!(std::fs::read(&level).unwrap(), then);
        }
    }

    /// Nothing is kept of what a look finds in a folder that is not the server's any more,
    /// so it would find it again each time.
    #[tokio::test]
    async fn a_look_ends_when_the_server_has_another_folder() {
        let dir = tempfile::tempdir().unwrap();
        let backups = super::super::service::tests::one_server_quick(dir.path());
        let Ok(Auto::Made(made)) = backups.auto("a", EVERY).await else {
            panic!("nothing was made");
        };
        at_rest(&backups).await;
        let place = dir.path().join("backups");
        let list = place.join(format!("auto/lists/{}.json", made.id));
        std::fs::write(&list, "{").unwrap();
        let (plans, other) = (backups.ctx.plans.clone(), dir.path().join("other"));
        past::tests::meanwhile(&list, move || {
            let changed = plans.change("a", |plans| {
                plans.backup.dir = Some(other);
                Ok(())
            });
            changed.unwrap();
        });
        backups.look_behind("a");
        let looked = tokio::time::timeout(Duration::from_secs(5), backups.all_looked_at());
        let is_over = looked.await.is_ok();
        assert_eq!(backups.take_failed().len(), 1);
        assert!(is_over);
    }

    /// A doubt about a backup in the folder of before says nothing of the new one.
    #[tokio::test]
    async fn a_doubt_in_the_folder_of_before_makes_no_backup_in_the_new_one() {
        let dir = tempfile::tempdir().unwrap();
        let backups = super::super::service::tests::one_server_quick(dir.path());
        backups.auto("a", EVERY).await.unwrap();
        at_rest(&backups).await;
        let (place, other) = (now_in(&backups), dir.path().join("other"));
        let plan = backups.ctx.plans.get("a").unwrap().backup;
        let moved = crate::plans::BackupPlan {
            dir: Some(other.clone()),
            ..plan
        };
        backups.set_plan("a", moved, false).await.unwrap();
        at_rest(&backups).await;

        let asked = backups.needs_another_in("a", &place, Instant::now());
        assert!(matches!(asked, Err(Error::Cancelled)), "{asked:?}");
        let made = backups.make_another("a", place).await.unwrap();
        assert_eq!(made, None);
        assert!(!backups.open("a", &other).unwrap().has_lists().unwrap());
        let made = backups.make_another("a", now_in(&backups)).await.unwrap();
        assert!(matches!(made, Some(Auto::Made(_))), "{made:?}");
    }

    /// The folder that the server has now.
    fn now_in(backups: &Backups) -> Place {
        Place {
            dir: backups.ctx.plans.get("a").unwrap().backup.dir.unwrap(),
            moves: backups.ctx.plans.moves("a"),
        }
    }

    /// Whoever changed it back had it looked at anew.
    #[tokio::test]
    async fn a_doubt_from_before_the_folder_was_away_makes_no_backup_in_it() {
        let dir = tempfile::tempdir().unwrap();
        let backups = super::super::service::tests::one_server_quick(dir.path());
        backups.auto("a", EVERY).await.unwrap();
        at_rest(&backups).await;
        let before = now_in(&backups);
        let plan = backups.ctx.plans.get("a").unwrap().backup;
        let other = crate::plans::BackupPlan {
            dir: Some(dir.path().join("other")),
            ..plan.clone()
        };
        for plan in [other, plan] {
            backups.set_plan("a", plan, false).await.unwrap();
            at_rest(&backups).await;
        }
        let now = now_in(&backups);
        assert_eq!(now.dir, before.dir);
        let asked = backups.needs_another_in("a", &before, Instant::now());
        assert!(matches!(asked, Err(Error::Cancelled)), "{asked:?}");
        let made = backups.make_another("a", before).await.unwrap();
        assert_eq!(made, None);
        let made = backups.make_another("a", now).await.unwrap();
        assert!(matches!(made, Some(Auto::Made(_))), "{made:?}");
    }

    /// The safety copy before something goes is this one, not what came in its place.
    #[test]
    fn what_was_just_made_is_not_taken_for_another_with_its_name() {
        let dir = tempfile::tempdir().unwrap();
        let (server, home) = many(dir.path());
        let [old, new] = each_with(&server, &home, ["old", "new"]);
        let list = home.existing(&new).unwrap();
        let hash = List::from_bytes(&std::fs::read(&list).unwrap())
            .unwrap()
            .hash;
        let one = Unlooked::just_made(&new, &hash);
        let (cancel, on) = (CancellationToken::new(), |_, _| {});
        let look = || home.look_at(&one, &mut Seen::default(), &way(&cancel, &on));
        assert_eq!(look().unwrap(), Found::Whole);
        std::fs::copy(home.existing(&old).unwrap(), &list).unwrap();
        assert_eq!(look().unwrap(), Found::Gone);
    }

    /// What was not to be is deleted, and not what came in its place.
    #[test]
    fn only_what_was_just_made_is_thrown_away() {
        let dir = tempfile::tempdir().unwrap();
        let (server, home) = many(dir.path());
        let worlds = world::find(&server.dir, "world").unwrap();
        let (cancel, now) = (CancellationToken::new(), SystemTime::now());
        let progress = Progress {
            on: &|_, _| {},
            cancel: &cancel,
        };
        let auto = || home.back_up(&server, &worlds, Cause::Manual, now, &progress);
        let full = || {
            let cause = Cause::Manual;
            let room = crate::backup::room::Room::default();
            let settle = std::fs::File::sync_all;
            let whole = home.back_up_whole_with(
                &server, &worlds, false, cause, "", now, None, &progress, &settle, &room,
            );
            let (made, _, file) = whole.unwrap();
            (made.info, file)
        };
        let (old, made) = (auto().unwrap().info, {
            std::fs::write(server.dir.join("world/0"), "it is another by now").unwrap();
            auto().unwrap().info
        });
        let list = |made: &BackupInfo| home.existing(&made.id).unwrap();
        let own = std::fs::read(list(&made)).unwrap();
        std::fs::copy(list(&old), list(&made)).unwrap();
        home.discard_auto(&made).unwrap();
        assert!(list(&made).exists(), "another one went");
        std::fs::write(list(&made), own).unwrap();
        home.discard_auto(&made).unwrap();
        assert!(home.is_gone(&made.id));
        // It is gone already.
        home.discard_auto(&made).unwrap();
        // Another one comes right after it was looked at.
        let made = auto().unwrap().info;
        let (from, to) = (dir.path().join("another"), list(&made));
        std::fs::copy(list(&old), &from).unwrap();
        let (told, came) = std::sync::mpsc::channel();
        past::tests::meanwhile(&to.clone(), move || {
            told.send(std::fs::rename(&from, &to).is_ok()).unwrap();
        });
        home.discard_auto(&made).unwrap();
        assert_eq!(!home.is_gone(&made.id), came.recv().unwrap());

        let (old, (made, file)) = (full().0, full());
        let zip = |made: &BackupInfo| home.dir().join("manual").join(&made.id);
        std::fs::rename(zip(&made), dir.path().join("own")).unwrap();
        std::thread::sleep(Duration::from_millis(20));
        std::fs::write(zip(&made), std::fs::read(zip(&old)).unwrap()).unwrap();
        home.discard_full(&made, file).unwrap();
        assert!(zip(&made).exists(), "another one went");
        // Of the same size and time.
        std::fs::remove_file(zip(&made)).unwrap();
        std::fs::copy(dir.path().join("own"), zip(&made)).unwrap();
        let written = |path: &Path| std::fs::metadata(path).unwrap().modified().unwrap();
        assert_eq!(written(&zip(&made)), written(&dir.path().join("own")));
        home.discard_full(&made, file).unwrap();
        assert!(zip(&made).exists(), "another one went");
        std::fs::remove_file(zip(&made)).unwrap();
        home.discard_full(&made, file).unwrap();
        std::fs::rename(dir.path().join("own"), zip(&made)).unwrap();
        home.discard_full(&made, file).unwrap();
        assert!(!zip(&made).exists());
    }

    /// There is no room for another backup until an old one went, and that waited for
    /// another backup.
    #[tokio::test]
    async fn a_full_drive_comes_out_of_a_doubt_that_is_over() {
        for is_gone in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let lists = dir.path().join("backups/auto/lists");
            let old = Arc::new(Mutex::new(None::<PathBuf>));
            let is_full = old.clone();
            let free = move |_: &Path| match &*locked(&is_full) {
                Some(old) if old.exists() => Some(0),
                _ => Some(u64::MAX),
            };
            let backups = super::super::service::tests::one_server_with_room(dir.path(), free);
            let place = dir.path().join("backups");
            let home = backups.open("a", &place).unwrap();
            let server = backups.ctx.store.with_server("a", |one| Ok(one.clone()));
            let server = server.unwrap();
            let worlds = world::find(&server.dir, "world").unwrap();
            let progress = Progress {
                on: &|_, _| {},
                cancel: &CancellationToken::new(),
            };
            let now = SystemTime::now();
            let [first, _, last] = [9, 1, 0].map(|days| {
                let at = now - Duration::from_secs(days * 24 * 3600);
                let made = home.back_up(&server, &worlds, EVERY, at, &progress);
                lists.join(format!("{}.json", made.unwrap().info.id))
            });
            let planned = backups.ctx.plans.change("a", |plans| {
                plans.backup.keep_days = Some(3);
                Ok(())
            });
            planned.unwrap();
            *locked(&old) = Some(first.clone());
            past::tests::fail(&last, 23, 500);
            backups.look_behind("a");
            at_rest(&backups).await;
            assert!(home.is_in_doubt() && first.exists());

            past::tests::mend(&last);
            if is_gone {
                std::fs::remove_file(&last).unwrap();
            }
            let refused = backups.auto("a", EVERY).await;
            assert!(matches!(refused, Err(Error::NoRoom { .. })), "{refused:?}");
            at_rest(&backups).await;
            assert!(!home.is_in_doubt(), "{is_gone}");
            assert!(!first.exists(), "{is_gone}");
            let made = backups.auto("a", EVERY).await;
            assert!(matches!(made, Ok(Auto::Made(_))), "{made:?}");
            at_rest(&backups).await;
        }
    }

    /// Each tidying asks for the list in doubt, also while no good backup came after it.
    #[test]
    fn a_doubt_about_a_list_ends_with_that() {
        for (what, is_over) in [
            ("read well", true),
            ("gone", true),
            ("all is away", false),
            ("the lists are away", false),
            ("an error", false),
            ("wrong bytes", false),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let (server, home) = many(dir.path());
            let id = back_up(&server, &home);
            let list = home.existing(&id).unwrap();
            fail(&home, &format!("{id}.json"), 23, 2);
            for expected in [Found::Doubtful, Found::Damaged] {
                assert_eq!(look(&home, &id, &mut Seen::default()), expected);
            }
            let away = dir.path().join("away");
            let folder = match what {
                "the lists are away" => home.lists_dir(),
                _ => home.auto(),
            };
            match what {
                "gone" => std::fs::remove_file(&list).unwrap(),
                "all is away" | "the lists are away" => std::fs::rename(&folder, &away).unwrap(),
                "an error" => fail(&home, &format!("{id}.json"), 1392, 1),
                "wrong bytes" => std::fs::write(&list, "{").unwrap(),
                _ => {}
            }
            assert_eq!(home.settle().unwrap(), !is_over, "{what}");
            if away.exists() {
                std::fs::rename(&away, &folder).unwrap();
            }
            assert_eq!(list.exists(), what != "gone", "{what}");
        }
    }

    /// Its pieces went while it was not there to name them, so it is no reason that an older
    /// one goes, and is looked at anew.
    #[test]
    fn a_list_that_a_sweep_did_not_read_proves_nothing_when_it_is_back() {
        for what in [
            "away",
            "away, for whoever knows the lists",
            "in doubt and away",
            "damaged while the user deletes",
            "another in its place",
            "another in its place, for whoever knows the lists",
            "another in its place while the user deletes",
        ] {
            let dir = tempfile::tempdir().unwrap();
            let (server, home) = many(dir.path());
            let [old, other, new] = each_with(&server, &home, ["old", "other", "new"]);
            assert_eq!(home.look_at_all().unwrap(), 0);
            assert_eq!(whole(&home, &[&new]), [true]);
            let list = home.existing(&new).unwrap();
            let bytes = std::fs::read(&list).unwrap();
            if what == "in doubt and away" {
                fail(&home, &format!("{new}.json"), 23, 2);
                for expected in [Found::Doubtful, Found::Damaged] {
                    assert_eq!(look(&home, &new, &mut Seen::default()), expected);
                }
            }
            match what {
                "damaged while the user deletes" => {
                    std::fs::write(&list, "{").unwrap();
                    home.delete_for_user(&other).unwrap();
                }
                _ => {
                    match what.starts_with("another") {
                        true => _ = std::fs::copy(home.existing(&old).unwrap(), &list).unwrap(),
                        false => std::fs::remove_file(&list).unwrap(),
                    }
                    match what {
                        _ if what.ends_with("for whoever knows the lists") => {
                            home.sweep_known(&mut Known::default()).unwrap();
                        }
                        _ if what.ends_with("while the user deletes") => {
                            home.delete_for_user(&other).unwrap();
                        }
                        _ => _ = home.sweep().unwrap(),
                    }
                }
            }
            assert!(!has(&home, "new"), "{what}");
            std::fs::write(&list, bytes).unwrap();
            assert_eq!(whole(&home, &[&new]), [false], "{what}");
            let mut known = home.know().unwrap();
            let refused = home.delete_auto_known(&mut known, &old);
            assert!(
                matches!(refused, Err(Error::BackupKept)),
                "{what} {refused:?}"
            );
            assert_eq!(home.look_at_all().unwrap(), 1, "{what}");
            assert!(home.is_in_doubt(), "{what}");
        }
    }

    /// When a backup was begun is known of its own list, not of one that has its name.
    #[test]
    fn another_list_under_the_name_of_a_good_backup_ends_no_doubt() {
        let dir = tempfile::tempdir().unwrap();
        let (server, home) = many(dir.path());
        let [first, _] = each_with(&server, &home, ["first", "bad"]);
        damage(&path_of(&home, "bad"));
        assert_eq!(home.look_at_all().unwrap(), 1);
        let [good] = each_with(&server, &home, ["good"]);
        std::fs::copy(
            home.existing(&first).unwrap(),
            home.existing(&good).unwrap(),
        )
        .unwrap();
        assert_eq!(look(&home, &good, &mut Seen::default()), Found::Whole);
        assert!(home.needs_another().unwrap());
        assert!(home.settle().unwrap());
    }

    /// Nothing of it can be put back any more, so no other backup is to come for it.
    #[test]
    fn a_doubt_about_pieces_ends_with_the_list_that_names_them() {
        for what in ["gone", "another in its place", "all lists away"] {
            let dir = tempfile::tempdir().unwrap();
            let (server, home) = many(dir.path());
            let [old, bad] = each_with(&server, &home, ["old", "bad"]);
            damage(&path_of(&home, "bad"));
            assert_eq!(home.look_at_all().unwrap(), 1);
            assert!(home.settle().unwrap(), "{what}");
            let list = home.existing(&bad).unwrap();
            match what {
                "gone" => std::fs::remove_file(&list).unwrap(),
                "all lists away" => {
                    std::fs::rename(home.lists_dir(), dir.path().join("away")).unwrap();
                }
                _ => _ = std::fs::copy(home.existing(&old).unwrap(), &list).unwrap(),
            }
            assert_eq!(home.settle().unwrap(), what == "all lists away", "{what}");
        }
    }

    /// One error can pass, and that of another list is not the second one of this.
    #[test]
    fn an_error_of_a_list_is_none_of_another_that_came_in_its_place() {
        for (is_other, is_swept) in [(true, true), (true, false), (false, true), (false, false)] {
            let dir = tempfile::tempdir().unwrap();
            let (server, home) = many(dir.path());
            let [old, new] = each_with(&server, &home, ["old", "new"]);
            let list = home.existing(&new).unwrap();
            // Once, as a pass does.
            let ask = || {
                past::tests::fail(&list, 23, 1);
                let mut seen = Seen::default();
                let last = home.unlooked(&mut seen, true).unwrap().pop().unwrap();
                assert_eq!(last.id, new);
                let (cancel, on) = (CancellationToken::new(), |_, _| {});
                home.look_at(&last, &mut seen, &way(&cancel, &on)).unwrap()
            };
            assert_eq!(ask(), Found::Doubtful);
            if is_other {
                std::fs::copy(home.existing(&old).unwrap(), &list).unwrap();
            }
            if is_swept {
                home.sweep().unwrap();
            }
            let found = match is_other {
                true => Found::Doubtful,
                false => Found::Damaged,
            };
            assert_eq!(ask(), found, "{is_other} {is_swept}");
            assert_eq!(home.is_in_doubt(), !is_other, "{is_other} {is_swept}");
        }
    }

    /// The good backup was made after the doubt about another list.
    #[test]
    fn a_damaged_list_in_place_of_another_damaged_one_is_a_doubt_of_its_own() {
        for is_other in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let (server, home) = many(dir.path());
            let [_, bad] = each_with(&server, &home, ["old", "bad"]);
            let list = home.existing(&bad).unwrap();
            std::fs::write(&list, "{").unwrap();
            assert_eq!(home.look_at_all().unwrap(), 1);
            let [good] = each_with(&server, &home, ["good"]);
            assert_eq!(look(&home, &good, &mut Seen::default()), Found::Whole);
            if is_other {
                std::fs::write(&list, "[").unwrap();
            }
            assert_eq!(home.settle().unwrap(), is_other);
            assert_eq!(list.exists(), is_other);
            if !is_other {
                continue;
            }
            assert!(home.needs_another().unwrap());
            // Nor does it begin anew each time.
            let [good] = each_with(&server, &home, ["better"]);
            assert_eq!(look(&home, &good, &mut Seen::default()), Found::Whole);
            assert!(!home.settle().unwrap());
            assert!(!list.exists());
        }
    }

    /// The look that was stopped for the new folder is still needed in the old one.
    #[tokio::test]
    async fn a_change_of_the_folder_that_fails_has_the_one_that_stays_looked_at() {
        let dir = tempfile::tempdir().unwrap();
        let backups = super::super::service::tests::one_server_quick(dir.path());
        let Ok(Auto::Made(made)) = backups.auto("a", EVERY).await else {
            panic!("nothing was made");
        };
        at_rest(&backups).await;
        let plan = backups.ctx.plans.get("a").unwrap().backup;
        let home = backups.open("a", &dir.path().join("backups")).unwrap();
        home.forget_whole();
        let other = dir.path().join("other");
        let moved = crate::plans::BackupPlan {
            dir: Some(other.clone()),
            ..plan
        };
        let list = home.existing(&made.id).unwrap();
        let (is_read, reads) = std::sync::mpsc::channel();
        past::tests::meanwhile(&list, move || {
            is_read.send(()).unwrap();
            // Once it was asked whether the new folder can be taken.
            std::thread::sleep(Duration::from_millis(500));
            std::fs::write(&other, "no folder").unwrap();
        });
        backups.look_behind("a");
        let begun = tokio::task::spawn_blocking(move || {
            reads.recv_timeout(Duration::from_secs(60)).unwrap();
        });
        begun.await.unwrap();
        let refused = backups.set_plan("a", moved, false).await;
        assert!(refused.is_err());
        at_rest(&backups).await;
        assert_eq!(whole(&home, &[&made.id]), [true]);
    }

    /// What took its list away for a while may have taken pieces too, also such as another
    /// backup was found whole with.
    #[test]
    fn a_list_that_is_back_from_a_doubt_proves_nothing_until_all_is_read_again() {
        for what in ["whole", "its own piece is gone", "a shared piece is gone"] {
            let dir = tempfile::tempdir().unwrap();
            let (server, home) = many(dir.path());
            let [old, new] = each_with(&server, &home, ["old", "new"]);
            for id in [&old, &new] {
                assert_eq!(look(&home, id, &mut Seen::default()), Found::Whole);
            }
            let list = home.existing(&new).unwrap();
            let bytes = std::fs::read(&list).unwrap();
            std::fs::write(&list, "{").unwrap();
            assert_eq!(home.look_at_all().unwrap(), 1, "{what}");
            match what {
                "whole" => {}
                "its own piece is gone" => std::fs::remove_file(path_of(&home, "new")).unwrap(),
                _ => {
                    let shared = format!("the file 7 in {}", dir.path().display());
                    std::fs::remove_file(path_of(&home, &shared)).unwrap();
                }
            }
            std::fs::write(&list, bytes).unwrap();
            assert!(!home.settle().unwrap(), "{what}");
            assert_eq!(whole(&home, &[&new]), [false], "{what}");
            let refused = home.delete_auto_known(&mut home.know().unwrap(), &old);
            assert!(
                matches!(refused, Err(Error::BackupKept)),
                "{what} {refused:?}"
            );
            let is_whole = what == "whole";
            let bad = home.look_at_all().unwrap();
            assert_eq!(bad, usize::from(!is_whole), "{what}");
            assert_eq!(whole(&home, &[&new]), [is_whole], "{what}");
            assert_eq!(home.is_in_doubt(), !is_whole, "{what}");
        }
    }

    /// The same with a rule by which the old one may go, and no room for another backup.
    #[tokio::test]
    async fn an_old_backup_goes_only_once_the_one_back_from_a_doubt_is_read_again() {
        for is_missing in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let is_full = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let full = is_full.clone();
            let free = move |_: &Path| match full.load(Ordering::SeqCst) {
                true => Some(0),
                false => Some(u64::MAX),
            };
            let backups = super::super::service::tests::one_server_with_room(dir.path(), free);
            let home = backups.open("a", &dir.path().join("backups")).unwrap();
            let server = backups.ctx.store.with_server("a", |one| Ok(one.clone()));
            let server = server.unwrap();
            let worlds = world::find(&server.dir, "world").unwrap();
            let progress = Progress {
                on: &|_, _| {},
                cancel: &CancellationToken::new(),
            };
            let now = SystemTime::now();
            let [old, new] = [(9, "old"), (0, "new")].map(|(days, text)| {
                std::fs::write(server.dir.join("world/own"), text).unwrap();
                let at = now - Duration::from_secs(days * 24 * 3600);
                let made = home.back_up(&server, &worlds, EVERY, at, &progress);
                home.existing(&made.unwrap().info.id).unwrap()
            });
            backups.look_behind("a");
            at_rest(&backups).await;
            assert!(home.proof().is_some());
            is_full.store(true, Ordering::SeqCst);
            let bytes = std::fs::read(&new).unwrap();
            std::fs::write(&new, "{").unwrap();
            backups.look_behind("a");
            at_rest(&backups).await;
            assert!(home.is_in_doubt());

            let planned = backups.ctx.plans.change("a", |plans| {
                plans.backup.keep_days = Some(3);
                Ok(())
            });
            planned.unwrap();
            backups.take_failed();
            if is_missing {
                std::fs::remove_file(path_of(&home, "new")).unwrap();
            }
            std::fs::write(&new, bytes).unwrap();
            backups.look_behind("a");
            at_rest(&backups).await;
            assert!(new.exists());
            assert_eq!(old.exists(), is_missing);
            assert_eq!(home.is_in_doubt(), is_missing);
            assert_eq!(backups.take_failed().is_empty(), !is_missing);
            let asked = past::tests::asked_in(dir.path());
            if !is_missing {
                backups.look_behind("a");
                at_rest(&backups).await;
                assert_eq!(past::tests::asked_in(dir.path()), asked);
            }
        }
    }

    /// Nobody knows then which folder the server has.
    #[tokio::test]
    async fn no_backup_is_made_for_a_doubt_while_the_plan_cannot_be_read() {
        let dir = tempfile::tempdir().unwrap();
        let backups = super::super::service::tests::one_server_quick(dir.path());
        let plan = backups.ctx.paths.state.join("plans/a.json");
        std::fs::write(&plan, "{").unwrap();
        let place = Place {
            dir: dir.path().join("backups"),
            moves: backups.ctx.plans.moves("a"),
        };
        let made = backups.make_another("a", place).await;
        assert!(matches!(made, Ok(Some(Auto::Nobody))), "{made:?}");
        assert!(backups.take_failed().is_empty());
    }

    /// Nothing goes while it is held, so nothing is to be forgotten either.
    #[test]
    fn a_tidying_that_removes_no_piece_forgets_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let (server, home) = many(dir.path());
        let [_, other, new] = each_with(&server, &home, ["old", "other", "new"]);
        assert_eq!(home.look_at_all().unwrap(), 0);
        let held = hold_alone(&home.existing(&new).unwrap());
        home.delete_for_user(&other).unwrap();
        drop(held);
        assert!(has(&home, "other") && has(&home, "new"));
        assert_eq!(whole(&home, &[&new]), [true]);
        // This one takes what the other left. The list that is there is read by it.
        home.sweep().unwrap();
        home.sweep_known(&mut Known::default()).unwrap();
        assert!(!has(&home, "other"));
        let asked = past::tests::asked_in(dir.path());
        assert_eq!(home.look_at_all().unwrap(), 0);
        assert_eq!(whole(&home, &[&new]), [true]);
        assert_eq!(past::tests::asked_in(dir.path()), asked);

        // Without a piece that could go it does not matter which lists are there.
        let list = home.existing(&new).unwrap();
        let bytes = std::fs::read(&list).unwrap();
        let same = back_up(&server, &home);
        std::fs::remove_file(&list).unwrap();
        home.sweep().unwrap();
        std::fs::write(&list, bytes).unwrap();
        assert_eq!(whole(&home, &[&new, &same]), [true, false]);
    }

    /// All of it was read just before its pieces went.
    #[test]
    fn a_look_during_which_pieces_go_begins_anew() {
        let dir = tempfile::tempdir().unwrap();
        let (server, home) = many(dir.path());
        let [_, new] = each_with(&server, &home, ["old", "new"]);
        let list = home.existing(&new).unwrap();
        let sweep = |done, total| {
            if done == total {
                let bytes = std::fs::read(&list).unwrap();
                std::fs::remove_file(&list).unwrap();
                home.sweep().unwrap();
                std::fs::write(&list, bytes).unwrap();
            }
        };
        let cancel = CancellationToken::new();
        let one = Unlooked::named(&new);
        let found = home.look_at(&one, &mut Seen::default(), &way(&cancel, &sweep));
        assert!(!has(&home, "new"));
        assert_eq!(found.unwrap(), Found::Again);
        assert_eq!(look(&home, &new, &mut Seen::default()), Found::Damaged);
    }

    /// Only a full drive is helped by a tidying, and it answers: one that hangs would have
    /// the next job wait.
    #[tokio::test]
    async fn after_another_error_than_a_full_drive_nothing_is_asked() {
        let dir = tempfile::tempdir().unwrap();
        let backups = super::super::service::tests::one_server_quick(dir.path());
        let Ok(Auto::Made(last)) = backups.auto("a", EVERY).await else {
            panic!("nothing was made");
        };
        at_rest(&backups).await;
        let home = backups.open("a", &dir.path().join("backups")).unwrap();
        home.forget_whole();
        fail(&home, &format!("{}.json", last.id), 23, 500);
        backups.look_behind("a");
        at_rest(&backups).await;
        assert!(home.is_in_doubt());
        let world = backups.ctx.paths.servers.join("a/world");
        std::fs::rename(&world, dir.path().join("away")).unwrap();
        let asked = past::tests::asked_in(dir.path());
        let refused = backups.auto("a", EVERY).await;
        assert!(matches!(refused, Err(Error::NoWorld)), "{refused:?}");
        at_rest(&backups).await;
        assert_eq!(past::tests::asked_in(dir.path()), asked);
    }

    /// One list is in doubt for good, and a good backup came after it. What only the list
    /// in doubt names was not read by that.
    #[test]
    fn while_a_doubt_lasts_every_backup_takes_only_what_the_drive_has() {
        let dir = tempfile::tempdir().unwrap();
        let (server, home) = many(dir.path());
        let ids = each_with(&server, &home, ["shared"]);
        fail(&home, &format!("{}.json", ids[0]), 23, 500);
        assert_eq!(home.look_at_all().unwrap(), 1);
        each_with(&server, &home, ["later"]);
        assert_eq!(home.look_at_all().unwrap(), 0);
        assert!(!home.needs_another().unwrap());
        let piece = path_of(&home, "shared");
        let mut bytes = std::fs::read(&piece).unwrap();
        bytes[0] ^= 1;
        std::fs::write(&piece, bytes).unwrap();
        let last = each_with(&server, &home, ["shared"]);
        assert_eq!(home.look_at_all().unwrap(), 0);
        assert_eq!(whole(&home, &[&last[0]]), [true]);
    }

    /// Two errors with hours between them, and nobody asked meanwhile.
    #[test]
    fn an_error_is_forgotten_if_a_pass_does_not_ask_again() {
        let mut notes = Notes::default();
        assert!(!notes.is_unread_since("a", None, Duration::ZERO));
        assert!(!notes.is_unread_since("b", None, Duration::ZERO));
        std::thread::sleep(Duration::from_millis(20));
        let begin = Instant::now();
        assert!(notes.is_unread_since("a", None, Duration::ZERO));
        assert!(!notes.is_unread_since("a", None, Duration::from_secs(60)));
        notes.forget_unasked(begin);
        assert!(notes.is_unread_since("a", None, Duration::ZERO));
        assert!(!notes.is_unread_since("b", None, Duration::ZERO));
    }

    /// Such as from a copy that another program keeps: its pieces are gone.
    #[test]
    fn a_list_that_was_deleted_and_put_back_proves_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let (server, home) = many(dir.path());
        let [first, second] = each_with(&server, &home, ["one", "two"]);
        assert_eq!(home.look_at_all().unwrap(), 0);
        let list = home.existing(&second).unwrap();
        let bytes = std::fs::read(&list).unwrap();
        home.delete_for_user(&second).unwrap();
        std::fs::write(&list, bytes).unwrap();
        assert_eq!(home.proof(), None);
        let mut known = home.know().unwrap();
        let refused = home.delete_auto_known(&mut known, &first);
        assert!(matches!(refused, Err(Error::BackupKept)), "{refused:?}");
    }

    /// What it has seen of the pieces may be gone since.
    #[test]
    fn a_look_during_which_a_list_goes_begins_anew() {
        let dir = tempfile::tempdir().unwrap();
        let (server, home) = many(dir.path());
        let [first, second] = each_with(&server, &home, ["one", "two"]);
        let delete = |done, _| {
            if done == PIECE as u64 {
                home.delete_for_user(&second).unwrap();
            }
        };
        let cancel = CancellationToken::new();
        let mut seen = Seen::default();
        let one = Unlooked::named(&first);
        let found = home.look_at(&one, &mut seen, &way(&cancel, &delete));
        assert_eq!(found.unwrap(), Found::Again);
        assert_eq!(whole(&home, &[&first]), [false]);
        assert_eq!(look(&home, &first, &mut seen), Found::Again);
        assert_eq!(look(&home, &first, &mut seen), Found::Whole);
    }

    /// That one goes says nothing against the newest: it would have to be read again for
    /// each that goes after.
    #[test]
    fn more_than_one_goes_for_a_newest_that_was_read_once() {
        let dir = tempfile::tempdir().unwrap();
        let (server, home) = many(dir.path());
        let ids = each_with(&server, &home, ["zero", "one", "two", "three"]);
        assert_eq!(home.look_at_all().unwrap(), 0);
        let asked = past::tests::asked_in(dir.path());
        let mut known = home.know().unwrap();
        for id in &ids[..3] {
            home.delete_auto_known(&mut known, id).unwrap();
        }
        home.sweep_known(&mut known).unwrap();
        assert!(!has(&home, "two"));
        assert_eq!(past::tests::asked_in(dir.path()), asked);
        assert!(home.proof().is_some());
    }

    /// The backup that is made for a doubt reads from the drive what it takes over.
    #[test]
    fn a_piece_that_a_backup_read_since_has_not_failed_twice() {
        let dir = tempfile::tempdir().unwrap();
        let (server, home) = many(dir.path());
        let [first, second] = each_with(&server, &home, ["one", "two"]);
        std::fs::write(home.existing(&second).unwrap(), "{").unwrap();
        assert_eq!(look(&home, &second, &mut Seen::default()), Found::Damaged);
        let shared = pieces_of(&home, &first);
        let one = PieceId::of(b"one");
        let (id, _) = shared.iter().find(|(id, _)| *id != one).unwrap();
        let mut seen = Seen::default();
        fail(&home, &id.to_string(), 23, 1);
        assert_eq!(look(&home, &first, &mut seen), Found::Doubtful);
        back_up(&server, &home);
        fail(&home, &id.to_string(), 23, 1);
        assert_eq!(look(&home, &first, &mut seen), Found::Doubtful);
        assert_eq!(look(&home, &first, &mut seen), Found::Whole);
    }

    /// The world as it was before a restore is not in it.
    #[test]
    fn a_damaged_one_from_before_a_restore_keeps_no_place_from_a_whole_one() {
        let dir = tempfile::tempdir().unwrap();
        let (server, home) = many(dir.path());
        let own = server.dir.join("world/own");
        let ids = [Cause::BeforeRestore, Cause::BeforeRestore].map(|cause| {
            std::fs::write(&own, another_text()).unwrap();
            back_up_for(&server, &home, cause)
        });
        let of_first: HashSet<PieceId> = pieces_of(&home, &ids[0])
            .into_iter()
            .map(|(id, _)| id)
            .collect();
        let of_second = pieces_of(&home, &ids[1]).into_iter();
        let mut only = of_second.filter(|(id, _)| !of_first.contains(id));
        damage(&only.next().unwrap().1);
        assert_eq!(look(&home, &ids[1], &mut Seen::default()), Found::Damaged);
        for _ in 0..2 {
            std::fs::write(&own, another_text()).unwrap();
            back_up(&server, &home);
        }
        assert_eq!(home.look_at_all().unwrap(), 0);
        assert!(!home.settle().unwrap());
        let kept = |all: Vec<crate::backup::keep::Weighed>| {
            let kept = all.into_iter().filter(|one| one.kept);
            kept.map(|one| one.id).collect::<Vec<_>>()
        };
        let mut known = home.know().unwrap();
        assert_eq!(kept(home.weigh_readable().unwrap()), [ids[0].as_str()]);
        let all = home.weigh_readable_known(&mut known).unwrap();
        assert_eq!(kept(all), [ids[0].as_str()]);
        let weights = [
            home.weight(&HashSet::new(), None).unwrap().unwrap(),
            home.weight_known(&mut known).unwrap().unwrap(),
        ];
        for weight in weights {
            let may_go: Vec<&str> = weight.may_go.iter().map(|one| one.id.as_str()).collect();
            assert!(may_go.contains(&ids[1].as_str()), "{may_go:?}");
            assert!(!may_go.contains(&ids[0].as_str()), "{may_go:?}");
        }
    }

    /// Another text each time.
    fn another_text() -> String {
        static COUNT: AtomicUsize = AtomicUsize::new(0);
        format!("own {}", COUNT.fetch_add(1, Ordering::Relaxed))
    }

    /// Two errors of the drive that have nothing to do with each other.
    #[test]
    fn what_was_read_since_has_not_failed_twice() {
        let dir = tempfile::tempdir().unwrap();
        let (server, home) = many(dir.path());
        let id = back_up(&server, &home);
        let (cancel, on) = (CancellationToken::new(), |_, _| {});
        let look = || {
            let one = Unlooked::named(&id);
            let found = home.look_at(&one, &mut Seen::default(), &way(&cancel, &on));
            found.unwrap()
        };
        for name in [format!("{id}.json"), pieces_of(&home, &id)[3].0.to_string()] {
            for _ in 0..2 {
                fail(&home, &name, 23, 1);
                assert_eq!(look(), Found::Doubtful, "{name}");
                assert_eq!(look(), Found::Whole, "{name}");
            }
        }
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
                home.raise();
            }
        };
        let cancel = CancellationToken::new();
        let mut seen = Seen::default();
        let found = home.look_at(&Unlooked::named(&id), &mut seen, &way(&cancel, &raise));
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
        let number = home.noted().number;
        assert_eq!(look(&home, &first, &mut behind), Found::Damaged);
        assert_eq!(home.noted().number, number);
        assert!(behind.damaged.contains(&id));

        let third = back_up(&server, &home);
        assert_eq!(look(&home, &third, &mut behind), Found::Again);
        assert_eq!(look(&home, &third, &mut behind), Found::Whole);
        // All of them are there still, and may go as any other from now on.
        assert!(!home.settle().unwrap());
        let all = home.weigh_readable().unwrap();
        assert_eq!(all.len(), 3);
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
        for (code, times, expected) in [(1117, 1, 0), (1117, 2, 1), (23, 1, 0), (23, 2, 1)] {
            for is_list in [false, true] {
                if is_list && code == 1117 {
                    continue;
                }
                let dir = tempfile::tempdir().unwrap();
                let (server, home) = many(dir.path());
                let id = back_up(&server, &home);
                let name = match is_list {
                    true => format!("{id}.json"),
                    false => pieces_of(&home, &id)[3].0.to_string(),
                };
                fail(&home, &name, code, times);
                assert_eq!(home.look_at_all().unwrap(), expected, "{code} {times}");
                assert_eq!(whole(&home, &[&id]), [expected == 0]);
                assert_eq!(home.is_in_doubt(), expected == 1);
            }
        }
        // Anything else says nothing of the piece.
        let dir = tempfile::tempdir().unwrap();
        let (server, home) = many(dir.path());
        let id = back_up(&server, &home);
        fail(&home, &pieces_of(&home, &id)[3].0.to_string(), 32, 1);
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
        fail(&home, &name, 1117, 3);
        let cancel = CancellationToken::new();
        let way = Way {
            once_more: Duration::from_secs(3600),
            ..way(&cancel, &|_, _| {})
        };
        let mut seen = Seen::default();
        let begin = Instant::now();
        for _ in 0..2 {
            let found = home.look_at(&Unlooked::named(&id), &mut seen, &way);
            assert_eq!(found.unwrap(), Found::Doubtful);
        }
        assert!(begin.elapsed() < Duration::from_secs(60));
        let mut notes = home.noted();
        let first = &mut notes.unread.get_mut(&name).unwrap().first;
        *first = first.checked_sub(way.once_more).unwrap();
        drop(notes);
        let found = home.look_at(&Unlooked::named(&id), &mut seen, &way);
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
