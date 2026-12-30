//! The page of how a server is started: its name, memory, Java, JVM options and
//! folder, which are kept in its `server.json`, and removing it.

use std::{collections::HashMap, path::PathBuf};

use gpui_kit::{
    AnyElement, AppContext as _, Context, Div, Entity, FocusHandle, InteractiveElement as _,
    IntoElement, ParentElement as _, Pixels, ScrollHandle, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, TestSupportExt as _, Window,
    component::input::InputEvent, div, prelude::FluentBuilder as _,
};
use mcsm_core::{
    files::RelPath,
    model::{JavaChoice, JavaVendor, ServerConfig},
    run::{command_line, split_args, validate_jvm_operands},
};
use mcsm_ui::{
    BtnStyle, IconName, InputState, Surface, button, card, text_input,
    tokens::{StyledText as _, color, size, text},
    with_scrollbar,
};

use super::{SettingsPage, copy::not_copyable};
use crate::{
    app::{WAITS, Wanted},
    backend::ServerChanges,
    open::Place,
    pages::{
        memory::{MemoryField, memory_control},
        path_line,
    },
    server_menu::{Act, sign},
    shell::line,
};

/// The longest name a server is given here.
pub(super) const NAME_MAX: usize = 64;
/// The lines of the card, in their order.
const ROWS: usize = 7;
const CORE_ROW: usize = 1;
const JAVA_ROW: usize = 3;

pub(crate) fn wrong_name(name: &str) -> Option<&'static str> {
    if name.trim().is_empty() {
        Some("이름을 적어 주세요")
    } else if name.trim().chars().count() > NAME_MAX {
        Some("이름은 64자까지 적을 수 있습니다")
    } else {
        None
    }
}

/// What is wrong with these JVM options for this server.
fn wrong_options(config: &ServerConfig, options: &str) -> Option<&'static str> {
    let Ok(words) = split_args(options) else {
        return Some("따옴표를 닫아 주세요");
    };
    if validate_jvm_operands(&words).is_err() {
        return Some("값이 빠진 Java 옵션이 있습니다");
    }
    let new = ServerConfig {
        jvm_args: options.to_string(),
        ..config.clone()
    };
    // Only the options can be at fault if the line was right before them.
    (command_line(&new, None).is_err() && command_line(config, None).is_ok())
        .then_some("@로 적은 파일은 서버 폴더 안에 있어야 합니다")
}

/// The buttons of the line of the core.
pub(super) struct CoreStops {
    pub(super) undo: FocusHandle,
    pub(super) change: FocusHandle,
    pub(super) cancel: FocusHandle,
}

pub(super) struct RunTab {
    /// What the user changed of `server.json`.
    name: Option<String>,
    memory: Option<u32>,
    pub(super) java: Option<JavaChoice>,
    options: Option<String>,
    name_input: Entity<InputState>,
    /// What the field was last given or gave.
    name_shown: String,
    options_input: Entity<InputState>,
    options_shown: String,
    memory_field: Option<MemoryField>,
    memory_total: Option<u32>,
    /// Which Java are installed, as far as it was asked.
    pub(super) installed: HashMap<(JavaVendor, u32), bool>,
    /// The file the user picked, and its version.
    pub(super) picked: Option<(PathBuf, u32)>,
    /// Counts the choices of the Java: a file that is still being asked for its
    /// version is not taken after a newer one.
    pub(super) asked: u64,
    pub(super) java_wrong: Option<String>,
    rows: [FocusHandle; ROWS],
    core_stops: CoreStops,
    pub(super) java_focus: FocusHandle,
    memory_focus: FocusHandle,
    scroll: ScrollHandle,
    focused: Option<usize>,
    /// The Java choice is to be in view, with the focus.
    show_java: bool,
    _heard: [Subscription; 2],
}

impl RunTab {
    pub(super) fn new(window: &mut Window, cx: &mut Context<SettingsPage>) -> RunTab {
        let name_input = cx.new(|cx| InputState::new(window, cx));
        let options_input = cx.new(|cx| InputState::new(window, cx));
        let named = cx.subscribe(&name_input, |page: &mut SettingsPage, input, event, cx| {
            if matches!(event, InputEvent::Change) {
                let value = input.read(cx).value().to_string();
                page.run.name_shown = value.clone();
                if let Some(config) = page.config(cx) {
                    page.run.name = (value != config.name).then_some(value);
                    page.changed(cx);
                }
            }
        });
        let typed = cx.subscribe(
            &options_input,
            |page: &mut SettingsPage, input, event, cx| {
                if matches!(event, InputEvent::Change) {
                    let value = input.read(cx).value().to_string();
                    page.run.options_shown = value.clone();
                    if let Some(config) = page.config(cx) {
                        page.run.options = (value != config.jvm_args).then_some(value);
                        page.changed(cx);
                    }
                }
            },
        );
        RunTab {
            name: None,
            memory: None,
            java: None,
            options: None,
            name_input,
            name_shown: String::new(),
            options_input,
            options_shown: String::new(),
            memory_field: None,
            memory_total: None,
            installed: HashMap::new(),
            picked: None,
            asked: 0,
            java_wrong: None,
            rows: std::array::from_fn(|_| cx.focus_handle()),
            core_stops: CoreStops {
                undo: cx.focus_handle(),
                change: cx.focus_handle(),
                cancel: cx.focus_handle(),
            },
            java_focus: cx.focus_handle().tab_index(0).tab_stop(true),
            memory_focus: cx.focus_handle(),
            scroll: ScrollHandle::new(),
            focused: None,
            show_java: false,
            _heard: [named, typed],
        }
    }

    /// Another server is chosen.
    pub(super) fn forget(&mut self) {
        self.undo();
        self.installed.clear();
        self.picked = None;
        self.scroll = ScrollHandle::new();
        self.focused = None;
    }

    pub(super) fn undo(&mut self) {
        self.name = None;
        self.memory = None;
        self.java = None;
        self.options = None;
        self.java_wrong = None;
        self.asked += 1;
    }

    /// The line of the core.
    pub(super) fn core_row(&self) -> &FocusHandle {
        &self.rows[CORE_ROW]
    }

    pub(super) fn core_stops(&self) -> &CoreStops {
        &self.core_stops
    }

    pub(super) fn show_java(&mut self) {
        self.show_java = true;
    }

    /// Forgets the changes that the server's settings hold by now.
    fn prune(&mut self, config: &ServerConfig) {
        self.name.take_if(|name| *name == config.name);
        self.memory.take_if(|memory| *memory == config.memory_mb);
        self.java.take_if(|java| *java == config.java);
        self.options.take_if(|options| *options == config.jvm_args);
    }

    pub(super) fn count(&self, config: &ServerConfig) -> usize {
        [
            self.name.as_ref().is_some_and(|name| *name != config.name),
            self.memory.is_some_and(|memory| memory != config.memory_mb),
            self.java.as_ref().is_some_and(|java| *java != config.java),
            self.options
                .as_ref()
                .is_some_and(|options| *options != config.jvm_args),
        ]
        .into_iter()
        .filter(|changed| *changed)
        .count()
    }

    pub(super) fn wrong(&self, config: &ServerConfig) -> bool {
        self.name
            .as_deref()
            .is_some_and(|name| wrong_name(name).is_some())
            || self
                .options
                .as_deref()
                .is_some_and(|options| wrong_options(config, options).is_some())
    }

    /// The fields of `config` that are to be saved, if any of them changed.
    pub(super) fn changes_of(&mut self, config: &ServerConfig) -> Option<ServerChanges> {
        // Spaces at the ends of a name are not kept.
        if let Some(name) = &mut self.name {
            *name = name.trim().to_string();
        }
        self.prune(config);
        (self.count(config) > 0).then(|| ServerChanges {
            name: self.name.clone(),
            java: self.java.clone(),
            memory_mb: self.memory,
            jvm_args: self.options.clone(),
        })
    }

    /// `saved` was written over `before`. A field that was taken back while it
    /// was being written still shows what was there, which is to be written
    /// again; one that now holds what was written is pruned with the next look.
    pub(super) fn written(&mut self, saved: &ServerChanges, before: &ServerConfig) {
        if saved.name.is_some() {
            self.name.get_or_insert_with(|| before.name.clone());
        }
        if saved.memory_mb.is_some() {
            self.memory.get_or_insert(before.memory_mb);
        }
        if saved.java.is_some() {
            self.java.get_or_insert_with(|| before.java.clone());
        }
        if saved.jvm_args.is_some() {
            self.options.get_or_insert_with(|| before.jvm_args.clone());
        }
    }
}

/// One line: what it is on the left, its control on the right.
fn row(focus: &FocusHandle, name: &'static str, notes: Vec<Div>, control: Div) -> Div {
    div().child(
        div()
            .id(name)
            .track_focus(focus)
            .w_full()
            .min_h(size::SETTINGS_ROW)
            .py(size::SETTINGS_ROW_PAD)
            .flex()
            .items_center()
            .gap(size::SETTINGS_ROW_GAP)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(div().text(text::LABEL).child(name))
                    .children(notes),
            )
            .child(control),
    )
}

/// One line whose control is as wide as the card, under its name.
fn wide_row(focus: &FocusHandle, name: &'static str, control: impl IntoElement) -> Div {
    div().child(
        div()
            .id(name)
            .track_focus(focus)
            .w_full()
            .min_h(size::SETTINGS_ROW)
            .py(size::SETTINGS_WIDE_PAD)
            .flex()
            .flex_col()
            .justify_center()
            .gap(size::SETTINGS_WIDE_GAP)
            .child(div().text(text::LABEL).child(name))
            .child(control),
    )
}

pub(super) fn note(id: &'static str, said: impl Into<SharedString>) -> Div {
    div()
        .text(text::CAPTION)
        .text_color(color::DIM)
        .child(line(id, said))
}

/// The room of a control at the right of its line.
pub(super) fn narrow() -> Div {
    div()
        .w(size::SETTINGS_CONTROL)
        .flex_none()
        .flex()
        .flex_col()
        .gap(size::FORM_GAP)
}

impl SettingsPage {
    /// The line of the core among what a search found.
    pub(super) fn found_core(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(config) = self.config(cx) else {
            return div().into_any_element();
        };
        let (notes, control) = self.core_line(&config, cx);
        row(&self.run.rows[CORE_ROW], "코어", notes, control).into_any_element()
    }

    /// Puts the server's settings, or what the user made of them, into the
    /// fields.
    pub(super) fn fill_run(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(config) = self.config(cx) else {
            return;
        };
        self.run.prune(&config);
        let name = self.run.name.clone().unwrap_or(config.name.clone());
        if self.run.name_shown != name {
            self.run.name_shown = name.clone();
            self.run
                .name_input
                .update(cx, |input, cx| input.set_value(name, window, cx));
        }
        let options = self.run.options.clone().unwrap_or(config.jvm_args.clone());
        if self.run.options_shown != options {
            self.run.options_shown = options.clone();
            self.run
                .options_input
                .update(cx, |input, cx| input.set_value(options, window, cx));
        }
        if let Some(total) = self.run.memory_total {
            let memory = self.run.memory.unwrap_or(config.memory_mb);
            MemoryField::fill(
                &mut self.run.memory_field,
                memory,
                total,
                window,
                cx,
                |page: &mut Self, mb, cx| {
                    if let Some(config) = page.config(cx) {
                        page.run.memory = (mb != config.memory_mb).then_some(mb);
                        page.changed(cx);
                    }
                },
            );
        }
    }

    /// Asks what the PC has: its memory and which Java are installed.
    pub(super) fn look_up(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(config) = self.config(cx) else {
            return;
        };
        let backend = self.model.read(cx).backend().clone();
        let major = config.java_major;
        let memory = backend.memory_total();
        let installed = [JavaVendor::Mojang, JavaVendor::Adoptium]
            .map(|vendor| (vendor, backend.installed_java(vendor, major)));
        let id = self.server.clone();
        cx.spawn_in(window, async move |page, cx| {
            let memory = memory.await;
            let mut found = Vec::new();
            for (vendor, asked) in installed {
                found.push((vendor, asked.await.is_some()));
            }
            let _ = page.update_in(cx, |page, window, cx| {
                if page.server != id {
                    return;
                }
                page.run.memory_total = Some(match memory {
                    0 => crate::pages::memory::ASSUMED_MEMORY,
                    total => total,
                });
                for (vendor, there) in found {
                    page.run.installed.insert((vendor, major), there);
                }
                page.fill_run(window, cx);
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn run_view(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let Some((config, dir)) = self.config(cx).zip(self.folder(cx)) else {
            return div().into_any_element();
        };
        let rows = self.run.rows.clone();

        let name_wrong = self.run.name.as_deref().and_then(wrong_name);
        let name = text_input(&self.run.name_input, "서버 이름", Surface::Card);
        let name = match name_wrong {
            Some(wrong) => name.invalid(wrong),
            None => name,
        };
        let options_wrong = self
            .run
            .options
            .as_deref()
            .and_then(|options| wrong_options(&config, options));
        let options = text_input(&self.run.options_input, "JVM 옵션", Surface::Card).mono();
        let options = match options_wrong {
            Some(wrong) => options.invalid(wrong),
            None => options,
        };

        let memory = self.run.memory.unwrap_or(config.memory_mb);
        let total = self.run.memory_total;
        let pc = total.map(|total| {
            let said = format!("이 PC는 {}입니다", crate::pages::memory::gigabytes(total));
            note("pc-memory", said)
        });

        let id = self.server.clone().unwrap_or_default();
        let copy_why = not_copyable(self.model.read(cx), &id);
        let waits = self.model.read(cx).asks_rights(&Wanted::Copy(id.clone()));
        let copy = button("copy-server", "서버 복사", BtnStyle::Secondary)
            .icon(sign(Act::Copy))
            .disabled(copy_why.is_some())
            .turns(waits, WAITS)
            .when_some(copy_why.clone(), |button, why| button.reason(why))
            .on_click(cx.listener(|page, _, window, cx| page.ask_copy(window, cx)));
        let open = button("open-folder", "열기", BtnStyle::Secondary)
            .icon(IconName::FolderOpen)
            .name("서버 폴더 열기")
            .on_click(cx.listener(move |page, _, _, cx| {
                page.model.update(cx, |model, cx| {
                    model.open_place(&id, Place::Folder(RelPath::root()), cx);
                });
            }));

        let (core_notes, core) = self.core_line(&config, cx);
        let lines: [Div; ROWS] = [
            row(&rows[0], "서버 이름", Vec::new(), narrow().child(name)),
            row(&rows[CORE_ROW], "코어", core_notes, core),
            row(
                &rows[2],
                "서버 메모리",
                pc.into_iter().collect(),
                memory_control(
                    "서버 메모리",
                    self.run.memory_field.as_ref(),
                    total.map(|_| memory),
                    total,
                    Some(&self.run.memory_focus),
                )
                .w(size::SETTINGS_CONTROL),
            ),
            row(&rows[3], "Java", Vec::new(), self.java_control(&config, cx)),
            wide_row(&rows[4], "JVM 옵션", options),
            row(
                &rows[5],
                "서버 폴더",
                std::iter::once(path_line("server-folder", dir.display().to_string()))
                    // Why the server cannot be copied, if it cannot.
                    .chain(copy_why.map(|why| note("copy-note", why)))
                    .collect(),
                div()
                    .flex()
                    .flex_none()
                    .gap(size::FORM_GAP)
                    .child(copy)
                    .child(open),
            ),
            div().child(
                div()
                    .id("remove-row")
                    .track_focus(&rows[6])
                    .child(self.remove_row(cx)),
            ),
        ];

        // The keyboard can reach a line that is scrolled out of the card.
        let focused = rows.iter().position(|row| row.contains_focused(window, cx));
        if focused != self.run.focused {
            self.run.focused = focused;
            if let Some(row) = focused
                && window.last_input_was_keyboard()
            {
                self.run.scroll.scroll_to_item(row);
            }
        }
        if std::mem::take(&mut self.run.show_java) {
            self.run.scroll.scroll_to_item(JAVA_ROW);
            window.focus(&self.run.java_focus, cx);
        }

        let lines = card()
            .id("run-card")
            .test_support()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&self.run.scroll)
            .px(size::FORM_PAD_X)
            .py(size::FORM_PAD_Y)
            .children(lines);
        with_scrollbar(lines, "run-bar", &self.run.scroll, Pixels::ZERO).into_any_element()
    }
}
