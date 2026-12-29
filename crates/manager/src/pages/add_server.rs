//! Making a new server, or adding a folder that has one. What the user chose
//! is kept in [`AddForm`]; this draws it, and the progress of a server that is
//! being made.

mod form;
mod packs;
mod progress;

use self::form::NewServerView;
use std::{
    cell::RefCell,
    path::PathBuf,
    time::{Duration, SystemTime},
};

use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Div, Entity, FocusHandle, InteractiveElement as _,
    IntoElement, ParentElement as _, PathPromptOptions, Pixels, Render, RenderOnce, ScrollHandle,
    SharedString, StatefulInteractiveElement as _, Styled as _, Subscription, TestSupportExt as _,
    Window, div, prelude::FluentBuilder as _,
};
use gpui_kit::{base::ElementExt as _, component::WindowExt as _};
use mcsm_core::{
    install::{InstallWarning, may_have_log4j_hole},
    model::{ArclightLoader, JavaChoice, JavaVendor, LaunchSpec, ServerConfig, ServerKind},
    provider::Channel,
};
use mcsm_ui::{
    BtnStyle, Chip, InputState, Reveal, Rise as _, Surface, arriving, button, card, choice_chips,
    coming_or_going,
    controls::Chips,
    fields::InputEvent,
    keyboard_scroll, link, reveal, segmented, select, switch, text_input,
    tokens::{StyledText as _, color, radius, size, text},
    with_scrollbar,
};

use super::{
    OWN_FOLDER,
    memory::{MemoryField, gigabytes, memory_control},
    said_of_locked, subject, vendor_name,
};
use crate::{
    app::{AppModel, WAITS, Wanted},
    eula::eula_dialog,
    messages::{Notice, explain_warning},
    pages::path_line,
    shell::{kind_name, line},
    win,
};

pub use form::{
    AddForm, Existing, Field, Java, KINDS, LOADERS, Listed, Look, MAX_NAME, Mode, NewServer,
    Ticket, description, java_for, suggested_memory,
};
pub use progress::plain_line;

pub const TITLE: &str = "서버 추가";

/// Where the maker of Forge takes support.
const FORGE_SUPPORT: &str = "https://www.patreon.com/LexManos/";

const SPIGOT_TAKES_LONG: &str = "처음에는 오래 걸립니다";
/// What the list of builds says while there is none, and why.
pub(crate) const BUILDS_LOADING: &str = "빌드 목록을 불러오는 중입니다";
pub(crate) const NO_BUILDS: &str = "이 버전에는 설치할 수 있는 빌드가 없습니다";
pub(crate) const NO_VERSIONS: &str = "버전 목록이 없습니다";

pub(crate) fn builds_unread(why: &Notice) -> String {
    format!("빌드 목록을 받지 못했습니다. {}", why.fix)
}
// An orange word says which row it is about.
const KIND_UNSURE: &str = "종류를 확인해 주세요";
const KIND_MISSING: &str = "종류를 찾지 못했습니다. 직접 고르세요";
const LOADER_MISSING: &str = "모드 로더를 찾지 못했습니다. 직접 고르세요";
const GAME_MISSING: &str = "버전을 찾지 못했습니다. 직접 고르세요";
const LAUNCH_UNSURE: &str = "실행 파일을 확인해 주세요";
const LAUNCH_MISSING: &str = "실행 파일을 찾지 못했습니다. 직접 고르세요";
const TRUST: &str = "서버를 켜면 이 폴더의 파일이 실행됩니다. 믿는 폴더만 추가하세요.";
const FOLDER_CHANGED: &str = "그 사이에 폴더가 바뀌어 다시 살펴봤습니다. 내용을 확인해 주세요.";
const NO_PICKER: &str = "고르는 창을 열지 못했습니다. 다시 눌러 보세요.";
const OLD_JAVA_8: &str =
    "Mojang의 Java 8은 2015년 버전이라 보안 수정이 없고 네트워크 사용량을 볼 수 없습니다";

/// What is said of a Java of this PC that is too old for the server.
fn said_too_old((has, needs): (u32, u32)) -> String {
    format!(
        "Java {has}입니다. 이 버전에는 Java {needs}{} 필요합니다",
        subject(needs)
    )
}

/// How many kinds stand in a line of `room`: all of them if their cells are
/// wide enough, or else on two lines of one length.
fn kind_columns(kinds: usize, room: Pixels) -> u16 {
    let gaps = size::FORM_GAP * kinds.saturating_sub(1) as f32;
    let fit = size::KIND_CELL_MIN * kinds as f32 + gaps <= room;
    let columns = if fit { kinds } else { kinds.div_ceil(2) };
    columns.max(1) as u16
}

/// A list that is older says when it was read.
const OLD_LIST: Duration = Duration::from_secs(24 * 3600);
/// Not fewer than the rows the form can have, with those that are not there.
const ROWS: usize = 18;

pub(crate) fn loader_name(loader: ArclightLoader) -> &'static str {
    match loader {
        ArclightLoader::Forge => "Forge",
        ArclightLoader::NeoForge => "NeoForge",
        ArclightLoader::Fabric => "Fabric",
    }
}

pub(crate) fn build_name(id: &str, channel: Channel) -> String {
    match channel {
        Channel::Stable => id.to_string(),
        Channel::Test => format!("{id}, 시험판"),
    }
}

fn launch_name(launch: &LaunchSpec) -> String {
    match launch {
        LaunchSpec::Jar { file } => file.clone(),
        LaunchSpec::ArgFiles { files } => files.join(", "),
    }
}

fn caption(id: impl Into<SharedString>, text_: impl Into<SharedString>) -> Div {
    let id: SharedString = id.into();
    div()
        .text(text::CAPTION)
        .text_color(color::DIM)
        .child(line(id, text_))
}

/// Something to look at before going on.
fn warning(id: impl Into<SharedString>, text_: impl Into<SharedString>) -> Div {
    caption(id, text_).text_color(color::WAIT)
}

/// A [`warning`] below a control, that is there or not.
fn warns(id: &'static str, said: Option<impl Into<SharedString>>) -> Reveal<SharedString> {
    reveal(id, said.map(Into::into), move |said, _, _| {
        warning(id, said)
    })
    .gap(size::FORM_GAP)
}

/// What is told of the chosen kind.
fn about_kind(id: &'static str, kind: Option<ServerKind>) -> Reveal<&'static str> {
    reveal(id, kind.map(description), move |said, window, cx| {
        let part = arriving(id, said, window, cx);
        let said = caption(id, said);
        said.risen(part, Pixels::ZERO)
    })
    .gap(size::FORM_GAP)
}

/// The way to support Forge, while that is the kind.
fn supports_forge(id: &'static str, kind: Option<ServerKind>) -> Reveal<()> {
    let is_forge = kind == Some(ServerKind::Forge);
    reveal(
        format!("{id}-row"),
        is_forge.then_some(()),
        move |(), _, _| forge_support(id),
    )
    .gap(size::FORM_GAP)
}

/// Which loader Arclight runs, `None` if that is not known.
pub(crate) type Loader = Option<usize>;

pub(crate) fn loader_choice(
    id: &'static str,
    selected: Loader,
    choose: impl Fn(usize, &mut App) + 'static,
) -> Chips {
    let chips = LOADERS
        .iter()
        .map(|loader| {
            let name = format!("{} 로더", loader_name(*loader));
            Chip::new(loader_name(*loader)).name(name)
        })
        .collect();
    choice_chips(id, chips, selected)
        .at_start()
        .name("모드 로더")
        .on_select(move |ix, _, cx| choose(ix, cx))
}

/// A value that is only shown.
fn value(id: impl Into<SharedString>, text_: impl Into<SharedString>) -> Div {
    let id: SharedString = id.into();
    div().min_w_0().child(line(id, text_))
}

/// A path or options, as they are.
fn mono(id: impl Into<SharedString>, text_: impl Into<SharedString>) -> Div {
    value(id, text_).text(text::CONSOLE).text_color(color::DIM)
}

/// What opens the dialog of Windows, without holding up the screen. `chosen`
/// gets the path that was taken, if one was; `form` is told if the dialog did
/// not open, for what `ticket` was taken for.
fn ask_path(
    directories: bool,
    form: Entity<AddForm>,
    ticket: Ticket,
    cx: &mut App,
    chosen: impl FnOnce(PathBuf, &mut App) + 'static,
) {
    let paths = cx.prompt_for_paths(PathPromptOptions {
        files: !directories,
        directories,
        multiple: false,
        prompt: None,
    });
    cx.spawn(async move |cx| match paths.await {
        Ok(Ok(Some(mut paths))) => {
            if let Some(path) = paths.pop() {
                cx.update(|cx| chosen(path, cx));
            }
        }
        // Its text can name a folder of the user.
        Ok(Err(_)) => {
            tracing::warn!("cannot open the dialog for files");
            cx.update(|cx| form.update(cx, |form, cx| form.picker_failed(ticket, cx)));
        }
        _ => {}
    })
    .detach();
}

/// Asks for a path for `field` of the form, and hands it over only if nothing
/// else was asked or set for it meanwhile.
fn pick(
    directories: bool,
    field: Field,
    form: &Entity<AddForm>,
    cx: &mut App,
    chosen: impl FnOnce(&mut AddForm, PathBuf, Ticket, &mut Context<AddForm>) + 'static,
) {
    let ticket = form.update(cx, |form, _| form.ticket(field));
    let to = form.clone();
    ask_path(directories, form.clone(), ticket, cx, move |path, cx| {
        to.update(cx, |form, cx| {
            if form.holds(ticket) {
                chosen(form, path, ticket, cx);
            }
        });
    });
}

/// Tells the model that a dialog of consent of this page is gone, so that the
/// shell puts up one that waited for it.
fn dialog_gone(model: &Entity<AppModel>, cx: &mut App) {
    model.update(cx, |_, cx| cx.notify());
}

pub struct AddServerPage {
    model: Entity<AppModel>,
    form: Entity<AddForm>,
    name: Entity<InputState>,
    /// The form's name that the field was last given or gave. The field is
    /// only set when the form says something else: what was typed reaches the
    /// form a moment after it is in the field.
    shown_name: String,
    memory: Option<MemoryField>,
    /// How much of what is below the ways of adding a server has arrived.
    arrived: f32,
    builds_open: bool,
    /// Whether the lines of an installer are shown, the box they are in, and
    /// the last one that was shown.
    output_open: bool,
    output_scroll: ScrollHandle,
    /// Of the page of a job, which scrolls if it is taller than the window.
    job_scroll: ScrollHandle,
    output_last: Option<String>,
    scroll: ScrollHandle,
    /// The form of a saved folder, to scroll it by keyboard.
    card_focus: FocusHandle,
    /// The record of an installer, likewise.
    output_focus: FocusHandle,
    /// One for each line of the form, to bring the focused one into view.
    rows: [FocusHandle; ROWS],
    /// The width inside the card, as the window is now.
    room: Pixels,
    /// Whether the form is longer than its card, as it was last laid out: what
    /// is said of a line that can be out of sight is then said below the card.
    scrolls: bool,
    focused_row: Option<usize>,
    /// "모드팩", once it was in front.
    packs: Option<packs::PackView>,
    _subscriptions: Vec<Subscription>,
}

impl AddServerPage {
    pub fn new(model: Entity<AppModel>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let form = model.read(cx).add_form().clone();
        let name = cx.new(|cx| InputState::new(window, cx).placeholder("예: 겨울 서버"));
        let typed = cx.subscribe(&name, |page: &mut Self, name, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                let name = name.read(cx).value();
                page.shown_name = name.to_string();
                page.form.update(cx, |form, cx| form.set_name(&name, cx));
            }
        });
        let pack_form = model.read(cx).pack_form().clone();
        let subscriptions = vec![
            typed,
            cx.observe(&pack_form, |page: &mut Self, _, cx| {
                page.settle_pack_web(cx);
                cx.notify();
            }),
            cx.observe(&model, |page: &mut Self, _, cx| {
                page.settle_pack_web(cx);
                cx.notify();
            }),
            cx.observe(&form, |_, _, cx| cx.notify()),
        ];
        AddServerPage {
            model,
            form,
            name,
            shown_name: String::new(),
            memory: None,
            scrolls: false,
            arrived: 1.,
            builds_open: false,
            output_open: false,
            output_scroll: ScrollHandle::new(),
            job_scroll: ScrollHandle::new(),
            output_last: None,
            scroll: ScrollHandle::new(),
            card_focus: cx.focus_handle(),
            output_focus: cx.focus_handle(),
            rows: std::array::from_fn(|_| cx.focus_handle()),
            focused_row: None,
            room: Pixels::ZERO,
            packs: None,
            _subscriptions: subscriptions,
        }
    }

    /// Puts what the form says into the controls that keep a value of their own.
    fn fill(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let form = self.form.read(cx);
        let name = form.name().to_string();
        let memory = form.memory().zip(form.memory_total());
        if self.shown_name != name {
            self.shown_name = name.clone();
            self.name
                .update(cx, |input, cx| input.set_value(name, window, cx));
        }
        let Some((memory, total)) = memory else {
            return;
        };
        MemoryField::fill(
            &mut self.memory,
            memory,
            total,
            window,
            cx,
            |page, mb, cx| {
                page.form.update(cx, |form, cx| form.set_memory(mb, cx));
            },
        );
    }

    /// Scrolls the form, whose scroll is `scroll`, to the row the keyboard moved
    /// to.
    fn follow_focus(&mut self, scroll: ScrollHandle, window: &mut Window, cx: &mut Context<Self>) {
        let focused = self
            .rows
            .iter()
            .position(|row| row.contains_focused(window, cx));
        if focused != self.focused_row {
            self.focused_row = focused;
            if let Some(row) = focused
                && window.last_input_was_keyboard()
            {
                // Before each line stands the room between it and the one above.
                scroll.scroll_to_item(row * 2 + 1);
                cx.notify();
            }
        }
    }

    // The rows

    fn kind_row(&self, cx: &mut Context<Self>) -> Div {
        let form = self.form.read(cx);
        let existing = form.existing().filter(|_| form.mode == Mode::Existing);
        let kind = form.kind();
        let chips = KINDS
            .iter()
            .map(|kind| Chip::new(kind_name(*kind)).description(description(*kind)))
            .collect();
        let selected = kind.and_then(|kind| KINDS.iter().position(|k| *k == kind));
        let to = self.form.clone();
        let kinds = choice_chips("kinds", chips, selected)
            .cells(kind_columns(KINDS.len(), self.room))
            .name("종류");
        let control = column().child(kinds.on_select(move |ix, _, cx| {
            to.update(cx, |form, cx| form.set_kind(KINDS[ix], cx));
        }));
        let slow = kind == Some(ServerKind::Spigot) && existing.is_none();
        let mark = existing.and_then(|existing| match existing.kind {
            None => Some(KIND_MISSING),
            Some(_) => existing.kind_unsure().then_some(KIND_UNSURE),
        });
        let control = control
            .child(about_kind("kind-about", kind))
            .child(warns("spigot", slow.then_some(SPIGOT_TAKES_LONG)))
            .child(warns("kind-mark", mark))
            .child(supports_forge("forge", kind));
        cell("종류", None, control)
    }

    /// The loader, if the kind has one.
    fn loader(&self, cx: &App) -> Option<Loader> {
        let form = self.form.read(cx);
        (form.kind() == Some(ServerKind::Arclight)).then(|| {
            let loader = form.loader()?;
            LOADERS.iter().position(|l| *l == loader)
        })
    }

    fn loader_row(&self, selected: Loader) -> Div {
        let to = self.form.clone();
        let loaders = loader_choice("loaders", selected, move |ix, cx| {
            to.update(cx, |form, cx| form.set_loader(LOADERS[ix], cx));
        });
        let missing = selected.is_none().then_some(LOADER_MISSING);
        let control = column().child(loaders).child(warns("loader-mark", missing));
        cell("모드 로더", None, control)
    }

    fn game_row(&self, cx: &mut Context<Self>) -> Div {
        let form = self.form.read(cx);
        let versions = form.versions();
        let selected = form
            .game()
            .and_then(|game| versions.iter().position(|v| v == game));
        let read = form.list_read_at().filter(|at| {
            SystemTime::now()
                .duration_since(*at)
                .is_ok_and(|age| age > OLD_LIST)
        });
        let read = read.map(win::local_time).map(|at| {
            format!(
                "{}월 {}일 {:02}:{:02}에 받은 목록입니다",
                at.wMonth, at.wDay, at.wHour, at.wMinute
            )
        });
        let missing = form.mode == Mode::Existing && form.game().is_none();
        let empty = versions.is_empty().then_some(NO_VERSIONS);
        let test = form.test_versions();
        let gone = form
            .version_gone()
            .then_some("새로 받은 목록에 없는 버전입니다");

        let options: Vec<SharedString> = versions.iter().cloned().map(Into::into).collect();
        let to = self.form.clone();
        let toggle = self.form.clone();
        // On the line of the name, at its right.
        let tests = div()
            .flex()
            .items_center()
            .gap(size::FORM_GAP)
            .text(text::CAPTION)
            .text_color(color::DIM)
            .child("시험 버전도 보기")
            .child(switch("test-versions", "시험 버전도 보기", test).on_change(
                move |on, _, cx| {
                    toggle.update(cx, |form, cx| form.set_test_versions(on, cx));
                },
            ));
        let control = column()
            .child(
                select("game", "버전", &options, selected, Surface::Card).on_select(
                    move |ix, _, cx| {
                        let game = versions[ix].clone();
                        to.update(cx, |form, cx| form.set_game(game, cx));
                    },
                ),
            )
            .children(read.map(|read| caption("list-read", read)))
            .child(warns("version-gone", gone))
            .child(warns("game-mark", missing.then_some(GAME_MISSING)))
            .child(warns("no-versions", empty));
        cell("버전", Some(tests.into_any_element()), control)
    }

    fn build_row(&self, drawn: &NewServerView, cx: &mut Context<Self>) -> Div {
        let form = self.form.read(cx);
        let builds = drawn.builds.as_deref();
        let build = drawn.build.as_ref();
        let summary = match (builds, build) {
            (Some(_), Some(build)) => value(
                "build",
                format!("빌드 {}", build_name(&build.id, build.channel)),
            ),
            (Some(_), None) => warning("build", NO_BUILDS),
            (None, _) => match form.builds_failed() {
                Some(why) => warning("build", builds_unread(why)),
                None => caption("build", BUILDS_LOADING),
            },
        };
        let again = builds.is_none() && form.builds_failed().is_some();
        let retry = self.form.clone();
        let dropped = form
            .dropped_build
            .as_ref()
            .map(|build| format!("고른 빌드 {build}이(가) 목록에서 빠져 최신 빌드로 바꿨습니다"));

        let builds = builds.unwrap_or_default();
        let options: Vec<SharedString> = builds
            .iter()
            .map(|b| build_name(&b.id, b.channel).into())
            .collect();
        let selected = build.and_then(|build| builds.iter().position(|b| b.id == build.id));
        let open = self.builds_open && !builds.is_empty();
        let has_builds = !builds.is_empty();
        let ids: Vec<String> = builds.iter().map(|build| build.id.clone()).collect();
        let to = self.form.clone();
        let page = cx.entity();

        let control = column()
            .child(
                // As a field, with the way to the others inside it.
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .min_h(size::CONTROL)
                    .gap(size::FORM_GAP)
                    .pl(size::FIELD_PAD)
                    .pr((size::CONTROL - size::FIELD_BUTTON) / 2.)
                    .rounded(radius::CONTROL)
                    .bg(color::MAIN)
                    .child(summary.flex_1().min_w_0())
                    .when(has_builds, |this| {
                        this.child(
                            button("change-build", "빌드 바꾸기", BtnStyle::Secondary)
                                .small()
                                .expanded(open)
                                .on_click(move |_, _, cx| {
                                    page.update(cx, |page, cx| {
                                        page.builds_open = !page.builds_open;
                                        cx.notify();
                                    });
                                }),
                        )
                    }),
            )
            .child(
                reveal(
                    "builds-list",
                    open.then_some((options, ids, selected)),
                    move |(options, ids, selected), _, _| {
                        select("builds", "빌드", &options, selected, Surface::Card).on_select(
                            move |ix, _, cx| {
                                let build = ids[ix].clone();
                                to.update(cx, |form, cx| form.set_build(build, cx));
                            },
                        )
                    },
                )
                .gap(size::FORM_GAP),
            )
            .child(
                reveal("builds-retry", again.then_some(()), move |(), _, _| {
                    div().flex().justify_end().child(
                        button("builds-again", "다시 받기", BtnStyle::Secondary)
                            .small()
                            .name("빌드 목록 다시 받기")
                            .on_click(move |_, _, cx| {
                                retry.update(cx, |form, cx| form.retry_builds(cx));
                            }),
                    )
                })
                .gap(size::FORM_GAP),
            )
            .child(warns("dropped", dropped));
        cell("빌드", None, control)
    }

    fn launch_row(&self, existing: &Existing, outside: bool) -> Div {
        let options: Vec<SharedString> = existing
            .launches
            .iter()
            .map(|launch| launch_name(launch).into())
            .collect();
        let mark = match existing.launch {
            None => Some(LAUNCH_MISSING),
            Some(_) => existing.launch_unsure().then_some(LAUNCH_UNSURE),
        };
        let (to, picked) = (self.form.clone(), self.form.clone());
        let control = column()
            .child(
                select(
                    "launch",
                    "실행 파일",
                    &options,
                    existing.launch,
                    Surface::Card,
                )
                .on_select(move |ix, _, cx| {
                    to.update(cx, |form, cx| form.set_launch(ix, cx));
                }),
            )
            .child(
                div().flex().justify_end().child(
                    button("pick-jar", "jar 파일 고르기", BtnStyle::Secondary)
                        .small()
                        .on_click(move |_, _, cx| {
                            pick(false, Field::Jar, &picked, cx, |form, file, _, cx| {
                                form.pick_jar(&file, cx);
                            });
                        }),
                ),
            )
            .child(warns("launch-mark", mark))
            .child(warns(
                "jar-outside",
                outside.then_some("서버 폴더 안의 jar 파일을 골라 주세요"),
            ));
        cell("실행 파일", None, control)
    }

    fn name_row(&self, cx: &mut Context<Self>) -> Div {
        let form = self.form.read(cx);
        // A missing name is only said once it matters.
        let error = form.name_error().filter(|_| {
            form.tried || !form.name().trim().is_empty() || form.mode == Mode::Existing
        });
        let field = text_input(&self.name, "이름", Surface::Card);
        let field = match error {
            Some(error) => field.invalid(error),
            None => field,
        };
        cell("이름", None, column().child(field))
    }

    fn memory_row(&self, cx: &mut Context<Self>) -> Div {
        let form = self.form.read(cx);
        let total = form.memory_total();
        let note = total.map(|total| {
            let said = format!("이 PC는 {}입니다", gigabytes(total));
            caption("pc-memory", said).into_any_element()
        });
        let control =
            memory_control("메모리", self.memory.as_ref(), form.memory(), total, None).w_full();
        cell("메모리", note, control)
    }

    /// What is wrong with the folder new servers would be made in.
    fn parent_note(&self, cx: &App) -> Option<SharedString> {
        let is = self.form.read(cx).parent_is()?;
        let one_drive = || {
            is.one_drive
                .then_some("OneDrive 안의 폴더는 월드가 손상될 수 있어 다른 폴더를 권합니다".into())
        };
        if is.own {
            Some(OWN_FOLDER.into())
        } else if !is.writable {
            said_of_locked(
                is.rights,
                "이 폴더에는 쓸 수 없습니다. 다른 폴더를 고르세요",
            )
            .or_else(one_drive)
        } else {
            one_drive()
        }
    }

    fn parent_row(
        &self,
        (parent, default): (Option<PathBuf>, Option<PathBuf>),
        cx: &mut Context<Self>,
    ) -> Div {
        let shown = parent.map(|path| path.display().to_string());
        let to = self.form.clone();
        let control = column()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(size::FORM_GAP)
                    .child(path_line("parent", shown.unwrap_or_default()))
                    .child(
                        button("change-parent", "바꾸기", BtnStyle::Secondary)
                            .name("만들 폴더 바꾸기")
                            .on_click(move |_, _, cx| {
                                let default = default.clone();
                                pick(true, Field::Parent, &to, cx, move |form, dir, _, cx| {
                                    form.set_parent(dir, default.as_deref(), cx);
                                });
                            }),
                    ),
            )
            .child(warns("parent-mark", self.parent_note(cx)));
        cell("만들 폴더", None, control)
    }

    fn java_row(&self, cx: &mut Context<Self>) -> Div {
        let settings_vendor = self
            .model
            .read(cx)
            .settings()
            .map(|settings| settings.java_vendor)
            .unwrap_or_default();
        let form = self.form.read(cx);
        let needed = form.java_needed();
        let java = form.java();
        let automatic = match needed {
            // Adoptium for Java 8, whatever the settings say.
            Some(major) => {
                let vendor = if major == 8 {
                    JavaVendor::Adoptium
                } else {
                    settings_vendor
                };
                format!("자동 ({}, Java {major})", vendor_name(vendor))
            }
            None => "자동".to_string(),
        };
        let mut options: Vec<SharedString> =
            vec![automatic.into(), "Mojang".into(), "Adoptium".into()];
        let selected = match &java.choice {
            JavaChoice::Auto => 0,
            JavaChoice::Vendor(JavaVendor::Mojang) => 1,
            JavaChoice::Vendor(JavaVendor::Adoptium) => 2,
            JavaChoice::Custom { .. } => {
                let major = java.major.map(|major| format!(" (Java {major})"));
                options.push(format!("이 PC의 Java{}", major.unwrap_or_default()).into());
                3
            }
        };
        options.push("이 PC의 Java 고르기".into());
        let last = options.len() - 1;

        let old = java.choice == JavaChoice::Vendor(JavaVendor::Mojang) && needed == Some(8);
        let custom = match &java.choice {
            JavaChoice::Custom { path } => Some(path.display().to_string()),
            _ => None,
        };
        let too_old = form.java_too_old().map(said_too_old);
        let error = form.java_error().cloned();
        let checking = form.java_checking();

        let to = self.form.clone();
        let control = column()
            .child(
                select("java", "Java", &options, Some(selected), Surface::Card).on_select(
                    move |ix, _, cx| {
                        let choice = match ix {
                            0 => JavaChoice::Auto,
                            1 => JavaChoice::Vendor(JavaVendor::Mojang),
                            2 => JavaChoice::Vendor(JavaVendor::Adoptium),
                            ix if ix == last => {
                                pick(false, Field::Java, &to, cx, |form, exe, ticket, cx| {
                                    form.choose_java(exe, ticket, cx);
                                });
                                return;
                            }
                            // The Java of this PC stays.
                            _ => return,
                        };
                        to.update(cx, |form, cx| {
                            form.set_java(
                                Java {
                                    choice,
                                    major: None,
                                },
                                cx,
                            );
                        });
                    },
                ),
            )
            .child(
                reveal("java-checked", checking.then_some(()), |(), _, _| {
                    caption("java-checking", "Java를 확인하는 중입니다")
                })
                .gap(size::FORM_GAP),
            )
            .child(warns("java-old", old.then_some(OLD_JAVA_8)))
            .child(
                reveal("java-custom", custom, |path, _, _| {
                    path_line("java-path", path)
                })
                .gap(size::FORM_GAP),
            )
            .child(warns("java-too-old", too_old))
            .child(
                reveal("java-wrong", error, |why, _, _| {
                    warning("java-error", why.what).child(line("java-error-fix", why.fix))
                })
                .gap(size::FORM_GAP),
            );
        cell("Java", None, control)
    }

    // The modes

    /// A row that stands.
    fn stands(&self, mode: Mode, rows: &mut Vec<AnyElement>, row: Div) {
        let at = rows.len() / 2;
        rows.push(spread(room_of(mode, at), at > 0).into_any_element());
        rows.push(row.track_focus(&self.rows[at]).into_any_element());
    }

    /// A row that is there or not. It keeps its number in the form, so that
    /// those after it keep theirs. `build` can find that the form has nothing
    /// for it any more while it closes: then its place closes without it.
    fn comes<T: Clone + 'static>(
        &self,
        rows: &mut Vec<AnyElement>,
        id: &'static str,
        shown: Option<T>,
        cx: &mut Context<Self>,
        build: impl FnOnce(&Self, T, &mut Context<Self>) -> Option<Div> + 'static,
    ) {
        let at = rows.len() / 2;
        let focus = self.rows[at].clone();
        let page = cx.entity();
        let there = at > 0 && shown.is_some();
        rows.push(spread(room_of(self.form.read(cx).mode, at), there).into_any_element());
        // The forms are not each other's: nothing opens when one takes the
        // place of the other.
        let id = (id, self.form.read(cx).mode as usize);
        let row = reveal(id, shown, move |shown, _, cx| {
            let row = page.update(cx, |page, cx| build(page, shown, cx));
            row.map_or_else(div, |row| row.track_focus(&focus))
        });
        rows.push(row.into_any_element());
    }

    fn new_rows(&self, drawn: &NewServerView, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut rows = Vec::new();
        self.stands(Mode::New, &mut rows, self.kind_row(cx));
        let loader = self.loader(cx);
        self.comes(&mut rows, "loader-row", loader, cx, |page, loader, _| {
            Some(page.loader_row(loader))
        });
        let line = pair(self.game_row(cx), self.name_row(cx));
        self.stands(Mode::New, &mut rows, line);
        let line = pair(self.build_row(drawn, cx), self.memory_row(cx));
        self.stands(Mode::New, &mut rows, line);
        let line = pair(self.java_row(cx), div());
        self.stands(Mode::New, &mut rows, line);
        let parent = (drawn.parent.clone(), drawn.default_parent.clone());
        let line = self.parent_row(parent, cx);
        self.stands(Mode::New, &mut rows, line);
        rows
    }

    fn folder_row(&self, cx: &mut Context<Self>) -> Div {
        let chosen = self
            .form
            .read(cx)
            .folder
            .as_ref()
            .map(|chosen| chosen.dir.display().to_string());
        let to = self.form.clone();
        let control = column().child(
            div()
                .flex()
                .items_center()
                .gap(size::FORM_GAP)
                .children(chosen.map(|dir| path_line("folder", dir)))
                .child(
                    button("pick-folder", "폴더 고르기", BtnStyle::Secondary).on_click(
                        move |_, _, cx| {
                            pick(true, Field::Folder, &to, cx, |form, dir, _, cx| {
                                form.choose_folder(dir, cx);
                            });
                        },
                    ),
                ),
        );
        cell("서버 폴더", None, control)
    }

    fn saved_rows(
        &self,
        rows: &mut Vec<AnyElement>,
        config: Option<&ServerConfig>,
        cx: &mut Context<Self>,
    ) {
        let read_only = |name: &'static str, id: &'static str, text_: String| {
            let shown = column().child(first_line().child(value(id, text_)));
            cell(name, None, shown)
        };
        // What is run is shown as it is, however long.
        let as_is = |name: &'static str, id: &'static str| {
            move |_: &Self, text_: String, _: &mut Context<Self>| {
                let shown = mono(id, text_).max_w_full();
                let shown = column().child(first_line().child(shown));
                Some(cell(name, None, shown))
            }
        };
        // The folder can come from someone else, and these are run. They come
        // first, so that they are seen without scrolling.
        let launch = config.map(|config| launch_name(&config.launch));
        self.comes(
            rows,
            "launch-is",
            launch,
            cx,
            as_is("실행 파일", "saved-launch"),
        );
        let options = config
            .filter(|config| !config.jvm_args.trim().is_empty())
            .map(|config| config.jvm_args.clone());
        self.comes(
            rows,
            "options-are",
            options,
            cx,
            as_is("Java 옵션", "saved-options"),
        );
        let path = config.and_then(|config| match &config.java {
            JavaChoice::Custom { path } => Some(path.display().to_string()),
            _ => None,
        });
        self.comes(rows, "path-is", path, cx, as_is("Java 파일", "saved-path"));
        let who = config.map(|config| {
            let kind = format!("{} {}", kind_name(config.kind), config.game);
            (config.name.clone(), kind)
        });
        self.comes(rows, "who-is", who, cx, move |_, (name, kind), _| {
            let name = read_only("이름", "saved-name", name);
            Some(pair(name, read_only("종류", "saved-kind", kind)))
        });
        let with = config.map(|config| {
            let java = match &config.java {
                JavaChoice::Auto => "자동".to_string(),
                JavaChoice::Vendor(vendor) => vendor_name(*vendor).to_string(),
                JavaChoice::Custom { .. } => "이 PC의 Java".to_string(),
            };
            (gigabytes(config.memory_mb), java)
        });
        self.comes(rows, "with-what", with, cx, move |_, (memory, java), _| {
            let memory = read_only("메모리", "saved-memory", memory);
            Some(pair(memory, read_only("Java", "saved-java", java)))
        });
    }

    fn existing_rows(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut rows = Vec::new();
        self.stands(Mode::Existing, &mut rows, self.folder_row(cx));
        let form = self.form.read(cx);
        let look = form.folder.as_ref().map(|chosen| &chosen.look);
        let looking = matches!(look, Some(Look::Looking)).then_some(());
        let failed = match look {
            Some(Look::Failed(why)) => Some(why.clone()),
            _ => None,
        };
        let saved = match look {
            Some(Look::Saved(saved)) => Some(saved.1.clone()),
            _ => None,
        };
        let is_server = matches!(look, Some(Look::Server(_)));
        self.comes(&mut rows, "looking-row", looking, cx, |_, (), _| {
            Some(row().child(caption("looking", "폴더를 살펴보는 중입니다")))
        });
        self.comes(&mut rows, "failed-row", failed, cx, |_, why, _| {
            Some(
                row().child(
                    column()
                        .child(value("folder-what", why.what).text_color(color::FAIL))
                        .child(value("folder-fix", why.fix).text_color(color::DIM)),
                ),
            )
        });
        self.saved_rows(&mut rows, saved.as_ref(), cx);

        let there = is_server.then_some(());
        // Of another folder nothing of this one is told any more.
        type Row = fn(&AddServerPage, &mut Context<AddServerPage>) -> Div;
        let of_server = |row: Row| {
            move |page: &Self, (): (), cx: &mut Context<Self>| {
                let still = page.form.read(cx).existing().is_some();
                still.then(|| row(page, cx))
            }
        };
        self.comes(&mut rows, "kind-row", there, cx, of_server(Self::kind_row));
        let loader = self.loader(cx).filter(|_| is_server);
        self.comes(&mut rows, "loader-row", loader, cx, |page, loader, _| {
            Some(page.loader_row(loader))
        });
        self.comes(&mut rows, "game-row", there, cx, |page, (), cx| {
            page.form.read(cx).existing()?;
            Some(pair(page.game_row(cx), page.name_row(cx)))
        });
        self.comes(&mut rows, "launch-row", there, cx, |page, (), cx| {
            let form = page.form.read(cx);
            let launch = page.launch_row(form.existing()?, form.jar_outside);
            Some(pair(launch, page.memory_row(cx)))
        });
        self.comes(&mut rows, "java-row", there, cx, |page, (), cx| {
            page.form.read(cx).existing()?;
            Some(pair(page.java_row(cx), div()))
        });
        rows
    }

    /// Below the form: what the page does, and what has to be read before
    /// doing it. It is never scrolled away.
    fn actions(&self, drawn: Option<NewServerView>, cx: &mut Context<Self>) -> Option<Div> {
        let form = self.form.read(cx);
        let mode = form.mode as usize;
        let warns = |id: &'static str, said: Option<SharedString>| {
            reveal((id, mode), said, move |said, _, _| warning(id, said))
        };
        let fails = |id: &'static str, said: Option<String>| {
            reveal(
                (id, mode),
                said.map(SharedString::from),
                move |said, _, _| caption(id, said).text_color(color::FAIL),
            )
        };
        let no_picker = form.picker_error().then(|| NO_PICKER.into());
        let changed = form.folder_changed && form.mode == Mode::Existing;
        // Said here too while the line of the Java can be out of sight. For a
        // new server it is also what keeps the button off.
        let out_of_sight = form.java_too_old().filter(|_| self.scrolls);
        let too_old = out_of_sight.map(|too_old| said_too_old(too_old).into());
        // What kept the last press from doing anything, unless it is said of
        // the chosen folder already.
        let noted = (form.mode == Mode::New)
            .then(|| self.parent_note(cx))
            .flatten();
        let refused = form.refused(form.mode);
        let refused = refused.map(|why| format!("{} {}", why.what, why.fix));
        let refused = refused.filter(|said| noted.as_deref() != Some(said.as_str()));
        // Of a new server it is the folder that Windows refused.
        let (of_new, refused) = match form.mode {
            Mode::New => (refused, None),
            Mode::Existing => (None, refused),
        };
        let of_folder = (noted.clone().filter(|_| self.scrolls), of_new);
        let said = of_folder.0.is_some() || of_folder.1.is_some();
        let default = drawn
            .as_ref()
            .and_then(|drawn| drawn.default_parent.clone());
        let mut notes = vec![
            warns("no-picker", no_picker).into_any_element(),
            warns("folder-changed", changed.then(|| FOLDER_CHANGED.into())).into_any_element(),
            self.with_other_folder(said.then_some(of_folder), default, mode),
            warns("java-too-old", too_old).into_any_element(),
            fails("rights-refused", refused).into_any_element(),
        ];
        // What is run is the folder's own, whoever made it.
        let added = match form.folder.as_ref().map(|chosen| &chosen.look) {
            _ if form.mode == Mode::New => None,
            Some(Look::Saved(saved)) => Some(Some((saved.1.kind, saved.1.game.as_str()))),
            Some(Look::Server(_)) => Some(form.kind().zip(form.game())),
            _ => None,
        };
        let hole = added
            .flatten()
            .is_some_and(|(kind, game)| may_have_log4j_hole(kind, game));
        let hole = hole.then(|| {
            let why = explain_warning(&InstallWarning::OldLog4j);
            format!("{} {}", why.what, why.fix).into()
        });
        notes.push(warns("old-log4j", hole).into_any_element());
        notes.push(warns("trust", added.map(|_| TRUST.into())).into_any_element());
        let mut relist_failed = None;
        let button_ = match form.mode {
            Mode::New => drawn.map(|drawn| self.make_button(drawn, cx)),
            Mode::Existing => match form.folder.as_ref().map(|chosen| &chosen.look) {
                Some(Look::Saved(_)) => {
                    relist_failed = form.relist_failed.clone();
                    let model = self.model.clone();
                    let waits = self.model.read(cx).asks_rights(&Wanted::Relist);
                    let again = button("relist", "다시 추가", BtnStyle::Primary)
                        .disabled(form.relisting())
                        .turns(waits, WAITS)
                        .on_click(move |_, _, cx| {
                            model.update(cx, |model, cx| model.relist_folder(cx));
                        });
                    Some(again.into_any_element())
                }
                Some(Look::Server(_)) => Some(self.add_button(cx)),
                Some(Look::Looking | Look::Failed(_)) | None => None,
            },
        };
        let relist_failed = relist_failed.map(|why| format!("{} {}", why.what, why.fix));
        notes.push(fails("action-failed", relist_failed).into_any_element());
        Some(
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(size::FORM_BAR_ABOVE)
                .mt(size::FORM_BAR_ABOVE)
                .child(div().flex_1().min_w_0().children(notes))
                .children(button_.map(|button_| div().flex_none().child(button_))),
        )
    }

    /// What is said of the folder for new servers, and right beside it the way
    /// to another.
    fn with_other_folder(
        &self,
        said: Option<(Option<SharedString>, Option<String>)>,
        default: Option<PathBuf>,
        mode: usize,
    ) -> AnyElement {
        let to = self.form.clone();
        reveal(("folder-said", mode), said, move |(note, refused), _, _| {
            let refused =
                refused.map(|said| caption("rights-refused", said).text_color(color::FAIL));
            div()
                .flex()
                .items_center()
                .gap(size::FORM_GAP)
                .child(
                    div()
                        .min_w_0()
                        .children(note.map(|note| warning("parent-mark", note)))
                        .children(refused),
                )
                .child(
                    div().flex_none().child(
                        button("other-folder", "폴더 고르기", BtnStyle::Secondary)
                            .small()
                            .on_click(move |_, _, cx| {
                                let default = default.clone();
                                pick(true, Field::Parent, &to, cx, move |form, dir, _, cx| {
                                    form.set_parent(dir, default.as_deref(), cx);
                                });
                            }),
                    ),
                )
        })
        .into_any_element()
    }

    fn make_button(&self, drawn: NewServerView, cx: &App) -> AnyElement {
        let (to, model) = (self.form.clone(), self.model.clone());
        let name = self.name.clone();
        let request = drawn.request;
        let waits = self.model.read(cx).asks_rights(&Wanted::NewServer);
        button("create", "서버 만들기", BtnStyle::Primary)
            .disabled(!drawn.can_make)
            .turns(waits, WAITS)
            .on_click(move |_, window, cx| {
                to.update(cx, |form, cx| {
                    form.tried = true;
                    cx.notify();
                });
                let Some((request, draft)) = request.clone() else {
                    if to.read(cx).name_error().is_some() {
                        name.update(cx, |name, cx| name.focus(window, cx));
                    }
                    return;
                };
                // A second press before the dialog is drawn finds it open.
                if window.has_active_dialog(cx) {
                    return;
                }
                let asked = RefCell::new(Some((request, draft)));
                let (model, cancelled) = (model.clone(), model.clone());
                eula_dialog()
                    .on_cancel(move |_, cx| dialog_gone(&cancelled, cx))
                    .consent("동의하고 만들기", move |_, cx| {
                        if model.read(cx).quitting() {
                            return;
                        }
                        // Taken out, so that it is asked for once.
                        let Some((mut request, draft)) = asked.borrow_mut().take() else {
                            return;
                        };
                        request.eula_accepted = true;
                        model.update(cx, |model, cx| model.make_server(request, draft, cx));
                    })
                    .open(window, cx);
            })
            .into_any_element()
    }

    fn add_button(&self, cx: &mut Context<Self>) -> AnyElement {
        let form = self.form.read(cx);
        let accepted = form
            .existing()
            .is_some_and(|existing| existing.found.eula_accepted);
        let can = form.can_add();
        let (to, model) = (self.form.clone(), self.model.clone());
        let waits = self.model.read(cx).asks_rights(&Wanted::Import);
        button("import", "서버 추가", BtnStyle::Primary)
            .name("이 폴더의 서버 추가")
            .disabled(!can)
            .turns(waits, WAITS)
            .on_click(move |_, window, cx| {
                let Some((request, draft)) = to.read(cx).import_request() else {
                    return;
                };
                if window.has_active_dialog(cx) {
                    return;
                }
                let asked = RefCell::new(Some((request, draft)));
                let cancelled = model.clone();
                let model = model.clone();
                let start = move |eula_accepted, cx: &mut App| {
                    if model.read(cx).quitting() {
                        return;
                    }
                    let Some((mut request, draft)) = asked.borrow_mut().take() else {
                        return;
                    };
                    request.eula_accepted = eula_accepted;
                    model.update(cx, |model, cx| model.add_folder(request, draft, cx));
                };
                // The folder says yes already, or the user is asked.
                if accepted {
                    start(false, cx);
                } else {
                    eula_dialog()
                        .on_cancel(move |_, cx| dialog_gone(&cancelled, cx))
                        .consent("동의하고 추가", move |_, cx| start(true, cx))
                        .open(window, cx);
                }
            })
            .into_any_element()
    }

    /// Nothing that is seen: once the card is laid out it is known whether the
    /// form is longer than it.
    fn tells_whether_it_scrolls(&self, cx: &Context<Self>) -> Div {
        let (page, scroll) = (cx.entity(), self.scroll.clone());
        div()
            .w_full()
            .flex_none()
            .on_prepaint(move |_, window, cx| {
                let scrolls = scroll.max_offset().y > Pixels::ZERO;
                if page.read(cx).scrolls == scrolls {
                    return;
                }
                let page = page.clone();
                window.defer(cx, move |_, cx| {
                    page.update(cx, |page, cx| {
                        page.scrolls = scrolls;
                        cx.notify();
                    });
                });
            })
    }

    fn form_view(
        &mut self,
        drawn: Option<NewServerView>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.follow_focus(self.scroll.clone(), window, cx);
        let arrived = self.arrived;
        let form = self.form.read(cx);
        let mode = form.mode;
        let rows = match &drawn {
            Some(drawn) => self.new_rows(drawn, cx),
            None => self.existing_rows(cx),
        };
        let card = card()
            .id("add-form")
            .test_support()
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .flex()
            .flex_col()
            .px(size::FORM_PAD_X)
            .py(size::FORM_PAD_Y)
            .children(rows)
            .child(self.tells_whether_it_scrolls(cx));
        let saved = mode == Mode::Existing
            && self
                .form
                .read(cx)
                .folder
                .as_ref()
                .is_some_and(|chosen| matches!(chosen.look, Look::Saved(_)));
        let card = if saved {
            keyboard_scroll(
                card,
                "저장된 설정",
                radius::CARD,
                &self.scroll,
                &self.card_focus,
                window,
            )
        } else {
            card.into_any_element()
        };
        let card = with_scrollbar(filled(card), "add-form-bar", &self.scroll, Pixels::ZERO);
        let card = card.flex_1();
        div()
            .size_full()
            .min_h_0()
            .flex()
            .flex_col()
            .child(mode_row(&self.model, &self.form, cx))
            .child(progress::failed_note(self, cx))
            .child(card.risen(arrived, size::ARRIVE))
            .children(
                self.actions(drawn, cx)
                    .map(|actions| actions.risen(arrived, size::ARRIVE)),
            )
            .into_any_element()
    }
}

/// The ways of adding a server, with room for what belongs to the chosen one.
fn mode_row(model: &Entity<AppModel>, form: &Entity<AddForm>, cx: &App) -> Div {
    let pack_form = model.read(cx).pack_form().clone();
    let at = match (pack_form.read(cx).is_front(), form.read(cx).mode) {
        (true, _) => 1,
        (false, Mode::New) => 0,
        (false, Mode::Existing) => 2,
    };
    let form = form.clone();
    div()
        .flex()
        .flex_none()
        .items_center()
        .justify_between()
        // As high as the button that one of them has beside the row, so that
        // nothing moves from tab to tab.
        .h(size::CONTROL)
        .mb(size::CARD_GAP)
        .child(
            segmented("mode", &["새로 만들기", "모드팩", "서버 불러오기"], at)
                .name("추가 방법")
                // It stands on the ground of the page.
                .on(Surface::Main)
                .on_select(move |ix, _, cx| {
                    pack_form.update(cx, |packs, cx| packs.set_front(ix == 1, cx));
                    let mode = match ix {
                        0 => Mode::New,
                        2 => Mode::Existing,
                        _ => return,
                    };
                    form.update(cx, |form, cx| form.set_mode(mode, cx));
                }),
        )
}

/// A quiet way to the page of the one who makes Forge.
pub(crate) fn forge_support(id: &'static str) -> Div {
    div()
        .flex()
        .child(link(id, "Forge 후원하기").on_click(|_, _, cx| cx.open_url(FORGE_SUPPORT)))
}

/// What the room above the line `at` of the form is known by. The forms are not
/// each other's.
fn room_of(mode: Mode, at: usize) -> (&'static str, usize) {
    match mode {
        Mode::New => ("new-room", at),
        Mode::Existing => ("folder-room", at),
    }
}

/// The room above a line of the form, where there is some to spare: the lines
/// move apart evenly, up to a limit. `there`: whether a line follows that has
/// one above it. It comes and goes as that line does.
#[derive(IntoElement)]
pub(crate) struct Spread {
    id: (&'static str, usize),
    there: bool,
}

pub(crate) fn spread(id: (&'static str, usize), there: bool) -> Spread {
    Spread { id, there }
}

impl RenderOnce for Spread {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let part = coming_or_going(self.id, self.there, window, cx);
        div()
            .flex_grow(1.)
            .flex_basis(Pixels::ZERO)
            .min_h_0()
            .max_h(size::FORM_SPREAD * part)
    }
}

/// What takes all the height there is left, and gives it to what is in it.
pub(crate) fn filled(inside: impl IntoElement) -> Div {
    div()
        .flex_1()
        .min_h_0()
        .grid()
        .grid_cols(1)
        .grid_rows(1)
        .child(inside)
}

/// A line of the form over both of its columns.
fn row() -> Div {
    div().flex_none().flex().flex_col().py(size::FORM_LINE_PAD)
}

/// A name above what it names, with `note` at the right of the line of the name.
fn cell(name: &'static str, note: Option<AnyElement>, control: Div) -> Div {
    let name = div()
        .id(SharedString::from(format!("label-{name}")))
        .test_support()
        .text(text::LABEL)
        .child(name);
    let line = div()
        .flex()
        .items_center()
        .justify_between()
        .gap(size::FORM_GAP)
        .min_h(size::FORM_NAME)
        .child(name)
        .children(note);
    row().gap(size::FORM_GAP).child(line).child(control)
}

/// A line of the two columns, which are of one width.
fn pair(left: Div, right: Div) -> Div {
    let half = |cell: Div| div().flex_1().min_w_0().child(cell);
    div()
        .flex_none()
        .flex()
        .items_start()
        .gap(size::FORM_ROW_GAP)
        .child(half(left))
        .child(half(right))
}

/// A control whose first line is as high as a field, also if what is in it is
/// lower.
fn first_line() -> Div {
    div()
        .min_h(size::CONTROL)
        .flex()
        .flex_col()
        .justify_center()
}

/// What stands below a name.
fn column() -> Div {
    div().min_w_0().flex().flex_col().gap(size::FORM_GAP)
}

impl Render for AddServerPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let around = size::RAIL + (size::PAGE_PAD_X + size::FORM_PAD_X) * 2.;
        self.room = window.viewport_size().width - around;
        let default = self
            .model
            .read(cx)
            .settings()
            .map(|settings| settings.servers_dir.clone());
        let builds = self
            .form
            .update(cx, |form, cx| form.sync(default.as_deref(), cx));
        self.fill(window, cx);
        let pack_form = self.model.read(cx).pack_form().read(cx);
        let pack_front = pack_form.is_front();
        let front = match (pack_front, self.form.read(cx).mode) {
            (true, _) if pack_form.chosen().is_some() => 3,
            (true, _) => 2,
            (false, mode) => mode as usize,
        };
        self.arrived = arriving("add-front", front, window, cx);
        match self.model.read(cx).watching().cloned() {
            Some(job) => progress::view(self, &job, window, cx),
            None if pack_front => self.packs_view(window, cx),
            None => {
                let form = self.form.read(cx);
                let drawn = (form.mode == Mode::New).then(|| form.new_server_view(builds, default));
                self.form_view(drawn, window, cx)
            }
        }
    }
}
