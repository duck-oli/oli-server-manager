//! Rights for a folder the user chose, where only an administrator may write:
//! the one way of every press that the core answers so. Windows is asked at
//! once, for that one folder, and the same work is done once more. A folder that
//! still takes rights then is not asked about again. Nothing that runs by itself
//! comes here: it says what failed, and the notice of a failed backup has a
//! button. The path of the folder goes to no log.
//!
//! A press is one thing from its beginning until what came of it is in the
//! model: [`Press`] goes with whatever sees to it, and the close of the window
//! waits for it. Only a press that no prompt has come up beside brings one up:
//! else it ends quietly, and the user presses again.

use std::{fmt::Debug, future::Future, path::PathBuf, rc::Rc};

use gpui_kit::{App, Context, Task};
use mcsm_core::{
    Error, Result,
    import::ImportRequest,
    install::InstallRequest,
    packs::PackRequest,
    places::Kind,
    rights::{Need, Use},
};
use tokio::sync::oneshot;

use super::{AppModel, Page, pack_form::Chosen};
use crate::{
    backend::ParentFolder,
    messages::{Notice, explain},
    pages::add_server::{Existing, Mode, NewServer},
    win,
};

/// What the ring on a button says while Windows is asked for its press.
pub(crate) const WAITS: &str = "관리자 권한 확인 중";

/// The press that Windows is asked about, so that its button turns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Wanted {
    /// [서버 만들기] of a new server.
    NewServer,
    /// [서버 만들기] of a modpack.
    PackServer,
    /// A copy of this server.
    Copy(String),
    Import,
    /// [다시 추가].
    Relist,
    /// The folder new servers are made in.
    ServersDir,
    /// Java or the cache is moved.
    Place(Kind),
    /// The folder of the backups of a server.
    BackupPlan(String),
    /// [지금 백업] of a server.
    BackUp(String),
    /// [권한 허용] of the notice of a failed backup.
    BackupAgain(String),
    /// The server, and the world it is to open.
    World(String, String),
    /// The core of a server.
    Core(String),
    /// The contents of a server.
    Content(String),
    /// The modpack of a server.
    Pack(String),
    Start(String),
    Restart(String),
    /// A job that failed is tried once more.
    Retry(u64),
}

#[derive(Default)]
pub(super) struct RightsState {
    /// The press Windows is asked about. One at a time.
    asking: Option<Wanted>,
    /// How often Windows was asked.
    asked: u64,
    /// The presses that are on their way.
    presses: usize,
    /// What is pressed for and has no result yet: two presses of the same are
    /// one.
    becoming: Vec<(Wanted, String)>,
    /// The window was closed while a press was on its way, with this number
    /// among the questions. What the close does is done once all are through.
    closed: Option<u64>,
    /// How many folders were picked for new servers.
    picks: u64,
}

/// A press of the user that is on its way. Every task that sees to it holds
/// one, and it is over once the last of them has let go.
#[derive(Debug, Clone)]
pub(crate) struct Press {
    pub(super) seen: Seen,
    /// Nothing is sent over it: that it is dropped is what is heard.
    _on_its_way: Rc<oneshot::Sender<()>>,
}

/// What was so when a press was made, by which it is told whether it may still
/// bring up the prompt of Windows.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Seen {
    asked: u64,
    /// Windows was asked about another one then.
    meanwhile: bool,
}

/// Whether an error says something of the rights for a folder, and of nothing
/// else.
pub(crate) fn is_of_rights(error: &Error) -> bool {
    matches!(
        error,
        Error::NeedsRights { .. }
            | Error::NoRights(_)
            | Error::RightsDeclined
            | Error::RightsNotTaken
            | Error::RightsNotPutBack
    )
}

impl AppModel {
    /// Whether Windows is asked for what this press wants done.
    pub(crate) fn asks_rights(&self, wanted: &Wanted) -> bool {
        self.rights.asking.as_ref() == Some(wanted)
    }

    /// Whether Windows is asked for rights right now, for whatever press.
    pub(super) fn asking_for_rights(&self) -> bool {
        self.rights.asking.is_some()
    }

    /// Whether Windows is asked for the start of this server, which counts as
    /// no start as long as that goes on.
    pub(super) fn asks_start(&self, id: &str) -> bool {
        matches!(&self.rights.asking, Some(Wanted::Start(of) | Wanted::Restart(of)) if of == id)
    }

    pub(super) fn seen(&self) -> Seen {
        Seen {
            asked: self.rights.asked,
            meanwhile: self.rights.asking.is_some(),
        }
    }

    /// A press that is made now.
    pub(crate) fn press(&mut self, cx: &mut Context<Self>) -> Press {
        let seen = self.seen();
        self.press_since(seen, cx)
    }

    /// A press that was made when that was `seen`, and is waited for from now
    /// on.
    pub(super) fn press_since(&mut self, seen: Seen, cx: &mut Context<Self>) -> Press {
        let (on_its_way, over) = oneshot::channel::<()>();
        self.rights.presses += 1;
        cx.spawn(async move |this, cx| {
            let _ = over.await;
            let _ = this.update(cx, |model, cx| model.press_over(cx));
        })
        .detach();
        Press {
            seen,
            _on_its_way: Rc::new(on_its_way),
        }
    }

    /// Whether this press may have Windows asked: not once a prompt has come up
    /// beside it, and not once the app is to end.
    pub(crate) fn may_ask(&self, seen: Seen) -> bool {
        !self.quitting() && !seen.meanwhile && seen.asked == self.rights.asked
    }

    /// Whether a press is on its way.
    pub(super) fn presses_on_their_way(&self) -> bool {
        self.rights.presses > 0
    }

    fn press_over(&mut self, cx: &mut Context<Self>) {
        self.rights.presses -= 1;
        if self.presses_on_their_way() {
            return;
        }
        match self.rights.closed.take() {
            Some(at) => self.close_again(at, cx),
            None => self.check_quit(cx),
        }
    }

    /// The window was closed, and the app stays for the presses on their way.
    pub(super) fn close_waits(&mut self) {
        self.rights.closed = Some(self.number());
    }

    /// The user is back: the close that waited is off.
    pub(super) fn close_is_off(&mut self) {
        if self.rights.closed.take().is_some() && !self.quitting() {
            self.backend.end_waits(false);
        }
    }

    /// Notes that `pressed` is on its way. `false` if it is already, and the
    /// press is nothing.
    pub(super) fn is_first_press(&mut self, pressed: &(Wanted, String)) -> bool {
        let first = !self.rights.becoming.contains(pressed);
        if first {
            self.rights.becoming.push(pressed.clone());
        }
        first
    }

    pub(super) fn press_answered(&mut self, pressed: &(Wanted, String)) {
        self.rights.becoming.retain(|one| one != pressed);
    }

    /// Has `work` done, and where it takes rights for a folder, has Windows
    /// asked for them and does it once more: see [`Self::allowed_then`].
    ///
    /// The work goes on to its end also if the returned task is dropped, as
    /// with a page that is left or a window that is closed. With its answer
    /// comes the press, to be held until that is in the model.
    pub(crate) fn with_rights<T, F>(
        &mut self,
        wanted: Wanted,
        work: impl Fn() -> F + 'static,
        cx: &mut Context<Self>,
    ) -> Task<(Result<T>, Press)>
    where
        T: 'static,
        F: Future<Output = Result<T>> + 'static,
    {
        let press = self.press(cx);
        self.with_rights_of(press, wanted, |_, _| true, work, cx)
    }

    /// [`Self::with_rights`] for a press that was made before, or for what the
    /// user can choose anew meanwhile: `still` says whether what was pressed
    /// for is still what is chosen. No prompt comes up for another.
    pub(crate) fn with_rights_of<T, F>(
        &mut self,
        press: Press,
        wanted: Wanted,
        still: impl Fn(&AppModel, &App) -> bool + 'static,
        work: impl Fn() -> F + 'static,
        cx: &mut Context<Self>,
    ) -> Task<(Result<T>, Press)>
    where
        T: 'static,
        F: Future<Output = Result<T>> + 'static,
    {
        let (answer, answered) = oneshot::channel();
        let theirs = press.clone();
        cx.spawn(async move |this, cx| {
            let done = match work().await {
                Err(Error::NeedsRights { folder, what }) => {
                    let allowed = this.update(cx, |model, cx| {
                        if model.may_ask(theirs.seen) && still(model, cx) {
                            let press = Some(theirs.clone());
                            model.allowed_then(press, wanted, folder, what, work, cx)
                        } else {
                            Task::ready(Err(Error::Cancelled))
                        }
                    });
                    match allowed {
                        Ok(allowed) => allowed.await,
                        Err(_) => Err(Error::Cancelled),
                    }
                }
                done => done,
            };
            let _ = answer.send(done);
            drop(theirs);
        })
        .detach();
        cx.spawn(async move |_, _| {
            let done = answered.await.unwrap_or(Err(Error::Cancelled));
            (done, press)
        })
    }

    /// Has Windows asked for `folder`, in front of the window of the app, and
    /// then does `work` once. `Error::RightsNotTaken` if it takes rights still:
    /// Windows is not asked a second time.
    ///
    /// The `press` is held until all of that is over, if the caller does not hold it
    /// itself for as long as it waits.
    ///
    /// `Error::Cancelled`, and nothing is done, for a press while Windows is
    /// asked about another one, and once the app is to end.
    pub(crate) fn allowed_then<T, F>(
        &mut self,
        press: Option<Press>,
        wanted: Wanted,
        folder: PathBuf,
        what: Use,
        work: impl Fn() -> F + 'static,
        cx: &mut Context<Self>,
    ) -> Task<Result<T>>
    where
        T: 'static,
        F: Future<Output = Result<T>> + 'static,
    {
        if self.quitting() || self.rights.asking.is_some() {
            return Task::ready(Err(Error::Cancelled));
        }
        tracing::info!(?what, "Windows is asked for a folder");
        self.rights.asking = Some(wanted);
        self.rights.asked += 1;
        cx.notify();
        let allowed = self.backend.allow_folder(folder, what, win::own_window());
        let (answer, answered) = oneshot::channel();
        cx.spawn(async move |this, cx| {
            let allowed = allowed.await;
            let goes_on = this.update(cx, |model, cx| {
                model.rights.asking = None;
                cx.notify();
                !model.quitting()
            });
            let done = match allowed {
                Ok(()) if goes_on.unwrap_or(false) => match work().await {
                    Err(Error::NeedsRights { .. }) => Err(Error::RightsNotTaken),
                    done => done,
                },
                Ok(()) => Err(Error::Cancelled),
                Err(error) => Err(error),
            };
            let _ = answer.send(done);
            drop(press);
        })
        .detach();
        cx.spawn(async move |_, _| answered.await.unwrap_or(Err(Error::Cancelled)))
    }

    /// For a work that becomes a job among the downloads: `folder` is asked
    /// about before any is made. `pressed` is what for, and what was asked
    /// for: a second press of the same while that goes on is nothing.
    ///
    /// `then` gets `Ok` once the folder can be written to, and else what to say
    /// of it, and whether what was pressed for is `still` what is chosen. What
    /// is wrong with a choice that was left is not said.
    pub(crate) fn once_writable(
        &mut self,
        pressed: (Wanted, &dyn Debug),
        folder: Option<PathBuf>,
        what: Use,
        still: impl Fn(&AppModel, &App) -> bool + Clone + 'static,
        then: impl FnOnce(&mut AppModel, std::result::Result<(), Notice>, bool, &mut Context<Self>)
        + 'static,
        cx: &mut Context<Self>,
    ) {
        // Unread settings name no folder: the job says what is wrong then.
        let Some(folder) = folder else {
            then(self, Ok(()), true, cx);
            return;
        };
        let (wanted, asked) = pressed;
        let key = (wanted.clone(), format!("{asked:?}"));
        if !self.is_first_press(&key) {
            return;
        }
        let backend = self.backend.clone();
        let work = move || backend.check_folder_rights(folder.clone(), what);
        let press = self.press(cx);
        let checked = self.with_rights_of(press, wanted, still.clone(), work, cx);
        cx.spawn(async move |this, cx| {
            // The press is held until the job is there.
            let (checked, _press) = checked.await;
            let _ = this.update(cx, |model, cx| {
                model.press_answered(&key);
                if !model.quitting() && !matches!(checked, Err(Error::Cancelled)) {
                    let current = still(model, cx);
                    let checked = checked.map_err(|error| explain(&error));
                    if current || checked.is_ok() {
                        then(model, checked, current, cx);
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    /// A folder that was picked for new servers: it is taken if it can be
    /// written to, and where that takes rights Windows is asked first. Also
    /// with the page gone by then.
    ///
    /// `told` gets what is known of the folder, and why Windows did not give
    /// it, before it is taken. It is not called if nothing is to be said:
    /// another was picked since, or the press ended quietly.
    pub(crate) fn pick_servers_dir(
        &mut self,
        dir: PathBuf,
        told: impl FnOnce(ParentFolder, Option<Notice>, &mut App) + 'static,
        cx: &mut Context<Self>,
    ) {
        self.rights.picks += 1;
        let pick = self.rights.picks;
        let press = self.press(cx);
        let backend = self.backend.clone();
        cx.spawn(async move |this, cx| {
            let mut is = backend.check_parent(dir.clone()).await;
            let mut refused = None;
            let mut quiet = false;
            if !is.own && !is.writable && is.rights == Need::Rights {
                let (of, asks) = (dir.clone(), backend.clone());
                let work = move || asks.check_folder_rights(of.clone(), Use::Servers);
                let still = move |model: &AppModel, _: &App| model.rights.picks == pick;
                let allowed = this.update(cx, |model, cx| {
                    let press = press.clone();
                    model.with_rights_of(press, Wanted::ServersDir, still, work, cx)
                });
                let allowed = match allowed {
                    Ok(allowed) => allowed.await.0,
                    Err(_) => Err(Error::Cancelled),
                };
                match allowed {
                    // Looked at again: it can be written to now.
                    Ok(()) => is = backend.check_parent(dir.clone()).await,
                    Err(Error::Cancelled) => quiet = true,
                    Err(error) => refused = Some(explain(&error)),
                }
            }
            let _ = this.update(cx, |model, cx| {
                // The last choice wins, whichever is looked at first.
                if !quiet && model.rights.picks == pick {
                    let taken = refused.is_none() && !is.own && is.writable;
                    told(is, refused, cx);
                    if taken {
                        model.change_settings(move |settings| settings.servers_dir = dir, cx);
                    }
                }
            });
            drop(press);
        })
        .detach();
    }

    /// [서버 만들기] of a new server, once the user agreed to the EULA.
    pub(crate) fn make_server(
        &mut self,
        request: InstallRequest,
        draft: NewServer,
        cx: &mut Context<Self>,
    ) {
        self.add
            .update(cx, |form, cx| form.set_refused(Mode::New, None, cx));
        let folder = self.servers_folder(request.parent_dir.as_ref());
        let asked = format!("{request:?}");
        let still = self.still_drafted(Mode::New, cx);
        let then =
            move |model: &mut AppModel, checked, current, cx: &mut Context<AppModel>| match checked
            {
                Ok(()) => {
                    let job = model
                        .add
                        .update(cx, |form, cx| form.install(request, draft, cx));
                    if current {
                        model.watch_new(job, cx);
                    }
                }
                Err(notice) => model.add.update(cx, |form, cx| {
                    form.set_refused(Mode::New, Some(notice), cx);
                }),
            };
        let pressed = (Wanted::NewServer, &asked as &dyn Debug);
        self.once_writable(pressed, folder, Use::Servers, still, then, cx);
    }

    /// [서버 추가] of a folder, once the EULA is seen to.
    pub(crate) fn add_folder(
        &mut self,
        request: ImportRequest,
        draft: Existing,
        cx: &mut Context<Self>,
    ) {
        self.add
            .update(cx, |form, cx| form.set_refused(Mode::Existing, None, cx));
        let folder = Some(request.dir.clone());
        let asked = format!("{request:?}");
        let still = self.still_drafted(Mode::Existing, cx);
        let then =
            move |model: &mut AppModel, checked, current, cx: &mut Context<AppModel>| match checked
            {
                Ok(()) => {
                    let job = model
                        .add
                        .update(cx, |form, cx| form.add(request, draft, cx));
                    if current {
                        model.watch_new(job, cx);
                    }
                }
                Err(notice) => model.add.update(cx, |form, cx| {
                    form.set_refused(Mode::Existing, Some(notice), cx);
                }),
            };
        let pressed = (Wanted::Import, &asked as &dyn Debug);
        self.once_writable(pressed, folder, Use::Import, still, then, cx);
    }

    /// [다시 추가] of a folder that keeps what it was added with.
    pub(crate) fn relist_folder(&mut self, cx: &mut Context<Self>) {
        let asked = self.add.update(cx, |form, cx| form.begin_relist(cx));
        let Some((dir, seen, looked)) = asked else {
            return;
        };
        let (backend, of) = (self.backend.clone(), dir.clone());
        let work = move || backend.relist(of.clone(), seen.clone());
        let still = self.still_drafted(Mode::Existing, cx);
        let press = self.press(cx);
        let listed = self.with_rights_of(press, Wanted::Relist, still, work, cx);
        let form = self.add.clone();
        cx.spawn(async move |_, cx| {
            let (listed, _press) = listed.await;
            form.update(cx, |form, cx| form.relisted(looked, dir, listed, cx));
        })
        .detach();
    }

    /// Tells whether the draft of `mode` that is there now is still what the
    /// user has in front: its way of adding, and what was chosen in it.
    fn still_drafted(
        &self,
        mode: Mode,
        cx: &App,
    ) -> impl Fn(&AppModel, &App) -> bool + Clone + 'static + use<> {
        let choice = self.add.read(cx).choice(mode);
        move |model, cx| {
            let form = model.add.read(cx);
            let front = !model.pack_form.read(cx).is_front() && form.mode == mode;
            front && form.choice(mode) == choice
        }
    }

    /// [서버 만들기] of a modpack, once the user agreed to the EULA.
    pub(crate) fn make_pack_server(
        &mut self,
        mut request: PackRequest,
        draft: Chosen,
        cx: &mut Context<Self>,
    ) {
        self.pack_form
            .update(cx, |form, cx| form.set_refused(None, cx));
        let folder = self.servers_folder(request.parent_dir.as_ref());
        // It goes where was asked about, whatever the settings are by then.
        request.parent_dir = folder.clone();
        let asked = format!("{request:?}");
        let choice = self.pack_form.read(cx).asked();
        let still = move |model: &AppModel, cx: &App| model.pack_form.read(cx).asked() == choice;
        let then =
            move |model: &mut AppModel, checked, current, cx: &mut Context<AppModel>| match checked
            {
                Ok(()) => {
                    let job = model
                        .pack_form
                        .update(cx, |form, _| form.make(request, draft));
                    if current {
                        model.watch_new(job, cx);
                    }
                }
                Err(notice) => model.pack_form.update(cx, |form, cx| {
                    form.set_refused(Some(notice), cx);
                }),
            };
        let pressed = (Wanted::PackServer, &asked as &dyn Debug);
        self.once_writable(pressed, folder, Use::Servers, still, then, cx);
    }

    /// [서버 만들기] of what the form holds, without the window of the EULA:
    /// for `--demo rights-*`, where Windows stands before the server.
    pub fn make_demo_server(&mut self, cx: &mut Context<Self>) {
        let request = self.add.read(cx).new_server_view(None, None).request;
        if let Some((request, draft)) = request {
            self.make_server(request, draft, cx);
        }
    }

    /// Shows how a job that was just begun is getting on, if the user is still
    /// on the page it was asked on.
    fn watch_new(&mut self, job: u64, cx: &mut Context<Self>) {
        if self.page == Page::AddServer && self.watching.is_none() {
            self.watch_job(job, cx);
        }
    }

    /// The folder new servers are made in: `chosen` for this one, else that of
    /// the settings.
    pub(crate) fn servers_folder(&self, chosen: Option<&PathBuf>) -> Option<PathBuf> {
        let settings = || self.settings().map(|settings| settings.servers_dir.clone());
        chosen.cloned().or_else(settings)
    }
}
