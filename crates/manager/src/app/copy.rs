//! The copies of servers that are made. They are jobs among the downloads; only
//! the app knows which of those are copies, and of which server.

use gpui_kit::{App, Context};
use mcsm_core::{
    Error,
    backup::{BackupJob, Work},
    copy::CopyRequest,
    jobs::{JobState, JobView},
    rights::Use,
};

use super::{AppModel, Wanted};
use crate::messages::{Notice, explain, explain_copy};

/// A job whose end the app may wait for.
#[derive(Clone, Copy)]
pub(super) enum Waited<'a> {
    /// One of the list of downloads, by its number.
    Download(u64),
    Backup(&'a BackupJob),
}

impl AppModel {
    /// Copies a server into a new one. The new one is neither opened nor
    /// started when it is there. The folder it goes to is asked about first.
    pub(crate) fn copy_server(&mut self, mut request: CopyRequest, cx: &mut Context<Self>) {
        if self.quitting() {
            return;
        }
        let from = request.from.clone();
        tracing::info!(server = %from, "copy asked");
        let folder = self.servers_folder(None);
        // It goes where was asked about, whatever the settings are by then.
        request.parent_dir = folder.clone();
        let asked = format!("{request:?}");
        let wanted = Wanted::Copy(from.clone());
        let then = move |model: &mut AppModel, checked, _, cx: &mut Context<AppModel>| match checked
        {
            Ok(()) => {
                let job = model.backend.copy_server(request);
                model.copies.insert(job, from);
            }
            Err(notice) => {
                let title = format!("{} 복사하지 못했습니다", model.quoted(&from));
                model.fail(&title, vec![notice], cx);
            }
        };
        let still = |_: &AppModel, _: &App| true;
        let pressed = (wanted, &asked as &dyn std::fmt::Debug);
        self.once_writable(pressed, folder, Use::Servers, still, then, cx);
    }

    /// Has the list of downloads opened, for `--demo`.
    pub(crate) fn want_downloads(&mut self, cx: &mut Context<Self>) {
        self.downloads_wanted = true;
        cx.notify();
    }

    /// Whether [`AppModel::want_downloads`] was asked since this was last.
    pub(crate) fn take_downloads_wanted(&mut self) -> bool {
        std::mem::take(&mut self.downloads_wanted)
    }

    /// Whether this job is the copy of a server.
    pub(crate) fn is_copy(&self, job: u64) -> bool {
        self.copies.contains_key(&job)
    }

    /// A job was started once more: the new one is a copy if that was.
    pub(super) fn copy_tried_again(&mut self, job: u64, again: u64) {
        if let Some(from) = self.copies.get(&job).cloned() {
            self.copies.insert(again, from);
        }
    }

    /// Whether a server is read for a copy that is being made.
    pub(crate) fn is_copied(&self, id: &str) -> bool {
        let read = |job: u64| self.copies.get(&job).is_some_and(|from| from == id);
        self.downloads()
            .any(|job| matches!(job.state, JobState::Active) && read(job.id))
    }

    /// Whether the start of a server waits for the copy that reads it.
    pub(crate) fn waits_for_copy(&self, id: &str) -> bool {
        self.busy_starting(id) && self.is_copied(id)
    }

    /// What the app says while its end waits for this job, as it waits for a
    /// backup: such a job is neither asked about nor cancelled for the end.
    /// `None` for a download, which is, and for a job of the backups that is
    /// waited for as one. Whatever else changes a server as a job belongs here
    /// too.
    pub(super) fn waited_as(&self, job: Waited) -> Option<&'static str> {
        match job {
            Waited::Download(job) => self.is_copy(job).then_some("복사를 마치는 중"),
            // Among the jobs of the backups, and none of them.
            Waited::Backup(job) => match job.work {
                Work::Core => Some("코어를 바꾸는 중"),
                // Also a change of the core that is taken back.
                Work::Restore => Some("백업을 되살리는 중"),
                Work::World => Some("월드를 바꾸는 중"),
                Work::Pack => Some("모드팩을 업데이트하는 중"),
                _ => None,
            },
        }
    }

    /// What holds up the end of the app beside downloads and backups. Windows
    /// does not wait for it: the next start takes away what was left half made.
    pub(crate) fn held_by_work(&self) -> Option<&'static str> {
        if self.session {
            return None;
        }
        // A change of the contents that is cut off is left half done.
        let changing = self
            .changing_contents()
            .then_some("서버의 파일을 바꾸는 중");
        self.held_by_copies().or(changing)
    }

    /// The copies among what holds up the end of the app: of worlds into a
    /// server, and of a server.
    pub(crate) fn held_by_copies(&self) -> Option<&'static str> {
        // A world that is half copied is taken away again, which takes the app.
        if self.putting_world() {
            return Some("월드를 넣는 중");
        }
        let active = |job: &&JobView| matches!(job.state, JobState::Active);
        let mut active = self.downloads().filter(active);
        active.find_map(|job| self.waited_as(Waited::Download(job.id)))
    }

    /// Why a job failed, in the words that fit what it did.
    pub(crate) fn job_failure(&self, job: u64, error: &Error) -> Notice {
        if self.is_copy(job) {
            explain_copy(error)
        } else {
            explain(error)
        }
    }
}
