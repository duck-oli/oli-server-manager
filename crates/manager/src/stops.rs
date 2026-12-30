//! Questions whose yes may stop a server: a restore, another core, another
//! world, a change of the modpack, and the ways back.
//!
//! Such a yes is for the run that was on when the question was shown, and for
//! no other: on a later one there can be others, who nobody was told of. So the
//! run is taken with the question and handed to the core as it was then. When
//! the server has another one the question goes, and one about what is there
//! now takes its place; and when the core finds another one it is asked anew.

use gpui_kit::{App, Entity, Window};
use mcsm_core::{Error, backup::MayStop, run::RunState};
use mcsm_ui::Dialog;

use crate::{app::AppModel, server_menu::STARTING};

/// What a server does as the screens show it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RunShown {
    Off,
    /// It is being started and has no run yet that could be stopped.
    Starting,
    On(u64),
    /// It is on, or may be, and this app cannot stop it.
    Foreign,
}

impl RunShown {
    /// What a yes to a question that was shown with this gives leave to.
    pub(crate) fn leave(self) -> MayStop {
        match self {
            RunShown::On(run) => MayStop::Run(run),
            RunShown::Off | RunShown::Starting | RunShown::Foreign => MayStop::No,
        }
    }

    /// Why the yes cannot be given yet.
    pub(crate) fn waits(self) -> Option<&'static str> {
        (self == RunShown::Starting).then_some(STARTING)
    }
}

impl AppModel {
    pub(crate) fn run_shown(&self, id: &str) -> RunShown {
        match (self.status_of(id), self.run_of(id)) {
            (Some(RunState::Left { .. } | RunState::Unknown), _) => RunShown::Foreign,
            (Some(state), _) if state.is_off() => RunShown::Off,
            (Some(_), Some(run)) => RunShown::On(run),
            (Some(_), None) => RunShown::Starting,
            (None, _) => RunShown::Off,
        }
    }

    /// Whether the core refused with `error` because the server is not as it was
    /// shown when `leave` was given: that is asked about anew.
    pub(crate) fn is_of_another_run(&self, id: &str, error: &Error, leave: MayStop) -> bool {
        match error {
            Error::RunSince(_) => true,
            // Started since, and one that cannot be stopped stays on whatever
            // is asked.
            Error::AlreadyRunning(_) => {
                leave == MayStop::No && self.run_shown(id) != RunShown::Foreign
            }
            _ => false,
        }
    }
}

/// Binds a question to the run that the server has now, which is given with it:
/// `anew` asks in its place once the server has another one, or none.
pub(crate) fn of_run(
    question: Dialog,
    model: &Entity<AppModel>,
    id: &str,
    anew: impl Fn(&mut Window, &mut App) + 'static,
    cx: &App,
) -> (Dialog, RunShown) {
    let shown = model.read(cx).run_shown(id);
    let (model, id) = (model.clone(), id.to_string());
    let stands = move |cx: &App| model.read(cx).run_shown(&id) == shown;
    (question.stands_while(stands, anew), shown)
}
