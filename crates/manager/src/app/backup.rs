//! The backups of the listed servers, as the screens read and change them, and
//! what the user is told when one fails.
//!
//! A backup, bringing one back or writing one out that fails is told here, to
//! whoever asked for it or to no one in particular: a server is also backed up by
//! a schedule and when it stops. The pages need not tell it again.

use std::{
    cell::Cell,
    collections::{HashMap, HashSet},
    path::PathBuf,
    rc::Rc,
};

use gpui_kit::{App, Context, Task};
use mcsm_core::{
    Error,
    backup::{BackupJob, Cause, Chosen, Overview, Stage, Tab, What, Work},
    files::RelPath,
    jobs::JobState,
    packs::Leave,
};
use tokio::sync::watch;

use super::{
    AppModel, Notification, Page, Question, Waited, Wanted, is_of_rights, out::Out, packs::GivesUp,
};
use crate::stops::{Refused, Stands, is_answered, to_its_end};
use crate::{
    backend::Fut,
    messages::{Notice, core_taken_back, explain, explain_open, kind_of, taken_back},
    open::{OpenError, Place},
};

/// Initial UI state for the `--demo backup-*` screenshots.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackupDemo {
    Manual,
    Restore,
    Settings,
    /// The settings with the question about a new folder.
    Folder,
}

#[derive(Default)]
pub(super) struct BackupState {
    /// What is done with the backups, and what was done last for each server.
    jobs: Vec<BackupJob>,
    /// The backups of the servers a page has asked for.
    overviews: HashMap<String, Overview>,
    /// Why those of a server could not be read.
    errors: HashMap<String, Notice>,
    /// The backups that are being read: of a server, and of which of its folders, see
    /// `folders`.
    out: Out<(String, u64)>,
    /// How often the folder of the backups of a server was another one.
    folders: HashMap<String, u64>,
    /// The servers of which it was said that they may not be saving.
    not_saving: HashSet<String>,
    /// The automatic backups that wait for another folder, as theirs is never
    /// given: per server the cause, and the words that say so.
    owed: HashMap<String, (Cause, Question)>,
    /// The servers whose owed backup is being made.
    making_owed: HashSet<String>,
    /// What the start of the app found, until the servers are listed with their
    /// names.
    recovered: Vec<(String, mcsm_core::Result<Vec<String>>)>,
    /// The same of the servers that were getting another core then.
    core_recovered: Vec<(String, mcsm_core::Result<Vec<String>>)>,
    /// The servers whose folders a restore left half done, as the core last
    /// said.
    unfinished: HashSet<String>,
    /// How often the core was asked of each: only the latest answer counts.
    looked: HashMap<String, u64>,
    /// Optional demo mode for `--demo backup-*`.
    demo: Option<BackupDemo>,
    /// For `--demo total` and `--demo total-question`.
    total_demo: bool,
    /// Counts the changes of what `backups` may give, for whoever reads them
    /// itself.
    changes: u64,
    /// How much the backend has in hand of the backups: its own count, read
    /// when the app is about to leave, and no copy of it.
    work: Option<watch::Receiver<usize>>,
}

fn is_active(job: &BackupJob) -> bool {
    matches!(job.state, JobState::Active)
}

impl AppModel {
    /// Tells what the start of the app found of backups that were being put
    /// back, and follows the backups from then on.
    pub(super) fn follow_backups(&mut self, cx: &mut Context<Self>) {
        let recovered = self.backend.recovered();
        cx.spawn(async move |this, cx| {
            let recovered = recovered.await;
            let _ = this.update(cx, |model, cx| model.tell_recovered(recovered, cx));
        })
        .detach();
        let recovered = self.backend.core_changes_recovered();
        cx.spawn(async move |this, cx| {
            let recovered = recovered.await;
            let _ = this.update(cx, |model, cx| model.tell_core_recovered(recovered, cx));
        })
        .detach();

        let mut jobs = self.backend.backup_jobs();
        let now = jobs.borrow_and_update().clone();
        self.apply_backup_jobs(now, cx);
        cx.spawn(async move |this, cx| {
            while jobs.changed().await.is_ok() {
                let now = jobs.borrow_and_update().clone();
                if this
                    .update(cx, |model, cx| model.apply_backup_jobs(now, cx))
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();

        let mut work = self.backend.backup_work();
        self.backups.work = Some(work.clone());
        cx.spawn(async move |this, cx| {
            // The end of the app may wait for it to come to nothing.
            while work.changed().await.is_ok() {
                if this.update(cx, |model, cx| model.check_quit(cx)).is_err() {
                    break;
                }
            }
        })
        .detach();

        let mut changed = self.backend.backups_changed();
        cx.spawn(async move |this, cx| {
            loop {
                changed.borrow_and_update();
                if this
                    .update(cx, |model, cx| model.backups_changed(cx))
                    .is_err()
                    || changed.changed().await.is_err()
                {
                    break;
                }
            }
        })
        .detach();
    }

    /// Tells what became of the folders in which a backup was being put back
    /// when the app ended, once the servers are listed with their names.
    pub(super) fn tell_recovered(
        &mut self,
        recovered: Vec<(String, mcsm_core::Result<Vec<String>>)>,
        cx: &mut Context<Self>,
    ) {
        self.backups.recovered.extend(recovered);
        if !self.loaded {
            return;
        }
        for (id, recovered) in std::mem::take(&mut self.backups.recovered) {
            // If looking at the folders broke off as a whole, it is of no server.
            let title = match id.is_empty() {
                true => "백업을 되살리다 멈췄습니다".to_string(),
                false => format!("'{}'의 백업을 되살리다 멈췄습니다", self.name_of(&id)),
            };
            let notice = match recovered {
                Ok(kept) => taken_back(&kept),
                Err(error) => {
                    if !id.is_empty() {
                        self.restore_broke_off(&id, cx);
                    }
                    tracing::warn!(server = %id, kind = kind_of(&error), "a folder is not whole");
                    // Whatever was in the way, the server is not started as it is.
                    explain(&Error::RestoreUnfinished(id))
                }
            };
            self.tell(Notification::BackupFailed, &title, vec![notice], cx);
        }
    }

    /// Tells what became of the folders of the servers that were getting
    /// another core when the app ended, once the servers are listed with
    /// their names.
    pub(super) fn tell_core_recovered(
        &mut self,
        recovered: Vec<(String, mcsm_core::Result<Vec<String>>)>,
        cx: &mut Context<Self>,
    ) {
        self.backups.core_recovered.extend(recovered);
        if !self.loaded {
            return;
        }
        for (id, recovered) in std::mem::take(&mut self.backups.core_recovered) {
            let title = format!("'{}'의 코어를 바꾸다 멈췄습니다", self.name_of(&id));
            let notice = match recovered {
                Ok(kept) => core_taken_back(&kept),
                Err(error) => {
                    tracing::warn!(server = %id, kind = kind_of(&error), "a folder is not whole");
                    // Whatever was in the way, the server is not started as it is.
                    explain(&Error::RestoreUnfinished(id))
                }
            };
            self.tell(Notification::BackupFailed, &title, vec![notice], cx);
        }
    }

    /// Something about the backups may be different: those on the screen are
    /// read again, and it is looked whether a server may not be saving.
    fn backups_changed(&mut self, cx: &mut Context<Self>) {
        self.backups.changes += 1;
        cx.notify();
        // A restore, done or not, may have made such a folder whole.
        for id in self.backups.unfinished.clone() {
            self.look_at_folder(&id, cx);
        }
        // Reading them takes long with many backups of a large world. Those of
        // the other servers are read when their page is opened, and are not
        // kept until then.
        let selected = self.selected().map(|item| item.id.clone());
        let of_selected = |id: &String| Some(id) == selected.as_ref();
        self.backups.overviews.retain(|id, _| of_selected(id));
        self.backups.errors.retain(|id, _| of_selected(id));
        if self.window.is_some() && self.page == Page::Backup {
            self.load_selected_backups(false, cx);
        }
        let not_saving = self.backend.maybe_not_saving();
        cx.spawn(async move |this, cx| {
            let not_saving = not_saving.await;
            let _ = this.update(cx, |model, cx| {
                // Told once, until the server saves again.
                model
                    .backups
                    .not_saving
                    .retain(|id| not_saving.contains(id));
                for id in not_saving {
                    if model.backups.not_saving.insert(id.clone()) {
                        let title = format!("'{}'의 월드 저장을 확인하세요", model.name_of(&id));
                        let notice = explain(&Error::SavingMayBeOff(id));
                        model.tell(Notification::BackupFailed, &title, vec![notice], cx);
                    }
                }
            });
        })
        .detach();
    }

    fn apply_backup_jobs(&mut self, jobs: Vec<BackupJob>, cx: &mut Context<Self>) {
        self.backups.jobs = jobs;
        for job in self.backend.take_failed_backups() {
            // Why an automatic one was to be made goes with what is told of it.
            let cause = self.backend.take_backup_cause(job.id);
            let JobState::Failed(error) = &job.state else {
                continue;
            };
            tracing::warn!(server = %job.server_id, kind = kind_of(error), "a backup job failed");
            if matches!(**error, Error::RestoreUnfinished(_)) {
                self.restore_broke_off(&job.server_id, cx);
            }
            // Told by whoever asked for it, who may ask anew instead.
            if job.work == Work::Restore && is_answered(error) {
                continue;
            }
            // A backup that is owed, or never can be made as things are: the
            // words say why, until it is made. One that takes rights is told
            // with the button, below.
            let owed = self.backups.owed.get(&job.server_id);
            let owed = owed.map(|(cause, _)| cause.clone());
            let never = matches!(**error, Error::NoRights(_));
            let needs = matches!(**error, Error::NeedsRights { .. });
            if job.work == Work::Auto && (never || (owed.is_some() && !needs)) {
                let cause = cause.or(owed).unwrap_or(Cause::OnStop);
                self.owe_backup(&job.server_id, cause, error, cx);
                continue;
            }
            // An automatic one that takes rights is told with the way to give
            // them; one by hand is seen to by the press that asked for it.
            if matches!(**error, Error::NeedsRights { .. }) {
                match job.work {
                    Work::Auto => {
                        // As at a stop, which every automatic backup can be
                        // told as, should nothing be known of it.
                        let cause = cause.unwrap_or(Cause::OnStop);
                        // Nothing was asked of anyone yet.
                        let said = vec![Notice::new("관리자 권한이 필요합니다.", "")];
                        self.tell_backup_needs_rights(&job.server_id, cause, said, cx);
                        continue;
                    }
                    Work::Manual => continue,
                    _ => {}
                }
            }
            let server = self.quoted(&job.server_id);
            let title = match job.work {
                Work::Auto | Work::Manual => format!("{server} 백업하지 못했습니다"),
                Work::Restore => format!("{server} 되살리지 못했습니다"),
                Work::Export => format!("{server} 백업을 내보내지 못했습니다"),
                // Told to whoever asked for it, with the rest of the settings.
                Work::Move => continue,
                // Told in the window in which it was asked for.
                Work::Core | Work::World | Work::Pack => continue,
            };
            self.tell(Notification::BackupFailed, &title, vec![explain(error)], cx);
        }
        // The end of the app may have waited for one of them.
        self.check_quit(cx);
        cx.notify();
    }

    /// Tells that an automatic backup failed for lack of rights, with the
    /// button that allows it and makes it. Of each server the latest one.
    fn tell_backup_needs_rights(
        &mut self,
        id: &str,
        cause: Cause,
        notices: Vec<Notice>,
        cx: &mut Context<Self>,
    ) {
        // The button stands in for the words of one that is owed.
        self.drop_owed_words(id);
        self.drop_backup_notice(id);
        let question = Question::BackupNeedsRights {
            id: id.to_string(),
            cause,
            title: format!("{} 백업하지 못했습니다", self.quoted(id)),
            notices,
        };
        self.tell_question(Notification::BackupFailed, question, cx);
    }

    fn drop_backup_notice(&mut self, id: &str) {
        self.questions.retain(
            |(_, asked)| !matches!(asked, Question::BackupNeedsRights { id: of, .. } if of == id),
        );
    }

    /// An automatic backup that there is nothing to press for, as its folder is
    /// never given, or that failed when it was made after all: the words say
    /// why, and it is made once another folder is chosen and works.
    fn owe_backup(&mut self, id: &str, cause: Cause, error: &Error, cx: &mut Context<Self>) {
        self.drop_owed_words(id);
        self.drop_backup_notice(id);
        tracing::warn!(server = %id, kind = kind_of(error), "cannot back up");
        let question = Question::Failed {
            title: format!("{} 백업하지 못했습니다", self.quoted(id)),
            notices: vec![explain(error)],
        };
        let owed = (cause, question.clone());
        self.backups.owed.insert(id.to_string(), owed);
        self.tell_question(Notification::BackupFailed, question, cx);
    }

    fn drop_owed_words(&mut self, id: &str) {
        if let Some((_, said)) = self.backups.owed.get(id) {
            self.questions.retain(|(_, asked)| asked != said);
        }
    }

    /// The backup that was owed of the server is made: nothing is owed any
    /// more, and what was said of it goes.
    fn settle_owed(&mut self, id: &str, cx: &mut Context<Self>) {
        if !self.backups.owed.contains_key(id) {
            return;
        }
        self.drop_owed_words(id);
        self.drop_backup_notice(id);
        self.backups.owed.remove(id);
        cx.notify();
    }

    /// Another folder for the backups of a server was chosen, and works: the
    /// backup that is owed is made.
    pub(super) fn make_owed_backup(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some((cause, _)) = self.backups.owed.get(id) else {
            return;
        };
        if self.quitting() || !self.backups.making_owed.insert(id.to_string()) {
            return;
        }
        let made = self.backend.back_up_auto(id, cause.clone());
        let id = id.to_string();
        cx.spawn(async move |this, cx| {
            let made = made.await;
            let _ = this.update(cx, |model, cx| {
                model.backups.making_owed.remove(&id);
                // Given up or failed, it stays owed; how it failed is told with
                // the other backups.
                if made.is_ok() {
                    model.settle_owed(&id, cx);
                }
            });
        })
        .detach();
    }

    /// The notice of a backup that was not taken up is there again, unless a
    /// later failure has its own by now.
    fn tell_backup_needs_rights_again(
        &mut self,
        id: &str,
        cause: Cause,
        notices: Vec<Notice>,
        cx: &mut Context<Self>,
    ) {
        let later = |(_, asked): &(u64, Question)| matches!(asked, Question::BackupNeedsRights { id: of, .. } if of == id);
        if self.quitting() || self.questions.iter().any(later) {
            return;
        }
        self.tell_backup_needs_rights(id, cause, notices, cx);
    }

    /// A restore says that it left a folder half done. That is taken at its
    /// word until the core has looked.
    fn restore_broke_off(&mut self, id: &str, cx: &mut Context<Self>) {
        self.backups.unfinished.insert(id.to_string());
        self.look_at_folder(id, cx);
    }

    /// Asks the core whether the folder of a server is half done still.
    fn look_at_folder(&mut self, id: &str, cx: &mut Context<Self>) {
        let looked = self.backups.looked.entry(id.to_string()).or_default();
        *looked += 1;
        let looked = *looked;
        let (unfinished, of) = (self.backend.restore_unfinished(id), id.to_string());
        cx.spawn(async move |this, cx| {
            let unfinished = unfinished.await;
            let _ = this.update(cx, |model, cx| {
                if model.backups.looked.get(&of) != Some(&looked) {
                    return;
                }
                if unfinished {
                    model.backups.unfinished.insert(of);
                } else {
                    model.backups.unfinished.remove(&of);
                }
                cx.notify();
            });
        })
        .detach();
    }

    // What the screens read

    /// What is done with the backups now, and what was done last for each server.
    pub fn backup_jobs(&self) -> &[BackupJob] {
        &self.backups.jobs
    }

    /// Whether a restore of this run or the last has left the server's folder
    /// half done, and it is so still.
    pub(crate) fn restore_unfinished(&self, id: &str) -> bool {
        self.backups.unfinished.contains(id)
    }

    /// What is done with the backups of a server now, or else what was done last.
    pub fn backup_job_of(&self, id: &str) -> Option<&BackupJob> {
        let of = |job: &&BackupJob| job.server_id == id;
        let mut jobs = self.backups.jobs.iter().filter(of);
        let active = jobs.clone().find(|job| is_active(job));
        active.or_else(|| jobs.next_back())
    }

    /// How often the backups may have changed, as far as it was heard.
    pub(crate) fn backup_changes(&self) -> u64 {
        self.backups.changes
    }

    /// Whether something is done with the backups of any server.
    pub fn backing_up(&self) -> bool {
        self.backups.jobs.iter().any(is_active)
    }

    /// What the app says while its end waits for the jobs of the backups.
    pub(crate) fn backups_waited_as(&self) -> &'static str {
        let mut active = self.backups.jobs.iter().filter(|job| is_active(job));
        let named = active.find_map(|job| self.waited_as(Waited::Backup(job)));
        named.unwrap_or("백업을 마치는 중")
    }

    /// Whether the backend has something of the backups in hand, also what was
    /// asked for and has not begun, as it says itself at this moment.
    pub(super) fn backups_in_hand(&self) -> bool {
        let in_hand = self.backups.work.as_ref();
        in_hand.is_some_and(|work| *work.borrow() > 0)
    }

    /// Whether the start of a server waits for what is done with its backups.
    pub fn waits_for_backup(&self, id: &str) -> bool {
        // No start waits for a core or a modpack that is only fetched yet.
        let fetches = |job: &BackupJob| {
            matches!(job.work, Work::Core | Work::Pack) && job.stage == Stage::Fetching
        };
        let holds = |job: &BackupJob| is_active(job) && !fetches(job);
        self.busy_starting(id) && self.backup_job_of(id).is_some_and(holds)
    }

    /// What a server that is started says while it waits for a job of the
    /// backups or for a copy, `None` if it waits for neither.
    pub(crate) fn waits_as(&self, id: &str) -> Option<&'static str> {
        if self.waits_for_backup(id) {
            let work = self.backup_job_of(id).map(|job| job.work);
            return Some(match work {
                Some(Work::Core) => "코어를 바꾼 뒤 켭니다",
                Some(Work::World) => "월드를 바꾼 뒤 켭니다",
                Some(Work::Pack) => "모드팩을 업데이트한 뒤 켭니다",
                _ => "백업이 끝나면 켭니다",
            });
        }
        self.waits_for_copy(id).then_some("복사가 끝나면 켭니다")
    }

    /// Whether a server gets another core, from when that is fetched.
    pub(crate) fn changes_core(&self) -> bool {
        let of_core = |job: &BackupJob| job.work == Work::Core && is_active(job);
        self.backups.jobs.iter().any(of_core)
    }

    /// The backups of a server, once [`AppModel::load_backups`] has read them.
    pub fn backups_of(&self, id: &str) -> Option<&Overview> {
        self.backups.overviews.get(id)
    }

    /// Why the backups of a server could not be read.
    pub fn backups_error(&self, id: &str) -> Option<&Notice> {
        self.backups.errors.get(id)
    }

    pub fn set_backup_demo(&mut self, demo: BackupDemo, cx: &mut Context<Self>) {
        self.backups.demo = Some(demo);
        cx.notify();
    }

    pub(crate) fn backup_demo(&self) -> Option<BackupDemo> {
        self.backups.demo
    }

    /// Has the app's settings show the limit of all backups as `--demo total` and
    /// `--demo total-question` do: with 100 GB chosen and in view.
    pub fn set_total_demo(&mut self, cx: &mut Context<Self>) {
        self.backups.total_demo = true;
        cx.notify();
    }

    pub(crate) fn total_demo(&self) -> bool {
        self.backups.total_demo
    }

    /// Loads the backups of the currently selected server, if it can be read. `by_itself`:
    /// nothing says that they are others than before.
    pub(super) fn load_selected_backups(&mut self, by_itself: bool, cx: &mut Context<Self>) {
        let id = self
            .selected()
            .filter(|item| item.view().is_some())
            .map(|item| item.id.clone());
        if let Some(id) = id {
            self.read_backups(&id, !by_itself, cx);
        }
    }

    /// Another folder is the one of the backups from now on: what is read of the one before
    /// is waited for no more, and what was read there is not shown for this.
    pub(super) fn backups_moved(&mut self, id: &str, cx: &mut Context<Self>) {
        *self.backups.folders.entry(id.to_string()).or_default() += 1;
        self.backups.overviews.remove(id);
        self.backups.errors.remove(id);
        let is_shown = self.window.is_some() && self.page == Page::Backup;
        if is_shown && self.selected.as_deref() == Some(id) {
            self.load_selected_backups(false, cx);
        }
    }

    fn backup_folder(&self, id: &str) -> u64 {
        self.backups.folders.get(id).copied().unwrap_or_default()
    }

    /// Reads the backups of a server, now and whenever they change from now on.
    pub fn load_backups(&mut self, id: &str, cx: &mut Context<Self>) {
        self.read_backups(id, true, cx);
    }

    fn read_backups(&mut self, id: &str, changed: bool, cx: &mut Context<Self>) {
        let of = (id.to_string(), self.backup_folder(id));
        if !self.backups.out.begins(of.clone(), changed) {
            return;
        }
        let read = self.backend.backups(id);
        cx.spawn(async move |this, cx| {
            let read = read.await;
            let _ = this.update(cx, |model, cx| {
                let again = model.backups.out.is_over(&of);
                let (of, folder) = of;
                if model.backup_folder(&of) != folder {
                    return;
                }
                if again {
                    return model.load_backups(&of, cx);
                }
                match read {
                    Ok(overview) => {
                        model.backups.errors.remove(&of);
                        model.backups.overviews.insert(of, overview);
                    }
                    Err(error) => {
                        tracing::warn!(server = %of, kind = kind_of(&error), "cannot read the backups");
                        // What was read before may not be there any more.
                        model.backups.overviews.insert(of.clone(), Overview::default());
                        model.backups.errors.insert(of, explain(&error));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    // What the user does

    /// Makes a whole backup of a server. The folder it goes to is asked about
    /// before it is begun.
    pub fn back_up(&mut self, id: &str, note: String, cx: &mut Context<Self>) {
        if self.quitting() {
            return;
        }
        // A second press for the same while this one has no result is nothing.
        let pressed = (Wanted::BackUp(id.to_string()), note.clone());
        if !self.is_first_press(&pressed) {
            return;
        }
        tracing::info!(server = %id, "backup asked");
        let (backend, of) = (self.backend.clone(), id.to_string());
        let work = move || {
            let (backend, of, note) = (backend.clone(), of.clone(), note.clone());
            async move {
                // What else is wrong the backup tells itself. Nothing is begun
                // for a server that is gone.
                match backend.check_backup_folder(&of).await {
                    Err(error @ Error::UnknownServer(_)) => Err(error),
                    Err(error) if is_of_rights(&error) => Err(error),
                    _ => backend.back_up(&of, note).await,
                }
            }
        };
        let made = self.with_rights(Wanted::BackUp(id.to_string()), work, cx);
        let of = id.to_string();
        cx.spawn(async move |this, cx| {
            let (made, _press) = made.await;
            let _ = this.update(cx, |model, _| model.press_answered(&pressed));
            let made = match made {
                Ok(made) => made,
                // How else it fails is told with the other backups.
                Err(error) => {
                    let _ = this.update(cx, |model, cx| model.tell_refused_backup(&of, &error, cx));
                    return;
                }
            };
            let links = made.links_left_out.len();
            if links == 0 {
                return;
            }
            let _ = this.update(cx, |model, cx| {
                let title = format!("{} 백업했습니다", model.quoted(&of));
                let notice = Notice::new(
                    format!("바로가기 {links}개는 담지 않았습니다."),
                    "바로가기가 가리키는 곳은 따로 보관하세요.",
                );
                model.fail(&title, vec![notice], cx);
            });
        })
        .detach();
    }

    /// Says why a backup the user pressed for was not begun, if for lack of
    /// rights.
    fn tell_refused_backup(&mut self, id: &str, error: &Error, cx: &mut Context<Self>) {
        if !is_of_rights(error) {
            return;
        }
        tracing::warn!(server = %id, kind = kind_of(error), "cannot back up");
        let title = format!("{} 백업하지 못했습니다", self.quoted(id));
        self.tell(Notification::BackupFailed, &title, vec![explain(error)], cx);
    }

    /// [권한 허용] of the notice of an automatic backup that was to be made for
    /// `cause`, and that `said` so: Windows is asked for the folder that the
    /// backups go to now, and the backup is made. Until it is taken up the
    /// notice comes back.
    pub(super) fn back_up_allowed(
        &mut self,
        id: &str,
        cause: Cause,
        said: Vec<Notice>,
        cx: &mut Context<Self>,
    ) {
        if self.quitting() {
            return;
        }
        let begun = Rc::new(Cell::new(false));
        let work = {
            let (backend, of) = (self.backend.clone(), id.to_string());
            let (begun, cause) = (begun.clone(), cause.clone());
            move || {
                let (backend, of) = (backend.clone(), of.clone());
                let (begun, cause) = (begun.clone(), cause.clone());
                async move {
                    match backend.check_backup_folder(&of).await {
                        Err(error @ Error::UnknownServer(_)) => Err(error),
                        Err(error) if is_of_rights(&error) => Err(error),
                        _ => {
                            begun.set(true);
                            backend.back_up_auto(&of, cause).await
                        }
                    }
                }
            }
        };
        let made = self.with_rights(Wanted::BackupAgain(id.to_string()), work, cx);
        let of = id.to_string();
        cx.spawn(async move |this, cx| {
            let (made, _press) = made.await;
            let Err(error) = made else {
                let _ = this.update(cx, |model, cx| model.settle_owed(&of, cx));
                return;
            };
            let _ = this.update(cx, |model, cx| match error {
                // Ended quietly: Windows was asked about something else.
                Error::Cancelled if !begun.get() => {
                    model.tell_backup_needs_rights_again(&of, cause, said, cx);
                }
                // Never given: there is nothing to press for.
                Error::NoRights(_) => model.owe_backup(&of, cause, &error, cx),
                error if is_of_rights(&error) => {
                    let said = vec![explain(&error)];
                    model.tell_backup_needs_rights_again(&of, cause, said, cx);
                }
                // How else it fails is told with the other backups.
                _ => {}
            });
        })
        .detach();
    }

    pub fn cancel_backup(&mut self, job: u64, _: &mut Context<Self>) {
        self.backend.cancel_backup(job);
    }

    pub fn delete_backup(&mut self, id: &str, tab: Tab, backup: &str, cx: &mut Context<Self>) {
        let deleted = self.backend.delete_backup(id, tab, backup);
        self.change_backups(deleted, "백업을 지우지 못했습니다", cx);
    }

    /// Has an automatic backup stay whatever its age, or not any more.
    pub fn keep_backup(&mut self, id: &str, backup: &str, kept: bool, cx: &mut Context<Self>) {
        let done = self.backend.keep_backup(id, backup, kept);
        self.change_backups(done, "백업을 바꾸지 못했습니다", cx);
    }

    pub fn note_backup(&mut self, id: &str, backup: &str, note: String, cx: &mut Context<Self>) {
        let done = self.backend.note_backup(id, backup, note);
        self.change_backups(done, "메모를 저장하지 못했습니다", cx);
    }

    /// Writes an automatic backup out as a zip.
    pub fn export_backup(&mut self, id: &str, backup: &str, to: PathBuf, cx: &mut Context<Self>) {
        if self.quitting() {
            return;
        }
        tracing::info!(server = %id, "export of a backup asked");
        // It goes on by itself, and how it fails is told with the other backups.
        drop(self.backend.export_backup(id, backup, to));
        cx.notify();
    }

    /// Puts a backup back into the folder of its server, which is stopped for it
    /// if the user agreed to that with the `leave`. What waits for the next start
    /// is asked about if it is in the way, as long as the backup is still the one
    /// that `stands` chosen before the user. The task gives what was refused if the
    /// server turned out to be on without leave, or with another run: that is to
    /// ask anew. How it fails else is told, by this or with the other backups.
    pub fn restore_backup(
        &mut self,
        id: &str,
        (tab, backup): (Tab, impl Into<Chosen>),
        what: What,
        leave: impl Into<Leave>,
        stands: impl Fn(&App) -> bool + 'static,
        cx: &mut Context<Self>,
    ) -> Task<Option<Refused>> {
        if self.quitting() {
            return Task::ready(None);
        }
        tracing::info!(server = %id, "a backup is to be put back");
        let origin = self.page_in_front();
        let mut leave = leave.into();
        let stands: Stands = Rc::new(stands);
        let backup = backup.into();
        let ask =
            move |model: &mut Self, id: &str, leave: Leave, cx: &mut Context<Self>| -> Fut<_> {
                cx.notify();
                model
                    .backend
                    .restore_backup(id, tab, backup.clone(), what, leave)
            };
        let mut done = ask(self, id, leave.clone(), cx);
        let of = id.to_string();
        let work = cx.spawn(async move |this, cx| {
            let error = loop {
                let error = match done.await {
                    Err(error) if is_answered(&error) => error,
                    _ => return None,
                };
                if !matches!(error, Error::ContentWaits(_)) {
                    break error;
                }
                match Self::asked_to_give_up(&this, &of, &stands, "버리고 되살리기", cx).await
                {
                    GivesUp::Yes(change) => leave.gives_up = change,
                    GivesUp::No => return None,
                    GivesUp::NotAsked => {
                        let _ = this.update(cx, |model, cx| {
                            if !model.quitting() {
                                model.tell_restore_refused(&of, &error, cx);
                            }
                        });
                        return None;
                    }
                }
                let again = this.update(cx, |model, cx| {
                    (!model.quitting()).then(|| ask(model, &of, leave.clone(), cx))
                });
                done = again.ok().flatten()?;
            };
            let may_stop = leave.may_stop;
            let refused = this.update(cx, |model, cx| {
                let asks = model.is_of_another_run(&of, &error, may_stop);
                let tell = move |model: &mut Self, cx: &mut Context<Self>| {
                    let error = Error::AlreadyRunning(of.clone());
                    model.tell_restore_refused(&of, &error, cx);
                };
                let refused = model.refused(origin, tell, cx);
                asks.then_some(refused)
            });
            refused.ok().flatten()
        });
        to_its_end(work, cx)
    }

    /// A restore that left a server alone which is on, or for what waits, told as
    /// any other that fails.
    fn tell_restore_refused(&mut self, id: &str, error: &Error, cx: &mut Context<Self>) {
        let title = format!("{} 되살리지 못했습니다", self.quoted(id));
        self.tell(Notification::BackupFailed, &title, vec![explain(error)], cx);
    }

    /// Shows a whole backup in Explorer.
    pub fn show_backup(&mut self, id: &str, backup: &str, cx: &mut Context<Self>) {
        let shown = self.backend.show_backup(id, backup);
        self.tell_unopened(shown, cx);
    }

    /// Opens the folder of a server's backups in Explorer.
    pub fn open_backup_folder(&mut self, id: &str, cx: &mut Context<Self>) {
        let opened = self.backend.open_backup_folder(id);
        self.tell_unopened(opened, cx);
    }

    /// Says so if what was asked of Explorer did not open.
    fn tell_unopened(&mut self, opened: Fut<Result<(), OpenError>>, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let Err(error) = opened.await else {
                return;
            };
            tracing::warn!(?error, "cannot open what is of the backups");
            let _ = this.update(cx, |model, cx| {
                let notice = explain_open(error, &Place::Show(RelPath::root()));
                model.fail("열지 못했습니다", vec![notice], cx);
            });
        })
        .detach();
    }

    /// Says where the backups of a server that was just removed are, if it has
    /// any: they are not removed with it.
    pub(crate) fn tell_backups_left(&mut self, id: &str, name: String, cx: &mut Context<Self>) {
        let (plans, listed) = (self.backend.plans(id), self.backend.backups(id));
        cx.spawn(async move |this, cx| {
            let Some(dir) = plans.await.ok().and_then(|plans| plans.backup.dir) else {
                return;
            };
            // Those that cannot be read now, as on a drive that is away, are
            // there all the same.
            let none = listed.await.is_ok_and(|overview| {
                overview.auto.backups.is_empty()
                    && overview.manual.backups.is_empty()
                    && overview.auto.unreadable + overview.manual.unreadable == 0
            });
            if none {
                return;
            }
            let _ = this.update(cx, |model, cx| {
                let title = format!("'{name}'의 백업은 남아 있습니다");
                let notice =
                    Notice::new(dir.display().to_string(), "필요 없으면 이 폴더를 지우세요.");
                model.fail(&title, vec![notice], cx);
            });
        })
        .detach();
    }

    /// Tells the user if a change of the backups there are does not work.
    fn change_backups(
        &mut self,
        done: Fut<mcsm_core::Result<()>>,
        title: &'static str,
        cx: &mut Context<Self>,
    ) {
        if self.quitting() {
            return;
        }
        self.report(done, title, cx);
    }
}
