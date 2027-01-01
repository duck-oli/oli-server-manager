//! The line "코어" of a server's settings: which core it has, the window that
//! changes it, the question of the undo, and how far either is. The menu of a
//! server opens the same window.
//!
//! The versions and builds are those of the page for adding a server, which
//! the window keeps an [`AddForm`] of its own for.

use std::{
    mem::{Discriminant, discriminant},
    rc::Rc,
    time::{Duration, SystemTime},
};

use gpui_kit::{
    App, AppContext as _, Context, Div, Entity, FocusHandle, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, Styled as _, Subscription, Window,
    component::WindowExt as _, div, prelude::FluentBuilder as _,
};
use mcsm_core::{
    backup::{BackupJob, Work},
    core_change::{CanChange, Concern, CoreWish, Undo},
    jobs::JobState,
    model::{ArclightLoader, ServerConfig, ServerKind},
    provider::default_build,
    run::RunState,
};
use mcsm_ui::{
    BtnStyle, Chip, IconName, Reveal, Surface, button, choice_chips, dialog, moving_bar,
    progress_bar, reveal, select, toast,
    tokens::{StyledText as _, color, size, text},
};

use super::{
    SettingsPage,
    copy::COPYING,
    remove::{AskFirst, once},
    run::note,
};
use crate::{
    app::{AppModel, Content, CoreDemo, CoreDone, CoreOp, Page, WAITS, Wanted},
    backend::CoreSeen,
    downloads::{backup_doing, can_cancel},
    messages::{Notice, explain},
    pages::{
        Leave, Left,
        add_server::{
            AddForm, BUILDS_LOADING, KINDS, LOADERS, NO_BUILDS, NO_VERSIONS, build_name,
            builds_unread, description, forge_support, loader_choice,
        },
        backup::text::format_backup_time,
        object, subject, toward,
    },
    put_off::players_line,
    server_menu::{CHECKING, LEFT, ask_to_leave},
    shell::{kind_name, line},
    stops::{Refused, RunShown, ask_again, of_run},
};

const TITLE: &str = "코어 바꾸기";
const CHANGE_NAME: &str = "서버의 코어 바꾸기";
const BACKUP_FIRST: &str = "바꾸기 전에 서버 전체를 백업합니다.";
const BACKUP_NOW: &str = "지금 상태는 먼저 백업합니다.";
const EXCEEDS_TITLE: &str = "그래도 바꿀까요?";
pub(crate) const WOULD_EXCEED: &str = "용량 제한을 넘을 수 있습니다.";
const PLAYERS_TITLE: &str = "서버를 끄고 바꿀까요?";
const REMOVING: &str = "서버를 삭제하고 있습니다";
const CHANGING: &str = "코어를 바꾸는 중입니다";
const UNDOING: &str = "코어를 되돌리는 중입니다";
const ASKING: &str = "확인하는 중";
/// What takes less is not said to go on.
const LONG: Duration = Duration::from_millis(500);
const AWAY: &str = "백업이 있는 드라이브를 확인해 주세요";
pub(crate) const OLDER: &str = "지금보다 낮은 버전이라 월드가 열리지 않을 수 있습니다.";
pub(crate) const JAVA: &str = "고른 Java가 새 버전에 맞지 않습니다.";
/// Said of a server that was made of a modpack.
const PACK_MAY_NOT_FIT: &str = "모드팩과 맞지 않을 수 있습니다.";

/// What the line knows beside what the model does.
#[derive(Default)]
pub(super) struct CoreRow {
    /// What the core can be changed back to, as it was read last.
    undo: Option<Undo>,
    /// Number of the newest reading of it.
    asked: u64,
    /// What it was read after: how often the backups had changed, and whether
    /// something was being done with the core. `None` while the page is away.
    read_after: Option<(u64, bool)>,
}

impl CoreRow {
    /// Forgets the server that was shown. The number of the readings goes on,
    /// so that a late answer of an earlier visit is not taken for a new one.
    pub(super) fn forget(&mut self) {
        *self = CoreRow {
            asked: self.asked,
            ..CoreRow::default()
        };
    }
}

/// The server whose core is asked about.
#[derive(Clone)]
struct Of {
    server: String,
    /// Asked from its menu, which can be over a page of another server: then all
    /// that is asked and told names it.
    named: bool,
    /// Asks about what is not saved in the page in front.
    ask_first: AskFirst,
}

impl Of {
    /// `named` for a server that has to be named, else `else_`.
    fn title(&self, model: &AppModel, named: impl Fn(&str) -> String, else_: &str) -> String {
        match self.named {
            true => named(&model.name_of(&self.server)),
            false => else_.to_string(),
        }
    }
}

/// What the user agreed to in the window.
#[derive(Clone)]
struct Agreed {
    of: Of,
    wish: CoreWish,
    seen: CoreSeen,
    may_exceed: bool,
    /// What the server did as the question was shown that was answered last.
    run: RunShown,
}

/// Which core a server has, as far as choosing another one goes by it.
pub(super) fn core_of(config: &ServerConfig) -> (ServerKind, Option<ArclightLoader>, &str, &str) {
    (config.kind, config.loader, &config.game, &config.build)
}

/// "Paper 26.4.1, 빌드 93". For some kinds the build is the version itself.
pub(super) fn told_core(config: &ServerConfig) -> String {
    let core = format!("{} {}", kind_name(config.kind), config.game);
    match config.build.as_str() {
        build if build.is_empty() || build == config.game => core,
        build => format!("{core}, 빌드 {build}"),
    }
}

/// Why nothing can be done with the core of a server now: it is read for a
/// copy, which the core of the app refuses a change beside, or this app
/// cannot stop a server that is on, or may be.
pub(crate) fn unheld(model: &AppModel, id: &str) -> Option<&'static str> {
    if model.is_copied(id) {
        return Some(COPYING);
    }
    match model.status_of(id) {
        Some(RunState::Left { .. }) => Some(LEFT),
        Some(RunState::Unknown) => Some(CHECKING),
        _ => None,
    }
}

/// Whether the server is on and can be stopped for a change.
fn is_running(model: &AppModel, id: &str) -> bool {
    let on = model.status_of(id).is_some_and(|state| !state.is_off());
    on && unheld(model, id).is_none()
}

/// "3명이 접속해 있습니다", if someone is known to be on the server.
fn players_on(model: &AppModel, id: &str) -> Option<String> {
    if !is_running(model, id) {
        return None;
    }
    players_line(model.players_known(id)?)
}

/// Whether nobody would be put off a server that is stopped now: it is off, or
/// it is known that nobody is on it. A number that is not known yet is not
/// taken for none.
fn nobody_on(model: &AppModel, id: &str) -> bool {
    !is_running(model, id) || model.players_known(id) == Some(0)
}

/// The button that goes on, which stops a server that is on.
fn stops(
    model: &Entity<AppModel>,
    id: &str,
    shown: RunShown,
    stopping: &'static str,
    else_: &'static str,
) -> impl Fn(&App) -> (SharedString, bool) + use<> {
    let (model, id) = (model.clone(), id.to_string());
    move |cx| {
        let held = shown.waits().or(unheld(model.read(cx), &id));
        (shown.words(stopping, else_).into(), held.is_none())
    }
}

/// The lines of a question, one under the other.
fn lines(lines: Vec<(&'static str, String)>) -> Div {
    div()
        .flex()
        .flex_col()
        .gap(size::DIALOG_GAP)
        .text_color(color::DIM)
        .children(lines.into_iter().map(|(id, said)| line(id, said)))
}

/// The job that changes the core of a server or changes it back.
fn core_job<'a>(model: &'a AppModel, id: &str) -> Option<&'a BackupJob> {
    let op = model.core_op(id);
    model.backup_job_of(id).filter(|job| {
        matches!(job.state, JobState::Active)
            && (job.work == Work::Core || (op.is_some() && job.work == Work::Restore))
    })
}

fn may_cancel(job: &BackupJob) -> bool {
    job.work == Work::Core && can_cancel(job)
}

impl SettingsPage {
    /// Reads anew what the core can be changed back to, when that may be
    /// another by now.
    pub(super) fn follow_core(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.server.clone().filter(|_| self.front) else {
            self.core.read_after = None;
            return;
        };
        let model = self.model.read(cx);
        let now = (model.backup_changes(), model.core_op(&id).is_some());
        if self.core.read_after != Some(now) {
            self.core.read_after = Some(now);
            self.core.asked += 1;
            let asked = self.core.asked;
            let read = model.backend().undo_of_core(&id);
            cx.spawn_in(window, async move |page, cx| {
                let read = read.await;
                let _ = page.update(cx, |page, cx| {
                    if page.core.asked == asked && page.server.as_ref() == Some(&id) {
                        page.core.undo = read;
                        cx.notify();
                    }
                });
            })
            .detach();
        }
        self.show_demo(window, cx);
    }

    /// What `--demo core*` shows, once the page is there.
    fn show_demo(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.config(cx).is_none() {
            return;
        }
        let Some(demo) = self.model.update(cx, |model, _| model.take_core_demo()) else {
            return;
        };
        // Once the state of the server and who is on it have come.
        let later = std::time::Duration::from_millis(400);
        cx.spawn_in(window, async move |page, cx| {
            cx.background_executor().timer(later).await;
            let _ = page.update_in(cx, |page, window, cx| match demo {
                CoreDemo::Window(kind, game) => {
                    if let Some(of) = page.of(cx) {
                        open_window(&page.model, of, kind, game, window, cx);
                    }
                }
                CoreDemo::Players => page.ask_players_of_demo(window, cx),
                CoreDemo::Undo => {
                    if let Some(undo) = page.core.undo.clone() {
                        page.open_undo(undo, window, cx);
                    }
                }
                CoreDemo::Change => page.start_demo_change(window, cx),
                // Of the app's settings.
                CoreDemo::Kept => {}
            });
        })
        .detach();
    }

    /// The server that is shown, asked about from here.
    fn of(&self, cx: &Context<Self>) -> Option<Of> {
        let page = cx.entity().downgrade();
        Some(Of {
            server: self.server.clone()?,
            named: false,
            ask_first: Rc::new(move |left, window, cx| {
                let _ = page.update(cx, |page, cx| page.ask_to_leave(left, window, cx));
            }),
        })
    }

    fn demo_wish(&self, cx: &Context<Self>) -> Option<Agreed> {
        let config = self.config(cx)?;
        Some(Agreed {
            of: self.of(cx)?,
            wish: CoreWish {
                kind: ServerKind::Purpur,
                loader: None,
                game: config.game,
                build: None,
            },
            seen: CoreSeen::stand_in(0),
            may_exceed: false,
            run: self.model.read(cx).run_shown(self.server.as_ref()?),
        })
    }

    fn ask_players_of_demo(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(agreed) = self.demo_wish(cx) {
            ask_players(&self.model, agreed, window, cx);
        }
    }

    fn start_demo_change(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(agreed) = self.demo_wish(cx) {
            start_change(&self.model, agreed, window, cx);
        }
    }

    /// [바꾸기] of the line: what is not saved is asked about first, as the
    /// files can be others afterwards.
    fn ask_core(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (page, of) = (cx.entity().downgrade(), self.server.clone());
        let then = once(move |window, cx| {
            let _ = page.update(cx, |page, cx| {
                if let Some(of) = page.of(cx).filter(|_| page.server == of) {
                    open_core(&page.model, of, window, cx);
                }
            });
        });
        self.ask_to_leave(then, window, cx);
    }

    /// [되돌리기] of the line, in the same way.
    fn ask_undo(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((server, undo)) = self.server.clone().zip(self.core.undo.clone()) {
            self.ask_undo_of(server, undo, None, window, cx);
        }
    }

    /// Asks about this very way back of this server, if the page still has it: at
    /// once or after what is not saved. That a yes was `refused` is said by it.
    fn ask_undo_of(
        &mut self,
        server: String,
        undo: Undo,
        refused: Option<Refused>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.has_undo(&server, &undo, cx) {
            return;
        }
        let page = cx.entity().downgrade();
        let open = move |refused: Option<Refused>, window: &mut Window, cx: &mut App| {
            let opened = page.update(cx, |page, cx| {
                page.has_undo(&server, &undo, cx) && page.open_undo(undo, window, cx)
            });
            if let Some(refused) = refused.filter(|_| opened.unwrap_or(false)) {
                refused.asked();
            }
        };
        let then = match refused {
            Some(refused) => once_left(refused, |refused, window, cx| {
                open(Some(refused), window, cx);
            }),
            None => once(|window, cx| open(None, window, cx)),
        };
        self.ask_to_leave(then, window, cx);
    }

    /// Whether this is what [되돌리기] of the page would do now, and the page
    /// is in front.
    fn has_undo(&self, server: &str, undo: &Undo, cx: &App) -> bool {
        let here = (Page::Settings, Some(server.to_string()));
        self.model.read(cx).page_in_front() == here
            && self.server.as_deref() == Some(server)
            && self.core.undo.as_ref() == Some(undo)
    }

    /// Asks about `undo`, which is what the page has. Gives whether it does.
    fn open_undo(&mut self, undo: Undo, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if window.has_active_dialog(cx) || !undo.reachable {
            return false;
        }
        let Some(server) = self.server.clone() else {
            return false;
        };
        let core = format!("{} {}", kind_name(undo.kind), undo.game);
        let title = format!("{core}{} 되돌릴까요?", toward(&undo.game));
        let said = format!("{core}{} 되돌렸습니다", toward(&undo.game));
        let when = format_backup_time(undo.at, SystemTime::now());
        let back = format!("서버 전체가 {when}, 코어를 바꾸기 전으로 돌아갑니다.");
        let page = cx.entity().downgrade();
        let anew = {
            let (page, of, undo) = (page.clone(), server.clone(), undo.clone());
            move |window: &mut Window, cx: &mut App| {
                let _ = page.update(cx, |page, cx| {
                    if page.has_undo(&of, &undo, cx) {
                        page.open_undo(undo.clone(), window, cx);
                    }
                });
            }
        };
        let (question, shown) = of_run(dialog(title), &self.model, &server, anew, cx);
        let button_ = stops(&self.model, &server, shown, "끄고 되돌리기", "되돌리기");
        let (model, of) = (self.model.clone(), server.clone());
        let done_model = self.model.clone();
        question
            .body(move |_, cx| {
                let mut rest = vec![("core-undo-first", BACKUP_NOW.to_string())];
                let model = model.read(cx);
                let players = players_on(model, &of);
                // Among other sentences it ends as they do.
                rest.extend(players.map(|players| ("core-undo-players", format!("{players}."))));
                let why = shown.waits().or(unheld(model, &of));
                rest.extend(why.map(|why| ("core-unheld", why.to_string())));
                // What is lost stands apart from what is only so.
                div()
                    .flex()
                    .flex_col()
                    .gap(size::DIALOG_GAP)
                    .child(lines(vec![("core-undo-back", back.clone())]))
                    .child(warning(
                        "core-undo-lost",
                        "그 뒤에 플레이한 내용은 사라집니다.",
                    ))
                    .child(lines(rest))
            })
            .live_action(button_, BtnStyle::Primary, move |window, cx| {
                let stands = {
                    let (page, server, undo) = (page.clone(), server.clone(), undo.clone());
                    move |cx: &App| {
                        let page = page.upgrade();
                        page.is_some_and(|page| page.read(cx).has_undo(&server, &undo, cx))
                    }
                };
                let done = done_model.update(cx, |model, cx| {
                    model.undo_core(&server, undo.clone(), shown.leave(), stands, cx)
                });
                let (said, page) = (said.clone(), page.clone());
                let (model, server, undo) = (done_model.clone(), server.clone(), undo.clone());
                window
                    .spawn(cx, async move |cx| match done.await {
                        CoreDone::Changed => {
                            let _ = cx.update(|window, cx| toast(said).show(window, cx));
                        }
                        CoreDone::Stale(refused) => {
                            // Of what and of whose the question was goes with it:
                            // the page can be of another server by now.
                            let ask = |refused: Refused, window: &mut Window, cx: &mut App| {
                                let _ = page.update(cx, |page, cx| {
                                    page.ask_undo_of(server, undo, Some(refused), window, cx);
                                });
                            };
                            let _ = cx.update(|window, cx| {
                                ask_again(&model, refused, window, cx, ask);
                            });
                        }
                        CoreDone::Failed => {}
                    })
                    .detach();
                true
            })
            .open(window, cx);
        true
    }

    /// The buttons of [`Self::core_line`] that can be pressed now, from the left.
    pub(super) fn core_stops(&self, cx: &App) -> Vec<FocusHandle> {
        let Some(id) = &self.server else {
            return Vec::new();
        };
        let model = self.model.read(cx);
        let stops = self.run.core_stops();
        let job = core_job(model, id);
        if model.core_op(id).is_some() || job.is_some() {
            let cancel = job.is_some_and(may_cancel);
            return cancel.then(|| stops.cancel.clone()).into_iter().collect();
        }
        if unheld(model, id).is_some() {
            return Vec::new();
        }
        let back = (self.core.undo.as_ref()).is_some_and(|undo| undo.reachable);
        let waits = model.asks_rights(&Wanted::Core(id.clone()));
        let undo = back.then(|| stops.undo.clone());
        let change = (!waits).then(|| stops.change.clone());
        undo.into_iter().chain(change).collect()
    }

    /// The line under the name: the core, and what changes it or changes it
    /// back, or how far that is.
    pub(super) fn core_line(
        &self,
        config: &ServerConfig,
        cx: &mut Context<Self>,
    ) -> (Vec<Div>, Div) {
        let id = self.server.clone().unwrap_or_default();
        let model = self.model.read(cx);
        let op = model.core_op(&id);
        let job = core_job(model, &id);
        let mut notes = vec![note("core-now", told_core(config))];
        if op.is_some() || job.is_some() {
            let undoing = op == Some(CoreOp::Undo);
            let doing = job.map_or_else(|| "기다리는 중".to_string(), backup_doing);
            let fraction = job
                .and_then(|job| Some((job.done, job.total.filter(|total| *total > 0)?)))
                .map(|(done, total)| done as f32 / total as f32);
            let name: SharedString = doing.clone().into();
            let bar = match fraction {
                Some(fraction) => progress_bar(fraction, name),
                None => moving_bar(name),
            };
            let cancel = job.filter(|job| may_cancel(job)).map(|job| job.id);
            let name = if undoing {
                "코어 되돌리기 취소"
            } else {
                "코어 바꾸기 취소"
            };
            let control = div()
                .w(size::SETTINGS_CONTROL)
                .flex_none()
                .flex()
                .flex_col()
                .gap(size::FORM_GAP)
                .child(note("core-doing", doing))
                .child(bar.id("core-bar"))
                .children(cancel.map(|job| {
                    div().flex().justify_end().child(
                        button("cancel-core", "취소", BtnStyle::Secondary)
                            .small()
                            .name(name)
                            .track_focus(&self.run.core_stops().cancel)
                            .on_click(cx.listener(move |page, _, _, cx| {
                                page.model
                                    .update(cx, |model, cx| model.cancel_backup(job, cx));
                            })),
                    )
                }));
            return (notes, control);
        }
        let held = unheld(model, &id);
        let back = self.core.undo.as_ref().map(|undo| {
            let label = format!(
                "{} {}{} 되돌리기",
                kind_name(undo.kind),
                undo.game,
                toward(&undo.game)
            );
            button("undo-core", label, BtnStyle::Secondary)
                .icon(IconName::Undo2)
                .track_focus(&self.run.core_stops().undo)
                .disabled(held.is_some() || !undo.reachable)
                .when_some(held.or((!undo.reachable).then_some(AWAY)), |this, why| {
                    this.reason(why)
                })
                .on_click(cx.listener(|page, _, window, cx| page.ask_undo(window, cx)))
        });
        if self.core.undo.as_ref().is_some_and(|undo| !undo.reachable) {
            notes.push(note("core-undo-away", AWAY).text_color(color::WAIT));
        }
        notes.extend(held.map(|why| note("core-unheld", why).text_color(color::WAIT)));
        let asked = Wanted::Core(self.server.clone().unwrap_or_default());
        let waits = self.model.read(cx).asks_rights(&asked);
        let change = button("change-core", "바꾸기", BtnStyle::Secondary)
            .name(CHANGE_NAME)
            .track_focus(&self.run.core_stops().change)
            .disabled(held.is_some())
            .turns(waits, WAITS)
            .when_some(held, |this, why| this.reason(why))
            .on_click(cx.listener(|page, _, window, cx| page.ask_core(window, cx)));
        let control = div()
            .flex()
            .flex_none()
            .justify_end()
            .gap(size::CONTROL_GAP)
            .children(back)
            .child(change);
        (notes, control)
    }
}

/// Why the core of the server `id` cannot be changed now, where its settings have
/// the button off or do not show it. `None` also for one that is not listed.
pub(crate) fn not_changeable(model: &AppModel, id: &str) -> Option<String> {
    let item = model.servers().iter().find(|item| item.id == id)?;
    if model.removing(id) {
        return Some(REMOVING.to_string());
    }
    let unread = match &item.content {
        Content::Broken(notice) => Some(notice),
        Content::Server(_) => item.unread(),
    };
    if let Some(notice) = unread {
        return Some(notice.what.clone());
    }
    let why = match model.core_op(id) {
        Some(CoreOp::Change) => Some(CHANGING),
        Some(CoreOp::Undo) => Some(UNDOING),
        None => {
            let job = model.backup_job_of(id);
            let changes = job
                .is_some_and(|job| matches!(job.state, JobState::Active) && job.work == Work::Core);
            let waits = model.asks_rights(&Wanted::Core(id.to_string()));
            (changes.then_some(CHANGING))
                .or_else(|| unheld(model, id))
                .or(waits.then_some(WAITS))
        }
    };
    why.map(str::to_string)
}

/// Opens the window that changes the core of a server, over whatever page is in
/// front. Nothing is asked about one whose core cannot be changed now.
fn open_core(model: &Entity<AppModel>, of: Of, window: &mut Window, cx: &mut App) {
    let read = model.read(cx);
    if !read.quitting() && not_changeable(read, &of.server).is_none() {
        open_window(model, of, None, None, window, cx);
    }
}

/// [`open_core`] from the menu of the server.
pub(crate) fn open_named_core(
    model: &Entity<AppModel>,
    id: &str,
    ask_first: AskFirst,
    window: &mut Window,
    cx: &mut App,
) {
    let of = Of {
        server: id.to_string(),
        named: true,
        ask_first,
    };
    open_core(model, of, window, cx);
}

/// The window, with `kind` and `game` chosen in place of those of the server.
fn open_window(
    model: &Entity<AppModel>,
    of: Of,
    kind: Option<ServerKind>,
    game: Option<String>,
    window: &mut Window,
    cx: &mut App,
) -> Option<Entity<CoreWindow>> {
    if window.has_active_dialog(cx) {
        return None;
    }
    let read = model.read(cx);
    let config = facts(read, &of.server).config?;
    let to = model.clone();
    let view = cx.new(|cx| CoreWindow::new(to, of, config, kind, game, cx));
    show_window(model, view.clone(), window, cx);
    Some(view)
}

/// Shows the window with what is chosen in it.
fn show_window(
    model: &Entity<AppModel>,
    view: Entity<CoreWindow>,
    window: &mut Window,
    cx: &mut App,
) {
    let of = view.read(cx).of.clone();
    let named = |name: &str| format!("'{name}'의 {TITLE}");
    let title = of.title(model.read(cx), named, TITLE);
    let anew = {
        let (model, view) = (model.clone(), view.clone());
        move |window: &mut Window, cx: &mut App| show_window(&model, view.clone(), window, cx)
    };
    let (question, shown) = of_run(dialog(title), model, &of.server, anew, cx);
    view.update(cx, |view, _| view.run = shown);
    let (state, chosen) = (view.clone(), view.clone());
    let model = model.clone();
    question
        .wide()
        .body(move |_, _| view.clone())
        .live_action(
            move |cx| {
                let window = state.read(cx);
                (window.label().into(), window.agreed(cx).is_some())
            },
            BtnStyle::Primary,
            move |window, cx| {
                let Some(agreed) = chosen.read(cx).agreed(cx) else {
                    return false;
                };
                let model = model.clone();
                window.defer(cx, move |window, cx| {
                    if agreed.may_exceed {
                        ask_exceeds(&model, agreed, window, cx);
                    } else {
                        ask_players(&model, agreed, window, cx);
                    }
                });
                true
            },
        )
        .open(window, cx);
}

/// As a backup of one's own is asked about that goes over the limit.
fn ask_exceeds(model: &Entity<AppModel>, mut agreed: Agreed, window: &mut Window, cx: &mut App) {
    let (read, of) = (model.clone(), agreed.of.server.clone());
    let named = |name: &str| format!("'{name}'의 코어를 {EXCEEDS_TITLE}");
    let title = agreed.of.title(model.read(cx), named, EXCEEDS_TITLE);
    let anew = {
        let (model, agreed) = (model.clone(), agreed.clone());
        move |window: &mut Window, cx: &mut App| ask_exceeds(&model, agreed.clone(), window, cx)
    };
    let (question, shown) = of_run(dialog(title), model, &of, anew, cx);
    agreed.run = shown;
    let button_ = stops(model, &of, shown, "끄고 바꾸기", "바꾸기");
    let model = model.clone();
    question
        .body(move |_, cx| {
            let why = shown.waits().or(unheld(read.read(cx), &of));
            let mut said = vec![("core-exceeds", WOULD_EXCEED.to_string())];
            said.extend(why.map(|why| ("core-unheld", why.to_string())));
            lines(said)
        })
        .live_action(button_, BtnStyle::Primary, move |window, cx| {
            let (model, agreed) = (model.clone(), agreed.clone());
            window.defer(cx, move |window, cx| {
                ask_players(&model, agreed, window, cx);
            });
            true
        })
        .open(window, cx);
}

/// Asks before those who are on the server are put off it.
fn ask_players(model: &Entity<AppModel>, mut agreed: Agreed, window: &mut Window, cx: &mut App) {
    if nobody_on(model.read(cx), &agreed.of.server) {
        start_change(model, agreed, window, cx);
        return;
    }
    let (read, of) = (model.clone(), agreed.of.server.clone());
    let named = |name: &str| format!("'{name}'{} 끄고 바꿀까요?", object(name));
    let title = agreed.of.title(model.read(cx), named, PLAYERS_TITLE);
    // With nobody on it any more the window asks, in which it was chosen.
    let anew = {
        let (model, agreed) = (model.clone(), agreed.clone());
        move |window: &mut Window, cx: &mut App| {
            if nobody_on(model.read(cx), &agreed.of.server) {
                open_again(&model, agreed.of.clone(), agreed.wish.clone(), window, cx);
            } else {
                ask_players(&model, agreed.clone(), window, cx);
            }
        }
    };
    let (question, shown) = of_run(dialog(title), model, &of, anew, cx);
    agreed.run = shown;
    let button_ = stops(model, &of, shown, "끄고 바꾸기", "바꾸기");
    let model = model.clone();
    question
        .body(move |_, cx| {
            let model = read.read(cx);
            let why = shown.waits().or(unheld(model, &of)).map(str::to_string);
            let said = why.or_else(|| players_on(model, &of));
            lines(
                said.map(|said| ("core-players", said))
                    .into_iter()
                    .collect(),
            )
        })
        .live_action(button_, BtnStyle::Primary, move |window, cx| {
            let (model, agreed) = (model.clone(), agreed.clone());
            window.defer(cx, move |window, cx| {
                start_change(&model, agreed, window, cx);
            });
            true
        })
        .open(window, cx);
}

/// Has `then` ask anew after what is not saved was asked about. If the user goes on
/// with that, it is their own answer, and nothing more is told. If it could not be
/// saved nobody answered: it is told as if nobody had asked.
fn once_left(
    refused: Refused,
    then: impl FnOnce(Refused, &mut Window, &mut App) + 'static,
) -> Left {
    Box::new(move |go, window, cx| match go {
        Leave::Go => window.defer(cx, move |window, cx| then(refused, window, cx)),
        Leave::Stay => refused.asked(),
        Leave::Unsaved => {}
    })
}

/// Asks anew, with what the server is now and with `wish` as it was chosen: but
/// only where the yes was `refused` that was given, and after what was begun there
/// meanwhile and is not saved.
fn ask_anew(
    model: &Entity<AppModel>,
    of: Of,
    wish: CoreWish,
    refused: Refused,
    window: &mut Window,
    cx: &mut App,
) {
    let (to, ask_first, server) = (model.clone(), of.ask_first.clone(), of.server.clone());
    let ask = |refused: Refused, window: &mut Window, cx: &mut App| {
        // The answer about what is not saved comes later: it is looked again.
        let then = once_left(refused, move |refused, window, cx| {
            ask_again(&to, refused, window, cx, |refused, window, cx| {
                if open_again(&to, of, wish, window, cx) {
                    refused.asked();
                }
            });
        });
        ask_to_leave(model, &server, &ask_first, window, cx, then);
    };
    ask_again(model, refused, window, cx, ask);
}

/// The window anew, with `wish` chosen in it. `false` if there is none to open.
fn open_again(
    model: &Entity<AppModel>,
    of: Of,
    wish: CoreWish,
    window: &mut Window,
    cx: &mut App,
) -> bool {
    let opened = open_window(model, of, None, None, window, cx);
    if let Some(opened) = &opened {
        opened.update(cx, |window, cx| window.choose(wish, cx));
    }
    opened.is_some()
}

fn start_change(model: &Entity<AppModel>, agreed: Agreed, window: &mut Window, cx: &mut App) {
    let Agreed {
        of,
        wish,
        seen,
        run,
        ..
    } = agreed;
    let server = of.server.clone();
    let game = &wish.game;
    let said = format!("{} {game}{} 바꿨습니다", kind_name(wish.kind), toward(game));
    let named = |name: &str| format!("'{name}'의 코어를 {said}");
    let said = of.title(model.read(cx), named, &said);
    let (model, asked) = (model.clone(), wish.clone());
    let done = model.update(cx, |model, cx| {
        model.change_core(&server, (asked, seen), run.leave(), cx)
    });
    window
        .spawn(cx, async move |cx| match done.await {
            CoreDone::Changed => {
                let _ = cx.update(|window, cx| toast(said).show(window, cx));
            }
            CoreDone::Stale(refused) => {
                let _ = cx.update(|window, cx| ask_anew(&model, of, wish, refused, window, cx));
            }
            CoreDone::Failed => {}
        })
        .detach();
}

/// What is said of the wish that was asked about last.
enum Answer {
    Asking,
    Yes {
        concerns: Vec<Concern>,
        may_exceed: bool,
        seen: CoreSeen,
    },
    No(Notice),
}

/// What of a server the window goes by beside what is chosen in it: not what
/// it writes, what it uses or how far a job of it is.
#[derive(PartialEq)]
struct Facts {
    config: Option<ServerConfig>,
    state: Option<Discriminant<RunState>>,
    /// The job of its backups that is under way.
    job: Option<u64>,
}

fn facts(model: &AppModel, id: &str) -> Facts {
    let item = model.servers().iter().find(|item| item.id == id);
    let job = model.backup_job_of(id);
    Facts {
        config: item.and_then(|item| Some(item.view()?.config.clone())),
        state: model.status_of(id).map(|state| discriminant(&state)),
        job: job
            .filter(|job| matches!(job.state, JobState::Active))
            .map(|job| job.id),
    }
}

/// What is chosen in the window, and what the core says of it.
struct CoreWindow {
    model: Entity<AppModel>,
    of: Of,
    /// What the server did as the window was shown.
    run: RunShown,
    /// The server as it is, as far as it was heard.
    now: ServerConfig,
    facts: Facts,
    /// Whether the server was made of a modpack, once that is read: until then
    /// nothing is agreed to, as it is to be said first.
    of_pack: Option<bool>,
    form: Entity<AddForm>,
    /// The kinds that cannot be chosen at all, with why, and the number of
    /// the newest asking for them.
    refused: Vec<(ServerKind, SharedString)>,
    refused_asked: u64,
    /// The wish that was asked about last, and the number of that asking.
    wish: Option<CoreWish>,
    asked: u64,
    /// What is shown, and the number of the asking it answers: an older one
    /// stays in sight while the server is asked about anew.
    answer: Answer,
    answered: u64,
    /// The number of the last asking that took long.
    long: u64,
    _heard: [Subscription; 2],
}

impl CoreWindow {
    fn new(
        model: Entity<AppModel>,
        of: Of,
        now: ServerConfig,
        kind: Option<ServerKind>,
        game: Option<String>,
        cx: &mut Context<Self>,
    ) -> CoreWindow {
        let backend = model.read(cx).backend().clone();
        let form = cx.new(|cx| AddForm::new(backend.clone(), cx));
        form.update(cx, |form, cx| {
            form.start_from(now.kind, now.loader, &now.game, cx);
            if let Some(kind) = kind {
                form.set_kind(kind, cx);
            }
            if let Some(game) = game {
                form.set_game(game, cx);
            }
        });
        let heard = [
            cx.observe(&form, |window, _, cx| window.follow(cx)),
            cx.observe(&model, |window, _, cx| window.heed(cx)),
        ];
        let facts = facts(model.read(cx), &of.server);
        let about = backend.pack_about(&of.server);
        cx.spawn(async move |window, cx| {
            let of_pack = about.await.is_some();
            let _ = window.update(cx, |window: &mut CoreWindow, cx| {
                window.of_pack = Some(of_pack);
                cx.notify();
            });
        })
        .detach();
        let mut window = CoreWindow {
            run: model.read(cx).run_shown(&of.server),
            model,
            of,
            now,
            facts,
            of_pack: None,
            form,
            refused: Vec::new(),
            refused_asked: 0,
            wish: None,
            asked: 0,
            answer: Answer::Asking,
            answered: 0,
            long: 0,
            _heard: heard,
        };
        window.ask_refused(cx);
        window.follow(cx);
        window
    }

    /// Chooses what was chosen in the window before this one.
    fn choose(&mut self, wish: CoreWish, cx: &mut Context<Self>) {
        self.form.update(cx, |form, cx| {
            form.set_kind(wish.kind, cx);
            if let Some(loader) = wish.loader {
                form.set_loader(loader, cx);
            }
            form.set_game(wish.game, cx);
            if let Some(build) = wish.build {
                form.set_build(build, cx);
            }
        });
    }

    /// Takes over how the server is by now, and asks anew if that is another.
    fn heed(&mut self, cx: &mut Context<Self>) {
        let facts = facts(self.model.read(cx), &self.of.server);
        if facts != self.facts {
            let was = &self.facts;
            let kind = |facts: &Facts| facts.config.as_ref().map(|config| config.kind);
            // What the world is like can be another after a run or a job.
            let world = facts.state != was.state || facts.job != was.job;
            let world = world || kind(&facts) != kind(was);
            if let Some(config) = &facts.config {
                self.now = config.clone();
            }
            self.facts = facts;
            if world {
                self.ask_refused(cx);
            }
            if let Some(wish) = self.wish.clone() {
                self.asked += 1;
                self.ask(wish, cx);
            }
        }
        // Whether the server is on goes into the button.
        cx.notify();
    }

    fn ask_refused(&mut self, cx: &mut Context<Self>) {
        self.refused_asked += 1;
        let asked = self.refused_asked;
        let backend = self.model.read(cx).backend();
        let refused = backend.refused_core_kinds(&self.of.server);
        cx.spawn(async move |window, cx| {
            let refused = refused.await;
            let _ = window.update(cx, |window, cx| {
                if window.refused_asked != asked {
                    return;
                }
                window.refused = refused
                    .into_iter()
                    .map(|(kind, why)| (kind, explain(&why).what.into()))
                    .collect();
                cx.notify();
            });
        })
        .detach();
    }

    /// Takes over what is chosen by now, and asks about it if it is another
    /// wish than before.
    fn follow(&mut self, cx: &mut Context<Self>) {
        self.form.update(cx, |form, cx| {
            form.sync(None, cx);
        });
        let wish = self.chosen(cx);
        if wish != self.wish {
            self.wish = wish.clone();
            self.answer = Answer::Asking;
            self.asked += 1;
            if let Some(wish) = wish {
                self.ask(wish, cx);
            }
        }
        cx.notify();
    }

    fn ask(&self, wish: CoreWish, cx: &mut Context<Self>) {
        let asked = self.asked;
        let answer = self
            .model
            .read(cx)
            .backend()
            .can_change_core(&self.of.server, wish);
        cx.spawn(async move |window, cx| {
            cx.background_executor().timer(LONG).await;
            let _ = window.update(cx, |window, cx| {
                window.long = window.long.max(asked);
                cx.notify();
            });
        })
        .detach();
        cx.spawn(async move |window, cx| {
            let answer = answer.await;
            let _ = window.update(cx, |window, cx| {
                // Another choice was made meanwhile.
                if window.asked != asked {
                    return;
                }
                window.answered = asked;
                window.answer = match answer {
                    CanChange::Yes {
                        concerns,
                        may_exceed,
                        seen,
                    } => Answer::Yes {
                        concerns,
                        may_exceed,
                        seen,
                    },
                    CanChange::No(error) => Answer::No(explain(&error)),
                };
                cx.notify();
            });
        })
        .detach();
    }

    /// The core that is chosen now, if a version is.
    fn chosen(&self, cx: &App) -> Option<CoreWish> {
        let form = self.form.read(cx);
        let game = form.game()?.to_string();
        let build = form.new_server_view(form.builds(), None).build;
        Some(CoreWish {
            kind: form.new.kind,
            loader: form.loader(),
            game,
            build: build.map(|build| build.id),
        })
    }

    /// Whether it is the core that the server has. A build that cannot be told
    /// yet counts as the one that is there.
    fn is_as_now(&self, wish: &CoreWish) -> bool {
        (wish.kind, wish.loader, &wish.game) == (self.now.kind, self.now.loader, &self.now.game)
            && wish
                .build
                .as_ref()
                .is_none_or(|build| *build == self.now.build)
    }

    /// What [바꾸기] would agree to, if it can be pressed: another core than
    /// there is, of which the core has said that it can be had.
    fn agreed(&self, cx: &App) -> Option<Agreed> {
        let wish = self.chosen(cx)?;
        let Answer::Yes {
            may_exceed,
            ref seen,
            ..
        } = self.answer
        else {
            return None;
        };
        let held = self.waits(cx).is_some();
        if self.answered != self.asked || self.of_pack.is_none() || held {
            return None;
        }
        let form = self.form.read(cx);
        // Without a list the newest is taken, if it cannot be read at all.
        let builds = match form.builds() {
            Some(builds) => !builds.is_empty(),
            None => form.builds_failed().is_some(),
        };
        let ready = self.wish.as_ref() == Some(&wish) && !self.is_as_now(&wish) && builds;
        ready.then(|| Agreed {
            of: self.of.clone(),
            wish,
            seen: seen.clone(),
            may_exceed,
            run: self.run,
        })
    }

    /// Why nothing can be done with the core now.
    fn waits(&self, cx: &App) -> Option<&'static str> {
        let held = unheld(self.model.read(cx), &self.of.server);
        self.run.waits().or(held)
    }

    fn label(&self) -> &'static str {
        self.run.words("끄고 바꾸기", "바꾸기")
    }

    fn kinds(&self, cx: &App) -> Div {
        let chips = KINDS
            .iter()
            .map(|kind| {
                let chip = Chip::new(kind_name(*kind));
                match self.refused.iter().find(|(refused, _)| refused == kind) {
                    Some((_, why)) => chip.blocked(why.clone()),
                    None => chip.description(description(*kind)),
                }
            })
            .collect();
        let chosen = self.form.read(cx).new.kind;
        let selected = KINDS.iter().position(|kind| *kind == chosen);
        let form = self.form.clone();
        let kinds = choice_chips("core-kinds", chips, selected)
            .name("종류")
            .at_start()
            .on_select(move |ix, _, cx| {
                form.update(cx, |form, cx| form.set_kind(KINDS[ix], cx));
            });
        let is_forge = chosen == ServerKind::Forge;
        let support = reveal("core-forge-row", is_forge.then_some(()), |(), _, _| {
            forge_support("core-forge").justify_start()
        })
        .gap(size::FORM_GAP);
        field(
            "종류",
            div()
                .flex()
                .flex_col()
                .gap(size::FORM_GAP)
                .child(kinds)
                .child(support),
        )
    }

    fn loaders(&self, cx: &App) -> Reveal<Option<usize>> {
        let chosen = self.form.read(cx).loader();
        let chosen = chosen.map(|chosen| LOADERS.iter().position(|loader| *loader == chosen));
        let to = self.form.clone();
        reveal("core-loaders-row", chosen, move |selected, _, _| {
            let loaders = loader_choice("core-loaders", selected, move |ix, cx| {
                to.update(cx, |form, cx| form.set_loader(LOADERS[ix], cx));
            });
            field("로더", loaders.at_start())
        })
        .gap(size::DIALOG_GAP)
    }

    fn versions(&self, cx: &App) -> Div {
        let form = self.form.read(cx);
        let versions = form.versions();
        let selected = form
            .game()
            .and_then(|game| versions.iter().position(|version| version == game));
        let options: Vec<SharedString> = versions.iter().cloned().map(Into::into).collect();
        let empty = versions.is_empty();
        let to = self.form.clone();
        let versions = select("core-game", "버전", &options, selected, Surface::Card).on_select(
            move |ix, _, cx| {
                let game = versions[ix].clone();
                to.update(cx, |form, cx| form.set_game(game, cx));
            },
        );
        let none = empty.then(|| warning("core-no-versions", NO_VERSIONS));
        field(
            "버전",
            div().flex().flex_col().child(versions).children(none),
        )
    }

    fn builds(&self, cx: &App) -> Div {
        let form = self.form.read(cx);
        let builds = form.builds();
        let control = match builds.as_deref() {
            Some([]) => div().child(warning("core-no-builds", NO_BUILDS)),
            Some(builds) => {
                let latest = default_build(builds).id.clone();
                let is_as_now = self.chosen(cx).is_some_and(|wish| {
                    (wish.kind, wish.loader, &wish.game)
                        == (self.now.kind, self.now.loader, &self.now.game)
                });
                let options: Vec<SharedString> = builds
                    .iter()
                    .map(|build| {
                        let mut marks = Vec::new();
                        if build.id == latest {
                            marks.push("최신");
                        }
                        if is_as_now && build.id == self.now.build {
                            marks.push("지금");
                        }
                        let name = build_name(&build.id, build.channel);
                        match marks.is_empty() {
                            true => name.into(),
                            false => format!("{name} ({})", marks.join(", ")).into(),
                        }
                    })
                    .collect();
                let chosen = self.chosen(cx).and_then(|wish| wish.build);
                let selected = builds
                    .iter()
                    .position(|build| Some(&build.id) == chosen.as_ref());
                let ids: Vec<String> = builds.iter().map(|build| build.id.clone()).collect();
                let to = self.form.clone();
                div().child(
                    select("core-build", "빌드", &options, selected, Surface::Card).on_select(
                        move |ix, _, cx| {
                            let build = ids[ix].clone();
                            to.update(cx, |form, cx| form.set_build(build, cx));
                        },
                    ),
                )
            }
            None => match form.builds_failed() {
                Some(why) => {
                    let again = self.form.clone();
                    div()
                        .flex()
                        .items_center()
                        .gap(size::FORM_GAP)
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(warning("core-builds", builds_unread(why))),
                        )
                        .child(
                            button("core-builds-again", "다시 받기", BtnStyle::Secondary)
                                .small()
                                .name("빌드 목록 다시 받기")
                                .on_click(move |_, _, cx| {
                                    again.update(cx, |form, cx| form.retry_builds(cx));
                                }),
                        )
                }
                None => div().child(
                    div()
                        .text_color(color::DIM)
                        .child(line("core-builds", BUILDS_LOADING)),
                ),
            },
        };
        field("빌드", control)
    }

    /// Whether the server is asked about for so long that it is said.
    fn asks_long(&self) -> bool {
        self.answered != self.asked && self.long == self.asked && self.wish.is_some()
    }

    /// What is to be known before it is pressed.
    /// What is to be looked at before the change, each with the place it has.
    fn warnings(&self, cx: &App) -> Vec<(&'static str, SharedString)> {
        // Nothing else is of any use while the app cannot stop the server.
        if let Some(why) = self.waits(cx) {
            return vec![("core-unheld", why.into())];
        }
        let pack = (self.of_pack == Some(true)).then(|| ("core-pack", PACK_MAY_NOT_FIT.into()));
        let of_the_wish = match &self.answer {
            Answer::Asking => Vec::new(),
            Answer::No(why) => vec![("core-refused", format!("{} {}", why.what, why.fix).into())],
            Answer::Yes { concerns, .. } => concerns
                .iter()
                .map(|concern| match concern {
                    Concern::ContentStops => ("core-content", self.content_stops().into()),
                    Concern::OlderVersion => ("core-older", OLDER.into()),
                    Concern::JavaDoesNotFit => ("core-java", JAVA.into()),
                })
                .collect(),
        };
        pack.into_iter().chain(of_the_wish).collect()
    }

    /// Which of what the server has does not work with the chosen kind.
    fn content_stops(&self) -> String {
        let Some(wish) = &self.wish else {
            return String::new();
        };
        let plugins = takes_plugins(self.now.kind) && !takes_plugins(wish.kind);
        let mods = match (
            mods_of(self.now.kind, self.now.loader),
            mods_of(wish.kind, wish.loader),
        ) {
            (None, _) => false,
            // Quilt loads those of Fabric.
            (Some(Mods::Fabric), Some(Mods::Quilt)) => false,
            (now, then) => now != then,
        };
        let what = match (plugins, mods) {
            (true, true) => "모드나 플러그인",
            (false, true) => "모드",
            _ => "플러그인",
        };
        let rest = if mods {
            "모드가 만든 블록과 아이템은 월드에서 사라질 수 있습니다."
        } else {
            "파일은 그대로 둡니다."
        };
        format!(
            "{}에서는 지금 쓰는 {what}{} 작동하지 않습니다. {rest}",
            kind_name(wish.kind),
            subject(what)
        )
    }
}

/// Which mods a kind of server loads.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Mods {
    Fabric,
    Quilt,
    Forge,
    NeoForge,
}

fn mods_of(kind: ServerKind, loader: Option<ArclightLoader>) -> Option<Mods> {
    match (kind, loader) {
        (ServerKind::Fabric, _) | (ServerKind::Arclight, Some(ArclightLoader::Fabric)) => {
            Some(Mods::Fabric)
        }
        (ServerKind::Quilt, _) => Some(Mods::Quilt),
        (ServerKind::Forge, _) | (ServerKind::Arclight, Some(ArclightLoader::Forge)) => {
            Some(Mods::Forge)
        }
        (ServerKind::NeoForge, _) | (ServerKind::Arclight, Some(ArclightLoader::NeoForge)) => {
            Some(Mods::NeoForge)
        }
        _ => None,
    }
}

fn takes_plugins(kind: ServerKind) -> bool {
    use ServerKind as Kind;
    matches!(
        kind,
        Kind::Paper | Kind::Purpur | Kind::Spigot | Kind::Arclight
    )
}

/// One field of the window: what it is on the left, the choice on the right.
fn field(name: &'static str, control: impl IntoElement) -> Div {
    div()
        .flex()
        .items_start()
        .gap(size::DIALOG_GAP)
        .child(
            div()
                .w(size::DIALOG_LABEL)
                .flex_none()
                // Level with the first line of what is beside it.
                .min_h(size::CHOICE_CHIP)
                .flex()
                .items_center()
                .text(text::LABEL)
                .child(name),
        )
        .child(div().flex_1().min_w_0().child(control))
}

/// The places a warning of the change can stand in, from the top.
const WARNINGS: [(&str, &str); 6] = [
    ("core-unheld", "core-unheld-place"),
    ("core-pack", "core-pack-place"),
    ("core-refused", "core-refused-place"),
    ("core-content", "core-content-place"),
    ("core-older", "core-older-place"),
    ("core-java", "core-java-place"),
];

/// The warnings, which open and close with the choice that they are of.
fn said_first(
    warnings: Vec<(&'static str, SharedString)>,
) -> Reveal<Vec<(&'static str, SharedString)>> {
    let any = (!warnings.is_empty()).then_some(warnings);
    reveal("core-warnings", any, |warnings, _, _| {
        let places = WARNINGS.map(|(id, place)| {
            let said = warnings.iter().find(|(of, _)| *of == id);
            let said = said.map(|(_, said)| said.clone());
            reveal(place, said, move |said, _, _| warning(id, said)).gap(size::FORM_GAP)
        });
        div().flex().flex_col().gap(size::FORM_GAP).children(places)
    })
    .gap(size::DIALOG_GAP)
}

/// Something to look at before going on.
pub(crate) fn warning(id: &'static str, said: impl Into<SharedString>) -> Div {
    div()
        .text(text::BODY)
        .text_color(color::WAIT)
        .child(line(id, said))
}

impl Render for CoreWindow {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let warnings = self.warnings(cx);
        div()
            .id("core-window")
            .flex()
            .flex_col()
            .gap(size::DIALOG_GAP)
            .child(self.kinds(cx))
            .child(self.loaders(cx))
            .child(self.versions(cx))
            .child(self.builds(cx))
            .child(said_first(warnings))
            .child(
                reveal("core-asks", self.asks_long().then_some(()), |(), _, _| {
                    div()
                        .text_color(color::DIM)
                        .child(line("core-asking", ASKING))
                })
                .gap(size::DIALOG_GAP),
            )
            .child(
                div()
                    .text_color(color::DIM)
                    .child(line("core-backup-first", BACKUP_FIRST)),
            )
    }
}
