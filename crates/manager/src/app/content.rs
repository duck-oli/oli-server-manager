//! The contents of the listed servers, as far as the app looks after them
//! itself: that updates are looked for, what a start could not do with them,
//! and what is offered when a server does not start after a change. The page
//! of contents reads and changes them itself.

use std::{
    collections::{HashMap, HashSet},
    time::Duration,
};

use gpui_kit::Context;
use mcsm_core::{
    Error,
    content::{ChangeId, Left, Why},
    files::RelPath,
    run::RunState,
};

use super::{AppModel, Notification, Page, Question};
use crate::messages::{Notice, explain, kind_of};

/// How often updates are looked for while the app runs.
const LOOK_EVERY: Duration = Duration::from_secs(6 * 60 * 60);
/// How long the look waits for a server that is starting before it asks again.
const WHILE_STARTING: Duration = Duration::from_secs(1);

/// What `--demo` has the page of contents do once, for a picture of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContentDemo {
    /// Every plugin is updated.
    Updated,
    /// What another needs is about to be turned off.
    Need,
    /// The menu of the first line is open.
    Menu,
}

/// What can be done about a server that did not start after its contents were
/// to change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Instead {
    /// The changes still wait: they are given up and it is started as it is.
    WithoutChanges,
    /// The changes are made: they are taken back.
    TakeBack(ChangeId),
}

/// A folder the files page is to show.
pub(crate) struct FilesAt {
    /// It is asked anew with each number.
    pub(crate) number: u64,
    pub(crate) server: String,
    pub(crate) dir: RelPath,
    pub(crate) choose: Option<String>,
}

#[derive(Default)]
pub(super) struct ContentState {
    /// Counts the changes of the contents, for the page of them and the number
    /// beside the menu.
    changes: u64,
    /// Whether updates are looked for from time to time by now.
    looking: bool,
    /// The last change of each server that ended before it was on since.
    failed: HashMap<String, ChangeId>,
    /// The run of each server that ended in its last crash.
    crashed: HashMap<String, Option<u64>>,
    /// The servers of which such a change is being taken back.
    taking: HashSet<String>,
    files_at: Option<FilesAt>,
    asked: u64,
    demo: Option<ContentDemo>,
}

impl AppModel {
    /// Draws anew whenever the backend says that contents changed.
    pub(super) fn follow_content(&mut self, cx: &mut Context<Self>) {
        let mut changed = self.backend.content_changed();
        changed.borrow_and_update();
        cx.spawn(async move |this, cx| {
            while changed.changed().await.is_ok() {
                changed.borrow_and_update();
                let told = this.update(cx, |model, cx| {
                    model.content.changes += 1;
                    cx.notify();
                });
                if told.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    /// Looks for updates of the listed servers, one at a time, now and then
    /// again, from when they are first listed.
    pub(super) fn look_for_updates_from_now_on(&mut self, cx: &mut Context<Self>) {
        if std::mem::replace(&mut self.content.looking, true) {
            return;
        }
        cx.spawn(async move |this, cx| {
            loop {
                let Ok(servers) = this.update(cx, |model, _| model.listed_servers()) else {
                    return;
                };
                for server in servers {
                    // A start has the PC to itself.
                    loop {
                        match this.update(cx, |model, _| model.one_is_starting()) {
                            Ok(true) => cx.background_executor().timer(WHILE_STARTING).await,
                            Ok(false) => break,
                            Err(_) => return,
                        }
                    }
                    let looked = this.update(cx, |model, _| {
                        model.backend.look_for_content_updates(&server)
                    });
                    let Ok(looked) = looked else {
                        return;
                    };
                    if let Err(error) = looked.await {
                        tracing::info!(
                            server = %server,
                            kind = kind_of(&error),
                            "cannot look for updates"
                        );
                    }
                }
                cx.background_executor().timer(LOOK_EVERY).await;
            }
        })
        .detach();
    }

    fn listed_servers(&self) -> Vec<String> {
        let listed = self.servers.iter().filter(|item| item.view().is_some());
        listed.map(|item| item.id.clone()).collect()
    }

    fn one_is_starting(&self) -> bool {
        self.servers
            .iter()
            .filter_map(|item| item.view())
            .any(|view| matches!(view.state, RunState::Starting { .. }))
    }

    pub(crate) fn content_changes(&self) -> u64 {
        self.content.changes
    }

    pub fn set_content_demo(&mut self, demo: ContentDemo) {
        self.content.demo = Some(demo);
    }

    pub(crate) fn take_content_demo(&mut self) -> Option<ContentDemo> {
        self.content.demo.take()
    }

    /// Shows `dir` of the server on the files page, with `choose` chosen.
    pub(crate) fn open_files_at(
        &mut self,
        server: &str,
        dir: RelPath,
        choose: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if self.selected.as_deref() != Some(server) {
            return;
        }
        self.content.asked += 1;
        self.content.files_at = Some(FilesAt {
            number: self.content.asked,
            server: server.to_string(),
            dir,
            choose,
        });
        self.open(Page::Files, cx);
    }

    pub(crate) fn files_at(&self) -> Option<&FilesAt> {
        self.content.files_at.as_ref()
    }

    /// What the starts since the last call could not do with the contents.
    pub(super) fn tell_what_starts_left(&mut self, cx: &mut Context<Self>) {
        for (server, left) in self.backend.take_content_left() {
            self.tell_content_left(&server, left, cx);
        }
    }

    /// Tells once, by name, what was not done with the contents of a server.
    pub(crate) fn tell_content_left(
        &mut self,
        server: &str,
        left: Vec<Left>,
        cx: &mut Context<Self>,
    ) {
        if left.is_empty() {
            return;
        }
        let title = format!("'{}'에서 바꾸지 않은 것이 있습니다", self.name_of(server));
        // A line for each reason, with all that it is the reason of.
        let mut reasons: Vec<(Why, Vec<String>)> = Vec::new();
        for Left { title, why } in left {
            match reasons.iter_mut().find(|(of, _)| *of == why) {
                Some((_, names)) => names.push(title),
                None => reasons.push((why, vec![title])),
            }
        }
        let notices = reasons
            .into_iter()
            .map(|(why, names)| Notice::new(names.join(", "), what_to_do(&why)))
            .collect();
        self.tell(Notification::ContentLeft, &title, notices, cx);
    }

    /// Says that a server did not start, and offers what can be done about its
    /// contents if they were to change.
    pub(super) fn start_failed(
        &mut self,
        id: &str,
        title: String,
        notices: Vec<Notice>,
        cx: &mut Context<Self>,
    ) {
        let id = id.to_string();
        let waiting = self.backend.content_waiting(&id);
        let failed = self.backend.content_failed_after(&id);
        cx.spawn(async move |this, cx| {
            let way = match waiting.await {
                0 => failed.await.map(Instead::TakeBack),
                _ => Some(Instead::WithoutChanges),
            };
            let _ = this.update(cx, |model, cx| match way {
                Some(way) => model.ask(
                    Question::NotStarted {
                        id,
                        title,
                        notices,
                        way,
                    },
                    cx,
                ),
                None => model.fail(&title, notices, cx),
            });
        })
        .detach();
    }

    /// Gives up what waits for a server, and starts it.
    pub(super) fn start_without_changes(&mut self, id: &str, cx: &mut Context<Self>) {
        let dropped = self.backend.drop_content_waiting(id);
        let id = id.to_string();
        cx.spawn(async move |this, cx| {
            let dropped = dropped.await;
            let _ = this.update(cx, |model, cx| match dropped {
                Ok(()) => model.start(&id, false, cx),
                Err(error) => {
                    tracing::warn!(server = %id, kind = kind_of(&error), "cannot give up changes");
                    model.fail("켜지 않았습니다", vec![explain(&error)], cx);
                }
            });
        })
        .detach();
    }

    /// Takes a change of the contents back, after which a server did not start.
    pub fn take_back_change(&mut self, id: &str, change: ChangeId, cx: &mut Context<Self>) {
        let id = id.to_string();
        if !self.content.taking.insert(id.clone()) {
            return;
        }
        let taken = self.backend.take_back_content(&id, change.clone());
        cx.spawn(async move |this, cx| {
            let taken = taken.await;
            let _ = this.update(cx, |model, cx| {
                model.content.taking.remove(&id);
                match taken {
                    // Offered until it has worked.
                    Ok(_) => {
                        if model.content.failed.get(&id) == Some(&change) {
                            model.content.failed.remove(&id);
                        }
                        cx.notify();
                    }
                    Err(error) => {
                        tracing::warn!(
                            server = %id,
                            kind = kind_of(&error),
                            "cannot take a change back"
                        );
                        // What is not the last change any more stays so.
                        if matches!(error, Error::NoSuchChange)
                            && model.content.failed.get(&id) == Some(&change)
                        {
                            model.content.failed.remove(&id);
                        }
                        let mut title = "되돌리지 못했습니다".to_string();
                        if model.selected.as_deref() != Some(id.as_str()) {
                            title = format!("'{}'에서 {title}", model.name_of(&id));
                        }
                        model.fail(&title, vec![explain(&error)], cx);
                    }
                }
            });
        })
        .detach();
    }

    /// The change that can be taken back where the server's crash is told.
    pub(crate) fn failed_change(&self, id: &str) -> Option<&ChangeId> {
        self.content.failed.get(id)
    }

    /// Whether the last that this server did is to crash at the end of `run`.
    fn crashed_at_the_end_of(&self, id: &str, run: Option<u64>) -> bool {
        let item = self.servers.iter().find(|item| item.id == id);
        let view = item.and_then(|item| item.view());
        view.is_some_and(|view| matches!(view.state, RunState::Crashed { .. }))
            && self.content.crashed.get(id) == Some(&run)
    }

    /// Follows what the run of a server means for its contents.
    pub(super) fn contents_after(
        &mut self,
        id: &str,
        state: &RunState,
        last_run: Option<u64>,
        cx: &mut Context<Self>,
    ) {
        match state {
            RunState::Starting { .. } | RunState::Running { .. } => {
                self.content.failed.remove(id);
                self.tell_what_starts_left(cx);
            }
            RunState::Crashed { .. } => {
                let failed = self.backend.content_failed_after(id);
                let id = id.to_string();
                self.content.crashed.insert(id.clone(), last_run);
                cx.spawn(async move |this, cx| {
                    let Some(change) = failed.await else {
                        return;
                    };
                    let _ = this.update(cx, |model, cx| {
                        // Not for a later run than the one that was asked about.
                        if model.crashed_at_the_end_of(&id, last_run) {
                            model.content.failed.insert(id, change);
                            cx.notify();
                        }
                    });
                })
                .detach();
            }
            _ => {}
        }
    }
}

/// What is said under the names of what was not done for this reason.
fn what_to_do(why: &Why) -> &'static str {
    match why {
        Why::Changed => "파일이 바뀌었는지 확인하세요.",
        Why::NotHad => "받아 둔 파일이 없습니다. 다시 시도하세요.",
        Why::Needs => "함께 필요한 것이 빠졌습니다.",
        Why::NoRecycleBin => "이 드라이브에는 휴지통이 없습니다.",
        Why::NotTakenOut => "빼지 못했습니다. 다시 시도하세요.",
        Why::Elsewhere => "월드나 코어가 바뀌었습니다.",
    }
}
