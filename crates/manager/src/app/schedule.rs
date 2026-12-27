//! The schedules of the listed servers, as the screens read and change them.

use std::{
    collections::{HashMap, HashSet},
    time::SystemTime,
};

use gpui_kit::{Context, Task};
use mcsm_core::{
    plans::{Plans, RunResult, Schedule, Step},
    schedule::{Running, Told},
};
use tokio::sync::broadcast::error::RecvError;

use super::{AppModel, Notification};
use crate::{
    backend::{ScheduleChange, Template, apply_schedule_change},
    messages::{Notice, explain, explain_run_failure, kind_of},
};

#[derive(Default)]
pub(super) struct ScheduleState {
    /// Plans shown for each server.
    plans: HashMap<String, Plans>,
    /// Plans as last confirmed by the backend, used to revert a failed change.
    confirmed: HashMap<String, Plans>,
    /// Why a server's plans could not be read.
    errors: HashMap<String, Notice>,
    /// When each switched-on schedule is next due, per server.
    next: HashMap<String, HashMap<String, SystemTime>>,
    /// Schedules currently running across all servers.
    running: Vec<Running>,
    /// Request counter per server so stale reads do not overwrite newer state.
    asked: HashMap<String, u64>,
    /// Serializes writes per server so the last change wins.
    saving: HashMap<String, Task<()>>,
    /// How many saves are currently in flight per server.
    in_flight_saves: HashMap<String, usize>,
    /// The latest schedule added, with a sequence number so the page opens it once.
    added: Option<(u64, String, String)>,
    added_seq: u64,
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

    /// Tells the user of the runs that fail and of the servers that crash again
    /// and again, from now on.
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
        if self.schedules.in_flight_saves.get(id).copied().unwrap_or(0) > 0 {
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
                if model.schedules.asked.get(&of).copied() != Some(asked)
                    || model
                        .schedules
                        .in_flight_saves
                        .get(&of)
                        .copied()
                        .unwrap_or(0)
                        > 0
                {
                    return;
                }
                match plans {
                    Ok(plans) => {
                        model.schedules.errors.remove(&of);
                        model.schedules.confirmed.insert(of.clone(), plans.clone());
                        model.schedules.plans.insert(of.clone(), plans);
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

    /// Loads the schedules of the currently selected server, if it can be read.
    pub(super) fn load_selected_schedules(&mut self, cx: &mut Context<Self>) {
        let id = self
            .selected()
            .filter(|item| item.view().is_some())
            .map(|item| item.id.clone());
        if let Some(id) = id {
            self.load_schedules(&id, cx);
        }
    }

    pub fn schedules_of(&self, id: &str) -> Option<&[Schedule]> {
        self.schedules
            .plans
            .get(id)
            .map(|plans| plans.schedules.as_slice())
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

    pub fn add_schedule(&mut self, id: &str, template: Template, cx: &mut Context<Self>) {
        self.change_schedules(id, ScheduleChange::Add(template), cx);
    }

    pub fn save_schedule(&mut self, id: &str, schedule: Schedule, cx: &mut Context<Self>) {
        self.change_schedules(id, ScheduleChange::Save(schedule), cx);
    }

    pub fn delete_schedule(&mut self, id: &str, schedule_id: &str, cx: &mut Context<Self>) {
        self.change_schedules(id, ScheduleChange::Delete(schedule_id.to_string()), cx);
    }

    fn change_schedules(&mut self, id: &str, change: ScheduleChange, cx: &mut Context<Self>) {
        if self.quitting() {
            return;
        }
        // Any earlier read in flight is now stale.
        let asked = self.schedules.asked.entry(id.to_string()).or_default();
        *asked += 1;

        let is_add = matches!(change, ScheduleChange::Add(_));

        // Optimistically update the displayed plans for edits and deletes so controls respond
        // immediately; failed writes roll back to `confirmed`.
        if !is_add && let Some(plans) = self.schedules.plans.get_mut(id) {
            let mut preview = plans.clone();
            if apply_schedule_change(&mut preview, change.clone()).is_ok() {
                *plans = preview;
                cx.notify();
            }
        }

        *self
            .schedules
            .in_flight_saves
            .entry(id.to_string())
            .or_default() += 1;
        let ahead = self.schedules.saving.remove(id);
        let backend = self.backend.clone();
        let of = id.to_string();
        let task = cx.spawn(async move |this, cx| {
            if let Some(ahead) = ahead {
                ahead.await;
            }
            let saved = backend.change_schedules(&of, change).await;
            let _ = this.update(cx, |model, cx| {
                if let Some(count) = model.schedules.in_flight_saves.get_mut(&of) {
                    *count = count.saturating_sub(1);
                }
                match saved {
                    Ok(plans) => {
                        if is_add {
                            let new_id = plans
                                .schedules
                                .iter()
                                .find(|one| {
                                    !model.schedules.confirmed.get(&of).is_some_and(|prev| {
                                        prev.schedules.iter().any(|p| p.id == one.id)
                                    })
                                })
                                .or_else(|| plans.schedules.last())
                                .map(|one| one.id.clone());
                            if let Some(new_id) = new_id {
                                model.schedules.added_seq += 1;
                                model.schedules.added =
                                    Some((model.schedules.added_seq, of.clone(), new_id));
                            }
                        }
                        model.schedules.errors.remove(&of);
                        model.schedules.confirmed.insert(of.clone(), plans.clone());
                        model.schedules.plans.insert(of.clone(), plans);
                    }
                    Err(error) => {
                        tracing::warn!(server = %of, kind = kind_of(&error), "cannot save schedules");
                        if let Some(confirmed) = model.schedules.confirmed.get(&of).cloned() {
                            model.schedules.plans.insert(of.clone(), confirmed);
                        }
                        model.fail("예약을 저장하지 못했습니다", vec![explain(&error)], cx);
                    }
                }
                let next = model.backend.schedule_next(&of);
                model.schedules.next.insert(of, next);
                cx.notify();
            });
        });
        self.schedules.saving.insert(id.to_string(), task);
    }

    pub fn run_schedule(&mut self, id: &str, schedule: &str, cx: &mut Context<Self>) {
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
