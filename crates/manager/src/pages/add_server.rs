//! Making a new server, or adding a folder that has one. What the user chose
//! is kept in [`AddForm`]; this draws it, and the progress of a server that is
//! being made.

mod form;
mod packs;
mod progress;

use self::form::NewServerView;
use std::{cell::RefCell, path::PathBuf, time::Duration, time::SystemTime};

use gpui_kit::component::WindowExt as _;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Div, Entity, FocusHandle, InteractiveElement as _,
    IntoElement, ParentElement as _, PathPromptOptions, Pixels, Render, ScrollHandle, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, TestSupportExt as _, Window, div,
    prelude::FluentBuilder as _,
};
use mcsm_core::{
    install::{InstallWarning, may_have_log4j_hole},
    model::{ArclightLoader, JavaChoice, JavaVendor, LaunchSpec, ServerConfig, ServerKind},
    provider::Channel,
};
use mcsm_ui::{
    BtnStyle, Chip, InputState, Surface, button, card, choice_chips,
    fields::InputEvent,
    keyboard_scroll, link, segmented, select, switch, text_input,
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
const TRUST: &str = "서버를 켜면 이 폴더의 파일이 실행됩니다. 믿는 폴더만 추가하세요";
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

/// A list that is older says when it was read.
const OLD_LIST: Duration = Duration::from_secs(24 * 3600);
/// Not fewer than the rows the form can have.
const ROWS: usize = 9;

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
    more: bool,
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
    /// One for each row of the form, to bring the focused one into view.
    rows: [FocusHandle; ROWS],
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
            more: false,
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

    /// Scrolls the form to the row the keyboard moved to.
    fn follow_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let focused = self
            .rows
            .iter()
            .position(|row| row.contains_focused(window, cx));
        if focused != self.focused_row {
            self.focused_row = focused;
            if let Some(row) = focused
                && window.last_input_was_keyboard()
            {
                self.scroll.scroll_to_item(row);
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
        let kinds = choice_chips("kinds", chips, selected).name("종류");
        let mut control = wide().child(kinds.on_select(move |ix, _, cx| {
            to.update(cx, |form, cx| form.set_kind(KINDS[ix], cx));
        }));
        if let Some(kind) = kind {
            control = control.child(
                caption("kind-about", description(kind))
                    .flex()
                    .justify_end(),
            );
        }
        if kind == Some(ServerKind::Spigot) && existing.is_none() {
            control = control.child(warning("spigot", SPIGOT_TAKES_LONG).flex().justify_end());
        }
        if let Some(existing) = existing {
            let mark = match existing.kind {
                None => Some(KIND_MISSING),
                Some(_) => existing.kind_unsure().then_some(KIND_UNSURE),
            };
            control =
                control.children(mark.map(|mark| warning("kind-mark", mark).flex().justify_end()));
        }
        if kind == Some(ServerKind::Forge) {
            control = control.child(forge_support("forge"));
        }
        row_of(wide_label("종류"), control)
    }

    fn loader_row(&self, cx: &mut Context<Self>) -> Option<Div> {
        let form = self.form.read(cx);
        if form.kind() != Some(ServerKind::Arclight) {
            return None;
        }
        let selected = form
            .loader()
            .and_then(|loader| LOADERS.iter().position(|l| *l == loader));
        let chips = LOADERS
            .iter()
            .map(|loader| {
                let name = format!("{} 로더", loader_name(*loader));
                Chip::new(loader_name(*loader)).name(name)
            })
            .collect();
        let to = self.form.clone();
        let loaders = choice_chips("loaders", chips, selected).name("모드 로더");
        let mut control = wide().child(loaders.on_select(move |ix, _, cx| {
            to.update(cx, |form, cx| form.set_loader(LOADERS[ix], cx));
        }));
        if selected.is_none() {
            control = control.child(warning("loader-mark", LOADER_MISSING).flex().justify_end());
        }
        Some(row_of(wide_label("모드 로더"), control))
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
            .then(|| warning("version-gone", "새로 받은 목록에 없는 버전입니다"));

        let options: Vec<SharedString> = versions.iter().cloned().map(Into::into).collect();
        let to = self.form.clone();
        let toggle = self.form.clone();
        let control = narrow()
            .child(
                select("game", "버전", &options, selected, Surface::Card).on_select(
                    move |ix, _, cx| {
                        let game = versions[ix].clone();
                        to.update(cx, |form, cx| form.set_game(game, cx));
                    },
                ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap(size::FORM_GAP)
                    .text(text::CAPTION)
                    .text_color(color::DIM)
                    .child("시험 버전도 보기")
                    .child(switch("test-versions", "시험 버전도 보기", test).on_change(
                        move |on, _, cx| {
                            toggle.update(cx, |form, cx| form.set_test_versions(on, cx));
                        },
                    )),
            )
            .children(gone)
            .children(missing.then(|| warning("game-mark", GAME_MISSING)))
            .children(empty.map(|empty| warning("no-versions", empty)));
        row_of(label("버전", read.map(|read| ("list-read", read))), control)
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
        let to = self.form.clone();
        let page = cx.entity();

        let control = narrow()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(size::FORM_GAP)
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
            .when(open, |this| {
                let ids: Vec<String> = builds.iter().map(|build| build.id.clone()).collect();
                this.child(
                    select("builds", "빌드", &options, selected, Surface::Card).on_select(
                        move |ix, _, cx| {
                            let build = ids[ix].clone();
                            to.update(cx, |form, cx| form.set_build(build, cx));
                        },
                    ),
                )
            })
            .children(again.then(|| {
                div().flex().justify_end().child(
                    button("builds-again", "다시 받기", BtnStyle::Secondary)
                        .small()
                        .name("빌드 목록 다시 받기")
                        .on_click(move |_, _, cx| {
                            retry.update(cx, |form, cx| form.retry_builds(cx));
                        }),
                )
            }))
            .children(dropped.map(|dropped| warning("dropped", dropped)));
        row_of(label("빌드", None), control)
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
        let control = narrow()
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
            .children(mark.map(|mark| warning("launch-mark", mark)))
            .children(
                outside.then(|| warning("jar-outside", "서버 폴더 안의 jar 파일을 골라 주세요")),
            );
        row_of(label("실행 파일", None), control)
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
        row_of(label("이름", None), narrow().child(field))
    }

    fn memory_row(&self, cx: &mut Context<Self>) -> Div {
        let form = self.form.read(cx);
        let total = form.memory_total();
        let note = total.map(|total| ("pc-memory", format!("이 PC는 {}입니다", gigabytes(total))));
        let control = memory_control("메모리", self.memory.as_ref(), form.memory(), total, None);
        row_of(label("메모리", note), control)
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

    /// "더 보기" and, while it is closed, what is wrong with a folder behind it.
    /// It is below the form, so that it is never scrolled out of sight.
    fn more_button(&self, cx: &mut Context<Self>) -> (Div, Option<SharedString>) {
        let open = self.more;
        let page = cx.entity();
        let note = self
            .parent_note(cx)
            .filter(|_| !open && self.form.read(cx).mode == Mode::New);
        let more = div().flex_none().child(
            button("more", "더 보기", BtnStyle::Secondary)
                .expanded(open)
                .on_click(move |_, _, cx| {
                    page.update(cx, |page, cx| {
                        page.more = !page.more;
                        if page.more {
                            // What it holds is at the end of the form.
                            page.scroll.scroll_to_bottom();
                        }
                        cx.notify();
                    });
                }),
        );
        (more, note)
    }

    fn parent_row(&self, drawn: &NewServerView, cx: &mut Context<Self>) -> Div {
        let default = drawn.default_parent.clone();
        let shown = drawn.parent.as_ref().map(|path| path.display().to_string());
        let to = self.form.clone();
        let control = wide()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap(size::FORM_GAP)
                    .child(mono("parent", shown.unwrap_or_default()).truncate())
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
            .children(
                self.parent_note(cx)
                    .map(|note| warning("parent-mark", note).flex().justify_end()),
            );
        row_of(wide_label("만들 폴더"), control)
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
        let control =
            narrow()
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
                .children(checking.then(|| caption("java-checking", "Java를 확인하는 중입니다")))
                .children(old.then(|| warning("java-old", OLD_JAVA_8)))
                .children(custom.map(|path| mono("java-path", path)))
                .children(too_old.map(|too_old| warning("java-too-old", too_old)))
                .children(error.map(|why| {
                    warning("java-error", why.what).child(line("java-error-fix", why.fix))
                }));
        row_of(label("Java", None), control)
    }

    // The modes

    fn new_rows(&self, drawn: &NewServerView, cx: &mut Context<Self>) -> Vec<Div> {
        let mut rows = vec![self.kind_row(cx)];
        rows.extend(self.loader_row(cx));
        rows.push(self.game_row(cx));
        rows.push(self.build_row(drawn, cx));
        rows.push(self.name_row(cx));
        rows.push(self.memory_row(cx));
        if self.more {
            rows.push(self.parent_row(drawn, cx));
            rows.push(self.java_row(cx));
        }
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
        let control = wide().child(
            div()
                .flex()
                .items_center()
                .justify_end()
                .gap(size::FORM_GAP)
                .children(chosen.map(|dir| mono("folder", dir).truncate()))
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
        row_of(wide_label("서버 폴더"), control)
    }

    fn saved_rows(&self, config: &ServerConfig) -> Vec<Div> {
        let read_only = |name: &'static str, id: &'static str, text_: String| {
            row_of(wide_label(name), wide().items_end().child(value(id, text_)))
        };
        // What is run is shown as it is, however long, ending at the right like
        // the others.
        let as_is = |name: &'static str, id: &'static str, text_: String| {
            let shown = mono(id, text_).max_w_full().text_right();
            row_of(wide_label(name), wide().items_end().child(shown))
        };
        let java = match &config.java {
            JavaChoice::Auto => "자동".to_string(),
            JavaChoice::Vendor(vendor) => vendor_name(*vendor).to_string(),
            JavaChoice::Custom { .. } => "이 PC의 Java".to_string(),
        };
        // The folder can come from someone else, and these are run. They come
        // first, so that they are seen without scrolling.
        let launch = launch_name(&config.launch);
        let mut rows = vec![as_is("실행 파일", "saved-launch", launch)];
        if !config.jvm_args.trim().is_empty() {
            let options = config.jvm_args.clone();
            rows.push(as_is("Java 옵션", "saved-options", options));
        }
        if let JavaChoice::Custom { path } = &config.java {
            let path = path.display().to_string();
            rows.push(as_is("Java 파일", "saved-path", path));
        }
        rows.extend([
            read_only("이름", "saved-name", config.name.clone()),
            read_only(
                "종류",
                "saved-kind",
                format!("{} {}", kind_name(config.kind), config.game),
            ),
            read_only("메모리", "saved-memory", gigabytes(config.memory_mb)),
            read_only("Java", "saved-java", java),
        ]);
        rows
    }

    fn existing_rows(&self, cx: &mut Context<Self>) -> Vec<Div> {
        let mut rows = vec![self.folder_row(cx)];
        let form = self.form.read(cx);
        let Some(chosen) = &form.folder else {
            return rows;
        };
        match &chosen.look {
            Look::Looking => rows.push(row().child(caption("looking", "폴더를 살펴보는 중입니다"))),
            Look::Failed(why) => rows.push(
                row().child(
                    wide()
                        .child(value("folder-what", why.what.clone()).text_color(color::FAIL))
                        .child(value("folder-fix", why.fix.clone()).text_color(color::DIM)),
                ),
            ),
            Look::Saved(saved) => {
                let config = saved.1.clone();
                rows.extend(self.saved_rows(&config));
            }
            Look::Server(existing) => {
                let existing = existing.clone();
                let outside = form.jar_outside;
                rows.push(self.kind_row(cx));
                rows.extend(self.loader_row(cx));
                rows.push(self.game_row(cx));
                rows.push(self.launch_row(&existing, outside));
                rows.push(self.name_row(cx));
                rows.push(self.memory_row(cx));
                if self.more {
                    rows.push(self.java_row(cx));
                }
            }
        }
        rows
    }

    /// Below the form: what the page does, and what has to be read before
    /// doing it. It is never scrolled away.
    fn actions(&self, drawn: Option<NewServerView>, cx: &mut Context<Self>) -> Option<Div> {
        let form = self.form.read(cx);
        let with_more = match form.mode {
            Mode::New => true,
            Mode::Existing => form.existing().is_some(),
        };
        let more = with_more.then(|| self.more_button(cx));
        let (more, parent_note) = more.unzip();
        let form = self.form.read(cx);
        let mut notes = Vec::new();
        if form.picker_error() {
            notes.push(warning("no-picker", NO_PICKER));
        }
        if form.folder_changed && form.mode == Mode::Existing {
            notes.push(warning("folder-changed", FOLDER_CHANGED));
        }
        let mut of_folder: Vec<Div> = Vec::new();
        of_folder.extend(parent_note.flatten().map(|n| warning("parent-mark", n)));
        // Said here while the row of the Java is away. For a new server it is
        // also what keeps the button off.
        let away = form.java_too_old().filter(|_| !self.more && with_more);
        notes.extend(away.map(|too_old| warning("java-too-old", said_too_old(too_old))));
        // What kept the last press from doing anything, unless it is said of
        // the chosen folder already.
        let noted = (form.mode == Mode::New)
            .then(|| self.parent_note(cx))
            .flatten();
        let refused = form.refused(form.mode);
        let refused = refused.map(|why| format!("{} {}", why.what, why.fix));
        let refused = refused.filter(|said| noted.as_deref() != Some(said.as_str()));
        let refused = refused.map(|said| caption("rights-refused", said).text_color(color::FAIL));
        // Of a new server it is the folder that Windows refused.
        match form.mode {
            Mode::New => of_folder.extend(refused),
            Mode::Existing => notes.extend(refused),
        }
        if !of_folder.is_empty() {
            let default = drawn
                .as_ref()
                .and_then(|drawn| drawn.default_parent.clone());
            notes.push(self.with_other_folder(of_folder, default));
        }
        // What is run is the folder's own, whoever made it.
        let added = match form.folder.as_ref().map(|chosen| &chosen.look) {
            _ if form.mode == Mode::New => None,
            Some(Look::Saved(saved)) => Some(Some((saved.1.kind, saved.1.game.as_str()))),
            Some(Look::Server(_)) => Some(form.kind().zip(form.game())),
            _ => None,
        };
        if let Some(server) = added {
            if server.is_some_and(|(kind, game)| may_have_log4j_hole(kind, game)) {
                let why = explain_warning(&InstallWarning::OldLog4j);
                notes.push(warning("old-log4j", format!("{} {}", why.what, why.fix)));
            }
            notes.push(warning("trust", TRUST));
        }
        let button_ = match form.mode {
            Mode::New => drawn.map(|drawn| self.make_button(drawn, cx)),
            Mode::Existing => match form.folder.as_ref().map(|chosen| &chosen.look) {
                Some(Look::Saved(_)) => {
                    notes.extend(form.relist_failed.as_ref().map(|why| {
                        let said = format!("{} {}", why.what, why.fix);
                        caption("action-failed", said).text_color(color::FAIL)
                    }));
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
        if more.is_none() && button_.is_none() && notes.is_empty() {
            return None;
        }
        Some(
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(size::FORM_BAR_ABOVE)
                .mt(size::FORM_BAR_ABOVE)
                .children(more)
                .child(div().flex_1().min_w_0().children(notes))
                .children(button_.map(|button_| div().flex_none().child(button_))),
        )
    }

    /// What is said of the folder for new servers, and right beside it the way
    /// to another.
    fn with_other_folder(&self, said: Vec<Div>, default: Option<PathBuf>) -> Div {
        let to = self.form.clone();
        div()
            .flex()
            .items_center()
            .gap(size::FORM_GAP)
            .child(div().min_w_0().children(said))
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

    fn form_view(
        &mut self,
        drawn: Option<NewServerView>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.follow_focus(window, cx);
        let form = self.form.read(cx);
        let mode = form.mode;
        let rows = match &drawn {
            Some(drawn) => self.new_rows(drawn, cx),
            None => self.existing_rows(cx),
        };
        let rows = rows
            .into_iter()
            .zip(&self.rows)
            .map(|(row, focus)| row.track_focus(focus));
        let card = card()
            .id("add-form")
            .test_support()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .flex()
            .flex_col()
            .px(size::FORM_PAD_X)
            .py(size::FORM_PAD_Y)
            .children(rows);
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
        let card = with_scrollbar(card, "add-form-bar", &self.scroll, Pixels::ZERO);
        div()
            .size_full()
            .min_h_0()
            .flex()
            .flex_col()
            .child(mode_row(&self.model, &self.form, cx))
            .children(progress::failed_note(self, cx))
            .child(card)
            .children(self.actions(drawn, cx))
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
        .justify_end()
        .child(link(id, "Forge 후원하기").on_click(|_, _, cx| cx.open_url(FORGE_SUPPORT)))
}

/// A line of the form.
fn row() -> Div {
    div()
        .flex_none()
        .flex()
        .items_center()
        .gap(size::FORM_ROW_GAP)
        .min_h(size::FORM_ROW)
        .py(size::FORM_ROW_PAD)
}

fn row_of(label: Div, control: Div) -> Div {
    row().child(label).child(control)
}

/// The name of a line and what is said about it.
fn label(name: &'static str, note: Option<(&'static str, String)>) -> Div {
    div()
        .flex_1()
        .min_w_0()
        .child(div().text(text::LABEL).child(name))
        .children(note.map(|(id, note)| caption(id, note)))
}

/// The name of a line whose control takes the rest of it.
fn wide_label(name: &'static str) -> Div {
    div()
        .w(size::FORM_LABEL)
        .flex_none()
        .text(text::LABEL)
        .child(name)
}

fn narrow() -> Div {
    div()
        .w(size::FORM_CONTROL)
        .flex_none()
        .flex()
        .flex_col()
        .gap(size::FORM_GAP)
}

fn wide() -> Div {
    div()
        .flex_1()
        .min_w_0()
        .flex()
        .flex_col()
        .gap(size::FORM_GAP)
}

impl Render for AddServerPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let default = self
            .model
            .read(cx)
            .settings()
            .map(|settings| settings.servers_dir.clone());
        let builds = self
            .form
            .update(cx, |form, cx| form.sync(default.as_deref(), cx));
        self.fill(window, cx);
        let pack_front = self.model.read(cx).pack_form().read(cx).is_front();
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
