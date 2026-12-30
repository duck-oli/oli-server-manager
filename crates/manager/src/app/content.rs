//! The contents of the listed servers, as far as the app looks after them
//! itself: that updates are looked for, what a start could not do with them,
//! what is offered when a server does not start after a change, and what is
//! done with worlds, which goes on whatever page is in front. The page of
//! contents reads and changes them itself.

use std::{
    collections::{HashMap, HashSet},
    future::Future,
    path::PathBuf,
    sync::Arc,
    time::Duration,
};

use gpui_kit::{Context, Task};
use mcsm_core::{
    Error, Result,
    backup::MayStop,
    content::{
        ChangeId, Left, Why,
        worlds::{PutWorld, World},
    },
    files::RelPath,
    run::RunState,
};
use tokio::sync::{oneshot, watch};
use tokio_util::sync::CancellationToken;

use super::{AppModel, Notification, Page, Press, Question, Wanted};
use crate::messages::{Notice, explain, kind_of};
use crate::stops::{Refused, to_its_end};

/// How often updates are looked for while the app runs.
const LOOK_EVERY: Duration = Duration::from_secs(6 * 60 * 60);
/// How long the look waits for a server that is starting before it asks again.
pub(super) const WHILE_STARTING: Duration = Duration::from_secs(1);

/// What `--demo` has the page of contents do once, for a picture of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContentDemo {
    /// Every plugin is updated.
    Updated,
    /// What another needs is about to be turned off.
    Need,
    /// The menu of the first line is open.
    Menu,
    /// The window for own files is open.
    Put,
    /// The worlds tab is in front.
    Worlds,
    /// It is asked whether to change to another world.
    WorldUse,
    /// Something is being found.
    Find,
    /// The versions of the first line are listed.
    Versions,
    /// CurseForge is waited at for what is downloaded.
    Web,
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

/// A world that is being copied into a server, or waits for the one before it.
#[derive(Clone)]
pub(crate) struct WorldPut {
    pub(crate) id: u64,
    pub(crate) server: String,
    pub(crate) done: u64,
    pub(crate) total: Option<u64>,
    cancel: CancellationToken,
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
    /// The worlds that are being put in, in the order they were asked for.
    puts: Vec<WorldPut>,
    /// How many calls that put a world in are not back, cancelled ones too.
    calls_putting: usize,
    /// How many changes of the contents are under way.
    changing: usize,
    /// The servers that are being given another world.
    switching: HashSet<String>,
}

/// What became of a change to another world.
pub(crate) enum WorldUse {
    Used,
    /// It did not work, and the user was told or had stopped it.
    Not,
    /// The server is not as it was shown when the yes was given: it is as it
    /// was, and to be asked about anew.
    Refused(Refused),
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
                    // A newer version of its modpack counts on the menu too.
                    if this
                        .update(cx, |model, cx| model.read_pack(&server, cx))
                        .is_err()
                    {
                        return;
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

    pub(super) fn one_is_starting(&self) -> bool {
        self.servers
            .iter()
            .filter_map(|item| item.view())
            .any(|view| matches!(view.state, RunState::Starting { .. }))
    }

    pub(crate) fn content_changes(&self) -> u64 {
        self.content.changes
    }

    /// Whether the contents of a server are being changed, on whatever page.
    pub(crate) fn changing_contents(&self) -> bool {
        self.content.changing > 0
    }

    /// Has `work` change the contents of `server`, and Windows asked first where
    /// it takes rights for a folder. The press is handed on as
    /// [`Self::with_rights`] does; the work is waited for also once that is
    /// dropped: see [`Self::holding_for_contents`].
    pub(crate) fn change_contents<T, F>(
        &mut self,
        server: &str,
        work: impl Fn() -> F + 'static,
        cx: &mut Context<Self>,
    ) -> Task<(Result<T>, Press)>
    where
        T: 'static,
        F: Future<Output = Result<T>> + 'static,
    {
        let wanted = Wanted::Content(server.to_string());
        let press = self.press(cx);
        let done = self.with_rights_of(press.clone(), wanted, |_, _| true, work, cx);
        let done = self.holding_for_contents(async move { done.await.0 }, cx);
        cx.spawn(async move |_, _| (done.await, press))
    }

    /// Counts `work` on the contents of a server until it is over, also if the
    /// returned task is dropped. Until then the app neither ends nor moves its
    /// folders: what it cut off would be left half done, and a new version would
    /// take it back while this one still carries it out.
    pub(super) fn holding_for_contents<T: 'static>(
        &mut self,
        work: impl Future<Output = Result<T>> + 'static,
        cx: &mut Context<Self>,
    ) -> Task<Result<T>> {
        self.content.changing += 1;
        let (answer, answered) = oneshot::channel();
        cx.spawn(async move |this, cx| {
            let done = work.await;
            let _ = answer.send(done);
            let _ = this.update(cx, |model, cx| {
                model.content.changing -= 1;
                cx.notify();
                model.check_quit(cx);
            });
        })
        .detach();
        cx.spawn(async move |_, _| answered.await.unwrap_or(Err(Error::Cancelled)))
    }

    pub fn set_content_demo(&mut self, demo: ContentDemo) {
        self.content.demo = Some(demo);
    }

    pub(crate) fn take_content_demo(&mut self) -> Option<ContentDemo> {
        self.content.demo.take()
    }

    pub(crate) fn world_puts(&self) -> &[WorldPut] {
        &self.content.puts
    }

    /// Whether something of a world is still being copied, or taken away
    /// again: a put that was cancelled is gone from the list before that.
    pub(crate) fn putting_world(&self) -> bool {
        self.content.calls_putting > 0 || !self.content.puts.is_empty()
    }

    pub(crate) fn cancel_world_put(&mut self, id: u64, cx: &mut Context<Self>) {
        // Gone from the list at once; what was copied of it is taken away.
        self.content.puts.retain(|put| {
            if put.id == id {
                put.cancel.cancel();
            }
            put.id != id
        });
        cx.notify();
        self.check_quit(cx);
    }

    /// Whether the server is being given another world right now.
    pub(crate) fn switching_world(&self, id: &str) -> bool {
        self.content.switching.contains(id)
    }

    /// Copies worlds into a server, one after another: each is the folder or
    /// zip and where the world is in it. What does not work is told here,
    /// whatever is in front. Gives the names of those that are in.
    pub(crate) fn put_worlds(
        &mut self,
        server: &str,
        worlds: Vec<(PathBuf, String)>,
        cx: &mut Context<Self>,
    ) -> Task<Vec<String>> {
        if self.quitting() {
            return Task::ready(Vec::new());
        }
        let server = server.to_string();
        // All are listed from the start, so that each can be given up.
        let puts: Vec<_> = worlds
            .into_iter()
            .map(|(source, at)| {
                self.content.asked += 1;
                let id = self.content.asked;
                let cancel = CancellationToken::new();
                self.content.puts.push(WorldPut {
                    id,
                    server: server.clone(),
                    done: 0,
                    total: None,
                    cancel: cancel.clone(),
                });
                (id, source, at, cancel)
            })
            .collect();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let mut names = Vec::new();
            for (id, source, at, cancel) in puts {
                if cancel.is_cancelled() {
                    continue;
                }
                let (tell, mut told) = watch::channel((0, None));
                let on = Arc::new(move |done, total| {
                    let _ = tell.send((done, total));
                });
                let Ok(put) = this.update(cx, |model, _| {
                    model.content.calls_putting += 1;
                    model.backend.put_world(&server, source, at, on, cancel)
                }) else {
                    break;
                };
                let follow = this.clone();
                cx.spawn(async move |cx| {
                    while told.changed().await.is_ok() {
                        let (done, total) = *told.borrow_and_update();
                        let followed = follow.update(cx, |model, cx| {
                            let put = model.content.puts.iter_mut().find(|put| put.id == id);
                            if let Some(put) = put {
                                (put.done, put.total) = (done, total);
                                cx.notify();
                            }
                        });
                        if followed.is_err() {
                            break;
                        }
                    }
                })
                .detach();
                let put = put.await;
                let ended = this.update(cx, |model, cx| {
                    model.content.calls_putting -= 1;
                    model.content.puts.retain(|put| put.id != id);
                    cx.notify();
                    // Told and logged before the app may end.
                    let name = model.world_put(&server, put, cx);
                    model.check_quit(cx);
                    name
                });
                match ended {
                    Ok(Some(name)) => names.push(name),
                    Ok(None) => {}
                    Err(_) => break,
                }
            }
            names
        })
    }

    /// Tells what came of putting a world in, and gives its name if it is in.
    fn world_put(
        &mut self,
        server: &str,
        put: mcsm_core::Result<PutWorld>,
        cx: &mut Context<Self>,
    ) -> Option<String> {
        match put {
            Ok(PutWorld { name, as_it_is }) => {
                self.worlds_changed(cx);
                if as_it_is.is_some() {
                    let title = format!("'{name}' 월드를 있는 그대로 넣었습니다");
                    let notice = Notice::new(
                        "네더와 엔드를 옮기지 않았습니다.",
                        "네더와 엔드를 찾지 못할 수 있습니다.",
                    );
                    self.tell(Notification::World, &title, vec![notice], cx);
                }
                Some(name)
            }
            Err(Error::Cancelled) => None,
            Err(error) => {
                tracing::warn!(server = %server, kind = kind_of(&error), "cannot put a world in");
                self.tell_world(server, "월드를 넣지 못했습니다", explain(&error), cx);
                None
            }
        }
    }

    /// Has the server open the world `name` from now on, and gives what became
    /// of it.
    pub(crate) fn use_world(
        &mut self,
        server: &str,
        name: &str,
        may_stop: MayStop,
        cx: &mut Context<Self>,
    ) -> Task<WorldUse> {
        if self.quitting() || !self.content.switching.insert(server.to_string()) {
            return Task::ready(WorldUse::Not);
        }
        tracing::info!(server = %server, "another world is asked");
        let backend = self.backend.clone();
        let (of, to) = (server.to_string(), name.to_string());
        let work = move || backend.use_world(&of, &to, may_stop);
        let wanted = Wanted::World(server.to_string(), name.to_string());
        let used = self.with_rights(wanted, work, cx);
        let origin = self.page_in_front();
        let server = server.to_string();
        cx.notify();
        let work = cx.spawn(async move |this, cx| {
            let (used, _press) = used.await;
            this.update(cx, |model, cx| {
                model.content.switching.remove(&server);
                // Also the folders of data packs follow the world.
                model.worlds_changed(cx);
                match used {
                    Ok(()) => WorldUse::Used,
                    Err(Error::Cancelled) => WorldUse::Not,
                    Err(error) if model.is_of_another_run(&server, &error, may_stop) => {
                        let tell = move |model: &mut Self, cx: &mut Context<Self>| {
                            model.tell_world_not_used(&server, &error, cx);
                        };
                        WorldUse::Refused(model.refused(origin, tell, cx))
                    }
                    Err(error) => {
                        model.tell_world_not_used(&server, &error, cx);
                        WorldUse::Not
                    }
                }
            })
            .unwrap_or(WorldUse::Not)
        });
        to_its_end(work, cx)
    }

    fn tell_world_not_used(&mut self, server: &str, error: &Error, cx: &mut Context<Self>) {
        tracing::warn!(server = %server, kind = kind_of(error), "cannot change the world");
        self.tell_world(server, "월드를 바꾸지 못했습니다", explain(error), cx);
    }

    /// Moves a world of a server to the Recycle Bin. Whether it is gone.
    pub(crate) fn trash_world(
        &mut self,
        server: &str,
        world: World,
        cx: &mut Context<Self>,
    ) -> Task<bool> {
        if self.quitting() {
            return Task::ready(false);
        }
        let trashed = self.backend.trash_world(server, world);
        let server = server.to_string();
        cx.spawn(async move |this, cx| {
            let trashed = trashed.await;
            this.update(cx, |model, cx| {
                model.worlds_changed(cx);
                let Err(error) = trashed else {
                    return true;
                };
                tracing::warn!(server = %server, kind = kind_of(&error), "cannot delete a world");
                // There is no deleting for good of a world here.
                let notice = match error {
                    Error::NoRecycleBin { .. } => Notice::new(
                        "이 드라이브에는 휴지통이 없습니다.",
                        "탐색기로 열어 직접 지우세요.",
                    ),
                    error => explain(&error),
                };
                model.tell_world(&server, "월드를 삭제하지 못했습니다", notice, cx);
                false
            })
            .unwrap_or(false)
        })
    }

    /// The page of contents reads anew.
    fn worlds_changed(&mut self, cx: &mut Context<Self>) {
        self.content.changes += 1;
        cx.notify();
    }

    /// Tells what did not work with a world, by the name of its server if
    /// another one is in front by now.
    fn tell_world(&mut self, server: &str, title: &str, notice: Notice, cx: &mut Context<Self>) {
        let title = match self.selected.as_deref() == Some(server) {
            true => title.to_string(),
            false => format!("'{}'에서 {title}", self.name_of(server)),
        };
        self.tell(Notification::World, &title, vec![notice], cx);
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
        let dropped = self.holding_for_contents(dropped, cx);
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
        let (backend, of, back) = (self.backend.clone(), id.clone(), change.clone());
        let work = move || backend.take_back_content(&of, back.clone());
        let taken = self.change_contents(&id, work, cx);
        cx.spawn(async move |this, cx| {
            let (taken, _press) = taken.await;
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
                    // Pressed while Windows was asked about something else.
                    Err(Error::Cancelled) => {}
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
        Why::Needed => "다른 것에 필요합니다.",
        Why::NoRecycleBin => "이 드라이브에는 휴지통이 없습니다.",
        Why::NotTakenOut => "빼지 못했습니다. 다시 시도하세요.",
        Why::Elsewhere => "월드나 코어가 바뀌었습니다.",
    }
}
