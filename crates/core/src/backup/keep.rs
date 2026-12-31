//! Which automatic backups are to go, by their age and by the room they take.

use std::collections::HashMap;
use std::time::{Duration, SystemTime};

use super::PieceId;

/// One backup with the pieces it uses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Weighed {
    pub id: String,
    pub at: SystemTime,
    /// Counts up with each backup that is made: the one made last has the highest,
    /// whatever the clock said. `None` for one from before that was written,
    /// which was made before all that have one.
    pub number: Option<u64>,
    pub kept: bool,
    /// Its server was running, or had ended in order. Otherwise the world in it may
    /// be half written.
    pub clean: bool,
    /// It was read back from the drive. Until then it neither goes nor is a reason
    /// that another one does: neither for its age nor for the room it takes.
    pub looked: bool,
    /// Some of it is damaged. It may go as any other, but is no reason that another one
    /// does.
    pub damaged: bool,
    /// Each with what it takes on the disk.
    pub pieces: Vec<(PieceId, u64)>,
}

/// What the automatic backups of one server take, for a limit of the room: all
/// that is needed of their pieces, which are too many to keep.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Weight {
    /// What the pieces take that a backup uses.
    pub bytes: u64,
    /// The latest time one of them has.
    pub latest: Option<SystemTime>,
    /// Those that may go, the oldest first.
    pub may_go: Vec<MayGo>,
}

/// An automatic backup that goes with a limit, to be shown before it is kept.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Doomed {
    /// The id of its server.
    pub server: String,
    pub id: String,
    pub at: SystemTime,
}

/// The oldest first, in an order that does not change from one look to the next.
pub(super) fn oldest_first(doomed: &mut [Doomed]) {
    doomed.sort_by(|a, b| (a.at, &a.server, &a.id).cmp(&(b.at, &b.server, &b.id)));
}

/// A backup that may go for the room.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MayGo {
    pub id: String,
    pub at: SystemTime,
    /// What it frees once those before it are gone: the pieces that no later one
    /// uses, and none that stays.
    pub frees: u64,
}

impl Weighed {
    /// Whether it is known what is in it, so that it may go.
    pub(super) fn is_known(&self) -> bool {
        self.looked || self.damaged
    }
}

impl Weight {
    /// The backups to delete, the oldest first, until all take no more than
    /// `limit` with the `other_bytes` that are not theirs, or none that may go is
    /// left: what `over_limit` gives.
    pub fn over(&self, other_bytes: u64, limit: u64) -> Vec<String> {
        let mut total = other_bytes + self.bytes;
        let mut gone = Vec::new();
        for backup in &self.may_go {
            if total <= limit {
                break;
            }
            total -= backup.frees;
            gone.push(backup.id.clone());
        }
        gone
    }
}

/// What `over_total` gives, of servers that were weighed one after the other.
pub fn over_all(all: &[(String, Weight)], other_bytes: u64, limit: u64) -> Vec<(String, String)> {
    let weights = all.iter().map(|(_, weight)| weight.bytes);
    let mut total = other_bytes + weights.sum::<u64>();
    let mut may_go: Vec<(&String, &MayGo)> = all
        .iter()
        .flat_map(|(server, weight)| weight.may_go.iter().map(move |backup| (server, backup)))
        .collect();
    // Of those of one moment the id of the server decides, not the order they
    // are given in: what is planned first is then also what goes first.
    may_go.sort_by(|(of, a), (other, b)| {
        (a.at, super::auto::order(&a.id), of).cmp(&(b.at, super::auto::order(&b.id), other))
    });
    let mut gone = Vec::new();
    for (server, backup) in may_go {
        if total <= limit {
            break;
        }
        total -= backup.frees;
        gone.push((server.clone(), backup.id.clone()));
    }
    gone
}

/// The backups made more than `days` before `now`, the oldest first. The newest
/// stays however old it is.
pub fn too_old(all: &[Weighed], now: SystemTime, days: u32) -> Vec<String> {
    let limit = Duration::from_secs(u64::from(days) * 24 * 60 * 60);
    removable(all)
        .into_iter()
        // One from after `now`, as when the clock was set back, is not old.
        .filter(|backup| now.duration_since(backup.at).is_ok_and(|age| age > limit))
        .map(|backup| backup.id.clone())
        .collect()
}

/// The backups to delete, the oldest first, until all take no more than `limit`
/// with the `other_bytes` that are not theirs, or none that may go is left.
pub fn over_limit(all: &[Weighed], other_bytes: u64, limit: u64) -> Vec<String> {
    // How many backups use each piece, which takes its room until the last of
    // them is gone.
    let mut uses: HashMap<PieceId, usize> = HashMap::new();
    let mut total = other_bytes;
    for backup in all.iter().filter(|backup| backup.is_known()) {
        for (piece, bytes) in distinct(backup) {
            let count = uses.entry(piece).or_default();
            if *count == 0 {
                total += bytes;
            }
            *count += 1;
        }
    }
    // What these use stays, whichever of the others goes.
    for backup in all.iter().filter(|backup| !backup.is_known()) {
        for piece in distinct(backup).keys() {
            uses.entry(*piece).and_modify(|count| *count += 1);
        }
    }
    let mut gone = Vec::new();
    for backup in removable(all) {
        if total <= limit {
            break;
        }
        for (piece, bytes) in distinct(backup) {
            if let Some(count) = uses.get_mut(&piece) {
                *count -= 1;
                if *count == 0 {
                    total -= bytes;
                }
            }
        }
        gone.push(backup.id.clone());
    }
    gone
}

/// The backups to delete of all servers, each with its server, the oldest of all
/// first, until all take no more than `limit` with the `other_bytes` that are not
/// theirs, or none that may go is left. Of each server the kept ones and the
/// newest stay. A piece is of the server it is in: one that two servers have takes
/// its room twice.
pub fn over_total(
    all: &[(String, Vec<Weighed>)],
    other_bytes: u64,
    limit: u64,
) -> Vec<(String, String)> {
    let mut uses: HashMap<(usize, PieceId), usize> = HashMap::new();
    let mut total = other_bytes;
    let mut may_go = Vec::new();
    for (server, (_, backups)) in all.iter().enumerate() {
        for backup in backups.iter().filter(|backup| backup.is_known()) {
            for (piece, bytes) in distinct(backup) {
                let count = uses.entry((server, piece)).or_default();
                if *count == 0 {
                    total += bytes;
                }
                *count += 1;
            }
        }
        for backup in backups.iter().filter(|backup| !backup.is_known()) {
            for piece in distinct(backup).keys() {
                let count = uses.entry((server, *piece));
                count.and_modify(|count| *count += 1);
            }
        }
        let removable = removable(backups).into_iter();
        may_go.extend(removable.map(|backup| (server, backup)));
    }
    // Of those of one moment the id of the server decides, not the order they
    // are given in: what is planned first is then also what goes first.
    may_go.sort_by(|(of, a), (other, b)| {
        (a.at, super::auto::order(&a.id), &all[*of].0).cmp(&(
            b.at,
            super::auto::order(&b.id),
            &all[*other].0,
        ))
    });
    let mut gone = Vec::new();
    for (server, backup) in may_go {
        if total <= limit {
            break;
        }
        for (piece, bytes) in distinct(backup) {
            if let Some(count) = uses.get_mut(&(server, piece)) {
                *count -= 1;
                if *count == 0 {
                    total -= bytes;
                }
            }
        }
        gone.push((all[server].0.clone(), backup.id.clone()));
    }
    gone
}

/// How many of the newest stay if the server did not end in order before one that was
/// just made: any of them may be half written.
const NOT_CLEAN: usize = 3;

/// All but the kept ones, the one made last and the last clean one, the oldest
/// first. The one with the highest number may be the last, and so may the one with
/// the latest time: both stay. Those that were not looked at stay too, and none of
/// them, nor of the damaged ones, is any of these. Without a whole one all stay.
pub(super) fn removable(all: &[Weighed]) -> Vec<&Weighed> {
    let known: Vec<&Weighed> = all.iter().filter(|one| one.is_known()).collect();
    let all: Vec<&Weighed> = all.iter().filter(|one| one.looked).collect();
    if all.is_empty() {
        return Vec::new();
    }
    let last = |clean: bool, count: usize| {
        let some = all.iter().filter(|one| one.clean || !clean);
        let mut some: Vec<&Weighed> = some.copied().collect();
        some.sort_by(|a, b| made(b).cmp(&made(a)));
        let mut last: Vec<&str> = some.iter().take(count).map(|one| one.id.as_str()).collect();
        some.sort_by(|a, b| latest(b).cmp(&latest(a)));
        last.extend(some.iter().take(count).map(|one| one.id.as_str()));
        last
    };
    let mut newest = last(false, 1);
    let is_unclean = |backup: &Weighed| !backup.clean && newest.contains(&backup.id.as_str());
    if all.iter().copied().any(is_unclean) {
        newest = last(false, NOT_CLEAN);
    }
    let last = [newest, last(true, 1)].concat();
    let is_last = |backup: &Weighed| last.contains(&backup.id.as_str());
    let mut oldest_first = known;
    oldest_first.sort_by(|a, b| latest(a).cmp(&latest(b)));
    oldest_first.retain(|backup| !backup.kept && !is_last(backup));
    oldest_first
}

/// What backups are sorted by, the oldest first.
fn latest(backup: &Weighed) -> (SystemTime, (usize, &str)) {
    (backup.at, super::auto::order(&backup.id))
}

/// What tells which backup was made last, however the clock was set: its number.
/// Those without one go by their time, before all that have one. Numbers that
/// were counted in another folder tell nothing, so the time is asked as well.
pub(super) fn made(backup: &Weighed) -> (Option<u64>, SystemTime, (usize, &str)) {
    (backup.number, backup.at, super::auto::order(&backup.id))
}

/// The pieces of a backup, one that it uses more than once only once.
fn distinct(backup: &Weighed) -> HashMap<PieceId, u64> {
    backup.pieces.iter().copied().collect()
}
