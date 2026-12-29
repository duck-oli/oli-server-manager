//! Rights for a folder the user chose, where only an administrator may write:
//! the one way of every press that the core answers so. Windows is asked at
//! once, for that one folder, and the same work is done once more. A folder that
//! still takes rights then is not asked about again. Nothing that runs by itself
//! comes here: it says what failed, and the notice of a failed backup has a
//! button. The path of the folder goes to no log.

use std::{future::Future, path::PathBuf};

use gpui_kit::{Context, Task};
use mcsm_core::{
    Error, Result, import::ImportRequest, install::InstallRequest, packs::PackRequest,
    places::Kind, rights::Use,
};
use tokio::sync::oneshot;

use super::{AppModel, Page, pack_form::Chosen};
use crate::{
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
    /// A job that failed is tried once more.
    Retry(u64),
}

#[derive(Default)]
pub(super) struct RightsState {
    /// The press Windows is asked about. One at a time.
    asking: Option<Wanted>,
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

    /// Whether Windows is asked for the start of this server.
    pub(super) fn asks_start(&self, id: &str) -> bool {
        matches!(&self.rights.asking, Some(Wanted::Start(of)) if of == id)
    }

    /// Has `work` done, and where it takes rights for a folder, has Windows
    /// asked for them and does it once more: see [`Self::allowed_then`].
    ///
    /// The work goes on to its end also if the returned task is dropped, as
    /// with a page that is left or a window that is closed.
    pub(crate) fn with_rights<T, F>(
        &mut self,
        wanted: Wanted,
        work: impl Fn() -> F + 'static,
        cx: &mut Context<Self>,
    ) -> Task<Result<T>>
    where
        T: 'static,
        F: Future<Output = Result<T>> + 'static,
    {
        let (answer, answered) = oneshot::channel();
        cx.spawn(async move |this, cx| {
            let done = match work().await {
                Err(Error::NeedsRights { folder, what }) => {
                    let allowed = this.update(cx, |model, cx| {
                        model.allowed_then(wanted, folder, what, work, cx)
                    });
                    match allowed {
                        Ok(allowed) => allowed.await,
                        Err(_) => Err(Error::Cancelled),
                    }
                }
                done => done,
            };
            let _ = answer.send(done);
        })
        .detach();
        cx.spawn(async move |_, _| answered.await.unwrap_or(Err(Error::Cancelled)))
    }

    /// Has Windows asked for `folder`, in front of the window of the app, and
    /// then does `work` once. `Error::RightsNotTaken` if it takes rights still:
    /// Windows is not asked a second time.
    ///
    /// `Error::Cancelled`, and nothing is done, for a press while Windows is
    /// asked about another one, and once the app is to end.
    pub(crate) fn allowed_then<T, F>(
        &mut self,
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
        })
        .detach();
        cx.spawn(async move |_, _| answered.await.unwrap_or(Err(Error::Cancelled)))
    }

    /// For a work that becomes a job among the downloads: `folder` is asked
    /// about before any is made. `then` gets `Ok` once it can be written to,
    /// and else what to say of it.
    pub(crate) fn once_writable(
        &mut self,
        wanted: Wanted,
        folder: Option<PathBuf>,
        what: Use,
        then: impl FnOnce(&mut AppModel, std::result::Result<(), Notice>, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) {
        // Unread settings name no folder: the job says what is wrong then.
        let Some(folder) = folder else {
            then(self, Ok(()), cx);
            return;
        };
        let backend = self.backend.clone();
        let work = move || backend.check_folder_rights(folder.clone(), what);
        let checked = self.with_rights(wanted, work, cx);
        cx.spawn(async move |this, cx| {
            let checked = checked.await;
            let _ = this.update(cx, |model, cx| {
                if model.quitting() || matches!(checked, Err(Error::Cancelled)) {
                    return;
                }
                then(model, checked.map_err(|error| explain(&error)), cx);
                cx.notify();
            });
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
        let then = move |model: &mut AppModel, checked, cx: &mut Context<AppModel>| match checked {
            Ok(()) => {
                let job = model
                    .add
                    .update(cx, |form, cx| form.install(request, draft, cx));
                model.watch_new(job, cx);
            }
            Err(notice) => model.add.update(cx, |form, cx| {
                form.set_refused(Mode::New, Some(notice), cx);
            }),
        };
        self.once_writable(Wanted::NewServer, folder, Use::Servers, then, cx);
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
        let then = move |model: &mut AppModel, checked, cx: &mut Context<AppModel>| match checked {
            Ok(()) => {
                let job = model
                    .add
                    .update(cx, |form, cx| form.add(request, draft, cx));
                model.watch_new(job, cx);
            }
            Err(notice) => model.add.update(cx, |form, cx| {
                form.set_refused(Mode::Existing, Some(notice), cx);
            }),
        };
        self.once_writable(Wanted::Import, folder, Use::Import, then, cx);
    }

    /// [다시 추가] of a folder that keeps what it was added with.
    pub(crate) fn relist_folder(&mut self, cx: &mut Context<Self>) {
        let asked = self.add.update(cx, |form, cx| form.begin_relist(cx));
        let Some((dir, seen, looked)) = asked else {
            return;
        };
        let (backend, of) = (self.backend.clone(), dir.clone());
        let work = move || backend.relist(of.clone(), seen.clone());
        let listed = self.with_rights(Wanted::Relist, work, cx);
        let form = self.add.clone();
        cx.spawn(async move |_, cx| {
            let listed = listed.await;
            form.update(cx, |form, cx| form.relisted(looked, dir, listed, cx));
        })
        .detach();
    }

    /// [서버 만들기] of a modpack, once the user agreed to the EULA.
    pub(crate) fn make_pack_server(
        &mut self,
        request: PackRequest,
        draft: Chosen,
        cx: &mut Context<Self>,
    ) {
        self.pack_form
            .update(cx, |form, cx| form.set_refused(None, cx));
        let folder = self.servers_folder(request.parent_dir.as_ref());
        let then = move |model: &mut AppModel, checked, cx: &mut Context<AppModel>| match checked {
            Ok(()) => {
                let job = model
                    .pack_form
                    .update(cx, |form, _| form.make(request, draft));
                model.watch_new(job, cx);
            }
            Err(notice) => model.pack_form.update(cx, |form, cx| {
                form.set_refused(Some(notice), cx);
            }),
        };
        self.once_writable(Wanted::PackServer, folder, Use::Servers, then, cx);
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
