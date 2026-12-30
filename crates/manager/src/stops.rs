//! Questions whose yes may stop a server: a restore, another core, another
//! world, a change of the modpack, and the ways back.
//!
//! Such a yes is for the run that was on when the question was shown, and for
//! no other: on a later one there can be others, who nobody was told of. So the
//! run is taken with the question and handed to the core as it was then. When
//! the server has another one the question goes, and one about what is there
//! now takes its place; and when the core finds another one it is asked anew.

use gpui_kit::{App, Context, Entity, Window, component::WindowExt as _};
use mcsm_core::{Error, backup::MayStop, run::RunState};
use mcsm_ui::Dialog;

use crate::{
    app::{AppModel, Page},
    server_menu::STARTING,
};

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

    /// What the button of the yes says: `stopping` where the server is on, so
    /// that it never says other than the leave that goes with it.
    pub(crate) fn words(self, stopping: &'static str, else_: &'static str) -> &'static str {
        match self {
            RunShown::On(_) | RunShown::Starting => stopping,
            RunShown::Off | RunShown::Foreign => else_,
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

/// The page that was in front as a yes was given, with its server.
pub(crate) type Origin = (Page, Option<String>);

/// Asks again after the core refused a yes for what [`AppModel::is_of_another_run`]
/// says: with `ask`, which gives whether what it was about is still there, and
/// only over the page `origin` and no other question. Else `tell` says that
/// nothing was done, and no question comes over what the user is at by now.
pub(crate) fn ask_again(
    model: &Entity<AppModel>,
    origin: &Origin,
    window: &mut Window,
    cx: &mut App,
    ask: impl FnOnce(&mut Window, &mut App) -> bool,
    tell: impl FnOnce(&mut AppModel, &mut Context<AppModel>),
) {
    let is_there = model.read(cx).page_in_front() == *origin && !window.has_active_dialog(cx);
    if !is_there || !ask(window, cx) {
        model.update(cx, tell);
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
