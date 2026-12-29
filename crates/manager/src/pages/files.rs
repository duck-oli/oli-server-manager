//! The files of a server: its folders with what can be done to what is in
//! them, and an editor for its text files.
//!
//! The page only reads [`AppModel`] and asks the server's [`FilesApi`]. All
//! rules of what may be changed are that of the backend; the page shows what it
//! says and asks the user what it wants asked.

use std::{cell::RefCell, collections::HashMap, path::PathBuf, rc::Rc, sync::Arc, time::Duration};

use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, ExternalPaths, FocusHandle,
    InteractiveElement as _, IntoElement, KeyDownEvent, MouseButton, MouseMoveEvent,
    ParentElement as _, PathPromptOptions, PlatformInput, Render, Role, ScrollStrategy,
    SharedString, StatefulInteractiveElement as _, Styled as _, Task, TestSupportExt as _,
    UniformListScrollHandle, Window, component::input::InputEvent, div, point,
    prelude::FluentBuilder as _, px, uniform_list,
};
use mcsm_core::{
    files::{FileEntry, RelPath},
    run::RunSnapshot,
};
use mcsm_ui::{
    BtnStyle, IconName, InputState, Rise as _, Surface, ToastId, arriving_in, breadcrumb, button,
    card, close_toast, focus_mark, icon_button, reveal, text_input, toast,
    tokens::{color, radius, size},
    with_scrollbar,
};
use tokio::sync::{Mutex, OwnedMutexGuard, watch};

use crate::{
    app::{AppModel, Page},
    backend::{FilesApi, Removed},
    messages::{Notice, explain, kind_of},
    open::Place,
    pages::{Left, clearing, nothing_found, nothing_yet},
    shell::{line, waiting},
};

mod actions;
mod editor;
mod kept;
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

/// What is said to who starts a second change of a folder.
const BUSY: &str = "다른 작업이 끝난 뒤 다시 하세요";

/// A folder of one server: where something was begun, which is where its
/// result belongs.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Spot {
    server: String,
    dir: RelPath,
}

/// Whether a server is off, and which of its runs this is. A start or a stop
/// changes it.
type Life = (bool, Option<u64>);

/// The right to change the folder of one server, held by one change at a time.
struct Turn {
    _gate: OwnedMutexGuard<()>,
    /// The app does not end by itself for a new version meanwhile.
    _at_work: Rc<()>,
}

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
    /// Why the latest search did not work.
    failed: Option<Notice>,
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

/// The entries still available to undo, shared by the notice and the keyboard.
type Undoable = Rc<RefCell<Batch>>;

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
    /// The folders a list is out for, one for each at most, and whether
    /// something changed since it was asked for.
    reading: Vec<(Spot, bool)>,
    selection: Selection,
    /// A name to choose, or to rename, once the list holds it.
    choose: Option<String>,
    name_next: Option<(Spot, String)>,
    scroll: UniformListScrollHandle,
    focus: FocusHandle,
    rename: Option<Rename>,
    search: Option<Search>,
    open: Option<Open>,
    /// Files with text that is not clean, of servers that are not shown.
    kept: Vec<editor::Open>,
    /// Number of the latest file that was asked to be opened.
    opening: u64,
    /// Whether the page was in front and the window seen, at the last look.
    seen: bool,
    importing: bool,
    /// One for each server whose folder was changed.
    gates: HashMap<String, Arc<Mutex<()>>>,
    /// The last removal of each server.
    undos: HashMap<String, Undoable>,
    /// The notice of a removal that is shown, and its server.
    notice: Option<(String, ToastId)>,
    /// The server that is chosen, as of the last look.
    chosen_server: Option<String>,
    /// The number of the latest folder that was asked for from elsewhere.
    asked_for: u64,
    /// A kept file of the user's own that is shown in place of the list, and
    /// the number of the latest one that was asked for.
    mine: Option<kept::Mine>,
    asked_kept: u64,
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
                    page.poll(window, cx);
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
            reading: Vec::new(),
            selection: Selection::default(),
            choose: None,
            name_next: None,
            scroll: UniformListScrollHandle::new(),
            focus: cx.focus_handle().tab_index(0).tab_stop(true),
            rename: None,
            search: None,
            open: None,
            kept: Vec::new(),
            opening: 0,
            seen: false,
            importing: false,
            gates: HashMap::new(),
            undos: HashMap::new(),
            notice: None,
            chosen_server: None,
            asked_for: 0,
            mine: None,
            asked_kept: 0,
            _tick: tick,
            model,
        };
        page.sync(window, cx);
        page
    }

    /// Whether the shell shows this page: not another one, nor something else
    /// in its place, such as the card of a server that cannot be read.
    fn in_place(&self, cx: &App) -> bool {
        let model = self.model.read(cx);
        let readable = model.selected().is_some_and(|item| {
            item.view().is_some() && item.unread().is_none() && !model.removing(&item.id)
        });
        model.page() == Page::Files && !model.quitting() && readable
    }

    /// Whether the user can see this page.
    fn front(&self, window: &Window, cx: &App) -> bool {
        self.in_place(cx) && window.is_visible()
    }

    /// Takes over what became of the chosen server.
    fn sync(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let model = self.model.read(cx);
        let selected = model.selected().filter(|item| item.view().is_some());
        let id = selected.map(|item| item.id.clone());
        let running = selected
            .and_then(|item| item.view())
            .is_some_and(|view| !view.state.is_off());
        let front = self.front(window, cx);
        let chosen = self.selected_server(cx);
        // A file that was asked for does not open over another page, or what
        // stands in the place of this one.
        if !self.in_place(cx) {
            self.opening += 1;
        }
        if chosen != self.chosen_server {
            self.chosen_server = chosen;
            // The notice of a removal does not stay over another server.
            if let Some((server, notice)) = self.notice.take() {
                if self.chosen_server.as_ref() == Some(&server) {
                    self.notice = Some((server, notice));
                } else {
                    close_toast(notice, window, cx);
                }
            }
        }

        let other = id != self.server;
        if other && id.is_some() {
            // Text that is not clean stays, whatever became of its server, but is
            // shown only under that one.
            if let Some(open) = self.open.take_if(|open| !open.clean()) {
                self.kept.push(open);
            }
            self.server = id.clone();
            self.forget_folder();
            let back = self.kept.iter().position(|open| open.is_of(id.as_deref()));
            self.open = back.map(|at| self.kept.remove(at));
            self.tell_edited(cx);
        }
        // Left for another page, it begins at the server's own folder again.
        // Text that is not clean stays where it was.
        let left = self.model.read(cx).page() != Page::Files;
        if left && self.open.as_ref().is_none_or(editor::Open::clean) {
            self.forget_folder();
        }
        let same = id == self.server;
        let changed = same && running != self.running;
        if same {
            self.running = running;
        }
        let appeared = front && !self.seen;
        self.seen = front;
        if appeared || other || changed {
            self.refresh(window, cx);
        }
        // A name whose search was broken off, as behind the card of a server
        // that could not be read, is asked again.
        if appeared {
            self.look_for_unanswered(window, cx);
        }
        self.go_where_asked(window, cx);
        self.show_kept_asked(window, cx);
        cx.notify();
    }

    /// Shows the folder another page asked for, once it is in front.
    fn go_where_asked(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.seen {
            return;
        }
        let asked = self.model.read(cx).files_at();
        let Some(at) = asked.filter(|at| at.number != self.asked_for) else {
            return;
        };
        if self.server.as_deref() != Some(&at.server) {
            return;
        }
        let (number, dir, choose) = (at.number, at.dir.clone(), at.choose.clone());
        self.asked_for = number;
        // Text that is not saved stays in front.
        if self.open.as_ref().is_some_and(|open| !open.clean()) {
            return;
        }
        self.open = None;
        self.tell_edited(cx);
        self.go(dir, choose, window, cx);
    }

    /// Everything that belongs to the folder of one server.
    fn forget_folder(&mut self) {
        self.dir = RelPath::root();
        self.entries.clear();
        self.loaded = false;
        self.unreadable = None;
        self.selection = Selection::default();
        self.choose = None;
        self.name_next = None;
        self.scroll = UniformListScrollHandle::new();
        self.rename = None;
        self.search = None;
        self.open = None;
        self.mine = None;
        self.opening += 1;
    }

    /// The files of the server that is shown.
    fn files(&self, cx: &App) -> Option<(String, Arc<dyn FilesApi>)> {
        let id = self.server.clone()?;
        let files = self.model.read(cx).backend().files(&id);
        Some((id, files))
    }

    /// The folder that is shown.
    fn here(&self) -> Option<Spot> {
        let server = self.server.clone()?;
        Some(Spot {
            server,
            dir: self.dir.clone(),
        })
    }

    fn shows(&self, spot: &Spot) -> bool {
        self.server.as_ref() == Some(&spot.server) && self.dir == spot.dir
    }

    /// Whether the list is on the screen.
    fn listing(&self, window: &Window, cx: &App) -> bool {
        self.front(window, cx)
            && self.open.is_none()
            && self.mine.is_none()
            && self.search.is_none()
    }

    fn out_for(&mut self, spot: &Spot) -> Option<&mut (Spot, bool)> {
        self.reading.iter_mut().find(|(of, _)| of == spot)
    }

    /// The look that is taken every so often.
    fn poll(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let listing = self.listing(window, cx);
        if let Some(here) = self.here().filter(|_| listing)
            && self.out_for(&here).is_none()
        {
            self.read(here, window, cx);
        }
    }

    /// The list on the screen may not be that of the folder any more. While a
    /// list is out, one more is read after it; while the list is not seen,
    /// none: it is read when it is seen again.
    fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let listing = self.listing(window, cx);
        let Some(here) = self.here().filter(|_| listing) else {
            return;
        };
        match self.out_for(&here) {
            Some((_, again)) => *again = true,
            None => self.read(here, window, cx),
        }
    }

    fn read(&mut self, spot: Spot, window: &mut Window, cx: &mut Context<Self>) {
        let files = self.model.read(cx).backend().files(&spot.server);
        self.reading.push((spot.clone(), false));
        let listed = files.list(spot.dir.clone());
        let done = move |page: &mut Self,
                         listed: mcsm_core::Result<Vec<FileEntry>>,
                         window: &mut Window,
                         cx: &mut Context<Self>| {
            let out = page.reading.iter().position(|(of, _)| *of == spot);
            let again = out.is_some_and(|at| page.reading.remove(at).1);
            if !page.shows(&spot) || page.search.is_some() {
                return;
            }
            page.apply(listed, again, window, cx);
            if again {
                page.refresh(window, cx);
            }
        };
        self.then(listed, done, window, cx);
    }

    /// Takes over a list. `stale`: something changed after it was asked for, so
    /// a name that is waited for may not be in it yet.
    fn apply(
        &mut self,
        listed: mcsm_core::Result<Vec<FileEntry>>,
        stale: bool,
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
                if let Some(name) = self.choose.clone() {
                    if let Some(ix) = self.position(&name) {
                        self.choose = None;
                        self.selection.only(&name);
                        self.scroll.scroll_to_item(ix, ScrollStrategy::Nearest);
                    } else if !stale {
                        self.choose = None;
                    }
                }
                if self
                    .rename
                    .as_ref()
                    .is_some_and(|rename| self.position(&rename.name).is_none())
                {
                    self.rename = None;
                }
                if let Some((spot, name)) = self.name_next.clone() {
                    let found = self.position(&name);
                    if found.is_some() || !stale {
                        self.name_next = None;
                    }
                    if let Some(ix) = found
                        && self.still_at(&spot, cx)
                        && self.open.is_none()
                    {
                        self.scroll.scroll_to_item(ix, ScrollStrategy::Nearest);
                        self.start_rename(&name, window, cx);
                    }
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
                self.refresh(window, cx);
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
        self.mine = None;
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
        self.refresh(window, cx);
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
            self.refresh(window, cx);
        }
    }

    fn open_place(
        &mut self,
        id: String,
        place: Place,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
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

    // One change at a time

    fn gate(&mut self, server: &str) -> Arc<Mutex<()>> {
        self.gates.entry(server.to_string()).or_default().clone()
    }

    /// Whether a change of the folder of `server` is under way.
    fn busy(&self, server: &str) -> bool {
        let gate = self.gates.get(server);
        gate.is_some_and(|gate| gate.try_lock().is_err())
    }

    /// Says so, if the folder that is shown is being changed.
    fn refuse_while_busy(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let busy = self.server.as_deref().is_some_and(|id| self.busy(id));
        if busy {
            toast(BUSY).show(window, cx);
        }
        busy
    }

    /// Takes the turn to change the folder of `server`, or says that another
    /// change is under way. Whoever drops it has the page drawn again.
    fn turn(&mut self, server: &str, window: &mut Window, cx: &mut Context<Self>) -> Option<Turn> {
        let turn = self.gate(server).try_lock_owned().ok().map(|gate| Turn {
            _gate: gate,
            _at_work: self.model.read(cx).at_work(),
        });
        match &turn {
            Some(_) => cx.notify(),
            None => toast(BUSY).show(window, cx),
        }
        turn
    }

    /// The state of `server` as it is at any time from now on.
    fn state_of(&self, server: &str, cx: &App) -> watch::Receiver<RunSnapshot> {
        self.model.read(cx).backend().state(server)
    }

    fn selected_server(&self, cx: &App) -> Option<String> {
        self.model.read(cx).selected().map(|item| item.id.clone())
    }

    /// Where something was begun, to be said if that is not what is on the
    /// screen.
    fn elsewhere(&self, spot: &Spot, cx: &App) -> Option<String> {
        if self.shows(spot) {
            return None;
        }
        let name = self.model.read(cx).name_of(&spot.server);
        let folder = match spot.dir.as_str() {
            "" => "서버 폴더".to_string(),
            dir => format!("{dir} 폴더"),
        };
        Some(format!("{name}의 {folder}에서 하던 일입니다."))
    }

    // Search

    fn start_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(search) = &self.search {
            search.input.update(cx, |input, cx| input.focus(window, cx));
            return;
        }
        self.rename = None;
        // A file still being read for the editor does not open over the hits.
        self.opening += 1;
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
            failed: None,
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
        self.refresh(window, cx);
        cx.notify();
    }

    fn look_for_unanswered(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(search) = &self.search else {
            return;
        };
        let query = search.input.read(cx).value();
        let query = query.trim();
        if !query.is_empty() && search.answered.as_deref() != Some(query) {
            self.look_for(window, cx);
        }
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
            search.failed = None;
            cx.notify();
            return;
        }
        search._wait = cx.spawn_in(window, async move |page, cx| {
            cx.background_executor().timer(SEARCH_AFTER).await;
            let current = page.update(cx, |page, cx| {
                page.in_place(cx) && page.search.as_ref().is_some_and(|s| s.asked == asked)
            });
            if !current.unwrap_or(false) {
                return;
            }
            let found = files.search(query.clone(), SEARCH_HITS).await;
            let _ = page.update(cx, |page, cx| {
                let Some(search) = page.search.as_mut().filter(|s| s.asked == asked) else {
                    return;
                };
                search.failed = None;
                match found {
                    Ok(found) => search.results = found,
                    Err(error) => {
                        tracing::warn!(kind = kind_of(&error), "cannot search a folder");
                        search.results.clear();
                        search.failed = Some(explain(&error));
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
                .child(
                    text_input(&search.input, "찾을 이름", Surface::Main)
                        .icon(IconName::Search)
                        .no_cross(),
                )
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
        let busy = self.server.as_deref().is_some_and(|id| self.busy(id));
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(size::CONTROL_GAP)
            .mb(size::FILE_BAR_BELOW)
            .child(at)
            .child(reveal(
                // Of each server its own, so that none closes on another.
                format!("importing-{}", self.server.as_deref().unwrap_or_default()),
                self.importing.then_some(()),
                |(), _, _| {
                    div()
                        .flex_none()
                        .text_color(color::DIM)
                        .child(line("importing", "파일을 넣는 중"))
                },
            ))
            .child(find)
            .child(
                button("new-folder", "새 폴더", BtnStyle::Secondary)
                    .icon(IconName::FolderPlus)
                    .disabled(busy)
                    .on_click(cx.listener(|page, _, window, cx| page.new_folder(window, cx))),
            )
            .child(
                button("import", "파일 넣기", BtnStyle::Secondary)
                    .icon(IconName::Upload)
                    .disabled(busy)
                    .on_click(cx.listener(|page, _, window, cx| page.pick_files(window, cx))),
            )
            .child(
                button("explorer", "탐색기로 열기", BtnStyle::Secondary)
                    .icon(IconName::FolderOpen)
                    .on_click(cx.listener(|page, _, window, cx| {
                        if let Some(id) = page.server.clone() {
                            page.open_place(id, Place::Folder(page.dir.clone()), window, cx);
                        }
                    })),
            )
    }

    /// What the card says when there is no line to show.
    fn nothing(&self, cx: &App) -> Option<AnyElement> {
        let said = |id: &'static str, what: String| {
            div()
                .p(size::FILE_EMPTY_PAD)
                .text_color(color::DIM)
                .child(line(id, what))
        };
        let failed = |why: &Notice| {
            div()
                .child(said("unreadable", why.what.clone()))
                .child(said("unreadable-fix", why.fix.clone()))
                .into_any_element()
        };
        if let Some(search) = &self.search {
            if let Some(why) = &search.failed {
                return Some(failed(why));
            }
            let answered = search.answered.is_some();
            // Before the first answer there is nothing to show but the wait.
            if !answered && !search.input.read(cx).value().trim().is_empty() {
                let wait = waiting("files-looking", "찾는 중").p(size::FILE_EMPTY_PAD);
                return Some(wait.into_any_element());
            }
            return (answered && search.results.is_empty()).then(|| {
                let clear = clearing(&search.input, cx);
                nothing_found("empty-search", "찾는 이름이 없습니다", clear).into_any_element()
            });
        }
        if let Some(why) = &self.unreadable {
            return Some(failed(why));
        }
        (self.loaded && self.entries.is_empty()).then(|| {
            let words = "빈 폴더입니다. 파일을 끌어다 놓으면 들어갑니다.";
            // The list is no column: the words are given its whole height.
            nothing_yet("empty-folder", words, [])
                .size_full()
                .into_any_element()
        })
    }

    /// Whether the line the keyboard stands at is one of those on the screen.
    fn cursor_seen(&self) -> bool {
        let keys = self.keys();
        let cursor = self.selection.cursor();
        let Some(ix) = cursor.and_then(|cursor| keys.iter().position(|key| key == cursor)) else {
            return false;
        };
        let handle = self.scroll.0.borrow().base_handle.clone();
        let height = handle.bounds().size.height;
        let top = size::FILE_ROW * ix as f32 + handle.offset().y;
        // Before the first frame nothing is scrolled.
        height <= px(0.) || (top + size::FILE_ROW > px(0.) && top < height)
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
        // The list shows the focus where no line can.
        let marked = !self.cursor_seen();
        let nothing = self.nothing(cx);
        let listed = nothing.is_none();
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
            .map(|this| match nothing {
                Some(nothing) => this.child(nothing),
                None => this.child(rows),
            });
        let area = card()
            .id("file-card")
            .test_support()
            .relative()
            .flex_1()
            .min_h_0()
            .p(size::FILE_LIST_PAD)
            .pr(size::BAR_ROOM)
            .on_drag_move::<ExternalPaths>(|_, window, cx| pointer_is_back(window, cx))
            .drag_over::<ExternalPaths>(|style, _, _, _| style.bg(color::RAIL))
            .on_drop(cx.listener(|page, dropped: &ExternalPaths, window, cx| {
                page.import_here(dropped.paths().to_vec(), window, cx);
            }))
            .child(list)
            // No line shows the focus while none is chosen.
            .when(marked, |this| {
                let mark = focus_mark(&self.focus, radius::CARD, window);
                this.children(mark.map(|mark| mark.id("list-mark").test_support()))
            });
        // Without a list there is nothing to scroll, and the handle still knows
        // of the last one.
        let area = if listed {
            with_scrollbar(area, "file-bar", &self.scroll, size::FILE_LIST_PAD)
                .flex_1()
                .into_any_element()
        } else {
            area.into_any_element()
        };
        div()
            .size_full()
            .min_h_0()
            .flex()
            .flex_col()
            .on_key_down(cx.listener(Self::on_page_key))
            .child(self.list_bar(cx))
            .child(area)
            .into_any_element()
    }

    /// Copies `sources` into the folder that is shown.
    fn import_here(&mut self, sources: Vec<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        if let (Some(spot), Some((_, files))) = (self.here(), self.files(cx)) {
            self.import(spot, files, sources, window, cx);
        }
    }

    fn pick_files(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // They go where they were asked for, wherever the user is by then.
        let (Some(spot), Some((_, files))) = (self.here(), self.files(cx)) else {
            return;
        };
        let chosen = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("넣기".into()),
        });
        let done = move |page: &mut Self, chosen, window: &mut Window, cx: &mut Context<Self>| {
            if let Ok(Ok(Some(paths))) = chosen {
                page.import(spot, files, paths, window, cx);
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
pub(super) fn pointer_is_back(window: &mut Window, cx: &mut App) {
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
        // The editor and a kept file come up, and the folders behind them. From
        // folder to folder the list changes at once, as long lists do.
        let shown = (self.open.is_some(), self.mine.is_some());
        let arrived = arriving_in("files-view", self.server.clone(), shown, window, cx);
        let view = match (&self.open, &self.mine) {
            (Some(_), _) => self.editor_view(cx),
            (None, Some(mine)) => self.kept_view(mine, cx),
            (None, None) => self.list_view(window, cx),
        };
        div()
            .size_full()
            .min_h_0()
            .flex()
            .flex_col()
            .risen(arrived, size::ARRIVE)
            .child(view)
            .into_any_element()
    }
}
