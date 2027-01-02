//! The schedules of the listed servers, as the screens read and change them.
//!
//! Changes for a server are queued as semantic operations and replayed over the
//! last backend-confirmed [`Plans`] so that a change made while a save is under
//! way is never lost. A change that cannot be saved takes with it those of its
//! schedule that wait behind it: they were made on top of it, and a step would
//! be another one without it.
//!
//! The plan of the backups, which is read with them, has a queue of its own: a
//! change of the folder takes as long as moving what is in it, and no schedule
//! waits for that.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    time::SystemTime,
};

use gpui_kit::{Context, Task};
use mcsm_core::{
    Error,
    plans::{AUTO_BACKUP, BackupPlan, Plans, Power, RunResult, Schedule, Step, When},
    schedule::{Running, Told},
};
use tokio::sync::broadcast::error::RecvError;

use super::{AppModel, Notification, Wanted, is_of_rights, out::Out, rights::Press};
use crate::{
    backend::{ScheduleChange, Template, apply_schedule_change},
    messages::{Notice, explain, explain_run_failure, kind_of},
};

/// Initial UI state for the `--demo schedule-*` screenshots.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScheduleDemo {
    Open,
    Add,
    When,
    Menu,
}

/// One queued change to a single schedule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SchedulePatch {
    SetName(String),
    SetWhen(When),
    SetOn(bool),
    SetOnlyRunning(bool),
    AddStep(Step),
    SetStep {
        index: usize,
        step: Step,
    },
    RemoveStep(usize),
    MoveStep {
        from: usize,
        to: usize,
    },
    /// Puts a step that was taken out back in its place, and switches on again
    /// what went off with it.
    RestoreStep {
        index: usize,
        step: Step,
        on: bool,
        only_running: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ScheduleOp {
    Add(Template),
    Delete(String),
    Patch {
        id: String,
        patch: SchedulePatch,
    },
    /// When the automatic backups are made; `None` is never.
    Interval(Option<When>),
}

impl ScheduleOp {
    /// The schedule it changes. `None` for one that is not there yet.
    fn schedule(&self) -> Option<&str> {
        match self {
            ScheduleOp::Add(_) => None,
            ScheduleOp::Delete(id) | ScheduleOp::Patch { id, .. } => Some(id),
            ScheduleOp::Interval(_) => Some(AUTO_BACKUP),
        }
    }
}

impl SchedulePatch {
    /// Applies this edit to `schedule`, enforcing step invariants:
    /// - A power step "켜기" that becomes the first step switches `only_running` off.
    /// - Removing the last step switches `on` off so the empty schedule can be saved.
    fn apply(&self, schedule: &mut Schedule) {
        let was_first_start = matches!(
            schedule.steps.first(),
            Some(Step::Power {
                action: Power::Start
            })
        );
        match self {
            SchedulePatch::SetName(name) => schedule.name.clone_from(name),
            SchedulePatch::SetWhen(when) => schedule.when = *when,
            SchedulePatch::SetOn(on) => schedule.on = *on,
            SchedulePatch::SetOnlyRunning(only) => schedule.only_running = *only,
            SchedulePatch::AddStep(step) => schedule.steps.push(step.clone()),
            SchedulePatch::SetStep { index, step } => {
                if let Some(slot) = schedule.steps.get_mut(*index) {
                    *slot = step.clone();
                }
            }
            SchedulePatch::RemoveStep(index) => {
                if *index < schedule.steps.len() {
                    schedule.steps.remove(*index);
                }
            }
            SchedulePatch::MoveStep { from, to } => {
                if *from < schedule.steps.len() && *to < schedule.steps.len() && from != to {
                    let step = schedule.steps.remove(*from);
                    schedule.steps.insert(*to, step);
                }
            }
            SchedulePatch::RestoreStep { index, step, .. } => {
                let index = (*index).min(schedule.steps.len());
                schedule.steps.insert(index, step.clone());
            }
        }
        let is_first_start = matches!(
            schedule.steps.first(),
            Some(Step::Power {
                action: Power::Start
            })
        );
        if is_first_start && !was_first_start {
            schedule.only_running = false;
        }
        if schedule.steps.is_empty() {
            schedule.on = false;
        }
        // Back as it was: nothing follows from the step's return.
        if let SchedulePatch::RestoreStep {
            on, only_running, ..
        } = self
        {
            schedule.on = *on;
            schedule.only_running = *only_running;
        }
    }
}

/// Converts a queued op into the `ScheduleChange` to send against `confirmed`.
/// Returns `None` if a patch targets a schedule that no longer exists in `confirmed`.
fn to_change(confirmed: &Plans, op: &ScheduleOp) -> Option<ScheduleChange> {
    match op {
        ScheduleOp::Add(template) => Some(ScheduleChange::Add(*template)),
        ScheduleOp::Delete(id) => Some(ScheduleChange::Delete(id.clone())),
        ScheduleOp::Interval(when) => Some(ScheduleChange::SetInterval(*when)),
        ScheduleOp::Patch { id, patch } => {
            let mut schedule = confirmed.schedules.iter().find(|s| s.id == *id)?.clone();
            patch.apply(&mut schedule);
            Some(ScheduleChange::Save(schedule))
        }
    }
}

/// Replays queued ops over `confirmed` for optimistic display.
/// Invalid patches are skipped in preview so bad values never stick on screen,
/// while still being sent to the backend so it reports the exact error.
fn replay(confirmed: &Plans, pending: &VecDeque<ScheduleOp>) -> Plans {
    let mut plans = confirmed.clone();
    for op in pending {
        // One that is added is shown once it is saved: only then is its id known.
        if matches!(op, ScheduleOp::Add(_)) {
            continue;
        }
        let Some(change) = to_change(&plans, op) else {
            continue;
        };
        let mut next = plans.clone();
        if apply_schedule_change(&mut next, change).is_ok() {
            plans = next;
        }
    }
    plans
}

#[derive(Default)]
pub(super) struct ScheduleState {
    /// Plans shown for each server (`confirmed` with `pending` replayed over it).
    plans: HashMap<String, Plans>,
    /// Plans as last confirmed by the backend.
    confirmed: HashMap<String, Plans>,
    /// Queued ops not yet confirmed by the backend, oldest first, per server.
    pending: HashMap<String, VecDeque<ScheduleOp>>,
    /// How many ops of each server were ever queued.
    begun: HashMap<String, u64>,
    /// Active drain task per server while `pending` is non-empty.
    draining: HashMap<String, Task<()>>,
    /// The plans of the backups that are not written yet, oldest first, per
    /// server, each with whether the backups there are go along.
    plan_writes: HashMap<String, VecDeque<(BackupPlan, bool, Press)>>,
    /// Why a server's plans could not be read.
    errors: HashMap<String, Notice>,
    /// When each switched-on schedule is next due, per server.
    next: HashMap<String, HashMap<String, SystemTime>>,
    /// Schedules currently running across all servers.
    running: Vec<Running>,
    /// The servers whose plans are being read.
    out: Out<String>,
    /// Request counter per server so stale reads do not overwrite newer state.
    asked: HashMap<String, u64>,
    /// The latest schedule added, with a sequence number so the page opens it once.
    added: Option<(u64, String, String)>,
    added_seq: u64,
    /// The servers whose plans may have changed while a change of ours was being
    /// saved: they are read once that is over.
    stale: HashSet<String>,
    /// The schedules to run once their changes are saved, each with its server.
    to_run: Vec<(String, String)>,
    /// The schedule whose changes were dropped last because one could not be
    /// saved, with a number so that the page closes what is open on it once.
    dropped: Option<(u64, String, String)>,
    /// Optional demo mode for `--demo schedule-*`.
    demo: Option<ScheduleDemo>,
}

impl AppModel {
    /// Starts listening to running schedules from the backend.
    pub(super) fn follow_schedules(&mut self, cx: &mut Context<Self>) {
        let mut running = self.backend.running_schedules();
        self.schedules.running = running.borrow_and_update().clone();
        cx.spawn(async move |this, cx| {
            while running.changed().await.is_ok() {
                let now = running.borrow_and_update().clone();
                let updated = this.update(cx, |model, cx| {
                    let ended: Vec<String> = model
                        .schedules
                        .running
                        .iter()
                        .filter(|old| {
                            !now.iter().any(|cur| {
                                cur.server_id == old.server_id && cur.schedule_id == old.schedule_id
                            })
                        })
                        .map(|old| old.server_id.clone())
                        .collect();
                    model.schedules.running = now;
                    // Refresh plans of any server whose run finished so `last` updates.
                    let mut seen = HashSet::new();
                    for id in ended {
                        if seen.insert(id.clone()) {
                            model.load_schedules(&id, cx);
                        }
                    }
                    cx.notify();
                });
                if updated.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    pub fn set_schedule_demo(&mut self, demo: ScheduleDemo, cx: &mut Context<Self>) {
        self.schedules.demo = Some(demo);
        cx.notify();
    }

    pub(crate) fn schedule_demo(&self) -> Option<ScheduleDemo> {
        self.schedules.demo
    }

    /// Tells the user of the runs that fail and of the servers that stay off after a
    /// crash, from now on.
    pub(super) fn follow_told(&mut self, cx: &mut Context<Self>) {
        let mut told = self.backend.schedules_told();
        cx.spawn(async move |this, cx| {
            loop {
                let told = match told.recv().await {
                    Ok(told) => told,
                    // Those that were lost are in the last results of the schedules.
                    Err(RecvError::Lagged(_)) => continue,
                    Err(RecvError::Closed) => break,
                };
                if this.update(cx, |model, cx| model.told(told, cx)).is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    fn told(&mut self, told: Told, cx: &mut Context<Self>) {
        let (server_id, schedule_id) = match told {
            Told::CrashLoop { server_id } => {
                let title = format!(
                    "'{}' 서버가 계속 비정상 종료됩니다",
                    self.name_of(&server_id)
                );
                let notice = Notice::new(
                    "10분 안에 세 번 꺼져 다시 켜지 않았습니다.",
                    "서버 기록을 확인한 뒤 직접 켜세요.",
                );
                self.tell(Notification::CrashLoop, &title, vec![notice], cx);
                return;
            }
            Told::NotRevived { server_id, kind } => {
                let title = format!("'{}' 서버를 다시 켜지 못했습니다", self.name_of(&server_id));
                let why = match kind.as_str() {
                    // It was started, and ended before players could join.
                    "NotRunning" => "켜는 중 비정상 종료",
                    kind => explain_run_failure(kind),
                };
                let notice = Notice::new(why, "확인한 뒤 직접 켜세요.");
                self.tell(Notification::NotRevived, &title, vec![notice], cx);
                return;
            }
            Told::Failed {
                server_id,
                schedule_id,
            } => (server_id, schedule_id),
        };
        // How it failed is written with the schedule.
        let plans = self.backend.plans(&server_id);
        cx.spawn(async move |this, cx| {
            let plans = plans.await.unwrap_or_default();
            let _ = this.update(cx, |model, cx| {
                let failed = plans.schedules.iter().find(|one| one.id == schedule_id);
                let last = failed.and_then(|one| Some((one, one.last.as_ref()?)));
                let what = match last {
                    Some((one, last)) => match &last.result {
                        RunResult::Failed { step, kind } => {
                            // A backup that fails is told of by itself.
                            if one.steps.get(*step as usize) == Some(&Step::Backup) {
                                return;
                            }
                            let why = explain_run_failure(kind);
                            format!("'{}' {}단계: {why}", one.name, step + 1)
                        }
                        _ => format!("'{}' 예약을 끝까지 하지 못했습니다.", one.name),
                    },
                    None => "예약을 끝까지 하지 못했습니다.".to_string(),
                };
                let title = format!("'{}'의 예약이 실패했습니다", model.name_of(&server_id));
                let notice = Notice::new(what, "예약 화면에서 확인하세요.");
                model.tell(Notification::ScheduleFailed, &title, vec![notice], cx);
            });
        })
        .detach();
    }

    /// Whether a run of any schedule goes on.
    pub(super) fn schedules_run(&self) -> bool {
        !self.schedules.running.is_empty()
    }

    /// Reads the schedules of `id` from the backend.
    pub fn load_schedules(&mut self, id: &str, cx: &mut Context<Self>) {
        self.read_schedules(id, true, cx);
    }

    fn read_schedules(&mut self, id: &str, changed: bool, cx: &mut Context<Self>) {
        if self.has_pending_saves(id) {
            // What is being saved would be lost: once that is over.
            self.schedules.stale.insert(id.to_string());
            return;
        }
        if !self.schedules.out.begins(id.to_string(), changed) {
            return;
        }
        let asked = {
            let entry = self.schedules.asked.entry(id.to_string()).or_default();
            *entry += 1;
            *entry
        };
        let next = self.backend.schedule_next(id);
        self.schedules.next.insert(id.to_string(), next);
        let plans = self.backend.plans(id);
        let of = id.to_string();
        cx.spawn(async move |this, cx| {
            let plans = plans.await;
            let _ = this.update(cx, |model, cx| {
                let again = model.schedules.out.is_over(&of);
                if model.has_pending_saves(&of) {
                    model.schedules.stale.insert(of);
                    return;
                }
                if again {
                    return model.load_schedules(&of, cx);
                }
                if model.schedules.asked.get(&of).copied() != Some(asked) {
                    return;
                }
                match plans {
                    Ok(plans) => {
                        model.schedules.errors.remove(&of);
                        model.schedules.confirmed.insert(of.clone(), plans);
                        model.refresh_displayed_plans(&of);
                        let next = model.backend.schedule_next(&of);
                        model.schedules.next.insert(of, next);
                    }
                    Err(error) => {
                        tracing::warn!(server = %of, kind = kind_of(&error), "cannot read schedules");
                        model.schedules.errors.insert(of, explain(&error));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn has_pending_saves(&self, id: &str) -> bool {
        self.schedules
            .pending
            .get(id)
            .is_some_and(|queue| !queue.is_empty())
    }

    /// Whether a change of this schedule is not saved yet.
    fn saves_schedule(&self, id: &str, schedule: &str) -> bool {
        let pending = self.schedules.pending.get(id);
        pending.is_some_and(|queue| queue.iter().any(|op| op.schedule() == Some(schedule)))
    }

    /// Whether a change of any schedule or plan is not on the disk yet. The app
    /// does not end or take a new version meanwhile.
    pub(super) fn schedules_unsaved(&self) -> bool {
        let mut pending = self.schedules.pending.values();
        !self.schedules.plan_writes.is_empty() || pending.any(|queue| !queue.is_empty())
    }

    /// Loads the schedules of the currently selected server, if it can be read. `by_itself`:
    /// nothing says that they are others than before.
    pub(super) fn load_selected_schedules(&mut self, by_itself: bool, cx: &mut Context<Self>) {
        let id = self
            .selected()
            .filter(|item| item.view().is_some())
            .map(|item| item.id.clone());
        if let Some(id) = id {
            self.read_schedules(&id, !by_itself, cx);
        }
    }

    pub fn schedules_of(&self, id: &str) -> Option<&[Schedule]> {
        self.schedules
            .plans
            .get(id)
            .map(|plans| plans.schedules.as_slice())
    }

    pub fn backup_plan_of(&self, id: &str) -> Option<&BackupPlan> {
        self.schedules.plans.get(id).map(|plans| &plans.backup)
    }

    /// Sets when the automatic backups of a server are made, which is a schedule.
    pub fn set_backup_interval(&mut self, id: &str, when: Option<When>, cx: &mut Context<Self>) {
        self.enqueue_schedule_op(id, ScheduleOp::Interval(when), cx);
    }

    /// Changes how the backups of a server are kept, and where. It is written
    /// after what was asked for before it, so that an earlier one never ends
    /// last, and it lies over what is saved until then.
    pub fn set_backup_plan(
        &mut self,
        id: &str,
        plan: BackupPlan,
        take_along: bool,
        cx: &mut Context<Self>,
    ) {
        if self.quitting() {
            return;
        }
        // Whether it may bring up a prompt goes by when it was pressed, not by
        // when its turn comes.
        let press = self.press(cx);
        let queue = self
            .schedules
            .plan_writes
            .entry(id.to_string())
            .or_default();
        queue.push_back((plan, take_along, press));
        let is_first = queue.len() == 1;
        self.refresh_displayed_plans(id);
        cx.notify();
        if !is_first {
            return;
        }
        let (backend, of) = (self.backend.clone(), id.to_string());
        cx.spawn(async move |this, cx| {
            loop {
                let next = this.update(cx, |model, _| {
                    let queue = model.schedules.plan_writes.get(&of)?;
                    queue.front().cloned()
                });
                let Ok(Some((plan, take_along, press))) = next else {
                    break;
                };
                let Ok(set) = this.update(cx, |model, cx| {
                    let (backend, id) = (backend.clone(), of.clone());
                    let work = move || backend.set_backup_plan(&id, plan.clone(), take_along);
                    let wanted = Wanted::BackupPlan(of.clone());
                    let press = press.clone();
                    model.with_rights_of(press, wanted, |_, _| true, work, cx)
                }) else {
                    break;
                };
                // The press of this round is held until its write is taken up.
                let (set, _) = set.await;
                let stored = backend.plans(&of).await.ok();
                let more = this.update(cx, |model, cx| {
                    model.backup_plan_written(&of, set, stored, cx)
                });
                if !matches!(more, Ok(true)) {
                    break;
                }
            }
        })
        .detach();
    }

    /// The oldest plan of a server was written, or could not be. `stored` is
    /// what is saved now, if it could be read. Whether more wait.
    fn backup_plan_written(
        &mut self,
        of: &str,
        set: mcsm_core::Result<()>,
        stored: Option<Plans>,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(queue) = self.schedules.plan_writes.get_mut(of) else {
            return false;
        };
        let moved = queue
            .pop_front()
            .is_some_and(|(plan, ..)| plan.dir.is_some());
        let chosen = moved && set.is_ok();
        if let Err(error) = set
            && !matches!(error, Error::Cancelled)
        {
            tracing::warn!(server = %of, kind = kind_of(&error), "cannot change the backup plan");
            // Those that wait were made on top of it. A folder that was not
            // allowed is the exception: what was changed beside it while
            // Windows was asked keeps the folder there is.
            if !(moved && is_of_rights(&error)) {
                queue.clear();
            }
            self.fail("백업 설정을 바꾸지 못했습니다", vec![explain(&error)], cx);
        }
        let more = self
            .schedules
            .plan_writes
            .get(of)
            .is_some_and(|queue| !queue.is_empty());
        if !more {
            self.schedules.plan_writes.remove(of);
        }
        let confirmed = self.schedules.confirmed.get_mut(of);
        if let (Some(stored), Some(confirmed)) = (stored, confirmed) {
            confirmed.backup = stored.backup;
        }
        self.refresh_displayed_plans(of);
        if chosen {
            self.backups_moved(of, cx);
            self.make_owed_backup(of, cx);
        }
        // The interval of the backups is a schedule, and the plan is read with
        // them.
        self.load_schedules(of, cx);
        // The end of the app may have waited for this.
        if self.quit_asked && self.written() {
            self.leave(cx);
        }
        cx.notify();
        more
    }

    pub fn schedules_error(&self, id: &str) -> Option<&Notice> {
        self.schedules.errors.get(id)
    }

    /// How many schedules of `id` are switched on.
    pub fn active_schedule_count(&self, id: &str) -> u32 {
        self.schedules.plans.get(id).map_or(0, |plans| {
            plans.schedules.iter().filter(|one| one.on).count() as u32
        })
    }

    pub fn schedule_next_of(&self, id: &str, schedule: &str) -> Option<SystemTime> {
        self.schedules.next.get(id)?.get(schedule).copied()
    }

    pub fn running_schedule(&self, id: &str, schedule: &str) -> Option<&Running> {
        self.schedules
            .running
            .iter()
            .find(|one| one.server_id == id && one.schedule_id == schedule)
    }

    pub fn has_waiting_schedule(&self, id: &str) -> bool {
        self.schedules
            .running
            .iter()
            .any(|one| one.server_id == id && one.until.is_some())
    }

    /// The latest schedule added, with its sequence number.
    pub(crate) fn added_schedule(&self) -> Option<(u64, &str, &str)> {
        self.schedules
            .added
            .as_ref()
            .map(|(seq, server, id)| (*seq, server.as_str(), id.as_str()))
    }

    /// The schedule whose changes were dropped last, with its number.
    pub(crate) fn dropped_schedule(&self) -> Option<(u64, &str, &str)> {
        let dropped = self.schedules.dropped.as_ref();
        dropped.map(|(number, server, id)| (*number, server.as_str(), id.as_str()))
    }

    /// How many changes of the schedules of a server were ever begun.
    pub(crate) fn schedules_begun(&self, id: &str) -> u64 {
        self.schedules.begun.get(id).copied().unwrap_or_default()
    }

    pub fn add_schedule(&mut self, id: &str, template: Template, cx: &mut Context<Self>) {
        self.enqueue_schedule_op(id, ScheduleOp::Add(template), cx);
    }

    pub(crate) fn patch_schedule(
        &mut self,
        id: &str,
        schedule_id: &str,
        patch: SchedulePatch,
        cx: &mut Context<Self>,
    ) {
        self.enqueue_schedule_op(
            id,
            ScheduleOp::Patch {
                id: schedule_id.to_string(),
                patch,
            },
            cx,
        );
    }

    pub fn delete_schedule(&mut self, id: &str, schedule_id: &str, cx: &mut Context<Self>) {
        self.enqueue_schedule_op(id, ScheduleOp::Delete(schedule_id.to_string()), cx);
    }

    fn enqueue_schedule_op(&mut self, id: &str, op: ScheduleOp, cx: &mut Context<Self>) {
        if self.quitting() {
            return;
        }
        // Any earlier read in flight is now stale.
        *self.schedules.asked.entry(id.to_string()).or_default() += 1;
        *self.schedules.begun.entry(id.to_string()).or_default() += 1;

        self.schedules
            .pending
            .entry(id.to_string())
            .or_default()
            .push_back(op);
        self.refresh_displayed_plans(id);
        cx.notify();

        if self.schedules.draining.contains_key(id) {
            return;
        }
        let backend = self.backend.clone();
        let of = id.to_string();
        let task = cx.spawn(async move |this, cx| {
            loop {
                let next = this.update(cx, |model, cx| model.next_schedule_change(&of, cx));
                let Ok(Some((change, is_add))) = next else {
                    break;
                };
                let saved = backend.change_schedules(&of, change).await;
                // What is saved, if this is not: it is shown in place of what
                // was made on top of it.
                let stored = match &saved {
                    Ok(_) => None,
                    Err(_) => backend.plans(&of).await.ok(),
                };
                let done = this.update(cx, |model, cx| {
                    model.schedule_change_done(&of, saved, stored, is_add, cx);
                });
                if done.is_err() {
                    break;
                }
            }
        });
        self.schedules.draining.insert(id.to_string(), task);
    }

    /// The next change of a server to save. `None` once there is none: what
    /// waited for that is done then.
    fn next_schedule_change(
        &mut self,
        of: &str,
        cx: &mut Context<Self>,
    ) -> Option<(ScheduleChange, bool)> {
        loop {
            let pending = self.schedules.pending.get(of);
            let Some(op) = pending.and_then(|queue| queue.front()).cloned() else {
                self.schedules.draining.remove(of);
                if self.schedules.stale.remove(of) {
                    self.load_schedules(of, cx);
                }
                // The end of the app may have waited for this.
                if self.quit_asked && self.written() {
                    self.leave(cx);
                }
                cx.notify();
                return None;
            };
            let confirmed = self.schedules.confirmed.get(of);
            match to_change(&confirmed.cloned().unwrap_or_default(), &op) {
                Some(change) => return Some((change, matches!(op, ScheduleOp::Add(_)))),
                None => {
                    // Its schedule was deleted by an earlier change.
                    if let Some(queue) = self.schedules.pending.get_mut(of) {
                        queue.pop_front();
                    }
                    self.refresh_displayed_plans(of);
                    self.run_saved(of, cx);
                }
            }
        }
    }

    /// The oldest change of a server was saved, or could not be. `stored` is
    /// what is saved in that case, if it could be read.
    fn schedule_change_done(
        &mut self,
        of: &str,
        saved: mcsm_core::Result<Plans>,
        stored: Option<Plans>,
        is_add: bool,
        cx: &mut Context<Self>,
    ) {
        let pending = self.schedules.pending.get_mut(of);
        let op = pending.and_then(VecDeque::pop_front);
        match saved {
            Ok(plans) => {
                if is_add {
                    let before = self.schedules.confirmed.get(of);
                    let is_new = |one: &&Schedule| {
                        !before.is_some_and(|prev| prev.schedules.iter().any(|p| p.id == one.id))
                    };
                    let new = plans.schedules.iter().find(is_new);
                    if let Some(new) = new.or(plans.schedules.last()) {
                        self.schedules.added_seq += 1;
                        let added = (self.schedules.added_seq, of.to_string(), new.id.clone());
                        self.schedules.added = Some(added);
                    }
                }
                self.schedules.errors.remove(of);
                self.schedules.confirmed.insert(of.to_string(), plans);
            }
            Err(error) => {
                tracing::warn!(server = %of, kind = kind_of(&error), "cannot save schedules");
                // What was changed on top of it is dropped with it: a step
                // would be another one without it. And it is not run.
                if let Some(failed) = op.as_ref().and_then(ScheduleOp::schedule) {
                    if let Some(queue) = self.schedules.pending.get_mut(of) {
                        queue.retain(|op| op.schedule() != Some(failed));
                    }
                    let waits =
                        |(server, schedule): &(String, String)| server == of && schedule == failed;
                    self.schedules.to_run.retain(|one| !waits(one));
                    // What is open on it on the page was made on top of it too.
                    let number = self.schedules.dropped.as_ref().map_or(0, |one| one.0) + 1;
                    let dropped = (number, of.to_string(), failed.to_string());
                    self.schedules.dropped = Some(dropped);
                }
                if let Some(stored) = stored {
                    self.schedules.confirmed.insert(of.to_string(), stored);
                }
                self.fail("예약을 저장하지 못했습니다", vec![explain(&error)], cx);
            }
        }
        self.refresh_displayed_plans(of);
        let next = self.backend.schedule_next(of);
        self.schedules.next.insert(of.to_string(), next);
        self.run_saved(of, cx);
        cx.notify();
    }

    /// Runs the schedules of a server that waited for their changes to be saved.
    fn run_saved(&mut self, of: &str, cx: &mut Context<Self>) {
        let waiting = std::mem::take(&mut self.schedules.to_run);
        for (server, schedule) in waiting {
            if server == of && !self.saves_schedule(of, &schedule) {
                self.run_schedule_now(of, &schedule, cx);
            } else {
                self.schedules.to_run.push((server, schedule));
            }
        }
    }

    fn refresh_displayed_plans(&mut self, id: &str) {
        let Some(confirmed) = self.schedules.confirmed.get(id) else {
            return;
        };
        let mut shown = match self.schedules.pending.get(id) {
            Some(queue) if !queue.is_empty() => replay(confirmed, queue),
            _ => confirmed.clone(),
        };
        // What is being written lies over it. The folder stays the one there is
        // until it has been changed.
        let writes = self.schedules.plan_writes.get(id);
        if let Some((plan, ..)) = writes.and_then(VecDeque::back) {
            let dir = shown.backup.dir.take();
            shown.backup = BackupPlan {
                dir,
                ..plan.clone()
            };
        }
        self.schedules.plans.insert(id.to_string(), shown);
    }

    /// Runs a schedule once now: with the steps the page shows, so only once
    /// they are saved, and not if they cannot be.
    pub fn run_schedule(&mut self, id: &str, schedule: &str, cx: &mut Context<Self>) {
        if self.quitting() {
            return;
        }
        if self.saves_schedule(id, schedule) {
            let waiting = (id.to_string(), schedule.to_string());
            if !self.schedules.to_run.contains(&waiting) {
                self.schedules.to_run.push(waiting);
            }
            return;
        }
        self.run_schedule_now(id, schedule, cx);
    }

    fn run_schedule_now(&mut self, id: &str, schedule: &str, cx: &mut Context<Self>) {
        if self.quitting() {
            return;
        }
        let ran = self.backend.run_schedule(id, schedule);
        self.report(ran, "예약을 실행하지 못했습니다", cx);
    }

    pub fn stop_schedule(&mut self, id: &str, schedule: &str, _: &mut Context<Self>) {
        self.backend.stop_schedule(id, schedule);
    }
}
