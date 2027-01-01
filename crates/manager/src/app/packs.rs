//! The modpacks of the listed servers, between the screens and the backend:
//! what is known and done of the pack of each. It lives as long as the app, so
//! that nothing is lost when a page is left. What is chosen for a server that
//! is yet to be made is in [`super::pack_form`].

use std::{
    cell::Cell,
    collections::{HashMap, VecDeque},
    rc::Rc,
    time::{Duration, Instant},
};

use gpui_kit::{AnyWindowHandle, App, AsyncApp, Context, Entity, Task, WeakEntity};
use mcsm_core::{
    Error,
    backup::{MayStop, Work},
    content::{
        ChangeId,
        modrinth::{Query, Sort, Version, What},
    },
    core_change::Concern,
    jobs::JobState,
    packs::{CanUpdate, Leave, PackAbout, PackChanged, PackUndo, Source},
};
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

use super::{AppModel, Narrow, Page, Question, Wanted, content::WHILE_STARTING};
use crate::{
    backend::Fut,
    messages::{Notice, explain, kind_of},
    pages::{object, settings::unheld},
    stops::{Origin, Refused, Stands, is_answered},
};

/// A pack is asked about no more often than this, unless it became another.
const ASK_NEWER_EVERY: Duration = Duration::from_secs(5 * 60);

/// A server, the version it had when it was asked about, and the question.
type AskedNewer = (
    String,
    Option<String>,
    Fut<mcsm_core::Result<Option<Version>>>,
);

/// What the user asked to have done with the pack of a server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PackChange {
    /// It is exchanged for this version.
    Update(Version),
    /// The last update is taken back.
    Undo(PackUndo),
}

impl PackChange {
    fn failed(&self) -> &'static str {
        match self {
            PackChange::Update(_) => "업데이트하지 못했습니다",
            PackChange::Undo(_) => "되돌리지 못했습니다",
        }
    }
}

/// How many changes of the contents wait, or 0 where the core alone knows of it,
/// and the last of them.
pub(crate) type Waits = (usize, Option<ChangeId>);

/// A question about the pack of a server that the page of contents is to ask.
pub(crate) struct AskPack {
    pub(crate) server: String,
    pub(crate) change: PackChange,
    /// What of the changes that wait the user has said may go with it.
    pub(crate) gives_up: Option<ChangeId>,
    /// What waits and may not be given up by what the user said: that is asked
    /// about in place of the change. With the leave that the yes gave, which
    /// says nothing of a later run.
    pub(crate) waits: Option<(Waits, MayStop)>,
    /// The yes before this was refused: then it is asked where that was given,
    /// at once or not at all.
    pub(crate) refused: Option<Refused>,
}

/// What `--demo` shows of the modpacks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PackDemo {
    /// "모드팩" of the page for adding a server.
    Find,
    /// The first pack that is found is chosen there.
    Form,
    /// CurseForge is waited at there for what is downloaded.
    Web,
    /// What is in the pack of a server is listed.
    Open,
    /// The question of its update is up.
    Update,
    /// It was updated, and the window of what was replaced is up.
    Settings,
    /// The window of all that updates kept is up.
    Kept,
}

/// What the question of an update hears by that it is to go, until the look has an answer
/// for it.
type Quiet = Rc<Cell<Option<oneshot::Sender<Option<Waits>>>>>;

/// What is known of the pack of one server.
#[derive(Default)]
pub(crate) struct ServerPack {
    /// `None` for a server that was made of no pack, and before it is read.
    pub(crate) about: Option<PackAbout>,
    /// The newer version Modrinth has.
    pub(crate) newer: Option<Version>,
    pub(crate) undo: Option<PackUndo>,
    /// The files of the user's own that updates set aside: the pack that was
    /// left, then the place.
    pub(crate) kept: Vec<String>,
    /// Those of them that the last update set aside.
    pub(crate) kept_last: Vec<String>,
    /// What is to be said before it is updated to the version of this id.
    pub(crate) can: Option<(String, CanPack)>,
    /// The look that tells it: given up when this is let go of.
    looking: Option<gpui_kit::Task<()>>,
    /// Has the question of that look go.
    quiet: Quiet,
    /// The number of that look: only the question that began the latest one may
    /// go by what it gives.
    look: u64,
    /// What the last update changed that the user has not looked at.
    pub(crate) changed: Option<PackChanged>,
    /// It is being updated or taken back.
    pub(crate) busy: bool,
    /// The number of the latest reading: an answer to an earlier one is dropped.
    asked: u64,
    /// When a newer version of it was last asked for.
    asked_newer: Option<Instant>,
}

/// What a look at a version of a pack said, before the server is updated to it.
pub(crate) enum CanPack {
    Asking,
    No(Notice),
    Yes {
        concerns: Vec<Concern>,
        may_exceed: bool,
    },
}

/// A kept file the files page is to show.
pub(crate) struct KeptAt {
    /// It is asked anew with each number.
    pub(crate) number: u64,
    pub(crate) server: String,
    pub(crate) name: String,
}

/// What came of asking whether what waits may go.
pub(super) enum GivesUp {
    Yes(Option<ChangeId>),
    No,
    /// The user is at something else by now.
    NotAsked,
}

/// A [`Question::ContentGoes`] that is not answered.
struct Goes {
    says: oneshot::Sender<bool>,
    stands: Stands,
    /// The window in which it was asked for.
    window: Option<AnyWindowHandle>,
}

#[derive(Default)]
pub(super) struct PackState {
    /// Who waits for the answer to a [`Question::ContentGoes`], by its number.
    goes: HashMap<u64, Goes>,
    servers: HashMap<String, ServerPack>,
    kept_at: Option<KeptAt>,
    wanted: Option<AskPack>,
    /// The server whose kept files are to be asked about anew.
    forget_wanted: Option<String>,
    asked: u64,
    demo: Option<PackDemo>,
    /// The servers whose packs are to be asked about, in that order.
    newer_wanted: VecDeque<String>,
    /// They are being asked about.
    asking_newer: bool,
}

/// Whether something waits that is not what the user said may go.
fn is_other((_, waits): &Waits, leave: &Leave) -> bool {
    waits.is_some() && *waits != leave.gives_up
}

impl AppModel {
    /// Opens what `demo` is of; the page does the rest once it has its lists.
    pub fn show_pack_demo(&mut self, demo: PackDemo, cx: &mut Context<Self>) {
        if demo == PackDemo::Web {
            self.packs.demo = Some(demo);
        } else if !matches!(demo, PackDemo::Find | PackDemo::Form) {
            self.packs.demo = Some(demo);
            self.open(Page::Content, cx);
            return;
        }
        self.open(Page::AddServer, cx);
        let form = self.pack_form.clone();
        form.update(cx, |form, cx| form.set_front(true, cx));
        if demo == PackDemo::Form {
            let query = Query {
                text: String::new(),
                fit: None,
                what: What::Pack {
                    game: None,
                    loaders: Vec::new(),
                },
                with: Vec::new(),
                without: Vec::new(),
                sort: Sort::Relevance,
                offset: 0,
            };
            let found = self.backend.search_content(query);
            cx.spawn(async move |_, cx| {
                let found = found.await.ok();
                if let Some(hit) = found.and_then(|page| page.hits.into_iter().next()) {
                    form.update(cx, |form, cx| {
                        form.choose_found(&hit, Narrow::default(), cx);
                    });
                }
            })
            .detach();
        }
    }

    pub(crate) fn take_pack_demo(&mut self) -> Option<PackDemo> {
        self.packs.demo.take()
    }

    /// Whether `--demo` asks for CurseForge on the page for adding a server.
    pub(crate) fn take_pack_web_demo(&mut self) -> bool {
        let asked = self.packs.demo == Some(PackDemo::Web);
        if asked {
            self.packs.demo = None;
        }
        asked
    }

    pub(crate) fn server_pack(&self, id: &str) -> Option<&ServerPack> {
        self.packs
            .servers
            .get(id)
            .filter(|pack| pack.about.is_some())
    }

    /// Whether the pack of a server has a newer version.
    pub(crate) fn pack_updates(&self, id: &str) -> usize {
        usize::from(
            self.server_pack(id)
                .is_some_and(|pack| pack.newer.is_some()),
        )
    }

    /// Reads what there is to know of the pack of a server, and has a newer
    /// version of it asked for.
    pub(crate) fn read_pack(&mut self, id: &str, cx: &mut Context<Self>) {
        let pack = self.packs.servers.entry(id.to_string()).or_default();
        pack.asked += 1;
        let asked = pack.asked;
        let id = id.to_string();
        let about = self.backend.pack_about(&id);
        let backend = self.backend.clone();
        cx.spawn(async move |this, cx| {
            let about = about.await;
            let of_modrinth = about.as_ref().is_some_and(|about| about.project.is_some());
            let was_made = about.is_some();
            let current = this.update(cx, |model, cx| {
                let pack = model.current_read(&id, asked)?;
                if pack.about != about {
                    // What was told of another version is not of this one.
                    if pack.about.is_some() {
                        pack.newer = None;
                    }
                    pack.asked_newer = None;
                    pack.about = about;
                    cx.notify();
                }
                Some(())
            });
            if !matches!(current, Ok(Some(()))) || !was_made {
                return;
            }
            let (undo, kept) = (backend.pack_undo(&id), backend.kept_files(&id));
            let (undo, kept) = (undo.await, kept.await);
            let _ = this.update(cx, |model, cx| {
                let Some(pack) = model.current_read(&id, asked) else {
                    return;
                };
                pack.undo = undo;
                pack.kept = kept;
                cx.notify();
                if of_modrinth {
                    model.want_newer(&id, cx);
                }
            });
        })
        .detach();
    }

    fn current_read(&mut self, id: &str, asked: u64) -> Option<&mut ServerPack> {
        let pack = self.packs.servers.get_mut(id)?;
        (pack.asked == asked).then_some(pack)
    }

    /// Has Modrinth asked for a newer version of the pack of a server, in its
    /// turn: one server after the other, and none while a server starts.
    fn want_newer(&mut self, id: &str, cx: &mut Context<Self>) {
        let wanted = &mut self.packs.newer_wanted;
        if !wanted.iter().any(|one| one == id) {
            wanted.push_back(id.to_string());
        }
        if std::mem::replace(&mut self.packs.asking_newer, true) {
            return;
        }
        cx.spawn(async move |this, cx| {
            loop {
                let Ok(starting) = this.update(cx, |model, _| model.one_is_starting()) else {
                    return;
                };
                if starting {
                    cx.background_executor().timer(WHILE_STARTING).await;
                    continue;
                }
                let Ok(Some((id, version, newer))) =
                    this.update(cx, |model, cx| model.next_newer(cx))
                else {
                    return;
                };
                let newer = newer.await;
                let told = this.update(cx, |model, cx| {
                    model.took_newer(&id, version, newer, cx);
                });
                if told.is_err() {
                    return;
                }
            }
        })
        .detach();
    }

    /// The next server to ask about, with the version it has and the question.
    /// One that was asked about lately is left out.
    fn next_newer(&mut self, cx: &Context<Self>) -> Option<AskedNewer> {
        let now = cx.background_executor().now();
        while let Some(id) = self.packs.newer_wanted.pop_front() {
            let Some(pack) = self.packs.servers.get_mut(&id) else {
                continue;
            };
            let lately = pack
                .asked_newer
                .is_some_and(|at| now.duration_since(at) < ASK_NEWER_EVERY);
            let Some(about) = pack.about.as_ref().filter(|about| about.project.is_some()) else {
                continue;
            };
            if lately {
                continue;
            }
            let version = about.version.clone();
            pack.asked_newer = Some(now);
            let newer = self.backend.newer_pack(&id);
            return Some((id, version, newer));
        }
        self.packs.asking_newer = false;
        None
    }

    /// An answer about another version than the server has by now is dropped.
    fn took_newer(
        &mut self,
        id: &str,
        version: Option<String>,
        newer: mcsm_core::Result<Option<Version>>,
        cx: &mut Context<Self>,
    ) {
        let Some(pack) = self.packs.servers.get_mut(id) else {
            return;
        };
        if pack
            .about
            .as_ref()
            .is_none_or(|about| about.version != version)
        {
            return;
        }
        match newer {
            Ok(newer) => {
                pack.newer = newer;
                cx.notify();
            }
            Err(error) => tracing::info!(
                server = %id,
                kind = kind_of(&error),
                "cannot look for a newer pack"
            ),
        }
    }

    /// Asks what is to be said before the pack of a server is exchanged for
    /// `to`: the question of the update shows it, and waits for it. What comes
    /// back is heard from if the question is to go: quietly, as the look takes
    /// rights and Windows was asked about something else, or for the question
    /// about what waits by now and was not given up.
    pub(crate) fn ask_can_update(
        &mut self,
        id: &str,
        to: &Version,
        gives_up: Option<ChangeId>,
        cx: &mut Context<Self>,
    ) -> oneshot::Receiver<Option<Waits>> {
        let (quiet, quieted) = oneshot::channel();
        let quiet: Quiet = Rc::new(Cell::new(Some(quiet)));
        let hush = {
            let quiet = quiet.clone();
            move |waits| _ = quiet.take().map(|quiet| quiet.send(waits))
        };
        let press = self.press(cx);
        let Some(pack) = self.packs.servers.get_mut(id) else {
            return quieted;
        };
        let Some(project) = pack.about.as_ref().and_then(|about| about.project.clone()) else {
            return quieted;
        };
        pack.can = Some((to.id.clone(), CanPack::Asking));
        pack.look += 1;
        let source = Source::Modrinth {
            project,
            version: to.clone(),
        };
        let look = self.backend.clone();
        let look = move |id: &str| look.can_update_pack(id, source.clone(), gives_up.clone());
        let asked = look(id);
        let (server, of) = (id.to_string(), to.id.clone());
        let answered = quiet.clone();
        let looking = cx.spawn(async move |this, cx| {
            let id = server;
            // Goes with this, and has the second look end that Windows is asked for.
            let given_up = CancellationToken::new();
            let _gives_up = given_up.clone().drop_guard();
            let mut can = asked.await;
            if let CanUpdate::No(Error::NeedsRights { folder, what }) = &can {
                let (folder, what) = (folder.clone(), *what);
                let Ok(allowed) = this.update(cx, |model, cx| {
                    if !model.may_ask(press.seen) {
                        return Task::ready(Err(Error::Cancelled));
                    }
                    let of = id.clone();
                    // Looked at once more, as the pack was.
                    let work = move || {
                        let given_up = given_up.clone();
                        let asked = (!given_up.is_cancelled()).then(|| look(&of));
                        async move {
                            let asked = asked.ok_or(Error::Cancelled)?;
                            match given_up.run_until_cancelled(asked).await {
                                None => Err(Error::Cancelled),
                                Some(CanUpdate::No(error @ Error::NeedsRights { .. })) => {
                                    Err(error)
                                }
                                Some(can) => Ok(can),
                            }
                        }
                    };
                    // The press stays with this look, and goes with it.
                    model.allowed_then(None, Wanted::Pack(id.clone()), folder, what, work, cx)
                }) else {
                    return;
                };
                can = match allowed.await {
                    // Nothing is said of it, and it may be pressed again.
                    Err(Error::Cancelled) => {
                        let _ = this.update(cx, |model, cx| {
                            if let Some(pack) = model.packs.servers.get_mut(&id) {
                                pack.can = None;
                                cx.notify();
                            }
                        });
                        hush(None);
                        return;
                    }
                    Err(error) => CanUpdate::No(error),
                    Ok(can) => can,
                };
            }
            if matches!(can, CanUpdate::No(Error::ContentWaits(_))) {
                let Ok(waits) = this.update(cx, |model, _| model.backend.content_waits(&id)) else {
                    return;
                };
                hush(Some(waits.await));
                return;
            }
            let can = match can {
                CanUpdate::No(error) => CanPack::No(explain(&error)),
                CanUpdate::Yes {
                    concerns,
                    may_exceed,
                } => CanPack::Yes {
                    concerns,
                    may_exceed,
                },
            };
            let _ = this.update(cx, |model, cx| {
                // Not for a version that was asked about since.
                let pack = model.packs.servers.get_mut(&id);
                if let Some((asked, answer)) = pack.and_then(|pack| pack.can.as_mut())
                    && *asked == of
                {
                    *answer = can;
                    cx.notify();
                }
            });
            // It has its answer.
            drop(answered.take());
            drop(press);
        });
        if let Some(pack) = self.packs.servers.get_mut(id) {
            pack.looking = Some(looking);
            pack.quiet = quiet;
        }
        quieted
    }

    /// The question of an update was closed without an answer: the look at
    /// the pack is given up, and nothing of it is agreed to.
    pub(crate) fn forget_can_update(&mut self, id: &str) {
        if let Some(pack) = self.packs.servers.get_mut(id) {
            pack.can = None;
            pack.looking = None;
            pack.quiet.take();
            pack.look += 1;
        }
    }

    /// Which look [`Self::ask_can_update`] began last, unless its question is
    /// gone.
    pub(crate) fn pack_look(&self, id: &str) -> Option<u64> {
        self.packs.servers.get(id).map(|pack| pack.look)
    }

    /// [`Self::forget_can_update`] of every pack that is still looked at, for the end of
    /// the app: it waits for no look that nobody has agreed to anything by yet. Their
    /// questions go too, as a window that is only made small can come back.
    pub(super) fn forget_pack_looks(&mut self) {
        for pack in self.packs.servers.values_mut() {
            if matches!(pack.can, Some((_, CanPack::Asking))) {
                pack.can = None;
                pack.looking = None;
                let _ = pack.quiet.take().map(|quiet| quiet.send(None));
            }
        }
    }

    /// Asks whether what waits for the next start may be given up for an update
    /// to `to`, before the pack is looked at: the core looks at none over what
    /// it was not told may go.
    pub(crate) fn ask_update_waits(
        &mut self,
        id: &str,
        waits: Waits,
        to: Version,
        stands: Stands,
        cx: &mut Context<Self>,
    ) {
        let asked = (PackChange::Update(to), self.run_shown(id).leave());
        self.ask_waits(id.to_string(), waits, asked, stands, cx);
    }

    pub(crate) fn has_forget_wanted(&self, id: &str) -> bool {
        self.packs.forget_wanted.as_deref() == Some(id)
    }

    /// Whether the kept files of this server are to be asked about anew: once.
    pub(crate) fn take_forget_wanted(&mut self, id: &str) -> bool {
        self.packs.forget_wanted.take_if(|of| of == id).is_some()
    }

    /// Whether something is to be asked about the pack of `id`, the server the
    /// page has. What was refused is seen to wherever the user is by now.
    pub(crate) fn has_pack_wanted(&self, id: Option<&str>) -> bool {
        let wanted = self.packs.wanted.as_ref();
        wanted.is_some_and(|ask| ask.refused.is_some() || Some(&*ask.server) == id)
    }

    /// What [`Self::has_pack_wanted`] says there is: once.
    pub(crate) fn take_pack_wanted(&mut self) -> Option<AskPack> {
        self.packs.wanted.take()
    }

    /// The window is gone, and with it where a refused change would be asked
    /// about anew.
    pub(super) fn forget_pack_refused(&mut self) {
        self.packs.wanted.take_if(|ask| ask.refused.is_some());
    }

    /// Has a change of the pack that was refused with `error` asked about anew,
    /// where the yes was given, or else told: with what `waits`, if it was for
    /// that.
    fn refuse_pack(
        &mut self,
        id: String,
        (change, leave): (PackChange, Leave),
        (origin, error): (Origin, Error),
        waits: Option<Waits>,
        cx: &mut Context<Self>,
    ) {
        self.set_pack_busy(&id, false, cx);
        let is_there =
            self.window.is_some() && self.page_in_front() == origin && origin.0 == Page::Content;
        let (of, title) = (id.clone(), change.failed());
        let tell = move |model: &mut Self, cx: &mut Context<Self>| {
            model.pack_failed(&of, title, &error, cx);
        };
        let refused = self.refused(origin, tell, cx);
        if is_there {
            self.packs.wanted = Some(AskPack {
                server: id,
                change,
                gives_up: leave.gives_up,
                waits: waits.map(|waits| (waits, leave.may_stop)),
                refused: Some(refused),
            });
            cx.notify();
        }
    }

    /// Exchanges the pack of a server, or takes the last update back. What
    /// waits to be done with its contents and is not what the `leave` gives up
    /// is asked about first; the answer counts wherever the user is by then.
    /// The core gives it up, once nothing is in the way of the change.
    pub(crate) fn change_pack(
        &mut self,
        id: &str,
        change: PackChange,
        leave: impl Into<Leave>,
        cx: &mut Context<Self>,
    ) {
        self.do_change(id, change, leave.into(), cx);
    }

    /// Goes on, now that the user said that what waits may go. An update whose
    /// pack was not looked at yet is asked about first: what is to be said of
    /// that version comes before anything is agreed to.
    pub(super) fn change_over_waiting(
        &mut self,
        id: &str,
        change: PackChange,
        leave: Leave,
        cx: &mut Context<Self>,
    ) {
        let pack = self.server_pack(id);
        let told = |to: &Version| {
            let can = pack.and_then(|pack| pack.can.as_ref());
            can.is_some_and(|(of, can)| *of == to.id && matches!(can, CanPack::Yes { .. }))
        };
        if !matches!(&change, PackChange::Update(to) if !told(to)) {
            return self.do_change(id, change, leave, cx);
        }
        if self.quitting() || unheld(self, id).is_some() {
            return;
        }
        self.set_pack_busy(id, true, cx);
        let origin = self.page_in_front();
        let waits = self.backend.content_waits(id);
        let id = id.to_string();
        cx.spawn(async move |this, cx| {
            let waits = waits.await;
            let _ = this.update(cx, |model, cx| {
                // Others by now: asked anew.
                if is_other(&waits, &leave) {
                    let why = (origin, Error::ContentWaits(id.clone()));
                    model.refuse_pack(id, (change, leave), why, Some(waits), cx);
                    return;
                }
                model.set_pack_busy(&id, false, cx);
                model.packs.wanted = Some(AskPack {
                    server: id,
                    change,
                    gives_up: leave.gives_up,
                    waits: None,
                    refused: None,
                });
                cx.notify();
            });
        })
        .detach();
    }

    fn do_change(&mut self, id: &str, change: PackChange, leave: Leave, cx: &mut Context<Self>) {
        if self.quitting() || unheld(self, id).is_some() {
            return;
        }
        let Some(pack) = self.server_pack(id).filter(|pack| !pack.busy) else {
            return;
        };
        let project = pack.about.as_ref().and_then(|about| about.project.clone());
        if matches!(change, PackChange::Update(_)) && project.is_none() {
            return;
        }
        // What the user was told of this version is what they agreed to.
        let agreed = match (&change, &pack.can) {
            (PackChange::Update(to), Some((of, CanPack::Yes { concerns, .. }))) if *of == to.id => {
                concerns.clone()
            }
            _ => Vec::new(),
        };
        self.set_pack_busy(id, true, cx);
        let backend = self.backend.clone();
        let origin = self.page_in_front();
        let id = id.to_string();
        cx.spawn(async move |this, cx| {
            let waits = backend.content_waits(&id).await;
            if waits.0 > 0 && is_other(&waits, &leave) {
                let _ = this.update(cx, |model, cx| {
                    let why = (origin, Error::ContentWaits(id.clone()));
                    model.refuse_pack(id, (change, leave), why, Some(waits), cx);
                });
                return;
            }
            // The app may have been told to end meanwhile. The jobs there are
            // tell a failure of this one from those before it.
            let Ok(Some(before)) = this.update(cx, |model, cx| {
                if model.quitting() {
                    model.set_pack_busy(&id, false, cx);
                    return None;
                }
                let jobs = model.backend.backup_jobs();
                let before = jobs.borrow().iter().map(|job| job.id).collect::<Vec<u64>>();
                Some(before)
            }) else {
                return;
            };
            // Until what came of it is in the model.
            let mut _held = None;
            let done = match change.clone() {
                PackChange::Update(to) => {
                    let source = Source::Modrinth {
                        project: project.unwrap_or_default(),
                        version: to,
                    };
                    let Ok(done) = this.update(cx, |model, cx| {
                        let (backend, of, leave) = (backend.clone(), id.clone(), leave.clone());
                        let work = move || {
                            let (source, agreed) = (source.clone(), agreed.clone());
                            backend.update_pack(&of, source, agreed, leave.clone())
                        };
                        model.with_rights(Wanted::Pack(id.clone()), work, cx)
                    }) else {
                        return;
                    };
                    let (done, press) = done.await;
                    _held = Some(press);
                    done.map(Some)
                }
                PackChange::Undo(undo) => {
                    let done = backend.undo_pack(&id, undo, leave.clone()).await;
                    done.map(|()| None)
                }
            };
            // The yes was for the run before, or for less than waits by now: asked
            // anew, or else told.
            let done = match done {
                Err(error) => {
                    let of_waits = matches!(error, Error::ContentWaits(_));
                    let waits = match of_waits {
                        true => Some(backend.content_waits(&id).await),
                        false => None,
                    };
                    let kept = this.update(cx, |model, cx| {
                        if !of_waits && !model.is_of_another_run(&id, &error, leave.may_stop) {
                            return Some(error);
                        }
                        let asked = (change.clone(), leave.clone());
                        model.refuse_pack(id.clone(), asked, (origin, error), waits, cx);
                        None
                    });
                    match kept {
                        Ok(Some(error)) => Err(error),
                        _ => return,
                    }
                }
                done => done,
            };
            // With what it set aside, so that each file of the report can be
            // opened as soon as the report is there.
            let kept = backend.kept_files(&id).await;
            let _ = this.update(cx, |model, cx| {
                model.set_pack_busy(&id, false, cx);
                model.changed_pack(&id, &change, done, kept, &before, cx);
            });
        })
        .detach();
    }

    /// Asks whether what waits for the contents of `id` may go with a backup that
    /// is put back or the core that comes back, as `label` says, and waits for the
    /// answer.
    pub(super) async fn asked_to_give_up(
        this: &WeakEntity<Self>,
        id: &str,
        stands: &Stands,
        label: &'static str,
        cx: &mut AsyncApp,
    ) -> GivesUp {
        let waits = this.update(cx, |model, _| model.backend.content_waits(id));
        let Ok(waits) = waits else {
            return GivesUp::No;
        };
        let (count, change) = waits.await;
        let said = this.update(cx, |model, cx| {
            model.ask_goes(id, count, label, stands.clone(), cx)
        });
        let Ok(said) = said else {
            return GivesUp::No;
        };
        match said.await {
            Ok(true) => GivesUp::Yes(change),
            Ok(false) => GivesUp::No,
            Err(_) => GivesUp::NotAsked,
        }
    }

    /// The question of all that is done over what waits for the next start. What
    /// this gives says what was answered, or fails if nobody answers any more:
    /// it is shown, and its answer taken, only while it `stands` in the window
    /// there is now, see [`Self::goes_stands`].
    fn ask_goes(
        &mut self,
        id: &str,
        count: usize,
        label: &'static str,
        stands: Stands,
        cx: &mut Context<Self>,
    ) -> oneshot::Receiver<bool> {
        let (says, said) = oneshot::channel();
        self.packs.asked += 1;
        let number = self.packs.asked;
        let window = self.window;
        // Without a window there is nobody to ask, and none is opened for it.
        if window.is_some() {
            let goes = Goes {
                says,
                stands,
                window,
            };
            self.packs.goes.insert(number, goes);
            let question = Question::ContentGoes {
                number,
                id: id.to_string(),
                count,
                label,
            };
            self.ask(question, cx);
        }
        said
    }

    /// Whether the question `number` of [`Self::ask_goes`] is about what the user
    /// has before them. If not it goes, and nothing is done.
    pub(crate) fn goes_stands(model: &Entity<Self>, number: u64, cx: &mut App) -> bool {
        let now = model.read(cx);
        let stands = now.packs.goes.get(&number);
        let stands = stands.filter(|goes| goes.window == now.window);
        let stands = stands.map(|goes| goes.stands.clone());
        if stands.is_some_and(|stands| stands(cx)) {
            return true;
        }
        model.update(cx, |model, cx| {
            model.packs.goes.remove(&number);
            model.questions.retain(
                |(_, asked)| !matches!(asked, Question::ContentGoes { number: of, .. } if *of == number),
            );
            cx.notify();
        });
        false
    }

    pub(super) fn answer_goes(&mut self, number: u64, yes: bool) {
        if let Some(goes) = self.packs.goes.remove(&number) {
            let _ = goes.says.send(yes);
        }
    }

    /// Nobody is to answer any more: the window is gone, or the app ends.
    pub(super) fn forget_goes(&mut self) {
        self.packs.goes.clear();
        self.questions
            .retain(|(_, question)| !matches!(question, Question::ContentGoes { .. }));
    }

    /// Asks whether what waits may be given up for a change of the pack.
    pub(crate) fn ask_waits(
        &mut self,
        id: String,
        (count, asked): Waits,
        (change, may_stop): (PackChange, MayStop),
        stands: Stands,
        cx: &mut Context<Self>,
    ) {
        self.set_pack_busy(&id, false, cx);
        let label = match change {
            PackChange::Update(_) => "버리고 업데이트",
            PackChange::Undo(_) => "버리고 되돌리기",
        };
        let said = self.ask_goes(&id, count, label, stands, cx);
        cx.spawn(async move |this, cx| {
            let said = said.await;
            let _ = this.update(cx, |model, cx| match said {
                Ok(true) => {
                    let leave = Leave {
                        may_stop,
                        gives_up: asked,
                    };
                    model.change_over_waiting(&id, change, leave, cx);
                }
                Ok(false) => {}
                // To tell it would open the window that the user has just closed.
                Err(_) if model.quitting() || model.window.is_none() => {}
                Err(_) => {
                    let error = Error::ContentWaits(id.clone());
                    model.pack_failed(&id, change.failed(), &error, cx);
                }
            });
        })
        .detach();
    }

    fn changed_pack(
        &mut self,
        id: &str,
        change: &PackChange,
        done: mcsm_core::Result<Option<PackChanged>>,
        kept: Vec<String>,
        before: &[u64],
        cx: &mut Context<Self>,
    ) {
        match done {
            Ok(changed) => {
                if let Some(pack) = self.packs.servers.get_mut(id) {
                    // What is noted of it is of another version now.
                    pack.newer = None;
                    pack.can = None;
                    let is_new = |name: &&String| !pack.kept.contains(name);
                    pack.kept_last = kept.iter().filter(is_new).cloned().collect();
                    pack.kept = kept;
                    pack.changed = changed.filter(|changed| {
                        !changed.settings_kept.is_empty()
                            || !changed.mods_kept.is_empty()
                            || !changed.mods_off.is_empty()
                    });
                }
                let said = match change {
                    PackChange::Update(_) => "업데이트했습니다",
                    PackChange::Undo(_) => "되돌렸습니다",
                };
                self.say_of_pack(id, said, cx);
            }
            // The user's own doing, in the downloads.
            Err(Error::Cancelled) => {}
            Err(error) => {
                // The way back runs as a restore, whose failure the list of
                // backups tells of already.
                let told = matches!(change, PackChange::Undo(_))
                    && !self.failed_restores(id, before).is_empty();
                // The pack is there: only the noting is open.
                let title = match error {
                    Error::PackUnsettled(_) => "기록하지 못했습니다",
                    _ => change.failed(),
                };
                if !told {
                    self.pack_failed(id, title, &error, cx);
                }
            }
        }
        // The version, the game and the core may be others now.
        if let Some(pack) = self.packs.servers.get_mut(id) {
            pack.asked_newer = None;
        }
        self.reload(cx);
        self.read_pack(id, cx);
    }

    /// The restores of the server that failed since `before`, of those that
    /// are told of by the list of backups.
    fn failed_restores(&self, id: &str, before: &[u64]) -> Vec<u64> {
        let jobs = self.backend.backup_jobs();
        let jobs = jobs.borrow();
        jobs.iter()
            .filter(|job| {
                job.server_id == id
                    && job.work == Work::Restore
                    && matches!(&job.state, JobState::Failed(error)
                        if !is_answered(error))
                    && !before.contains(&job.id)
            })
            .map(|job| job.id)
            .collect()
    }

    fn set_pack_busy(&mut self, id: &str, busy: bool, cx: &mut Context<Self>) {
        if let Some(pack) = self.packs.servers.get_mut(id) {
            pack.busy = busy;
            cx.notify();
        }
    }

    fn pack_failed(&mut self, id: &str, title: &str, error: &Error, cx: &mut Context<Self>) {
        tracing::warn!(server = %id, kind = kind_of(error), "cannot change the modpack");
        let title = match self.selected.as_deref() == Some(id) {
            true => title.to_string(),
            false => {
                let name = self.name_of(id);
                format!("'{name}'{} {title}", object(&name))
            }
        };
        self.fail(&title, vec![explain(error)], cx);
    }

    /// Says what was done, if the page of contents of that server is in front.
    fn say_of_pack(&mut self, id: &str, said: &'static str, cx: &mut Context<Self>) {
        if self.page != Page::Content || self.selected.as_deref() != Some(id) {
            return;
        }
        if let Some(window) = self.window {
            let _ = window.update(cx, |_, window, cx| {
                mcsm_ui::toast(said).show(window, cx);
            });
        }
    }

    /// The window about what was set aside was answered: it is not shown of
    /// itself again.
    pub(crate) fn seen_pack_changes(&mut self, id: &str, cx: &mut Context<Self>) {
        if let Some(pack) = self.packs.servers.get_mut(id) {
            pack.changed = None;
            cx.notify();
        }
    }

    /// Sends the kept files of the user's own to the Recycle Bin.
    pub(crate) fn forget_kept(&mut self, id: &str, asked: Vec<String>, cx: &mut Context<Self>) {
        // Not while the pack is changed.
        if self.quitting() || self.server_pack(id).is_none_or(|pack| pack.busy) {
            return;
        }
        let done = self.backend.forget_kept_files(id, asked);
        let backend = self.backend.clone();
        let id = id.to_string();
        cx.spawn(async move |this, cx| {
            let done = done.await;
            // Only they can be others now.
            let kept = backend.kept_files(&id).await;
            let _ = this.update(cx, |model, cx| {
                if let Some(pack) = model.packs.servers.get_mut(&id) {
                    pack.kept = kept;
                    cx.notify();
                }
                match done {
                    Ok(()) => model.seen_pack_changes(&id, cx),
                    // Others are kept by now: asked anew.
                    Err(Error::Changed { .. }) => model.packs.forget_wanted = Some(id),
                    Err(error) => {
                        model.pack_failed(&id, "휴지통으로 보내지 못했습니다", &error, cx);
                    }
                }
            });
        })
        .detach();
    }

    /// Shows a kept file of the server on the files page, to be read only.
    pub(crate) fn open_kept(&mut self, server: &str, name: String, cx: &mut Context<Self>) {
        if self.selected.as_deref() != Some(server) {
            return;
        }
        self.packs.asked += 1;
        self.packs.kept_at = Some(KeptAt {
            number: self.packs.asked,
            server: server.to_string(),
            name,
        });
        self.open(Page::Files, cx);
    }

    pub(crate) fn kept_at(&self) -> Option<&KeptAt> {
        self.packs.kept_at.as_ref()
    }
}
