//! Changing the core of a server and changing it back, as the settings page
//! asks for them: which servers it is being done to, and what the user is told
//! when it does not work. The page shows how far it is from the job of the
//! backups, and says when it is done.

use std::{collections::HashMap, rc::Rc};

use gpui_kit::{App, Context, Task};
use mcsm_core::{
    Error,
    backup::{BackupJob, MayStop, Work},
    core_change::{CoreWish, Undo},
    jobs::JobState,
    model::ServerKind,
    packs::Leave,
};

use super::{AppModel, Notification, Wanted, packs::GivesUp};
use crate::stops::{Refused, Stands, is_answered, to_its_end};
use crate::{
    backend::CoreSeen,
    messages::{explain, kind_of},
};

/// What is being done with the core of a server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CoreOp {
    Change,
    Undo,
}

/// How a change or an undo ended.
pub enum CoreDone {
    Changed,
    /// It did not work, and the user was told or had stopped it.
    Failed,
    /// The server is not what the answer that was agreed to was given of: it is
    /// to be asked anew.
    Stale(Refused),
}

/// Initial UI state for the `--demo core*` screenshots.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CoreDemo {
    /// The window, with these kind and version chosen.
    Window(Option<ServerKind>, Option<String>),
    /// The window, and the question for a server with players.
    Players,
    /// The question of the undo.
    Undo,
    /// A change under way.
    Change,
    /// The kept cores in the app's settings.
    Kept,
}

#[derive(Default)]
pub(super) struct CoreState {
    /// The servers whose core this app is changing or changing back.
    ops: HashMap<String, CoreOp>,
    demo: Option<CoreDemo>,
}

impl AppModel {
    /// What is being done with the core of a server, if anything.
    pub fn core_op(&self, id: &str) -> Option<CoreOp> {
        self.cores.ops.get(id).copied()
    }

    pub fn set_core_demo(&mut self, demo: CoreDemo, cx: &mut Context<Self>) {
        self.cores.demo = Some(demo);
        cx.notify();
    }

    /// The demo state of a server's settings that has not been shown yet: it is
    /// shown once.
    pub(crate) fn take_core_demo(&mut self) -> Option<CoreDemo> {
        self.cores.demo.take_if(|demo| *demo != CoreDemo::Kept)
    }

    /// Whether `--demo kept-cores` is still to be shown.
    pub(crate) fn take_kept_demo(&mut self) -> bool {
        self.cores
            .demo
            .take_if(|demo| *demo == CoreDemo::Kept)
            .is_some()
    }

    /// Changes the core of a server as `wish`, which the user agreed to with
    /// the answer that came with `seen`. It `may_stop` the server if the
    /// button that was pressed said so.
    pub(crate) fn change_core(
        &mut self,
        id: &str,
        (wish, seen): (CoreWish, CoreSeen),
        may_stop: MayStop,
        cx: &mut Context<Self>,
    ) -> Task<CoreDone> {
        if self.quitting() || self.cores.ops.contains_key(id) {
            return Task::ready(CoreDone::Failed);
        }
        tracing::info!(server = %id, kind = ?wish.kind, game = %wish.game, "a change of the core is asked");
        let asked_at = self.page_in_front();
        let (backend, of) = (self.backend.clone(), id.to_string());
        let work = move || backend.change_core(&of, wish.clone(), seen.clone(), may_stop);
        let done = self.with_rights(Wanted::Core(id.to_string()), work, cx);
        self.cores.ops.insert(id.to_string(), CoreOp::Change);
        cx.notify();
        let id = id.to_string();
        let work = cx.spawn(async move |this, cx| {
            let (done, _press) = done.await;
            let ended = this.update(cx, |model, cx| {
                model.cores.ops.remove(&id);
                // The list says which core the server has now.
                let read = model.reread(cx);
                cx.notify();
                let Err(error) = done else {
                    return (CoreDone::Changed, read);
                };
                tracing::warn!(server = %id, kind = kind_of(&error), "cannot change the core");
                // Whatever ended the change came after the stop then, and that
                // is told with it.
                let stopped = model.backend.was_stopped_for_core(&id);
                let another = model.is_of_another_run(&id, &error, may_stop);
                let is_stale = another || (matches!(error, Error::Changing(_)) && !stopped);
                match error {
                    Error::Cancelled => {}
                    error if is_stale => {
                        let tell = move |model: &mut Self, cx: &mut Context<Self>| {
                            model.tell_not_changed(&id, &error, stopped, cx);
                        };
                        return (CoreDone::Stale(model.refused(asked_at, tell, cx)), read);
                    }
                    error => model.tell_not_changed(&id, &error, stopped, cx),
                }
                (CoreDone::Failed, read)
            });
            let Ok((ended, read)) = ended else {
                return CoreDone::Failed;
            };
            // The window that opens anew goes by the server as it is.
            match ended {
                CoreDone::Stale(_) => read.await,
                _ => read.detach(),
            }
            ended
        });
        to_its_end(work, cx)
    }

    /// Tells that the core of a server was not changed, and that the server
    /// is off if it was `stopped` for it.
    pub(crate) fn tell_not_changed(
        &mut self,
        id: &str,
        error: &Error,
        stopped: bool,
        cx: &mut Context<Self>,
    ) {
        let name = self.name_of(id);
        let title = match stopped {
            true => {
                let object = crate::pages::object(&name);
                format!("'{name}'{object} 껐지만 코어를 바꾸지 못했습니다")
            }
            false => format!("'{name}'의 코어를 바꾸지 못했습니다"),
        };
        let notices = vec![explain(error)];
        self.tell(Notification::BackupFailed, &title, notices, cx);
    }

    pub(crate) fn tell_not_undone(&mut self, id: &str, error: &Error, cx: &mut Context<Self>) {
        tracing::warn!(server = %id, kind = kind_of(error), "cannot undo a change of the core");
        let title = format!("'{}'의 코어를 되돌리지 못했습니다", self.name_of(id));
        self.tell(Notification::BackupFailed, &title, vec![explain(error)], cx);
    }

    /// Changes the core of a server back, as the user agreed to with `undo`.
    /// It may stop the server if the button that was pressed said so, and asks
    /// about what waits for the next start, as long as the undo `stands` before
    /// the user.
    pub(crate) fn undo_core(
        &mut self,
        id: &str,
        undo: Undo,
        leave: impl Into<Leave>,
        stands: impl Fn(&App) -> bool + 'static,
        cx: &mut Context<Self>,
    ) -> Task<CoreDone> {
        if self.quitting() || self.cores.ops.contains_key(id) {
            return Task::ready(CoreDone::Failed);
        }
        tracing::info!(server = %id, "the core is to be changed back");
        let asked_at = self.page_in_front();
        // Those that failed before are told of already.
        let jobs = self.backend.backup_jobs();
        let before: Vec<u64> = jobs.borrow().iter().map(|job| job.id).collect();
        let mut leave = leave.into();
        let stands: Stands = Rc::new(stands);
        let ask = move |model: &mut Self, id: &str, leave: Leave, cx: &mut Context<Self>| {
            model.cores.ops.insert(id.to_string(), CoreOp::Undo);
            cx.notify();
            model.backend.undo_core(id, undo.clone(), leave)
        };
        let mut done = ask(self, id, leave.clone(), cx);
        let id = id.to_string();
        let work = cx.spawn(async move |this, cx| {
            let done = loop {
                let error = match done.await {
                    Err(error @ Error::ContentWaits(_)) => error,
                    done => break done,
                };
                // Nothing is done while that is asked.
                let _ = this.update(cx, |model, cx| {
                    model.cores.ops.remove(&id);
                    cx.notify();
                });
                match Self::asked_to_give_up(&this, &id, &stands, "버리고 되돌리기", cx).await
                {
                    GivesUp::Yes(change) => leave.gives_up = change,
                    GivesUp::No => return CoreDone::Failed,
                    GivesUp::NotAsked => {
                        let _ = this.update(cx, |model, cx| {
                            if !model.quitting() {
                                model.tell_not_undone(&id, &error, cx);
                            }
                        });
                        return CoreDone::Failed;
                    }
                }
                let again = this.update(cx, |model, cx| {
                    if model.quitting() {
                        return None;
                    }
                    if model.cores.ops.contains_key(&id) {
                        model.tell_not_undone(&id, &Error::Changing(id.clone()), cx);
                        return None;
                    }
                    Some(ask(model, &id, leave.clone(), cx))
                });
                match again {
                    Ok(Some(again)) => done = again,
                    _ => return CoreDone::Failed,
                }
            };
            let may_stop = leave.may_stop;
            let ended = this.update(cx, |model, cx| {
                model.cores.ops.remove(&id);
                model.reload(cx);
                cx.notify();
                let Err(error) = done else {
                    return CoreDone::Changed;
                };
                // A job that failed is told of with the other backups, but not
                // one that is asked about instead.
                let is_told = |job: &BackupJob| {
                    job.server_id == id
                        && job.work == Work::Restore
                        && matches!(&job.state, JobState::Failed(error)
                            if !is_answered(error))
                        && !before.contains(&job.id)
                };
                let told = model.backend.backup_jobs().borrow().iter().any(is_told);
                if model.is_of_another_run(&id, &error, may_stop) {
                    let tell = move |model: &mut Self, cx: &mut Context<Self>| {
                        model.tell_not_undone(&id, &error, cx);
                    };
                    return CoreDone::Stale(model.refused(asked_at, tell, cx));
                }
                if !told && !matches!(error, Error::Cancelled) {
                    model.tell_not_undone(&id, &error, cx);
                }
                CoreDone::Failed
            });
            ended.unwrap_or(CoreDone::Failed)
        });
        to_its_end(work, cx)
    }
}
