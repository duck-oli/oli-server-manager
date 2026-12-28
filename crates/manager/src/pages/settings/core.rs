//! The line "코어" of a server's settings: which core it has, the window that
//! changes it, the question of the undo, and how far either is.
//!
//! The versions and builds are those of the page for adding a server, which
//! the window keeps an [`AddForm`] of its own for.

use std::time::SystemTime;

use gpui_kit::{
    App, AppContext as _, Context, Div, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, Styled as _, Subscription, Window,
    component::WindowExt as _, div, prelude::FluentBuilder as _,
};
use mcsm_core::{
    backup::{Stage, Work},
    core_change::{CanChange, Concern, CoreWish, Undo},
    jobs::JobState,
    model::{ArclightLoader, ServerConfig, ServerKind},
    provider::default_build,
};
use mcsm_ui::{
    BtnStyle, Chip, IconName, Surface, button, choice_chips, dialog, moving_bar, progress_bar,
    select, toast,
    tokens::{StyledText as _, color, size, text},
};

use super::{SettingsPage, remove::once, run::note};
use crate::{
    app::{AppModel, CoreDemo, CoreDone, CoreOp},
    backend::CoreSeen,
    downloads::backup_doing,
    messages::{Notice, explain},
    pages::{
        add_server::{
            AddForm, BUILDS_LOADING, KINDS, LOADERS, NO_BUILDS, NO_VERSIONS, build_name,
            builds_unread, description, loader_name,
        },
        backup::text::format_backup_time,
        subject, toward,
    },
    shell::{kind_name, line},
};

const TITLE: &str = "코어 바꾸기";
const CHANGE_NAME: &str = "서버의 코어 바꾸기";
const BACKUP_FIRST: &str = "바꾸기 전에 서버 전체를 백업합니다.";
const BACKUP_NOW: &str = "지금 상태는 먼저 백업합니다.";
const EXCEEDS_TITLE: &str = "그래도 바꿀까요?";
const WOULD_EXCEED: &str = "용량 제한을 넘을 수 있습니다.";
const PLAYERS_TITLE: &str = "서버를 끄고 바꿀까요?";
const AWAY: &str = "백업이 있는 드라이브를 확인해 주세요";
const OLDER: &str = "지금보다 낮은 버전이라 월드가 열리지 않을 수 있습니다.";
const JAVA: &str = "고른 Java가 새 버전에 맞지 않습니다.";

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

/// What the user agreed to in the window.
#[derive(Clone)]
struct Agreed {
    server: String,
    wish: CoreWish,
    seen: CoreSeen,
    may_exceed: bool,
}

/// Which core a server has, as far as choosing another one goes by it.
pub(super) fn core_of(config: &ServerConfig) -> (ServerKind, Option<ArclightLoader>, &str, &str) {
    (config.kind, config.loader, &config.game, &config.build)
}

/// "Paper 26.4.1, 빌드 93". For some kinds the build is the version itself.
fn told_core(config: &ServerConfig) -> String {
    let core = format!("{} {}", kind_name(config.kind), config.game);
    match config.build.as_str() {
        build if build.is_empty() || build == config.game => core,
        build => format!("{core}, 빌드 {build}"),
    }
}

fn is_running(model: &AppModel, id: &str) -> bool {
    model.status_of(id).is_some_and(|state| !state.is_off())
}

/// "3명이 접속해 있습니다", if someone is on the server.
fn players_on(model: &AppModel, id: &str) -> Option<String> {
    if !is_running(model, id) {
        return None;
    }
    let item = model.servers().iter().find(|item| item.id == id)?;
    let online = item.view()?.overview.players.online;
    (online > 0).then(|| format!("{online}명이 접속해 있습니다"))
}

/// The button that goes on, which stops a server that is on.
fn stops(
    model: &Entity<AppModel>,
    id: &str,
    stopping: &'static str,
    else_: &'static str,
) -> impl Fn(&App) -> (SharedString, bool) + use<> {
    let (model, id) = (model.clone(), id.to_string());
    move |cx| {
        let label = if is_running(model.read(cx), &id) {
            stopping
        } else {
            else_
        };
        (label.into(), true)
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
                CoreDemo::Window(kind, game) => page.open_core_window(kind, game, window, cx),
                CoreDemo::Players => page.ask_players_of_demo(window, cx),
                CoreDemo::Undo => page.open_undo(window, cx),
                CoreDemo::Change => page.start_demo_change(window, cx),
                // Of the app's settings.
                CoreDemo::Kept => {}
            });
        })
        .detach();
    }

    fn demo_wish(&self, cx: &Context<Self>) -> Option<Agreed> {
        let config = self.config(cx)?;
        Some(Agreed {
            server: self.server.clone()?,
            wish: CoreWish {
                kind: ServerKind::Purpur,
                loader: None,
                game: config.game,
                build: None,
            },
            seen: CoreSeen::stand_in(0),
            may_exceed: false,
        })
    }

    fn ask_players_of_demo(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(agreed) = self.demo_wish(cx) {
            self.ask_players(agreed, window, cx);
        }
    }

    fn start_demo_change(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(agreed) = self.demo_wish(cx) {
            self.start_change(agreed, window, cx);
        }
    }

    /// [바꾸기] and [되돌리기] of the line: what is not saved is asked about
    /// first, as the files can be others afterwards.
    fn ask_core(&mut self, undo: bool, window: &mut Window, cx: &mut Context<Self>) {
        let (page, of) = (cx.entity().downgrade(), self.server.clone());
        let then = once(move |window, cx| {
            let _ = page.update(cx, |page, cx| {
                if page.server != of {
                    return;
                }
                if undo {
                    page.open_undo(window, cx);
                } else {
                    page.open_core_window(None, None, window, cx);
                }
            });
        });
        self.ask_to_leave(then, window, cx);
    }

    /// The window that changes the core, with `kind` and `game` chosen in
    /// place of those of the server.
    fn open_core_window(
        &mut self,
        kind: Option<ServerKind>,
        game: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if window.has_active_dialog(cx) {
            return;
        }
        let Some((server, config)) = self.server.clone().zip(self.config(cx)) else {
            return;
        };
        let model = self.model.clone();
        let view = cx.new(|cx| CoreWindow::new(model, server, config, kind, game, cx));
        let page = cx.entity().downgrade();
        let (state, chosen) = (view.clone(), view.clone());
        dialog(TITLE)
            .wide()
            .body(move |_, _| view.clone())
            .live_action(
                move |cx| {
                    let window = state.read(cx);
                    (window.label(cx).into(), window.agreed(cx).is_some())
                },
                BtnStyle::Primary,
                move |window, cx| {
                    let Some(agreed) = chosen.read(cx).agreed(cx) else {
                        return false;
                    };
                    let page = page.clone();
                    window.defer(cx, move |window, cx| {
                        let _ = page.update(cx, |page, cx| {
                            if agreed.may_exceed {
                                page.ask_exceeds(agreed, window, cx);
                            } else {
                                page.ask_players(agreed, window, cx);
                            }
                        });
                    });
                    true
                },
            )
            .open(window, cx);
    }

    /// As a backup of one's own is asked about that goes over the limit.
    fn ask_exceeds(&mut self, agreed: Agreed, window: &mut Window, cx: &mut Context<Self>) {
        let page = cx.entity().downgrade();
        let button_ = stops(&self.model, &agreed.server, "끄고 바꾸기", "바꾸기");
        dialog(EXCEEDS_TITLE)
            .text(WOULD_EXCEED)
            .live_action(button_, BtnStyle::Primary, move |window, cx| {
                let (page, agreed) = (page.clone(), agreed.clone());
                window.defer(cx, move |window, cx| {
                    let _ = page.update(cx, |page, cx| page.ask_players(agreed, window, cx));
                });
                true
            })
            .open(window, cx);
    }

    /// Asks before those who are on the server are put off it.
    fn ask_players(&mut self, agreed: Agreed, window: &mut Window, cx: &mut Context<Self>) {
        let Some(players) = players_on(self.model.read(cx), &agreed.server) else {
            self.start_change(agreed, window, cx);
            return;
        };
        let page = cx.entity().downgrade();
        dialog(PLAYERS_TITLE)
            .text(players)
            .careful_action("끄고 바꾸기", BtnStyle::Primary, move |window, cx| {
                let (page, agreed) = (page.clone(), agreed.clone());
                window.defer(cx, move |window, cx| {
                    let _ = page.update(cx, |page, cx| page.start_change(agreed, window, cx));
                });
                true
            })
            .open(window, cx);
    }

    fn start_change(&mut self, agreed: Agreed, window: &mut Window, cx: &mut Context<Self>) {
        let Agreed {
            server, wish, seen, ..
        } = agreed;
        let game = &wish.game;
        let said = format!("{} {game}{} 바꿨습니다", kind_name(wish.kind), toward(game));
        let done = self
            .model
            .update(cx, |model, cx| model.change_core(&server, wish, seen, cx));
        cx.spawn_in(window, async move |page, cx| match done.await {
            CoreDone::Changed => {
                let _ = cx.update(|window, cx| toast(said).show(window, cx));
            }
            // Asked anew, with what the server is now.
            CoreDone::Stale => {
                let _ = page.update_in(cx, |page, window, cx| {
                    if page.server.as_ref() == Some(&server) {
                        page.open_core_window(None, None, window, cx);
                    }
                });
            }
            CoreDone::Failed => {}
        })
        .detach();
    }

    fn open_undo(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if window.has_active_dialog(cx) {
            return;
        }
        let undo = self.core.undo.clone().filter(|undo| undo.reachable);
        let Some((server, undo)) = self.server.clone().zip(undo) else {
            return;
        };
        let core = format!("{} {}", kind_name(undo.kind), undo.game);
        let title = format!("{core}{} 되돌릴까요?", toward(&undo.game));
        let said = format!("{core}{} 되돌렸습니다", toward(&undo.game));
        let when = format_backup_time(undo.at, SystemTime::now());
        let back = format!(
            "서버 전체가 {when}, 코어를 바꾸기 전으로 돌아갑니다. 그 뒤에 플레이한 내용은 사라집니다."
        );
        let button_ = stops(&self.model, &server, "끄고 되돌리기", "되돌리기");
        let (model, of) = (self.model.clone(), server.clone());
        let done_model = self.model.clone();
        dialog(title)
            .body(move |_, cx| {
                let mut said = vec![
                    ("core-undo-back", back.clone()),
                    ("core-undo-first", BACKUP_NOW.to_string()),
                ];
                let players = players_on(model.read(cx), &of);
                said.extend(players.map(|players| ("core-undo-players", players)));
                lines(said)
            })
            .live_action(button_, BtnStyle::Primary, move |window, cx| {
                let done =
                    done_model.update(cx, |model, cx| model.undo_core(&server, undo.clone(), cx));
                let said = said.clone();
                window
                    .spawn(cx, async move |cx| {
                        if done.await == CoreDone::Changed {
                            let _ = cx.update(|window, cx| toast(said).show(window, cx));
                        }
                    })
                    .detach();
                true
            })
            .open(window, cx);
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
        let job = model.backup_job_of(&id).filter(|job| {
            matches!(job.state, JobState::Active)
                && (job.work == Work::Core || (op.is_some() && job.work == Work::Restore))
        });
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
            // The core that is being got can be given up; what follows cannot.
            let cancel = job
                .filter(|job| job.stage == Stage::Fetching)
                .map(|job| job.id);
            let name = if undoing {
                "코어 되돌리기 취소"
            } else {
                "코어 바꾸기 취소"
            };
            let control = div()
                .w(size::FORM_CONTROL)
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
                            .on_click(cx.listener(move |page, _, _, cx| {
                                page.model
                                    .update(cx, |model, cx| model.cancel_backup(job, cx));
                            })),
                    )
                }));
            return (notes, control);
        }
        let back = self.core.undo.as_ref().map(|undo| {
            let label = format!(
                "{} {}{} 되돌리기",
                kind_name(undo.kind),
                undo.game,
                toward(&undo.game)
            );
            button("undo-core", label, BtnStyle::Secondary)
                .icon(IconName::Undo2)
                .disabled(!undo.reachable)
                .when(!undo.reachable, |this| this.reason(AWAY))
                .on_click(cx.listener(|page, _, window, cx| page.ask_core(true, window, cx)))
        });
        if self.core.undo.as_ref().is_some_and(|undo| !undo.reachable) {
            notes.push(note("core-undo-away", AWAY).text_color(color::WAIT));
        }
        let change = button("change-core", "바꾸기", BtnStyle::Secondary)
            .name(CHANGE_NAME)
            .on_click(cx.listener(|page, _, window, cx| page.ask_core(false, window, cx)));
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

/// What is chosen in the window, and what the core says of it.
struct CoreWindow {
    model: Entity<AppModel>,
    server: String,
    /// The server as it was when the window came.
    now: ServerConfig,
    form: Entity<AddForm>,
    /// The kinds that cannot be chosen at all, with why.
    refused: Vec<(ServerKind, SharedString)>,
    /// The wish that was asked about last, and the number of that asking.
    wish: Option<CoreWish>,
    asked: u64,
    answer: Answer,
    _heard: [Subscription; 2],
}

impl CoreWindow {
    fn new(
        model: Entity<AppModel>,
        server: String,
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
            // Whether the server is on goes into the button.
            cx.observe(&model, |_, _, cx| cx.notify()),
        ];
        let refused = backend.refused_core_kinds(&server);
        cx.spawn(async move |window, cx| {
            let refused = refused.await;
            let _ = window.update(cx, |window, cx| {
                window.refused = refused
                    .into_iter()
                    .map(|(kind, why)| (kind, explain(&why).what.into()))
                    .collect();
                cx.notify();
            });
        })
        .detach();
        let mut window = CoreWindow {
            model,
            server,
            now,
            form,
            refused: Vec::new(),
            wish: None,
            asked: 0,
            answer: Answer::Asking,
            _heard: heard,
        };
        window.follow(cx);
        window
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
            .can_change_core(&self.server, wish);
        cx.spawn(async move |window, cx| {
            let answer = answer.await;
            let _ = window.update(cx, |window, cx| {
                // Another choice was made meanwhile.
                if window.asked != asked {
                    return;
                }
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
        let form = self.form.read(cx);
        // Without a list the newest is taken, if it cannot be read at all.
        let builds = match form.builds() {
            Some(builds) => !builds.is_empty(),
            None => form.builds_failed().is_some(),
        };
        let ready = self.wish.as_ref() == Some(&wish) && !self.is_as_now(&wish) && builds;
        ready.then(|| Agreed {
            server: self.server.clone(),
            wish,
            seen: seen.clone(),
            may_exceed,
        })
    }

    fn label(&self, cx: &App) -> &'static str {
        if is_running(self.model.read(cx), &self.server) {
            "끄고 바꾸기"
        } else {
            "바꾸기"
        }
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
        field("종류", kinds)
    }

    fn loaders(&self, cx: &App) -> Option<Div> {
        let form = self.form.read(cx);
        let chosen = form.loader()?;
        let chips = LOADERS
            .iter()
            .map(|loader| {
                let name = format!("{} 로더", loader_name(*loader));
                Chip::new(loader_name(*loader)).name(name)
            })
            .collect();
        let selected = LOADERS.iter().position(|loader| *loader == chosen);
        let to = self.form.clone();
        let loaders = choice_chips("core-loaders", chips, selected)
            .name("모드 로더")
            .at_start()
            .on_select(move |ix, _, cx| {
                to.update(cx, |form, cx| form.set_loader(LOADERS[ix], cx));
            });
        Some(field("로더", loaders))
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

    /// What is to be known before it is pressed.
    fn warnings(&self) -> Vec<Div> {
        match &self.answer {
            Answer::Asking => Vec::new(),
            Answer::No(why) => vec![warning("core-refused", format!("{} {}", why.what, why.fix))],
            Answer::Yes { concerns, .. } => concerns
                .iter()
                .map(|concern| match concern {
                    Concern::ContentStops => warning("core-content", self.content_stops()),
                    Concern::OlderVersion => warning("core-older", OLDER),
                    Concern::JavaDoesNotFit => warning("core-java", JAVA),
                })
                .collect(),
        }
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

/// Something to look at before going on.
fn warning(id: &'static str, said: impl Into<SharedString>) -> Div {
    div()
        .text(text::BODY)
        .text_color(color::WAIT)
        .child(line(id, said))
}

impl Render for CoreWindow {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let warnings = self.warnings();
        div()
            .id("core-window")
            .flex()
            .flex_col()
            .gap(size::DIALOG_GAP)
            .child(self.kinds(cx))
            .children(self.loaders(cx))
            .child(self.versions(cx))
            .child(self.builds(cx))
            .when(!warnings.is_empty(), |this| {
                this.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(size::FORM_GAP)
                        .children(warnings),
                )
            })
            .child(
                div()
                    .text_color(color::DIM)
                    .child(line("core-backup-first", BACKUP_FIRST)),
            )
    }
}
