//! Questions whose yes may stop a server: a restore, another core, another
//! world, a change of the modpack, and the ways back.
//!
//! Such a yes is for the run that was on when the question was shown, and for
//! no other: on a later one there can be others, who nobody was told of. So the
//! run is taken with the question and handed to the core as it was then. When
//! the server has another one the question goes, and one about what is there
//! now takes its place; and when the core finds another one it is asked anew.

use std::rc::Rc;

use gpui_kit::{App, Context, Entity, Task, Window, component::WindowExt as _};
use mcsm_core::{Error, backup::MayStop, run::RunState};
use mcsm_ui::Dialog;
use tokio::sync::oneshot;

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

/// Whether a restore that fails with `error` is told, or asked about anew, by
/// whoever asked for it, and not with the other backups.
pub(crate) fn is_answered(error: &Error) -> bool {
    matches!(
        error,
        Error::AlreadyRunning(_) | Error::RunSince(_) | Error::ContentWaits(_)
    )
}

/// The page that was in front as a yes was given, with its server.
pub(crate) type Origin = (Page, Option<String>);

/// Whether what a question is about is still what the user has before them: the
/// page it was asked from, with its server and what was chosen there. Not to be
/// asked while the model or that page is being changed.
pub(crate) type Stands = Rc<dyn Fn(&App) -> bool>;

/// A yes that the core refused, and nothing was done. It is told by itself, once,
/// when this goes without [`Self::asked`]: also with the window, the page or the
/// task that had it, so nobody who is given one can forget that.
pub struct Refused {
    /// Where the yes was given: only there it is asked about anew.
    origin: Origin,
    asked: oneshot::Sender<()>,
}

impl Refused {
    /// The user is asked anew, which says all there is to say.
    pub(crate) fn asked(self) {
        let _ = self.asked.send(());
    }
}

impl AppModel {
    /// A yes that was given at `origin` is refused: `tell` says so if nobody asks
    /// about it anew.
    pub(crate) fn refused(
        &self,
        origin: Origin,
        tell: impl FnOnce(&mut Self, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> Refused {
        let (asked, was_asked) = oneshot::channel();
        cx.spawn(async move |model, cx| {
            if was_asked.await.is_err() {
                let _ = model.update(cx, tell);
            }
        })
        .detach();
        Refused { origin, asked }
    }
}

/// `work`, which goes on when nobody waits for it any more: what it gives is let
/// go of then, as a [`Refused`] is that is to be told.
pub(crate) fn to_its_end<T: 'static>(work: Task<T>, cx: &App) -> Task<T> {
    let (gives, given) = oneshot::channel();
    cx.spawn(async move |_| {
        let _ = gives.send(work.await);
    })
    .detach();
    cx.spawn(async move |_| match given.await {
        Ok(given) => given,
        // Only as the app ends.
        Err(_) => std::future::pending().await,
    })
}

/// Asks again after a yes was `refused`, with `ask`: only over the page where it was
/// given and over no other question. `ask` says of `refused` that it is asked, if
/// what it was about is still there. Else it is told that nothing was done, and no
/// question comes over what the user is at by now.
pub(crate) fn ask_again(
    model: &Entity<AppModel>,
    refused: Refused,
    window: &mut Window,
    cx: &mut App,
    ask: impl FnOnce(Refused, &mut Window, &mut App),
) {
    let is_there = model.read(cx).page_in_front() == refused.origin;
    if is_there && !window.has_active_dialog(cx) {
        ask(refused, window, cx);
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
