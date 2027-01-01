//! Doing what waits: what is on the disk is compared with what was written
//! down, all that can be done is exchanged at once, and it is noted.

use std::collections::{HashMap, HashSet};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::keep::{copy_checked, keep};
use super::later::{self, There};
use super::{
    Applied, ChangeId, Draft, Found, FoundIn, Left, Next, Noting, Rest, Standing, Step, Why, find,
    key, kind_at, turned,
};
use crate::backup::moment::{Moment, reached};
use crate::backup::restore::{recover_one, refuse_running, swap_in, told};
use crate::backup::service::PATIENT;
use crate::backup::world::{path_of, resolved};
use crate::backup::{Backups, Cause};
use crate::content::choose::serves;
use crate::content::list::sha512_of;
use crate::content::modrinth::How;
use crate::content::{Contents, Held, ItemId, Kind, Sha512, lock, tab, tabs};
use crate::exchange::{Purpose, Unit, last, purpose_of, spot};
use crate::files::RelPath;
use crate::files::handles::failed;
use crate::model::Server;
use crate::plans::Step as PlanStep;
use crate::{Error, Result, config};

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
    /// not keep the rest from being done. What is there already as it is to
    /// be, or was taken out by the user, is not the doing of the app: it is
    /// neither counted nor noted, and never taken back. If the server makes
    /// automatic backups, its worlds are backed up first, and nothing is done
    /// if that fails or if nobody can read whether it makes them.
    ///
    /// A record that cannot be written keeps the server from nothing, as the
    /// folder is whole: what was done stays written down, and is noted at
    /// the next start, change or look.
    pub async fn apply(self: &Arc<Self>, backups: &Arc<Backups>, id: &str) -> Result<Applied> {
        // What an update of the modpack left to be noted is noted first: the
        // server is not started with what is noted of another pack. A start that is
        // given up lets go of this, so it can wait.
        let (keeper, of) = (backups.clone(), id.to_string());
        self.blocking(move |_| keeper.settle_pack(&of, PATIENT))
            .await?;
        let waits = self.next_file(id).is_some_and(|file| file.exists());
        if !waits && !self.is_left_open(backups, id).await {
            return Ok(Applied::default());
        }
        self.apply_what_waits(backups, id).await
    }

    /// What the next start takes rights for, asked before a server that is on
    /// is stopped to be started again: the backup that is made before what
    /// waits is done. Fails only for lack of rights, with nothing begun and
    /// nothing written; what else is wrong the start tells.
    pub async fn ask_before_start(
        self: &Arc<Self>,
        backups: &Arc<Backups>,
        id: &str,
    ) -> Result<()> {
        let held = self.held(id);
        let next = {
            let _changing = held.changing.lock().await;
            let (of, kept) = (id.to_string(), held.clone());
            self.blocking(move |contents| contents.read_next_anew(&of, &kept))
                .await
        };
        // Done, and only to be noted, or nothing at all: no backup for that.
        let moves = next
            .ok()
            .flatten()
            .and_then(|next| next.waits())
            .is_some_and(|next| !next.steps.is_empty());
        if !moves || !self.backs_up(backups, id).await.unwrap_or(false) {
            return Ok(());
        }
        match backups.ask_ahead(id).await {
            Err(error @ (Error::NeedsRights { .. } | Error::NoRights(_))) => Err(error),
            _ => Ok(()),
        }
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
        self.apply_as(backups, id, Way::Do).await
    }

    /// Does what waits, or only brings to an end what was begun, by the `way`.
    pub(super) async fn apply_as(
        self: &Arc<Self>,
        backups: &Arc<Backups>,
        id: &str,
        way: Way,
    ) -> Result<Applied> {
        let held = self.held(id);
        let _changing = held.changing.lock().await;
        // One that was broken off is taken back first, once it is the turn
        // of the server.
        if backups.exchanges(id) {
            return Err(Error::Changing(id.to_string()));
        }
        let (of, kept) = (id.to_string(), held.clone());
        let (next, noted) = self
            .blocking(move |contents| contents.note_part(&of, &kept, way))
            .await?;
        let waits = next.as_ref().is_some_and(|next| !next.steps.is_empty());
        if !waits {
            let (of, kept) = (id.to_string(), held.clone());
            self.blocking(move |contents| contents.write_next(&of, &kept, None))
                .await?;
            // What was broken off is still taken back below.
            if !self.is_left_open(backups, id).await {
                return Ok(noted);
            }
        }
        // Nothing new is moved for a change that is only to be noted or to
        // be given up: that needs no backup, and it is done as it is.
        let moves = waits && way == Way::Do && next.is_some_and(|next| next.noting.is_none());
        if moves {
            // Whether it is off is looked at first: a server that is on is
            // not backed up for what cannot be done.
            let (keeper, of) = (backups.clone(), id.to_string());
            self.blocking(move |contents| {
                let off = |server: &Server| refuse_running(&keeper, server);
                contents.store.with_server(&of, off)
            })
            .await?;
            // A new mod can change the world, which taking the mod back does
            // not take back.
            if self.backs_up(backups, id).await? {
                match backups.auto(id, Cause::BeforeContent).await {
                    // A server that was never on has none to lose.
                    Ok(_) | Err(Error::NoWorld) => {}
                    Err(error) => return Err(error),
                }
            }
        }
        let (contents, of, kept) = (self.clone(), id.to_string(), held.clone());
        let applied = backups
            .in_turn(id, move |backups| {
                contents.apply_in_turn(backups, &of, &kept, way)
            })
            .await;
        self.tell();
        applied.map(|applied| Applied {
            changed: applied.changed + noted.changed,
            ..applied
        })
    }

    /// What waits, once what is done of it is noted, if only a part was: the
    /// rest has its turn at this very start. Where that cannot be noted it is
    /// as it was, and the rest waits for the next one, unless it is given up.
    fn note_part(&self, id: &str, held: &Arc<Held>, way: Way) -> Result<(Option<Next>, Applied)> {
        let next = self.read_next_anew(id, held)?;
        let Some(mut part) = next.clone().filter(|next| next.rest.is_some()) else {
            return Ok((next, Applied::default()));
        };
        if way == Way::GiveUp {
            part.rest = None;
            self.write_next(id, held, Some(&part))?;
        }
        let noted = self.note_again(id, held, &part);
        Ok((self.read_next_anew(id, held)?, noted))
    }

    /// A change is backed up for when it is done, now or before the next
    /// start. Where the folder for that takes rights, this says so before
    /// anything is fetched or noted, unless nothing would be left to do.
    pub(super) async fn ask_for_backup(
        self: &Arc<Self>,
        backups: &Arc<Backups>,
        id: &str,
        drafts: &[Draft],
    ) -> Result<()> {
        // A plan that cannot be read is told when the change is done.
        if drafts.is_empty() || !self.backs_up(backups, id).await.unwrap_or(false) {
            return Ok(());
        }
        let Err(why) = backups.ask_ahead(id).await else {
            return Ok(());
        };
        let held = self.held(id);
        let _changing = held.changing.lock().await;
        let (of, kept, drafts) = (id.to_string(), held.clone(), drafts.to_vec());
        let waits = self.blocking(move |contents| contents.leaves_waiting(&of, &kept, drafts));
        if waits.await { Err(why) } else { Ok(()) }
    }

    /// Whether the server makes automatic backups. A plan that is there and
    /// cannot be read is an error: nobody knows then whether it is to be
    /// backed up, and it is not changed without.
    async fn backs_up(self: &Arc<Self>, backups: &Arc<Backups>, id: &str) -> Result<bool> {
        let (plans, of) = (backups.ctx.plans.clone(), id.to_string());
        self.blocking(move |_| {
            let plans = plans.get(&of)?;
            let by_time =
                |one: &crate::plans::Schedule| one.on && one.steps.contains(&PlanStep::Backup);
            Ok(plans.backup.on_stop || plans.schedules.iter().any(by_time))
        })
        .await
    }

    /// The rest of `apply`, for whoever has the turn of the server.
    fn apply_in_turn(
        &self,
        backups: &Backups,
        id: &str,
        held: &Arc<Held>,
        way: Way,
    ) -> Result<Applied> {
        // What is done already is noted wherever the server is by now.
        if let Some(next) = self.read_next_anew(id, held)?
            && next.noting.is_some()
        {
            return Ok(self.note_again(id, held, &next));
        }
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
            self.apply_to(backups, id, held, server, way)
        })
    }

    pub(super) fn apply_to(
        &self,
        backups: &Backups,
        id: &str,
        held: &Arc<Held>,
        server: &Server,
        way: Way,
    ) -> Result<Applied> {
        let Some(mut next) = self.read_next_anew(id, held)? else {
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
        // Where the bytes of what comes are, if they are had. A file that is
        // there and cannot be read just now does not say that they are not.
        let source = |sha: &Sha512| -> Result<Option<PathBuf>> {
            let cached = cache.as_ref().map(|cache| cache.join(sha.hex()));
            let mut unreadable = None;
            for file in cached.into_iter().chain([old.join(sha.hex())]) {
                match sha512_of(&file) {
                    Ok(found) if found == *sha => return Ok(Some(file)),
                    Ok(_) => {}
                    Err(error) if error.kind() == ErrorKind::NotFound => {}
                    Err(error) => unreadable = Some(failed(&file, error)),
                }
            }
            unreadable.map_or(Ok(None), Err)
        };

        // The folders that the server has for contents now. Settings that
        // are not there mean the world that the game takes; where they
        // cannot be read nobody can tell its world, and nothing of data
        // packs is touched.
        let settings = config::load(&server.dir).ok();
        let world = settings.and_then(|settings| config::world_path(config::level_name(&settings)));
        let mut standing: Vec<Standing> = Vec::new();
        for step in &next.steps {
            standing.push(match is_elsewhere(server, world.as_deref(), step) {
                true => Standing::Left(Why::Elsewhere),
                false => match stand(&root, step) {
                    Ok(standing) => standing,
                    // Nothing of what was not begun need be read to be given up.
                    Err(_) if way != Way::Do && !step.begun => Standing::GivenUp,
                    Err(error) => return Err(error),
                },
            });
        }
        // Which thing each file was, before any of them is moved.
        let ids = ids_in(server);
        // What goes is kept first, and what comes has to be had.
        for (step, standing) in next.steps.iter().zip(&mut standing) {
            if *standing != Standing::Todo {
                continue;
            }
            if way != Way::Do {
                *standing = Standing::GivenUp;
                continue;
            }
            let comes = step.then.as_ref().filter(|_| !step.is_renamed());
            let lacks = match comes.and_then(|then| then.sha512) {
                Some(sha) => source(&sha)?.is_none(),
                None => false,
            };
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
        let now = self.there_now(id, held, server);
        leave_what_needs(&next.steps, &mut standing, &now);
        leave_what_is_needed(&next.steps, &mut standing, &now);

        let todo: Vec<usize> = (0..standing.len())
            .filter(|at| standing[*at] == Standing::Todo)
            .collect();
        if !todo.is_empty() {
            // Written down before anything is moved: these are the steps
            // that the app does. After a break only they count as done by
            // it, where they are as they should be.
            for at in &todo {
                next.steps[*at].begun = true;
            }
            self.write_next(id, held, Some(&next))?;
            reached(Moment::ContentBegun);
            let exchanged: Vec<&Step> = todo.iter().map(|at| &next.steps[*at]).collect();
            let has_units = exchanged.iter().any(|step| step.then.is_some());
            let swapped = match has_units {
                true => exchange(backups, id, &root, &exchanged, &source),
                false => Ok(()),
            };
            // Nothing is given up if it fails, with the folder as it was or
            // not whole: all of it waits, the server is not started, and the
            // user is told why.
            if let Err(error) = swapped {
                tracing::warn!(server = %id, kind = error.kind(), "the contents were not changed");
                // Also where it ended before its first move, as with a
                // folder for it that is not this one's by then: only one
                // that is left unfinished may have moved something.
                let is_as_it_was = !matches!(error, Error::RestoreUnfinished(_));
                if is_as_it_was {
                    // So none of these is begun, also if it was marked at
                    // an earlier try that broke off: each was still to do,
                    // and is known not to be done.
                    for at in &todo {
                        next.steps[*at].begun = false;
                    }
                    if self.write_next(id, held, Some(&next)).is_err() {
                        tracing::warn!(server = %id, "cannot write down that nothing was begun");
                    }
                }
                return Err(error);
            }
            reached(Moment::ContentSwapped);
            let mut gone = false;
            for at in &todo {
                let step = &next.steps[*at];
                let (Some(was), None) = (&step.was, &step.then) else {
                    continue;
                };
                // Only the very thing that was chosen goes, as it is right
                // before it goes.
                match find(&root, was) {
                    Ok(Found::Is) => {}
                    Ok(_) => {
                        standing[*at] = Standing::Left(Why::Changed);
                        continue;
                    }
                    // It cannot be read just now. While nothing is moved yet
                    // all of it goes on waiting.
                    Err(error) if !has_units && !gone => {
                        for at in &todo {
                            next.steps[*at].begun = false;
                        }
                        self.write_next(id, held, Some(&next))?;
                        return Err(error);
                    }
                    Err(_) => {
                        standing[*at] = Standing::Left(Why::NotTakenOut);
                        continue;
                    }
                }
                let trashed = self.trash(server, &was.path);
                gone |= trashed.is_ok();
                if let Err(error) = trashed {
                    // The folder is whole, and the thing is where it was:
                    // this keeps the server from nothing.
                    tracing::warn!(server = %id, kind = error.kind(), "cannot take something out");
                    standing[*at] = Standing::Left(match error {
                        Error::NoRecycleBin { .. } => Why::NoRecycleBin,
                        _ => Why::NotTakenOut,
                    });
                }
            }
        }

        // What the app did: now, or before a break.
        let mut changed = 0;
        for (step, standing) in next.steps.iter_mut().zip(&standing) {
            step.done = matches!(standing, Standing::Todo | Standing::Done);
            changed += usize::from(step.done);
        }
        if way == Way::KeepRest {
            return self.keep_rest(id, held, server, next, &ids);
        }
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
        let left_at = next.steps.iter().zip(&standing);
        let left_at: Vec<ItemId> = left_at
            .filter(|(_, at)| matches!(at, Standing::Left(_)))
            .filter_map(|(step, _)| item_of(step, &ids))
            .collect();
        tracing::info!(server = %id, changed, left = left.len(), "the contents are changed");
        if changed == 0 {
            self.write_next(id, held, None)?;
            return Ok(Applied {
                changed,
                left,
                left_at,
            });
        }
        // It is done, and to be noted. Written down first: a record that
        // cannot be written just now does not lose what was done.
        next.noting = Some(Noting {
            left: left.clone(),
            ran: false,
        });
        self.write_next(id, held, Some(&next))?;
        reached(Moment::ContentDone);
        if let Err(error) = self.note_done(id, held, server, &next, Some(&ids)) {
            // The folder is whole and the server starts. It stays written
            // down, and is noted at the next occasion.
            tracing::warn!(server = %id, kind = error.kind(), "a change of contents is not noted yet");
        }
        Ok(Applied {
            changed,
            left,
            left_at,
        })
    }

    /// Notes the steps of `next` that are done, and has the others wait as if
    /// they had not been begun. Both are written down at once first, so that an
    /// end of the app or a record that cannot be written loses neither.
    fn keep_rest(
        &self,
        id: &str,
        held: &Arc<Held>,
        server: &Server,
        mut next: Next,
        ids: &HashMap<String, String>,
    ) -> Result<Applied> {
        let (done, mut rest): (Vec<Step>, Vec<Step>) =
            next.steps.drain(..).partition(|step| step.done);
        rest.iter_mut().for_each(|step| step.begun = false);
        if done.is_empty() {
            next.steps = rest;
            self.write_next(id, held, Some(&next))?;
            return Ok(Applied::default());
        }
        let changed = done.len();
        next.steps = done;
        next.noting = Some(Noting::default());
        next.rest = (!rest.is_empty()).then(|| Rest {
            change: ChangeId::new(),
            steps: rest,
        });
        self.write_next(id, held, Some(&next))?;
        reached(Moment::ContentDone);
        if let Err(error) = self.note_done(id, held, server, &next, Some(ids)) {
            tracing::warn!(server = %id, kind = error.kind(), "a part of a change of contents is not noted yet");
        }
        Ok(Applied {
            changed,
            ..Applied::default()
        })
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

/// What becomes of what waits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Way {
    /// It is done.
    Do,
    /// What the app did of it is noted, and the rest is given up.
    GiveUp,
    /// What the app did of it is noted, and the rest waits on.
    KeepRest,
}

/// Whether a step is about a place that the server has no more: of a kind it
/// takes nothing of, as after it got another core, or data packs of a world
/// that is not its world now.
fn is_elsewhere(server: &Server, world: Option<&str>, step: &Step) -> bool {
    let was = step.was.iter().map(|was| (kind_at(was), was));
    let then = step.then.iter().map(|then| (Some(step.kind), then));
    was.chain(then).any(|(kind, thing)| {
        let Some(kind) = kind else {
            return true;
        };
        if !tabs(server.config.kind).contains(&tab(kind)) {
            return true;
        }
        let folder = thing.path.rsplit_once('/').map_or("", |(folder, _)| folder);
        let is_of_world = world.is_some_and(|world| {
            let packs = [
                format!("{world}/datapacks"),
                format!("{world}/datapacks-disabled"),
            ];
            packs.iter().any(|packs| key(packs) == key(folder))
        });
        kind == Kind::DataPack && !is_of_world
    })
}

/// How far a step is, by what is on the disk. What is as it should be was
/// done by the app only if the step was to do when the change was begun.
fn stand(root: &Path, step: &Step) -> Result<Standing> {
    use Found::{Is, Missing};
    let done = match step.begun {
        true => Standing::Done,
        false => Standing::Already,
    };
    Ok(match (&step.was, &step.then) {
        (None, None) => Standing::Already,
        (Some(was), Some(then)) if step.is_in_place() => {
            match (find(root, then)?, find(root, was)?) {
                // Also what is to be there already.
                (Is, _) => done,
                (_, Is) => Standing::Todo,
                _ => Standing::Left(Why::Changed),
            }
        }
        (Some(was), Some(then)) => match (find(root, was)?, find(root, then)?) {
            (Missing, Is) => done,
            (Is, Missing) => Standing::Todo,
            // Changed or gone, or something is in the place.
            _ => Standing::Left(Why::Changed),
        },
        (None, Some(then)) => match find(root, then)? {
            Is => done,
            Missing => Standing::Todo,
            Found::Other => Standing::Left(Why::Changed),
        },
        (Some(was), None) => match find(root, was)? {
            Missing => done,
            Is => Standing::Todo,
            Found::Other => Standing::Left(Why::Changed),
        },
    })
}

/// The project that a step brings or turns.
fn project_of(step: &Step) -> Option<&String> {
    let comes = step.then.as_ref().and_then(|then| then.known.as_ref());
    comes
        .and_then(|known| known.project.as_ref())
        .or(step.project.as_ref())
}

/// Whether the server has or awaits anything of the project that is of this
/// kind: with that, no other kind stands in for it.
fn has_own(steps: &[Step], now: &[There], project: &str, kind: Kind) -> bool {
    let waits = steps.iter().any(|step| {
        let of_it = project_of(step).is_some_and(|of| of == project);
        step.then.is_some() && step.kind == kind && of_it
    });
    waits || later::has_kind(now, project, kind)
}

/// Leaves what does not work without something that is left and not there
/// all the same. What a step needs is asked of all that waits, by the project
/// and not by a place: so it holds for whichever file of that project waits
/// by now. An update that is left takes nothing from those who need the one
/// that stays on.
fn leave_what_needs(steps: &[Step], standing: &mut [Standing], now: &[There]) {
    loop {
        let done = steps.iter().zip(standing.iter());
        let done = done.filter(|(_, at)| matches!(at, Standing::Todo | Standing::Done));
        let then = later::after(now, done.map(|(step, _)| step));
        let left: HashSet<&String> = steps
            .iter()
            .zip(standing.iter())
            .filter(|(step, at)| step.then.is_some() && matches!(at, Standing::Left(_)))
            .filter_map(|(step, _)| project_of(step))
            .collect();
        let lacks = |step: &Step| {
            let known = step.then.as_ref().and_then(|then| then.known.as_ref());
            let needs = known.iter().flat_map(|known| &known.needs);
            let mut needed = needs
                .filter(|need| need.how == How::Required)
                .filter_map(|need| need.project.as_ref())
                .filter(|project| Some(*project) != project_of(step));
            needed.any(|project| {
                left.contains(project)
                    && !later::is_there(
                        &then,
                        project,
                        step.kind,
                        has_own(steps, now, project, step.kind),
                    )
            })
        };
        let mut changed = false;
        for (step, at) in steps.iter().zip(standing.iter_mut()) {
            if *at == Standing::Todo && lacks(step) {
                *at = Standing::Left(Why::Needs);
                changed = true;
            }
        }
        if !changed {
            return;
        }
    }
}

/// Leaves what turns off or takes out something that another does not work
/// without, as it will be then. Who the user was told of when they asked for
/// it is not asked about again: that was their choice.
fn leave_what_is_needed(steps: &[Step], standing: &mut [Standing], now: &[There]) {
    loop {
        let done = steps.iter().zip(standing.iter());
        let done = done.filter(|(_, at)| matches!(at, Standing::Todo | Standing::Done));
        let then = later::after(now, done.map(|(step, _)| step));
        let mut changed = false;
        for (step, at) in steps.iter().zip(standing.iter_mut()) {
            if *at != Standing::Todo {
                continue;
            }
            let Some((kind, project)) = later::taken_away(step, now) else {
                continue;
            };
            let is_needed = later::needers(&then, &project).any(|(needer, of)| {
                let has_own = has_own(steps, now, &project, of);
                serves(of, kind, has_own)
                    && !later::is_there(&then, &project, of, has_own)
                    && !step.told.iter().any(|told| told == needer)
            });
            if is_needed {
                *at = Standing::Left(Why::Needed);
                changed = true;
            }
        }
        if !changed {
            return;
        }
    }
}

/// What a step is about, by the id the list gave it: of what was there, or
/// of what was to come, by its place while it is on. `ids` says which thing
/// each file was.
fn item_of(step: &Step, ids: &HashMap<String, String>) -> Option<ItemId> {
    let thing = step.was.as_ref().or(step.then.as_ref())?;
    let id = ids.get(&key(&thing.path)).cloned();
    let folder = thing.sha512.is_none();
    Some(ItemId(
        id.unwrap_or_else(|| turned(&thing.path, folder, true)),
    ))
}

/// The id of each thing of the server, by its place as Windows compares it.
fn ids_in(server: &Server) -> HashMap<String, String> {
    let found = ids_and_stamps(server).into_iter();
    found.map(|(place, (at, _, _))| (place, at)).collect()
}

/// The id of each thing of the server, with the size of a file and when it
/// was written.
pub(super) fn ids_and_stamps(server: &Server) -> HashMap<String, (String, u64, i64)> {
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
    source: &dyn Fn(&Sha512) -> Result<Option<PathBuf>>,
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
                    let from = source(&sha512)?.ok_or_else(|| Error::HashMismatch {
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
