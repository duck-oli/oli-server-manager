//! New versions of the app, as the model goes about them: looked for by itself,
//! fetched only when the user says so, and put in place once nothing is under way.

use std::{rc::Rc, time::Duration};

use gpui_kit::{App, Context, Task};
use mcsm_core::{Error, update::Release};

use super::{AppModel, Intent, Page};
use crate::{
    messages::{Notice, explain, kind_of},
    update::Origin,
};

/// How often a new version is looked for while the app runs.
const LOOK_AGAIN: Duration = Duration::from_secs(24 * 3600);
/// How often it is seen whether the app can end for one, and how many times in a
/// row that has to be so: a server that is restarted is off for a moment.
const SEE: Duration = Duration::from_millis(500);
const QUIET: u32 = 5;
/// A schedule that is due this soon is waited for.
const SOON: Duration = Duration::from_secs(5 * 60);

/// Where the app is with a new version of itself.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Update {
    /// Nothing is known, also when looking by itself did not work.
    #[default]
    Unknown,
    Looking,
    /// There is no newer version.
    Newest,
    /// The user asked and it could not be found out.
    NotFound(Notice),
    There(Release),
    /// So much of it has arrived.
    Fetching(Release, u64),
    /// It is fetched, and put in place once nothing is under way.
    Waiting(Release),
    /// It could not be fetched.
    Failed(Release, Notice),
}

#[derive(Default)]
pub(super) struct Updates {
    is: Update,
    origin: Origin,
    /// Whether the end of the app is that for a new version.
    leaving: bool,
    /// What goes on for it, given up when it is dropped.
    work: Option<Task<()>>,
}

impl AppModel {
    pub fn update_state(&self) -> &Update {
        &self.updates.is
    }

    /// How this start of the app came about.
    pub fn origin(&self) -> Origin {
        self.updates.origin
    }

    /// Whether there is a new version the user has not decided about.
    pub fn has_update(&self) -> bool {
        matches!(self.updates.is, Update::There(_) | Update::Failed(..))
    }

    /// Whether the app ends to come back as a new version.
    pub fn updating(&self) -> bool {
        self.updates.leaving
    }

    pub fn started_as(&mut self, origin: Origin, cx: &mut Context<Self>) {
        self.updates.origin = origin;
        if origin == Origin::Failed {
            let notice = Notice {
                what: "새 버전을 켜지 못해 쓰던 버전으로 돌아왔습니다.".into(),
                fix: "서버와 설정은 그대로입니다. 매니저 설정에서 다시 해볼 수 있습니다.".into(),
            };
            self.fail("업데이트하지 못했습니다", vec![notice], cx);
        }
    }

    /// Looks for a new version now and every day.
    pub(super) fn follow_updates(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            while this
                .update(cx, |model, cx| model.look_for_update(false, cx))
                .is_ok()
            {
                cx.background_executor().timer(LOOK_AGAIN).await;
            }
        })
        .detach();
    }

    /// `asked`: by the user, who is told if it does not work.
    pub fn look_for_update(&mut self, asked: bool, cx: &mut Context<Self>) {
        let busy = matches!(
            self.updates.is,
            Update::Looking | Update::Fetching(..) | Update::Waiting(_)
        );
        if busy || self.quitting() {
            return;
        }
        let before = std::mem::replace(&mut self.updates.is, Update::Looking);
        let looked = self.backend.look_for_update();
        self.updates.work = Some(cx.spawn(async move |this, cx| {
            let looked = looked.await;
            let _ = this.update(cx, |model, cx| {
                model.updates.is = match looked {
                    Ok(Some(release)) => Update::There(release),
                    Ok(None) => Update::Newest,
                    Err(error) => {
                        tracing::warn!(kind = kind_of(&error), "cannot look for a new version");
                        if asked {
                            Update::NotFound(explain(&error))
                        } else {
                            // What was known stays.
                            before
                        }
                    }
                };
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// The user wants the new version.
    pub fn take_update(&mut self, cx: &mut Context<Self>) {
        let (Update::There(release) | Update::Failed(release, _)) = &self.updates.is else {
            return;
        };
        if self.quitting() {
            return;
        }
        let release = release.clone();
        tracing::info!(version = %release.version, "the user wants the new version");
        let (mut done, fetched) = self.backend.fetch_update(&release);
        self.updates.is = Update::Fetching(release.clone(), 0);
        self.updates.work = Some(cx.spawn(async move |this, cx| {
            let of = release.clone();
            let told = this.clone();
            let telling = cx.spawn(async move |cx| {
                while done.changed().await.is_ok() {
                    let bytes = *done.borrow_and_update();
                    let _ = told.update(cx, |model, cx| {
                        if let Update::Fetching(_, done) = &mut model.updates.is {
                            *done = bytes;
                            cx.notify();
                        }
                    });
                }
            });
            let fetched = fetched.await;
            drop(telling);
            let went = this.update(cx, |model, cx| {
                cx.notify();
                match fetched {
                    Ok(()) => {
                        model.updates.is = Update::Waiting(of);
                        true
                    }
                    Err(error) => {
                        tracing::warn!(kind = kind_of(&error), "cannot fetch the new version");
                        model.updates.is = Update::Failed(of, explain_fetch(&error));
                        false
                    }
                }
            });
            if !matches!(went, Ok(true)) {
                return;
            }
            let (mut quiet, mut changes) = (0, 0);
            loop {
                cx.background_executor().timer(SEE).await;
                let looked = this.read_with(cx, |model, cx| {
                    (model.holds_update(cx).is_some(), mcsm_ui::hold_changes(cx))
                });
                let Ok((held, now)) = looked else {
                    return;
                };
                // Also if what held it began and ended since the last look.
                if std::mem::replace(&mut changes, now) != now {
                    quiet = 0;
                }
                quiet = if held { 0 } else { quiet + 1 };
                if quiet >= QUIET {
                    // What is known of the schedules can be from before the clock was
                    // set: they are asked once more, right before.
                    let due = this.update(cx, |model, _| model.backend.schedule_due_now(SOON));
                    let Ok(due) = due else {
                        return;
                    };
                    if due.await {
                        quiet = 0;
                        continue;
                    }
                    let left = this.update(cx, |model, cx| {
                        mcsm_ui::hold_changes(cx) == changes && model.leave_for_update(&release, cx)
                    });
                    if left.unwrap_or(true) {
                        return;
                    }
                    quiet = 0;
                }
            }
        }));
        cx.notify();
    }

    /// Gives up fetching the new version or waiting for its turn.
    pub fn drop_update(&mut self, cx: &mut Context<Self>) {
        if self.quitting() {
            return;
        }
        if let Update::Fetching(release, _) | Update::Waiting(release) = &self.updates.is {
            self.backend.cancel_update();
            self.updates.is = Update::There(release.clone());
            self.updates.work = None;
            cx.notify();
        }
    }

    /// What the new version waits for, as the user reads it.
    pub fn holds_update(&self, cx: &App) -> Option<&'static str> {
        if self.quitting() {
            return Some("매니저를 끝내는 중입니다");
        }
        if self.moving().is_some() {
            return Some("폴더를 다 옮기면 바꿉니다");
        }
        // Not only `live()`: also one that an earlier run of the app left.
        let starts = !self.starting.is_empty() || self.backend.is_reviving();
        if self.servers.iter().any(|item| self.in_use(item)) || starts {
            return Some("서버가 모두 꺼지면 바꿉니다");
        }
        if self.active_jobs() > 0 {
            return Some("받고 있는 서버가 끝나면 바꿉니다");
        }
        // Also one that a server that has just stopped is about to get.
        if self.held_by_backups() {
            return Some("백업이 끝나면 바꿉니다");
        }
        if self.schedules_run() || self.backend.schedule_due(SOON) {
            return Some("예약이 끝나면 바꿉니다");
        }
        if !self.questions.is_empty()
            || !self.removing.is_empty()
            || self.leaving.is_some()
            || self.changing_contents()
            // While the prompt of Windows is open the program of the app is held,
            // and the answer of the press would find no one.
            || self.asking_for_rights()
            || self.reach_any_allowing()
            // A name that is written, or a way back that a notice offers still.
            || mcsm_ui::is_unfinished(cx)
        {
            return Some("하던 일이 끝나면 바꿉니다");
        }
        // Files are copied or moved, whichever page is in front by now.
        if Rc::strong_count(&self.at_work) > 1 {
            return Some("옮기던 파일을 다 옮기면 바꿉니다");
        }
        if !self.add.read(cx).new.name.trim().is_empty() {
            return Some("서버 추가 화면에 적던 서버를 만들거나 이름을 지우면 바꿉니다");
        }
        // These hold what the user types or does with files.
        // Those of contents, players and connection have windows with text and
        // choices.
        let at_work = self.window.is_some()
            && matches!(
                self.page,
                Page::Files
                    | Page::Settings
                    | Page::AddServer
                    | Page::Content
                    | Page::Users
                    | Page::Connection
                    | Page::Friends
            );
        if self.edited || at_work {
            return Some("파일, 설정, 서버 추가 화면에서 나오면 바꿉니다");
        }
        // Whatever is typed or chosen in a window would go with it.
        if mcsm_ui::dialog_is_open(cx) {
            return Some("열린 창을 닫으면 바꿉니다");
        }
        if !self.loaded || !self.written() {
            return Some("잠시 뒤 바꿉니다");
        }
        None
    }

    /// Gives whether the app ends now.
    fn leave_for_update(&mut self, release: &Release, cx: &mut Context<Self>) -> bool {
        // From here on none is started. One can have been, though, a moment ago:
        // it is looked once more while none gets past, and for an end that is
        // not taken none is given up.
        let mut in_the_way = || self.any_runs() || self.holds_update(cx).is_some();
        if !self.backend.end_starts_unless(&mut in_the_way) {
            return false;
        }
        tracing::info!(version = %release.version, "the app ends for the new version");
        self.backend.arm_update(release);
        self.updates.leaving = true;
        self.intent = Intent::Quit;
        self.quit(cx);
        cx.notify();
        true
    }
}

/// Where the new version goes is a folder the user chose, not one of the app.
fn explain_fetch(error: &Error) -> Notice {
    match error {
        Error::Io { source, .. } if source.kind() == std::io::ErrorKind::PermissionDenied => {
            Notice {
                what: "매니저가 있는 폴더에 쓸 수 없습니다.".into(),
                fix: "매니저 파일을 문서나 바탕 화면 같은 폴더로 옮긴 뒤 다시 켜서 해보세요."
                    .into(),
            }
        }
        error => explain(error),
    }
}
