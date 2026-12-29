//! What the demo has of the rights for folders: which folder takes them, what
//! Windows answers when it is asked, and how often that was. No prompt of
//! Windows comes up and no folder is touched.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

use mcsm_core::{
    Error, Result,
    backup::Cause,
    rights::{Need, Never, Use},
};
use tokio::sync::watch;

use super::{Call, DemoBackend, past};
use crate::backend::Fut;

/// What Windows and the run with rights answer to the next prompt.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum RightsAnswer {
    /// Yes, and the folder is given.
    #[default]
    Given,
    /// No.
    Declined,
    /// Yes, and the run could not give it.
    NotTaken,
    /// Yes, and the run says it went well, but the folder takes rights still,
    /// as when a virus scanner guards it.
    StillNeeded,
    /// Yes, and the run will not give it.
    Never(Never),
}

#[derive(Default)]
pub(super) struct DemoRights {
    needed: Option<(PathBuf, Use)>,
    never: Option<(PathBuf, Never)>,
    answer: RightsAnswer,
    prompts: Vec<(PathBuf, Use)>,
    held: Option<watch::Sender<bool>>,
    /// What the core is asked about a folder from now on waits for this.
    check_held: Option<watch::Sender<bool>>,
    /// Why the automatic backup that failed as this job was to be made.
    pub(super) causes: HashMap<u64, Cause>,
    /// The run each restart was asked for, oldest first.
    pub(super) restart_runs: Vec<Option<u64>>,
    /// How the next automatic backup ends, if not well.
    pub(super) auto_backup_fails: Option<Error>,
}

impl DemoBackend {
    /// `folder` takes rights for `what` until Windows gives them. Until then
    /// every work that the core asks about first answers so.
    pub fn need_rights(&self, folder: impl Into<PathBuf>, what: Use) {
        self.lock().rights.needed = Some((folder.into(), what));
    }

    /// `folder` is never given.
    pub fn never_give(&self, folder: impl Into<PathBuf>, why: Never) {
        self.lock().rights.never = Some((folder.into(), why));
    }

    /// Every folder can be written to from now on.
    pub fn give_every_folder(&self) {
        let mut inner = self.lock();
        inner.rights.needed = None;
        inner.rights.never = None;
    }

    /// The next automatic backup that is asked for ends with `error`. The core
    /// lists its job besides, which [`Self::set_backup_jobs`] stands in for.
    pub fn fail_next_auto_backup(&self, error: Error) {
        self.lock().rights.auto_backup_fails = Some(error);
    }

    /// The run each restart was asked for, oldest first.
    pub fn restart_runs(&self) -> Vec<Option<u64>> {
        self.lock().rights.restart_runs.clone()
    }

    pub fn answer_rights(&self, answer: RightsAnswer) {
        self.lock().rights.answer = answer;
    }

    /// The next prompt stays up until it is let go.
    pub fn hold_rights(&self) {
        self.lock().rights.held = Some(watch::Sender::new(true));
    }

    pub fn release_rights(&self) {
        if let Some(held) = self.lock().rights.held.take() {
            held.send_replace(false);
        }
    }

    /// What the core is asked about a folder from now on waits until the
    /// returned gate says `false`, and ends as it would have when it was asked.
    pub fn hold_folder_checks(&self) -> watch::Sender<bool> {
        let gate = watch::Sender::new(true);
        self.lock().rights.check_held = Some(gate.clone());
        gate
    }

    /// What is asked from now on is answered at once again.
    pub fn stop_holding_folder_checks(&self) {
        self.lock().rights.check_held = None;
    }

    pub(super) fn check_gate(&self) -> Option<watch::Receiver<bool>> {
        let inner = self.lock();
        inner
            .rights
            .check_held
            .as_ref()
            .map(watch::Sender::subscribe)
    }

    /// The automatic backup that failed as the job `job` was to be made for
    /// `cause`.
    pub fn set_backup_cause(&self, job: u64, cause: Cause) {
        self.lock().rights.causes.insert(job, cause);
    }

    /// The prompts there were, oldest first.
    pub fn prompts(&self) -> Vec<(PathBuf, Use)> {
        self.lock().rights.prompts.clone()
    }

    /// What a work answers that the core asks about before it begins, `None`
    /// if nothing is in its way.
    pub(super) fn refused_for_rights(&self) -> Option<Error> {
        let inner = self.lock();
        let rights = &inner.rights;
        let needed = rights.needed.as_ref();
        let never = rights.never.as_ref().map(|(_, why)| Error::NoRights(*why));
        never.or_else(|| {
            needed.map(|(folder, what)| Error::NeedsRights {
                folder: folder.clone(),
                what: *what,
            })
        })
    }

    pub(super) fn checked_rights(&self, folder: &Path, what: Use) -> Result<()> {
        let inner = self.lock();
        let rights = &inner.rights;
        if let Some((_, why)) = rights.never.as_ref().filter(|(of, _)| of == folder) {
            return Err(Error::NoRights(*why));
        }
        if rights.needed.as_ref().is_some_and(|(of, _)| of == folder) {
            return Err(Error::NeedsRights {
                folder: folder.to_path_buf(),
                what,
            });
        }
        Ok(())
    }

    pub(super) fn prompted(&self, folder: PathBuf, what: Use) -> Fut<Result<()>> {
        self.call(Call::AllowFolder(folder.clone(), what));
        let mut inner = self.lock();
        let answer = inner.rights.answer;
        // A folder that was given can be written to from then on.
        if answer == RightsAnswer::Given
            && let Some(parent) = inner.adding.parents.get_mut(&folder)
        {
            parent.writable = true;
            parent.rights = Need::Nothing;
        }
        let rights = &mut inner.rights;
        rights.prompts.push((folder, what));
        let answered = match answer {
            RightsAnswer::Given => {
                rights.needed = None;
                Ok(())
            }
            RightsAnswer::Declined => Err(Error::RightsDeclined),
            RightsAnswer::NotTaken => Err(Error::RightsNotTaken),
            RightsAnswer::StillNeeded => Ok(()),
            RightsAnswer::Never(why) => Err(Error::NoRights(why)),
        };
        let gate = rights.held.as_ref().map(watch::Sender::subscribe);
        past(gate, answered)
    }
}
