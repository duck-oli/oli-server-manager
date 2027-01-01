//! Where Java and the cache are kept, as the model goes about it: told if they are
//! not there, and moved when the user says so and nothing is under way.

use std::{path::PathBuf, rc::Rc};

use gpui_kit::{App, Context};
use mcsm_core::{Error, places::Kind, rights::Use};

use super::{AppModel, Intent, Update, Wanted, rights::Press};
use crate::{
    backend::KeptIn,
    messages::{Notice, explain, kind_of},
};

#[derive(Default)]
pub(super) struct Places {
    /// `None` until it was looked at.
    kept: Option<[KeptIn; 2]>,
    /// What is being moved.
    moving: Option<Kind>,
    /// Whether the end of the app is that for a new start.
    leaving: bool,
}

/// What is wrong with the folders, with what helps against both said once.
fn told_once(wrong: impl Iterator<Item = Notice>) -> Vec<Notice> {
    let mut told: Vec<Notice> = Vec::new();
    for notice in wrong {
        match told.iter_mut().find(|before| before.fix == notice.fix) {
            Some(before) if before.what == notice.what => {}
            Some(before) => before.what = format!("{} {}", before.what, notice.what),
            None => told.push(notice),
        }
    }
    told
}

impl AppModel {
    /// Where Java or the cache is. `None` until that is known.
    pub fn kept_in(&self, kind: Kind) -> Option<&KeptIn> {
        let [java, cache] = self.places.kept.as_ref()?;
        Some(match kind {
            Kind::Java => java,
            Kind::Cache => cache,
        })
    }

    pub fn moving(&self) -> Option<Kind> {
        self.places.moving
    }

    /// Whether the app ends to come back with other folders.
    pub fn restarting(&self) -> bool {
        self.places.leaving
    }

    /// Looks at the folders again. `first`: at the start, when the user is told if one
    /// is not there.
    pub fn look_at_places(&mut self, first: bool, cx: &mut Context<Self>) {
        let kept = self.backend.kept_in();
        cx.spawn(async move |this, cx| {
            let kept = kept.await;
            let _ = this.update(cx, |model, cx| {
                let wrong = told_once(kept.iter().filter_map(|of| of.wrong.clone()));
                model.places.kept = Some(kept);
                if first && !wrong.is_empty() {
                    tracing::warn!("a folder the user chose is not there");
                    model.fail("지금은 서버를 켤 수 없습니다", wrong, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Why Java and the cache cannot be moved now, as the user reads it.
    pub fn holds_places(&self, cx: &App) -> Option<&'static str> {
        if self.quitting() || self.places.moving.is_some() || !self.loaded {
            return Some("잠시 뒤 바꿀 수 있습니다");
        }
        if self.servers.iter().any(|item| self.in_use(item)) || !self.starting.is_empty() {
            return Some("서버를 모두 끄면 바꿀 수 있습니다");
        }
        // Nor is one to start while they are moved.
        if self.backend.is_reviving() {
            return Some("서버를 모두 끄면 바꿀 수 있습니다");
        }
        if !self.backend.running_schedules().borrow().is_empty() {
            return Some("예약이 끝나면 바꿀 수 있습니다");
        }
        if self.active_jobs() > 0 {
            return Some("받고 있는 서버가 끝나면 바꿀 수 있습니다");
        }
        // Its core is fetched into the cache, with the Java that is there.
        if self.changes_core() {
            return Some("코어 바꾸기가 끝나면 바꿀 수 있습니다");
        }
        if matches!(
            self.update_state(),
            Update::Fetching(..) | Update::Waiting(_)
        ) {
            return Some("업데이트가 끝나면 바꿀 수 있습니다");
        }
        if !self.removing.is_empty()
            || Rc::strong_count(&self.at_work) > 1
            || self.changing_contents()
        {
            return Some("하던 일이 끝나면 바꿀 수 있습니다");
        }
        // The app starts again, and what is typed there would go.
        if !self.add.read(cx).new.name.trim().is_empty() {
            return Some("서버 추가 화면에 적던 서버를 만들거나 이름을 지우면 바꿀 수 있습니다");
        }
        None
    }

    /// Moves Java or the cache to a folder in `to`, and has the app start again.
    pub fn move_place(&mut self, kind: Kind, to: PathBuf, cx: &mut Context<Self>) {
        if self.holds_places(cx).is_some() {
            return;
        }
        tracing::info!(?kind, "a folder of the app is moved");
        let press = self.press(cx);
        self.try_move(kind, to, press, false, cx);
    }

    /// `asked`: Windows has been asked for the folder, which is not done again.
    fn try_move(
        &mut self,
        kind: Kind,
        to: PathBuf,
        press: Press,
        asked: bool,
        cx: &mut Context<Self>,
    ) {
        self.places.moving = Some(kind);
        let moved = self.backend.move_place(kind, to.clone());
        cx.spawn(async move |this, cx| {
            let moved = moved.await;
            let _ = this.update(cx, |model, cx| {
                model.places.moving = None;
                match moved {
                    // The user may have ended the app meanwhile.
                    Ok(()) if model.quitting() => {}
                    Ok(()) => {
                        model.backend.arm_restart();
                        model.places.leaving = true;
                        model.intent = Intent::Quit;
                        model.quit(cx);
                        // None is on: no schedule begins during the move, and the
                        // screen offers no start.
                        model.stop_live(cx);
                    }
                    Err(Error::NeedsRights { .. }) if asked => {
                        model.not_moved(&Error::RightsNotTaken, cx);
                    }
                    Err(Error::NeedsRights { folder, what }) => {
                        // Not if Windows was asked about something else.
                        if model.may_ask(press.seen) {
                            model.ask_to_move(press.clone(), kind, to, folder, what, cx);
                        }
                    }
                    Err(error) => model.not_moved(&error, cx),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Has Windows asked for the folder, and then moves to it. What holds a
    /// move is looked at again: the rest of the app could be used meanwhile,
    /// which is also why nothing covers the window while Windows is asked.
    fn ask_to_move(
        &mut self,
        press: Press,
        kind: Kind,
        to: PathBuf,
        folder: PathBuf,
        what: Use,
        cx: &mut Context<Self>,
    ) {
        let done = || async { Ok(()) };
        let wanted = Wanted::Place(kind);
        let allowed = self.allowed_then(Some(press.clone()), wanted, folder, what, done, cx);
        cx.spawn(async move |this, cx| {
            let allowed = allowed.await;
            let _ = this.update(cx, |model, cx| {
                match allowed {
                    Ok(()) => match model.holds_places(cx) {
                        Some(why) => {
                            let why = vec![Notice::new(why, "")];
                            model.fail("폴더를 바꾸지 못했습니다", why, cx);
                        }
                        None => model.try_move(kind, to, press, true, cx),
                    },
                    // The app is to end, or Windows is asked about something else.
                    Err(Error::Cancelled) => {}
                    Err(error) => model.not_moved(&error, cx),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn not_moved(&mut self, error: &Error, cx: &mut Context<Self>) {
        tracing::warn!(kind = kind_of(error), "cannot move a folder of the app");
        self.fail("폴더를 바꾸지 못했습니다", vec![explain(error)], cx);
        self.look_at_places(false, cx);
    }
}
