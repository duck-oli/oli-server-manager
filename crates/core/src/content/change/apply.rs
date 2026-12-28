//! Doing what waits: what is on the disk is compared with what was written
//! down, all that can be done is exchanged at once, and it is noted.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use serde_json::Map;

use super::keep::{copy_checked, files_in, keep};
use super::{
    Applied, Before, Found, FoundIn, LastChange, Left, Next, Standing, Step, Why, find, key,
    last_change, turned,
};
use crate::backup::moment::{Moment, reached};
use crate::backup::restore::{recover_one, refuse_running, swap_in, told};
use crate::backup::world::{path_of, resolved};
use crate::backup::{Backups, Cause};
use crate::content::list::{seconds, sha512_of, without_off};
use crate::content::{Contents, Held, Known, Record, Sha512, lock};
use crate::exchange::{Purpose, Unit, last, purpose_of, spot};
use crate::files::RelPath;
use crate::files::handles::failed;
use crate::model::Server;
use crate::plans::Step as PlanStep;
use crate::{Error, Result};

impl Contents {
    /// Does what waits for the server, which is off. If nothing waits it is
    /// one look at the disk: an exchange of contents that was left open is
    /// taken back even then, or else no start would get past it once what
    /// waited is given up. The internet is not asked.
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
        if !waits && !self.is_left_open(backups, id).await {
            return Ok(Applied::default());
        }
        self.apply_what_waits(backups, id).await
    }

    /// Whether an exchange of the contents of the server was left open in
    /// its folder. This reads the disk.
    async fn is_left_open(self: &Arc<Self>, backups: &Arc<Backups>, id: &str) -> bool {
        let (keeper, of) = (backups.clone(), id.to_string());
        self.blocking(move |_| {
            let state = &keeper.ctx.paths.state;
            keeper.restore_unfinished(&of) && purpose_of(state, &of) == Purpose::Content
        })
        .await
    }

    pub(super) async fn apply_what_waits(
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
        let waits = next.is_some_and(|next| !next.steps.is_empty());
        if !waits {
            let (of, kept) = (id.to_string(), held.clone());
            self.blocking(move |contents| contents.write_next(&of, &kept, None))
                .await?;
            // What was broken off is still taken back below.
            if !self.is_left_open(backups, id).await {
                return Ok(Applied::default());
            }
        }
        // A new mod can change the world, which taking the mod back does not
        // take back.
        if waits && self.backs_up(backups, id).await {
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
        // The files that the record names as kept, up to now.
        let named = |record: &Record| -> HashSet<String> {
            let before = record.files.values();
            let before = before.filter_map(|known| Some(known.before.as_ref()?.sha512));
            let last = last_change(record).map_or_else(Vec::new, |last| last.parts);
            let gone = last.iter().filter_map(|part| part.was.as_ref()?.sha512);
            before.chain(gone).map(|sha| sha.hex()).collect()
        };
        let named_before = named(record);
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
        record.last_change = serde_json::to_value(last).ok();
        // Only the one file before each is kept, and what the last change
        // took away.
        let kept = named(record);
        drop(memory);
        // Nothing that was kept goes before the record that names it no more
        // is written.
        if !self.save(id, held) {
            return;
        }
        // Only what this record itself named until now goes. What no record
        // names, as after one that could not be read, goes by its age alone.
        for file in files_in(old) {
            let name = file.file_name().unwrap_or_default().to_string_lossy();
            if named_before.contains(&*name) && !kept.contains(&*name) {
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
