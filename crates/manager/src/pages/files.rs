//! The files of a server: its folders with what can be done to what is in
//! them, and an editor for its text files.
//!
//! The page only reads [`AppModel`] and asks the server's [`FilesApi`]. All
//! rules of what may be changed are that of the backend; the page shows what it
//! says and asks the user what it wants asked.

use std::{sync::Arc, time::Duration};

use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, ExternalPaths, FocusHandle,
    InteractiveElement as _, IntoElement, KeyDownEvent, MouseButton, MouseMoveEvent,
    ParentElement as _, PathPromptOptions, PlatformInput, Render, Role, ScrollStrategy,
    SharedString, StatefulInteractiveElement as _, Styled as _, Task, TestSupportExt as _,
    UniformListScrollHandle, Window, component::input::InputEvent, div, point,
    prelude::FluentBuilder as _, uniform_list,
};
use mcsm_core::{
    files::{FileEntry, RelPath},
    run::RunState,
};
use mcsm_ui::{
    BtnStyle, IconName, InputState, Surface, breadcrumb, button, card, focus_mark, icon_button,
    text_input,
    tokens::{color, radius, size},
};

use crate::{
    app::{AppModel, Page},
    backend::{FilesApi, Removed},
    messages::{Notice, explain, kind_of},
    open::Place,
    pages::Left,
    shell::line,
};

mod actions;
mod editor;
mod list;

use editor::Open;
use list::Selection;

pub const TITLE: &str = "파일";

/// How often the folder that is seen is read again.
const READ_EVERY: Duration = Duration::from_secs(2);
/// How long typing has to rest before names are looked for.
const SEARCH_AFTER: Duration = Duration::from_millis(300);
/// The most hits of a search.
const SEARCH_HITS: usize = 200;

/// A field to type the new name of an entry in.
struct Rename {
    name: String,
    input: Entity<InputState>,
    _heard: gpui_kit::Subscription,
}

/// A name that is looked for in all folders.
struct Search {
    input: Entity<InputState>,
    /// What was found, and the name it was found for.
    results: Vec<(RelPath, FileEntry)>,
    answered: Option<String>,
    /// Number of the latest search.
    asked: u64,
    _wait: Task<()>,
    _heard: gpui_kit::Subscription,
}

/// What one removal moved to the Recycle Bin.
struct Batch {
    server: String,
    files: Arc<dyn FilesApi>,
    removed: Vec<Removed>,
}

pub struct FilesPage {
    model: Entity<AppModel>,
    /// The server whose folder is shown, and whether it runs.
    server: Option<String>,
    running: bool,
    dir: RelPath,
    /// What is in `dir`, once it was read.
    entries: Vec<FileEntry>,
    loaded: bool,
    /// Why `dir` cannot be read.
    unreadable: Option<Notice>,
    /// Number of the latest list asked for: only its answer counts.
    asked: u64,
    /// The folder a list is being read of.
    reading: Option<RelPath>,
    selection: Selection,
    /// A name to choose, or to rename, once the list holds it.
    choose: Option<String>,
    name_next: Option<String>,
    scroll: UniformListScrollHandle,
    focus: FocusHandle,
    rename: Option<Rename>,
    search: Option<Search>,
    open: Option<Open>,
    /// Number of the latest file that was asked to be opened.
    opening: u64,
    /// Whether the page was in front and the window seen, at the last look.
    seen: bool,
    importing: bool,
    /// What [`되돌리기`] brings back.
    undo: Option<Batch>,
    _tick: Task<()>,
}

impl FilesPage {
    pub fn new(model: Entity<AppModel>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        cx.observe_in(&model, window, |page, _, window, cx| page.sync(window, cx))
            .detach();
        cx.observe_window_visibility(window, |page, _, window, cx| page.sync(window, cx))
            .detach();
        let tick = cx.spawn_in(window, async move |page, cx| {
            loop {
                cx.background_executor().timer(READ_EVERY).await;
                let read = page.update_in(cx, |page, window, cx| {
                    if page.front(window, cx) {
                        page.read(false, window, cx);
                    }
                });
                if read.is_err() {
                    break;
                }
            }
        });
        let mut page = FilesPage {
            server: None,
            running: false,
            dir: RelPath::root(),
            entries: Vec::new(),
            loaded: false,
            unreadable: None,
            asked: 0,
            reading: None,
            selection: Selection::default(),
            choose: None,
            name_next: None,
            scroll: UniformListScrollHandle::new(),
            focus: cx.focus_handle().tab_index(0).tab_stop(true),
            rename: None,
            search: None,
            open: None,
            opening: 0,
            seen: false,
            importing: false,
            undo: None,
            _tick: tick,
            model,
        };
        page.sync(window, cx);
        page
    }

    /// Whether the user can see this page.
    fn front(&self, window: &Window, cx: &App) -> bool {
        let model = self.model.read(cx);
        model.page() == Page::Files && !model.quitting() && window.is_visible()
    }

    /// Takes over what became of the chosen server.
    fn sync(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let model = self.model.read(cx);
        let selected = model.selected().filter(|item| item.view().is_some());
        let id = selected.map(|item| item.id.clone());
        let running = selected.and_then(|item| item.view()).is_some_and(|view| {
            !matches!(view.state, RunState::Stopped | RunState::Crashed { .. })
        });
        let front = self.front(window, cx);

        // Text that is not saved stays, whatever became of its server.
        let held = self.open.as_ref().is_some_and(Open::dirty);
        let other = id != self.server && !held;
        if other && id.is_some() {
            self.server = id.clone();
            self.forget_folder();
        }
        let same = id == self.server;
        let changed = same && running != self.running;
        if same {
            self.running = running;
        }
        let appeared = front && !self.seen;
        self.seen = front;
        if front && (appeared || other || changed) {
            self.read(true, window, cx);
        }
        cx.notify();
    }

    /// Everything that belongs to the folder of one server.
    fn forget_folder(&mut self) {
        self.dir = RelPath::root();
        self.entries.clear();
        self.loaded = false;
        self.unreadable = None;
        self.reading = None;
        self.asked += 1;
        self.selection = Selection::default();
        self.choose = None;
        self.name_next = None;
        self.scroll = UniformListScrollHandle::new();
        self.rename = None;
        self.search = None;
        self.open = None;
        self.opening += 1;
    }

    /// The files of the server that is shown.
    fn files(&self, cx: &App) -> Option<(String, Arc<dyn FilesApi>)> {
        let id = self.server.clone()?;
        let files = self.model.read(cx).backend().files(&id);
        Some((id, files))
    }

    /// Reads the folder. Without `force` not while it is being read already.
    fn read(&mut self, force: bool, window: &mut Window, cx: &mut Context<Self>) {
        // The list is not on the screen then.
        if self.open.is_some() || self.search.is_some() {
            return;
        }
        if !force && self.reading.as_ref() == Some(&self.dir) {
            return;
        }
        let Some((_, files)) = self.files(cx) else {
            return;
        };
        self.asked += 1;
        let asked = self.asked;
        self.reading = Some(self.dir.clone());
        let listed = files.list(self.dir.clone());
        let done = move |page: &mut Self, listed, window: &mut Window, cx: &mut Context<Self>| {
            if page.asked == asked {
                page.reading = None;
                page.apply(listed, window, cx);
            }
        };
        self.then(listed, done, window, cx);
    }

    fn apply(
        &mut self,
        listed: mcsm_core::Result<Vec<FileEntry>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match listed {
            Ok(entries) => {
                if entries != self.entries {
                    self.keep_place(&entries);
                    self.entries = entries;
                    let names = self.entries.iter().map(|entry| entry.name.as_str());
                    self.selection.retain(&names.collect::<Vec<_>>());
                }
                self.loaded = true;
                self.unreadable = None;
                if let Some(name) = self.choose.take()
                    && let Some(ix) = self.position(&name)
                {
                    self.selection.only(&name);
                    self.scroll.scroll_to_item(ix, ScrollStrategy::Nearest);
                }
                if self
                    .rename
                    .as_ref()
                    .is_some_and(|rename| self.position(&rename.name).is_none())
                {
                    self.rename = None;
                }
                if let Some(name) = self.name_next.take()
                    && let Some(ix) = self.position(&name)
                {
                    self.scroll.scroll_to_item(ix, ScrollStrategy::Nearest);
                    self.start_rename(&name, window, cx);
                }
            }
            // The folder is gone: the one that held it is shown.
            Err(mcsm_core::Error::Io { source, .. })
                if source.kind() == std::io::ErrorKind::NotFound && self.dir != RelPath::root() =>
            {
                let parent = self.dir.parent().unwrap_or_else(RelPath::root);
                self.dir = parent;
                self.entries.clear();
                self.loaded = false;
                self.selection = Selection::default();
                self.read(true, window, cx);
            }
            Err(error) => {
                tracing::warn!(kind = kind_of(&error), "cannot read a folder");
                self.entries.clear();
                self.loaded = true;
                self.unreadable = Some(explain(&error));
            }
        }
        cx.notify();
    }

    fn position(&self, name: &str) -> Option<usize> {
        self.entries.iter().position(|entry| entry.name == name)
    }

    fn entry(&self, name: &str) -> Option<&FileEntry> {
        self.entries.iter().find(|entry| entry.name == name)
    }

    /// Keeps the line at the top where it is when lines come or go above it.
    fn keep_place(&self, entries: &[FileEntry]) {
        let handle = self.scroll.0.borrow().base_handle.clone();
        let offset = handle.offset();
        let row = size::FILE_ROW;
        let top = (-offset.y / row).floor();
        if top <= 0. {
            return;
        }
        let kept = self
            .entries
            .iter()
            .enumerate()
            .skip(top as usize)
            .find_map(|(was, old)| {
                let now = entries.iter().position(|new| new.name == old.name)?;
                Some(now as f32 - was as f32)
            });
        if let Some(moved) = kept {
            handle.set_offset(point(offset.x, offset.y - row * moved));
        }
    }

    /// Shows the folder `dir`, with `choose` chosen in it.
    fn go(
        &mut self,
        dir: RelPath,
        choose: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.search = None;
        self.rename = None;
        self.opening += 1;
        if dir != self.dir {
            self.entries.clear();
            self.loaded = false;
            self.unreadable = None;
            self.scroll = UniformListScrollHandle::new();
            self.dir = dir;
        }
        self.selection = Selection::default();
        self.choose = choose;
        self.name_next = None;
        self.focus.focus(window, cx);
        self.read(true, window, cx);
        cx.notify();
    }

    /// Back to the folder above, with the one that was left chosen.
    fn go_up(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(parent) = self.dir.parent() {
            let left = self.dir.name().to_string();
            self.go(parent, Some(left), window, cx);
        }
    }

    /// Asks the backend for something and hands the answer back to the page.
    fn then<T: Send + 'static>(
        &self,
        work: impl Future<Output = T> + 'static,
        done: impl FnOnce(&mut Self, T, &mut Window, &mut Context<Self>) + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.spawn_in(window, async move |page, cx| {
            let answer = work.await;
            let _ = page.update_in(cx, |page, window, cx| done(page, answer, window, cx));
        })
        .detach();
    }

    /// Something in the folder of `server` is not as it was: it is counted
    /// again, and read if it is the one that is shown.
    fn changed(&mut self, server: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.model.read(cx).backend().recount(server);
        if self.server.as_deref() == Some(server) {
            self.read(true, window, cx);
        }
    }

    fn open_place(&mut self, place: Place, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.server.clone() else {
            return;
        };
        let opened = self.model.read(cx).backend().open(&id, place.clone());
        let done = move |page: &mut Self, opened, window: &mut Window, cx: &mut Context<Self>| {
            if let Err(error) = opened {
                tracing::warn!(?error, "cannot open a part of a server folder");
                let notice = crate::messages::explain_open_entry(error, &place);
                page.fail("열지 못했습니다", vec![notice], window, cx);
            }
        };
        self.then(opened, done, window, cx);
    }

    // Search

    fn start_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(search) = &self.search {
            search.input.update(cx, |input, cx| input.focus(window, cx));
            return;
        }
        self.rename = None;
        self.selection = Selection::default();
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("이름으로 찾기"));
        let heard = cx.subscribe_in(&input, window, |page, _, event, window, cx| match event {
            InputEvent::Change => page.look_for(window, cx),
            InputEvent::PressEnter { .. } => {
                let first = page.search.as_ref().and_then(|s| s.results.first());
                if let Some(key) = first.map(|(at, _)| at.as_str().to_string()) {
                    page.selection.only(&key);
                    page.focus.focus(window, cx);
                    cx.notify();
                }
            }
            InputEvent::Focus | InputEvent::Blur => cx.notify(),
        });
        input.update(cx, |input, cx| input.focus(window, cx));
        self.search = Some(Search {
            input,
            results: Vec::new(),
            answered: None,
            asked: 0,
            _wait: Task::ready(()),
            _heard: heard,
        });
        cx.notify();
    }

    fn end_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.search.take().is_none() {
            return;
        }
        self.selection = Selection::default();
        self.focus.focus(window, cx);
        self.read(true, window, cx);
        cx.notify();
    }

    /// The name in the field changed: it is looked for once typing rests.
    fn look_for(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((_, files)) = self.files(cx) else {
            return;
        };
        let Some(search) = &mut self.search else {
            return;
        };
        let query = search.input.read(cx).value().trim().to_string();
        search.asked += 1;
        let asked = search.asked;
        if query.is_empty() {
            search.results.clear();
            search.answered = None;
            cx.notify();
            return;
        }
        search._wait = cx.spawn_in(window, async move |page, cx| {
            cx.background_executor().timer(SEARCH_AFTER).await;
            let found = files.search(query.clone(), SEARCH_HITS).await;
            let _ = page.update(cx, |page, cx| {
                let Some(search) = page.search.as_mut().filter(|s| s.asked == asked) else {
                    return;
                };
                match found {
                    Ok(found) => search.results = found,
                    Err(error) => {
                        tracing::warn!(kind = kind_of(&error), "cannot search a folder");
                        search.results.clear();
                    }
                }
                search.answered = Some(query);
                page.selection = Selection::default();
                cx.notify();
            });
        });
    }

    // Keys

    /// The keys of the page's list, while the list itself has the focus.
    fn on_list_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if !self.focus.is_focused(window) {
            return;
        }
        let modifiers = event.keystroke.modifiers;
        let (ctrl, shift) = (modifiers.control, modifiers.shift);
        if modifiers.alt || modifiers.platform {
            return;
        }
        let keys = self.keys();
        let keys: Vec<&str> = keys.iter().map(String::as_str).collect();
        let cursor = self
            .selection
            .cursor()
            .and_then(|cursor| keys.iter().position(|key| *key == cursor));
        let last = keys.len().saturating_sub(1);
        let page = {
            let bounds = self.scroll.0.borrow().base_handle.bounds();
            ((bounds.size.height / size::FILE_ROW) as usize).max(1)
        };
        let target = |ix: usize| cursor.map_or(0, |_| ix);
        let to = match event.keystroke.key.as_str() {
            "up" => Some(target(cursor.unwrap_or(0).saturating_sub(1))),
            "down" => Some(target((cursor.unwrap_or(0) + 1).min(last))),
            "pageup" => Some(target(cursor.unwrap_or(0).saturating_sub(page))),
            "pagedown" => Some(target((cursor.unwrap_or(0) + page).min(last))),
            "home" => Some(0),
            "end" => Some(last),
            _ => None,
        };
        if let Some(to) = to {
            cx.stop_propagation();
            let Some(key) = keys.get(to) else {
                return;
            };
            if shift {
                self.selection.range_to(&keys, key);
            } else if ctrl {
                self.selection.move_to(key);
            } else {
                self.selection.only(key);
            }
            self.scroll.scroll_to_item(to, ScrollStrategy::Nearest);
            cx.notify();
            return;
        }
        let current = cursor.and_then(|ix| keys.get(ix)).copied();
        match (event.keystroke.key.as_str(), ctrl, shift) {
            ("enter", false, false) => {
                if let Some(key) = current {
                    self.activate(key, window, cx);
                }
            }
            ("space", _, false) => {
                if let Some(key) = current {
                    self.selection.toggle(key);
                }
            }
            ("a", true, false) => self.selection.all(&keys),
            ("escape", false, false) if self.search.is_some() => self.end_search(window, cx),
            ("escape", false, false) => self.selection.clear(),
            ("backspace", false, false) if self.search.is_none() => self.go_up(window, cx),
            ("delete", false, false) if self.search.is_none() => {
                self.remove_chosen(None, window, cx);
            }
            ("f2", false, false) if self.search.is_none() => {
                if let Some(key) = current {
                    self.start_rename(key, window, cx);
                }
            }
            _ => return,
        }
        cx.stop_propagation();
        cx.notify();
    }

    /// The keys that work from anywhere on the list's side of the page.
    fn on_page_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let modifiers = event.keystroke.modifiers;
        match (event.keystroke.key.as_str(), modifiers.control) {
            ("f", true) if !modifiers.shift => self.start_search(window, cx),
            ("z", true) if !modifiers.shift && self.rename.is_none() && self.search.is_none() => {
                self.undo_last(window, cx);
            }
            ("n", true) if modifiers.shift => self.new_folder(window, cx),
            ("escape", false) if self.rename.is_some() => {
                self.rename = None;
                self.focus.focus(window, cx);
            }
            ("escape", false) if self.search.is_some() => self.end_search(window, cx),
            _ => return,
        }
        cx.stop_propagation();
        cx.notify();
    }

    // What is drawn

    /// The location, as buttons that lead back along it. `file` is the one that
    /// is open.
    fn crumbs(&self, file: Option<&str>, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let name = self
            .server
            .as_deref()
            .map(|id| self.model.read(cx).name_of(id));
        let folders: Vec<String> = self
            .dir
            .as_str()
            .split('/')
            .filter(|part| !part.is_empty())
            .map(str::to_string)
            .collect();
        let parts: Vec<SharedString> = name
            .into_iter()
            .chain(folders.iter().cloned())
            .chain(file.map(str::to_string))
            .map(SharedString::from)
            .collect();
        let said = parts
            .iter()
            .map(SharedString::as_ref)
            .collect::<Vec<_>>()
            .join(" / ");
        let what = if file.is_some() {
            "파일 위치"
        } else {
            "폴더 위치"
        };
        let page = cx.entity().downgrade();
        let in_file = file.is_some();
        breadcrumb("crumbs", &parts)
            .name(format!("{what}: {said}"))
            .on_select(move |ix, window, cx| {
                let _ = page.update(cx, |page, cx| {
                    // The file's own name leads nowhere.
                    if in_file && ix > folders.len() {
                        return;
                    }
                    let Ok(to) = RelPath::parse(&folders[..ix.min(folders.len())].join("/")) else {
                        return;
                    };
                    let from = folders.get(ix).cloned();
                    if in_file {
                        page.leave_editor(to, from, window, cx);
                    } else {
                        page.go(to, from, window, cx);
                    }
                });
            })
    }

    fn list_bar(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let at = match &self.search {
            Some(search) => div()
                .flex_1()
                .min_w_0()
                .child(text_input(&search.input, "찾을 이름", Surface::Main).icon(IconName::Search))
                .into_any_element(),
            None => div()
                .flex_1()
                .min_w_0()
                .flex()
                .child(self.crumbs(None, cx))
                .into_any_element(),
        };
        let searching = self.search.is_some();
        let find = icon_button(
            "find",
            if searching {
                IconName::X
            } else {
                IconName::Search
            },
            if searching {
                "찾기 닫기"
            } else {
                "이름으로 찾기"
            },
        )
        .on_click(cx.listener(|page, _, window, cx| {
            if page.search.is_some() {
                page.end_search(window, cx);
            } else {
                page.start_search(window, cx);
            }
        }));
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(size::CONTROL_GAP)
            .mb(size::FILE_BAR_BELOW)
            .child(at)
            .when(self.importing, |this| {
                this.child(
                    div()
                        .flex_none()
                        .text_color(color::DIM)
                        .child(line("importing", "파일을 넣는 중")),
                )
            })
            .child(find)
            .child(
                button("new-folder", "새 폴더", BtnStyle::Secondary)
                    .icon(IconName::FolderPlus)
                    .on_click(cx.listener(|page, _, window, cx| page.new_folder(window, cx))),
            )
            .child(
                button("import", "파일 넣기", BtnStyle::Secondary)
                    .icon(IconName::Upload)
                    .on_click(cx.listener(|page, _, window, cx| page.pick_files(window, cx))),
            )
            .child(
                button("explorer", "탐색기로 열기", BtnStyle::Secondary)
                    .icon(IconName::FolderOpen)
                    .on_click(cx.listener(|page, _, window, cx| {
                        page.open_place(Place::Folder(page.dir.clone()), window, cx);
                    })),
            )
    }

    /// What the card says when there is no line to show.
    fn nothing(&self) -> Option<AnyElement> {
        let said = |id: &'static str, what: String| {
            div()
                .p(size::FILE_EMPTY_PAD)
                .text_color(color::DIM)
                .child(line(id, what))
        };
        if let Some(search) = &self.search {
            let answered = search.answered.is_some();
            return (answered && search.results.is_empty())
                .then(|| said("empty-search", "찾는 이름이 없습니다".into()).into_any_element());
        }
        if let Some(why) = &self.unreadable {
            return Some(
                div()
                    .child(said("unreadable", why.what.clone()))
                    .child(said("unreadable-fix", why.fix.clone()))
                    .into_any_element(),
            );
        }
        (self.loaded && self.entries.is_empty()).then(|| {
            said(
                "empty-folder",
                "빈 폴더입니다. 파일을 끌어다 놓으면 들어갑니다.".into(),
            )
            .into_any_element()
        })
    }

    fn list_view(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let count = self.keys().len();
        let rows = uniform_list(
            "rows",
            count,
            cx.processor(|page, range: std::ops::Range<usize>, window, cx| {
                range
                    .filter_map(|ix| page.row(ix, window, cx))
                    .collect::<Vec<_>>()
            }),
        )
        .size_full()
        .track_scroll(&self.scroll);
        let marked = self.selection.cursor().is_none();
        let list = div()
            .id("file-list")
            .test_support()
            .role(Role::ListBox)
            .aria_label("파일 목록")
            .track_focus(&self.focus)
            .relative()
            .size_full()
            .min_h_0()
            .on_key_down(cx.listener(Self::on_list_key))
            .map(|this| match self.nothing() {
                Some(nothing) => this.child(nothing),
                None => this.child(rows),
            });
        div()
            .size_full()
            .min_h_0()
            .flex()
            .flex_col()
            .on_key_down(cx.listener(Self::on_page_key))
            .child(self.list_bar(cx))
            .child(
                card()
                    .id("file-card")
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .p(size::FILE_LIST_PAD)
                    .on_drag_move::<ExternalPaths>(|_, window, cx| pointer_is_back(window, cx))
                    .drag_over::<ExternalPaths>(|style, _, _, _| style.bg(color::RAIL))
                    .on_drop(cx.listener(|page, dropped: &ExternalPaths, window, cx| {
                        page.import(dropped.paths().to_vec(), window, cx);
                    }))
                    .child(list)
                    // No line shows the focus while none is chosen.
                    .when(marked, |this| {
                        this.children(focus_mark(&self.focus, radius::CARD, window))
                    }),
            )
            .into_any_element()
    }

    fn pick_files(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let chosen = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("넣기".into()),
        });
        let done = |page: &mut Self, chosen, window: &mut Window, cx: &mut Context<Self>| {
            if let Ok(Ok(Some(paths))) = chosen {
                page.import(paths, window, cx);
            }
        };
        self.then(chosen, done, window, cx);
    }

    /// Whether text is not saved. The shell asks before the page is left.
    pub fn ask_to_leave(&mut self, left: Left, window: &mut Window, cx: &mut Context<Self>) {
        self.ask_about_text(left, window, cx);
    }
}

/// While files are dragged in from another window, nothing tells this one that
/// the pointer is what is used now: after a key it takes nothing as hovered,
/// and would let the drop pass. A move of the pointer says it.
fn pointer_is_back(window: &mut Window, cx: &mut App) {
    if !window.last_input_was_keyboard() {
        return;
    }
    window.defer(cx, |window, cx| {
        let moved = MouseMoveEvent {
            position: window.mouse_position(),
            pressed_button: Some(MouseButton::Left),
            modifiers: window.modifiers(),
        };
        window.dispatch_event(PlatformInput::MouseMove(moved), cx);
    });
}

impl Render for FilesPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.server.is_none() {
            return div().into_any_element();
        }
        match &self.open {
            Some(_) => self.editor_view(cx),
            None => self.list_view(window, cx),
        }
    }
}
