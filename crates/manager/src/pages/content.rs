//! The mods, plugins and data packs of the chosen server: a tab for each kind,
//! and in it a line for each. What changes them goes to the backend, which does
//! it at once or before the next start. Every answer is of the server it was
//! asked about, and one that comes late changes nothing that is shown.

pub(crate) mod find;
mod pack;
mod put;
mod put_window;
mod text;
mod versions;
pub(crate) mod web;
mod worlds;

use std::{cell::RefCell, collections::HashMap, path::PathBuf, rc::Rc};

use gpui_kit::{
    AnyElement, App, AppContext as _, Bounds, ClickEvent, Context, Entity, ExternalPaths,
    FocusHandle, InteractiveElement as _, IntoElement, KeyDownEvent, MouseButton, MouseDownEvent,
    ParentElement as _, Pixels, Point, Render, Role, ScrollStrategy, SharedString,
    StatefulInteractiveElement as _, Styled as _, Task, TestSupportExt as _,
    UniformListScrollHandle, WeakEntity, Window,
    base::ElementExt as _,
    component::{WindowExt as _, dialog::DialogId},
    div, point,
    prelude::FluentBuilder as _,
    px, uniform_list,
};
use mcsm_core::{
    content::{
        ChangeId, Done, Edit, From, Item, ItemId, Kind, Tab, Told, Waiting, choose::Choice, tabs,
    },
    run::RunState,
    web_files,
};
use mcsm_ui::{
    BtnStyle, IconName, Reveal, Rise as _, TabItem, ToastId, arriving_in, button, card,
    close_toast, context_menu,
    controls::Btn,
    dialog, focus_mark, icon_button, keyed_focus, layer_open, menu_entry, reveal, switch,
    tabs as tab_row, toast, toast_up,
    tokens::StyledText as _,
    tokens::{self, color, motion, radius, size, text as style},
    turning, with_scrollbar,
};

use crate::{
    app::{AppModel, ContentDemo, Page, Press, WAITS, Wanted},
    backend::{Fut, Settings},
    messages::{Notice, explain, kind_of},
    pages::{files::pointer_is_back, object, toward},
    shell::line,
};

use put::Source;

pub const TITLE: &str = "콘텐츠";

/// What is said of a change once it is made.
enum Said {
    Nothing,
    Updated(Vec<(String, String)>, Vec<String>),
    /// What was put in, by hand or found.
    Added {
        /// Their titles.
        names: Vec<String>,
        /// What had to come along with what was found.
        along: Vec<String>,
        /// The project of what was found.
        found: Option<String>,
    },
    /// Another version of this name, by its number.
    Changed(String, String),
    TakenOut {
        name: String,
        /// A data pack that is a folder: it cannot be brought back from the bin.
        folder: bool,
    },
}

/// Which of the two lists of a tab a line is of.
#[derive(Clone, Copy)]
enum RowsOf {
    /// What the user put in.
    Own,
    /// What came with the modpack.
    Pack,
}

pub struct ContentPage {
    model: Entity<AppModel>,
    /// The chosen server, if it could be read.
    server: Option<String>,
    /// The tab that was chosen for each server.
    chosen: HashMap<String, Tab>,
    lists: HashMap<Kind, Vec<Item>>,
    /// Why a list could not be read.
    unreadable: HashMap<Kind, Notice>,
    /// How much waits for the next start of the server.
    waiting: usize,
    /// The number of the latest reading: an answer to an earlier one is dropped.
    asked: u64,
    reading: bool,
    /// Something changed while a reading was under way.
    again: bool,
    /// The servers that are being changed, and what of each.
    busy: HashMap<String, Vec<ItemId>>,
    /// The line the keyboard stands at.
    cursor: Option<ItemId>,
    /// Around all of the page, to tell what is of it.
    root: FocusHandle,
    focus: FocusHandle,
    /// Of the tab that is chosen.
    tab_focus: FocusHandle,
    scroll: UniformListScrollHandle,
    /// Where the ⋯ of each line that was drawn is.
    dots: Rc<RefCell<HashMap<ItemId, Bounds<Pixels>>>>,
    /// The notice of what was done last, and its server.
    toast: Option<(String, ToastId)>,
    /// What the model last counted of changes.
    seen_changes: u64,
    /// Whether the page was in front at the last look.
    shown: bool,
    /// The number of the latest menu that was asked for.
    menu_asked: u64,
    worlds: worlds::Worlds,
    /// What is being put in by hand, if anything is.
    putting: Option<put::Putting>,
    /// The number of the latest putting.
    puts: u64,
    /// What is about to be changed was looked at twice already.
    looked_again: bool,
    /// The window for own files, if it may be open.
    put_window: Option<(DialogId, WeakEntity<put_window::PutWindow>)>,
    /// The tabs of the server, when it was last looked.
    tabs_seen: &'static [Tab],
    /// While something is being found, in place of the lists.
    finding: Option<find::Finding>,
    /// The modpack of the server, if it has one.
    pack: pack::PackPart,
}

/// What the switch of a line shows: how it is to be.
fn wished_on(item: &Item) -> bool {
    match item.waiting {
        Some(Waiting::On) => true,
        Some(Waiting::Off) => false,
        Some(Waiting::Becomes { on, .. }) => on,
        _ => item.on,
    }
}

/// Whether there is a newer one to put in its place, and nothing waits for it.
fn can_update(item: &Item) -> bool {
    item.newer.is_some() && item.waiting.is_none()
}

/// The files that a change takes from where the user has them.
fn taken_from(edits: &[Edit]) -> Vec<PathBuf> {
    edits
        .iter()
        .filter_map(|edit| match edit {
            Edit::PutFile { from, .. } => Some(from.clone()),
            _ => None,
        })
        .collect()
}

/// The files of this PC that a change takes, to be looked at anew.
fn to_look_at(edits: &[Edit]) -> Vec<Source> {
    edits
        .iter()
        .filter_map(|edit| match edit {
            Edit::PutFile { from, name, .. } => {
                // What was downloaded is in the cache under another name.
                let is_its_own = from.file_name().is_some_and(|file| file == name.as_str());
                Some(match is_its_own {
                    true => Source::Path(from.clone()),
                    false => Source::Downloaded {
                        file: from.clone(),
                        name: name.clone(),
                    },
                })
            }
            _ => None,
        })
        .collect()
}

/// Whether this is one of what was left.
fn is_left(edit: &Edit, left: &[ItemId]) -> bool {
    // What comes new is known by the name it was to have.
    let new = |name: &str| {
        left.iter().any(|at| {
            let file = at.as_str().rsplit('/').next().unwrap_or_default();
            file.eq_ignore_ascii_case(name)
        })
    };
    let there = |at: &ItemId| left.contains(at);
    match edit {
        Edit::On(at) | Edit::Off(at) | Edit::Out(at) | Edit::Back(at) => there(at),
        Edit::Put(put) => {
            let name = put.version.main_file().map(|file| file.name.as_str());
            put.over.as_ref().is_some_and(there) || name.is_some_and(new)
        }
        Edit::PutFile { name, over, .. } => over.as_ref().is_some_and(there) || new(name),
    }
}

/// Of what is to be said of these edits, only what was done: what was left is
/// told apart, with its reason.
fn done_only(said: Said, edits: &[Edit], left: &[ItemId]) -> Said {
    if left.is_empty() {
        return said;
    }
    let puts = edits.iter().filter_map(|edit| match edit {
        Edit::Put(put) => Some((put, is_left(edit, left))),
        _ => None,
    });
    let left_of: Vec<&str> = puts
        .clone()
        .filter_map(|(put, gone)| gone.then_some(put.title.as_str()))
        .collect();
    let done = |titles: Vec<String>| {
        let titles = titles.into_iter();
        titles
            .filter(|title| !left_of.contains(&title.as_str()))
            .collect::<Vec<_>>()
    };
    match said {
        Said::Added {
            names,
            along,
            found: Some(project),
        } => {
            let mut puts = puts.clone();
            match puts.any(|(put, gone)| gone && put.version.project == project) {
                true => Said::Nothing,
                false => Said::Added {
                    names,
                    along: done(along),
                    found: Some(project),
                },
            }
        }
        // Of own files, whose names are in the order of the edits.
        Said::Added {
            names,
            along,
            found: None,
        } => {
            let names = names.into_iter().zip(edits);
            let names: Vec<String> = names
                .filter(|(_, edit)| !is_left(edit, left))
                .map(|(name, _)| name)
                .collect();
            match names.is_empty() {
                true => Said::Nothing,
                false => Said::Added {
                    names,
                    along,
                    found: None,
                },
            }
        }
        Said::Updated(updated, along) => {
            let updated: Vec<(String, String)> = updated
                .into_iter()
                .filter(|(title, _)| !left_of.contains(&title.as_str()))
                .collect();
            match updated.is_empty() {
                true => Said::Nothing,
                false => Said::Updated(updated, done(along)),
            }
        }
        Said::Changed(name, number) => {
            let mut puts = puts.clone();
            match puts.any(|(put, gone)| gone && put.over.is_some()) {
                true => Said::Nothing,
                false => Said::Changed(name, number),
            }
        }
        Said::TakenOut { .. } if edits.iter().any(|edit| is_left(edit, left)) => Said::Nothing,
        said => said,
    }
}

/// What a change is about.
fn about(edits: &[Edit]) -> Vec<ItemId> {
    edits
        .iter()
        .filter_map(|edit| match edit {
            Edit::On(at) | Edit::Off(at) | Edit::Out(at) | Edit::Back(at) => Some(at.clone()),
            Edit::Put(put) => put.over.clone(),
            Edit::PutFile { over, .. } => over.clone(),
        })
        .collect()
}

impl ContentPage {
    pub fn new(model: Entity<AppModel>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        cx.observe_in(&model, window, |page, _, window, cx| page.sync(window, cx))
            .detach();
        // Files can be changed in Explorer meanwhile.
        cx.observe_window_activation(window, |page, window, cx| {
            if page.shown && window.is_window_active() {
                page.load(window, cx);
            }
        })
        .detach();
        // A control of a line can go while it has the focus: its line goes, or
        // there is nothing left for it to do.
        cx.on_focus_lost(window, Self::focus_lost).detach();
        cx.observe_self(Self::mark_finding).detach();
        let mut page = ContentPage {
            model,
            server: None,
            chosen: HashMap::new(),
            lists: HashMap::new(),
            unreadable: HashMap::new(),
            waiting: 0,
            asked: 0,
            reading: false,
            again: false,
            busy: HashMap::new(),
            cursor: None,
            root: cx.focus_handle(),
            focus: cx.focus_handle().tab_stop(true),
            tab_focus: cx.focus_handle(),
            scroll: UniformListScrollHandle::new(),
            dots: Rc::default(),
            toast: None,
            seen_changes: 0,
            shown: false,
            menu_asked: 0,
            worlds: worlds::Worlds::default(),
            putting: None,
            puts: 0,
            looked_again: false,
            put_window: None,
            tabs_seen: &[],
            finding: None,
            pack: pack::PackPart::new(cx),
        };
        page.sync(window, cx);
        page
    }

    fn sync(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.ask_wanted_update(window, cx);
        let model = self.model.read(cx);
        let front = model.page() == Page::Content;
        let selected = model.selected().filter(|item| item.view().is_some());
        let server = selected.map(|item| item.id.clone());
        let changes = model.content_changes();
        let other = server != self.server;
        if other || !front {
            self.abandon_putting(window, cx);
            self.close_put_window(window, cx);
            self.worlds.stop_counting();
        }
        if other {
            self.server = server;
            self.worlds = worlds::Worlds::default();
            self.lists.clear();
            self.unreadable.clear();
            self.waiting = 0;
            self.asked += 1;
            self.reading = false;
            self.again = false;
            self.cursor = None;
            self.scroll = UniformListScrollHandle::new();
            self.dots.borrow_mut().clear();
            self.finding = None;
            self.pack.forget();
            // A notice does not stay over another server.
            if let Some((of, shown)) = self.toast.take() {
                if self.server.as_ref() == Some(&of) {
                    self.toast = Some((of, shown));
                } else {
                    close_toast(shown, window, cx);
                }
            }
        }
        if !front {
            self.leave_web(cx);
        }
        let opened = front && (other || !self.shown);
        self.shown = front;
        if opened {
            self.load(window, cx);
            self.look(cx);
            if let Some(server) = self.server.clone() {
                self.model
                    .update(cx, |model, cx| model.read_pack(&server, cx));
            }
        } else if front && changes != self.seen_changes {
            self.load(window, cx);
        }
        self.seen_changes = changes;
        // The server's core can have changed meanwhile, and with it its tabs:
        // what is looked at or found for what it was is given up.
        let tabs = self.server_tabs(cx);
        if std::mem::replace(&mut self.tabs_seen, tabs) != tabs && !other {
            self.abandon_putting(window, cx);
            self.close_put_window(window, cx);
        }
        let kinds = self.kinds(cx);
        if self
            .finding
            .as_ref()
            .is_some_and(|finding| !kinds.contains(&finding.kind))
        {
            self.finding = None;
        }
        if front {
            self.search_anew(cx);
        }
        cx.notify();
    }

    /// The tabs of the chosen server.
    fn server_tabs(&self, cx: &App) -> &'static [Tab] {
        let view = self.model.read(cx).current();
        view.map_or(&[], |view| tabs(view.config.kind))
    }

    /// The kinds of the chosen server, in the order of their tabs.
    fn kinds(&self, cx: &App) -> Vec<Kind> {
        let of = self.server_tabs(cx).iter();
        of.filter_map(|tab| text::kind_of_tab(*tab)).collect()
    }

    /// The tab that is in front.
    fn tab(&self, cx: &App) -> Option<Tab> {
        let of = self.server_tabs(cx);
        let chosen = self.server.as_ref().and_then(|id| self.chosen.get(id));
        let chosen = chosen.copied().filter(|tab| of.contains(tab));
        chosen.or_else(|| of.first().copied())
    }

    /// Of what the tab in front lists, if it is not that of the worlds.
    fn kind(&self, cx: &App) -> Option<Kind> {
        self.tab(cx).and_then(text::kind_of_tab)
    }

    pub(super) fn on_worlds(&self, cx: &App) -> bool {
        self.shown && self.tab(cx) == Some(Tab::Worlds)
    }

    fn items(&self, cx: &App) -> &[Item] {
        let list = self.kind(cx).and_then(|kind| self.lists.get(&kind));
        list.map_or(&[], Vec::as_slice)
    }

    fn item(&self, at: &ItemId, cx: &App) -> Option<&Item> {
        let packed = self.kind(cx).map_or(&[][..], |kind| self.pack.of(kind));
        let mut items = self.items(cx).iter().chain(packed);
        items.find(|item| item.at == *at)
    }

    fn busy(&self) -> Option<&Vec<ItemId>> {
        self.server.as_ref().and_then(|id| self.busy.get(id))
    }

    /// Reads all the lists of the server anew.
    fn load(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(server) = self.server.clone() else {
            return;
        };
        if self.reading {
            self.again = true;
            return;
        }
        self.reading = true;
        self.asked += 1;
        let asked = self.asked;
        let backend = self.model.read(cx).backend().clone();
        let lists: Vec<_> = self
            .kinds(cx)
            .into_iter()
            .map(|kind| (kind, backend.contents(&server, kind)))
            .collect();
        let waiting = backend.content_waiting(&server);
        let worlds = backend.worlds(&server);
        cx.spawn_in(window, async move |page, cx| {
            let mut read = Vec::new();
            for (kind, list) in lists {
                read.push((kind, list.await));
            }
            let waiting = waiting.await;
            let worlds = worlds.await;
            let _ = page.update_in(cx, |page, window, cx| {
                if page.asked != asked {
                    return;
                }
                page.reading = false;
                page.waiting = waiting;
                let at_cursor = page.cursor_place(cx);
                page.dots.borrow_mut().clear();
                for (kind, list) in read {
                    match list {
                        Ok(items) => {
                            page.unreadable.remove(&kind);
                            let (packed, own) = items.into_iter().partition(|item| item.in_pack);
                            page.lists.insert(kind, own);
                            page.pack.items.insert(kind, packed);
                        }
                        Err(error) => {
                            tracing::warn!(kind = kind_of(&error), "cannot list the contents");
                            page.lists.remove(&kind);
                            page.pack.items.remove(&kind);
                            page.unreadable.insert(kind, explain(&error));
                        }
                    }
                }
                page.keep_cursor_by(at_cursor, cx);
                page.worlds.set(worlds);
                if page.on_worlds(cx) {
                    page.count_world_sizes(window, cx);
                }
                page.refresh_finding(window, cx);
                if std::mem::take(&mut page.again) {
                    page.load(window, cx);
                }
                page.show_demo(window, cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// Which line of the tab the cursor is at, if it was put at one.
    fn cursor_place(&self, cx: &App) -> Option<usize> {
        let cursor = self.cursor.as_ref()?;
        self.items(cx).iter().position(|item| item.at == *cursor)
    }

    /// Moves the cursor on to the neighbour of a line that is gone.
    fn keep_cursor_by(&mut self, was_at: Option<usize>, cx: &App) {
        if self.cursor_place(cx).is_some() {
            return;
        }
        if let Some(was_at) = was_at {
            let items = self.items(cx);
            let at = was_at.min(items.len().saturating_sub(1));
            self.cursor = items.get(at).map(|item| item.at.clone());
        }
    }

    /// Gives the focus that a control of the page had, and that nothing has
    /// now, back: to what is being found while that is shown, and else to the
    /// list, or to the tab if there is no line in it.
    fn focus_lost(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let taken = window.focused(cx);
        let covered = window.has_active_dialog(cx) || window.has_active_sheet(cx);
        if !self.shown
            || taken.is_some_and(|focus| focus.is_rendered(window))
            || covered
            || layer_open(window, cx)
        {
            return;
        }
        // Only what was inside the page: a dialog that closes, or what is
        // around the page, gives its own focus where it belongs.
        let near = window.focus_lost_restore_target(cx);
        if !near.is_some_and(|near| self.root.contains(&near, window)) {
            return;
        }
        if self.focus_finding(window, cx) {
            return;
        }
        let empty = match self.kind(cx) {
            Some(kind) => self.lists.get(&kind).map(Vec::is_empty),
            None => self.worlds.list.as_ref().map(Vec::is_empty),
        };
        let Some(empty) = empty else {
            return;
        };
        let to = if empty { &self.tab_focus } else { &self.focus };
        to.focus(window, cx);
        cx.notify();
    }

    /// Asks Modrinth, which the list never waits for. What comes of it is told
    /// by the backend as a change.
    fn look(&self, cx: &mut Context<Self>) {
        let Some(server) = &self.server else {
            return;
        };
        let looked = self
            .model
            .read(cx)
            .backend()
            .look_for_content_updates(server);
        cx.background_spawn(async move {
            if let Err(error) = looked.await {
                tracing::info!(kind = kind_of(&error), "cannot look for updates");
            }
        })
        .detach();
    }

    // What the user does

    fn choose_tab(&mut self, tab: Tab, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(server) = &self.server {
            self.chosen.insert(server.clone(), tab);
        }
        self.cursor = None;
        self.scroll = UniformListScrollHandle::new();
        self.dots.borrow_mut().clear();
        self.pack.cursor = None;
        self.pack.scroll = UniformListScrollHandle::new();
        // Finding is of a kind: another tab, or one without any, ends it.
        let kind = text::kind_of_tab(tab);
        let finding = self.finding.as_ref();
        if finding.is_some_and(|finding| kind != Some(finding.kind)) {
            self.finding = None;
        }
        match tab {
            // Their sizes are counted when they are looked at.
            Tab::Worlds => self.count_world_sizes(window, cx),
            _ => self.worlds.stop_counting(),
        }
        cx.notify();
    }

    /// The switch of a line, or Space on it.
    fn toggle(&mut self, at: ItemId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(item) = self.item(&at, cx) else {
            return;
        };
        if !wished_on(item) {
            self.change(vec![Edit::On(at)], Said::Nothing, window, cx);
            return;
        }
        let reasons = text::reasons(item);
        let title = format!("{}{} 끌까요?", item.name, object(&item.name));
        self.ask(
            title,
            reasons,
            "끄기",
            window,
            cx,
            move |page, window, cx| {
                page.change(vec![Edit::Off(at.clone())], Said::Nothing, window, cx);
            },
        );
    }

    fn take_out(&mut self, at: ItemId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(item) = self.item(&at, cx) else {
            return;
        };
        // Also one that is off and waits to be turned on can be needed.
        let reasons = match item.on || wished_on(item) {
            true => text::reasons(item),
            false => Vec::new(),
        };
        let title = format!("{}{} 뺄까요?", item.name, object(&item.name));
        let name = item.name.clone();
        let folder = item.folder;
        self.ask(
            title,
            reasons,
            "빼기",
            window,
            cx,
            move |page, window, cx| {
                let said = Said::TakenOut {
                    name: name.clone(),
                    folder,
                };
                page.change(vec![Edit::Out(at.clone())], said, window, cx);
            },
        );
    }

    /// Does `done` once the user has said `yes` to what speaks against it, or
    /// right away if nothing does.
    fn ask(
        &mut self,
        title: String,
        reasons: Vec<String>,
        yes: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
        done: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) {
        if reasons.is_empty() {
            done(self, window, cx);
            return;
        }
        let (page, server) = (cx.entity().downgrade(), self.server.clone());
        dialog(title)
            .body(move |_, _| {
                div().text_color(color::DIM).children(
                    reasons
                        .iter()
                        .enumerate()
                        .map(|(ix, reason)| line(("content-line", ix), reason.clone())),
                )
            })
            .careful_action(yes, BtnStyle::Primary, move |window, cx| {
                let _ = page.update(cx, |page, cx| {
                    // Not over another server than the one that was asked about.
                    if page.server == server {
                        done(page, window, cx);
                    }
                });
                true
            })
            .open(window, cx);
    }

    fn change(
        &mut self,
        edits: Vec<Edit>,
        said: Said,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(server) = self.server.clone() else {
            return;
        };
        if self.busy.contains_key(&server) {
            return;
        }
        // What was said before is of a change that is not the last any more.
        if let Some((_, shown)) = self.toast.take() {
            close_toast(shown, window, cx);
        }
        self.busy.insert(server.clone(), about(&edits));
        let again = std::mem::take(&mut self.looked_again);
        let asked = edits.clone();
        self.working_on(match &said {
            Said::Added { found, .. } => found.clone(),
            _ => None,
        });
        let made = self.asking_rights(&server, cx, {
            let (backend, of) = (self.model.read(cx).backend().clone(), server.clone());
            move || backend.change_content(&of, edits.clone())
        });
        cx.spawn_in(window, async move |page, cx| {
            let (made, _press) = made.await;
            let _ = page.update_in(cx, |page, window, cx| {
                page.busy.remove(&server);
                match made {
                    Ok(done) => {
                        // What was left is still to be had as it was.
                        let taken: Vec<Edit> = asked
                            .iter()
                            .filter(|edit| !is_left(edit, &done.left_at))
                            .cloned()
                            .collect();
                        let said = done_only(said, &asked, &done.left_at);
                        let from = taken_from(&taken);
                        page.put_from_web(&from, cx);
                        page.done(server, done, said, from, window, cx);
                    }
                    // One of the files is another than was looked at.
                    Err(mcsm_core::Error::Changed { .. })
                        if !again
                            && !to_look_at(&asked).is_empty()
                            && page.server.as_ref() == Some(&server)
                            && page.shown =>
                    {
                        page.put_these(to_look_at(&asked), true, window, cx);
                    }
                    // Pressed while Windows was asked about something else.
                    Err(mcsm_core::Error::Cancelled) => {}
                    Err(error) => {
                        let title = match said {
                            Said::Updated(..) => "업데이트하지 못했습니다",
                            Said::Added { .. } => "넣지 못했습니다",
                            _ => "바꾸지 못했습니다",
                        };
                        page.fail(&server, title, &error, cx);
                    }
                }
                page.load(window, cx);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Has `work` done on the contents of `server`, and Windows asked first
    /// where it takes rights for a folder.
    fn asking_rights<T: 'static>(
        &self,
        server: &str,
        cx: &mut Context<Self>,
        work: impl Fn() -> Fut<mcsm_core::Result<T>> + 'static,
    ) -> Task<(mcsm_core::Result<T>, Press)> {
        self.model
            .update(cx, |model, cx| model.change_contents(server, work, cx))
    }

    /// Tells what did not work, by the name of its server if another one is in
    /// front by now.
    fn fail(&self, server: &str, title: &str, error: &mcsm_core::Error, cx: &mut Context<Self>) {
        tracing::warn!(kind = kind_of(error), "cannot change the contents");
        let notice = explain(error);
        let another = self.server.as_deref() != Some(server);
        self.model.update(cx, |model, cx| {
            let title = match another {
                true => format!("'{}'에서 {title}", model.name_of(server)),
                false => title.to_string(),
            };
            model.fail(&title, vec![notice], cx);
        });
    }

    /// Says what was done, with the way back. `from` are the files of the user
    /// that the change took.
    fn done(
        &mut self,
        server: String,
        done: Done,
        said: Said,
        from: Vec<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !done.left.is_empty() {
            let left = done.left.clone();
            self.model.update(cx, |model, cx| {
                model.tell_content_left(&server, left, cx);
            });
        }
        if self.server.as_ref() != Some(&server) || !self.shown {
            return;
        }
        let at_once = done.told == Told::Now;
        let (message, gone_for_good) = match said {
            Said::Nothing => return,
            Said::Updated(updated, along) => (text::updated(&updated, &along), false),
            Said::Added {
                names,
                along,
                found,
            } => {
                // At once, before the server is asked again what it has.
                if let Some((finding, project)) = self.finding.as_mut().zip(found) {
                    finding.held.insert(project);
                }
                (text::added(&names, &along), false)
            }
            Said::Changed(name, number) => (text::changed(&name, &number), false),
            Said::TakenOut { name, folder } => {
                (text::taken_out(&name, !at_once), folder && at_once)
            }
        };
        let mut shown = toast(message);
        if !gone_for_good {
            let page = cx.entity().downgrade();
            let (server, change) = (server.clone(), done.change);
            shown = shown.action("되돌리기", move |window, cx| {
                let _ = page.update(cx, |page, cx| {
                    // The notice closes itself, and is being worked on now.
                    page.toast = None;
                    page.take_back(&server, change.clone(), from.clone(), window, cx);
                });
            });
        }
        let number = shown.show_numbered(window, cx);
        self.toast = number.map(|number| (server, number));
    }

    fn take_back(
        &mut self,
        server: &str,
        change: ChangeId,
        from: Vec<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.server.as_deref() != Some(server) || self.busy.contains_key(server) {
            return;
        }
        let server = server.to_string();
        self.busy.insert(server.clone(), Vec::new());
        self.working_on(None);
        let taken = self.asking_rights(&server, cx, {
            let (backend, of) = (self.model.read(cx).backend().clone(), server.clone());
            move || backend.take_back_content(&of, change.clone())
        });
        cx.spawn_in(window, async move |page, cx| {
            let (taken, _press) = taken.await;
            let _ = page.update_in(cx, |page, window, cx| {
                page.busy.remove(&server);
                match taken {
                    Ok(_) => page.give_back_to_web(&from, cx),
                    Err(mcsm_core::Error::Cancelled) => {}
                    Err(error) => page.fail(&server, "되돌리지 못했습니다", &error, cx),
                }
                page.load(window, cx);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Asks what updating these takes, and puts them in.
    fn update(&mut self, items: Vec<ItemId>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(server) = self.server.clone() else {
            return;
        };
        if items.is_empty() || self.busy.contains_key(&server) {
            return;
        }
        let kind = self.kind(cx);
        self.busy.insert(server.clone(), items.clone());
        let chosen = self.model.read(cx).backend().choose_updates(&server, items);
        cx.spawn_in(window, async move |page, cx| {
            let chosen = chosen.await;
            let _ = page.update_in(cx, |page, window, cx| {
                page.busy.remove(&server);
                cx.notify();
                // What was asked from there is not there to be seen any more:
                // nothing is put in unseen, and nothing is said of it.
                if page.server.as_ref() != Some(&server) || !page.shown || page.kind(cx) != kind {
                    return;
                }
                match chosen {
                    Err(error) => page.fail(&server, "업데이트하지 못했습니다", &error, cx),
                    Ok(choice) if choice.puts.is_empty() => page.load(window, cx),
                    Ok(choice) => page.put(choice, window, cx),
                }
            });
        })
        .detach();
        cx.notify();
    }

    /// Puts in what was chosen, after asking if something speaks against it.
    fn put(&mut self, choice: Choice, window: &mut Window, cx: &mut Context<Self>) {
        let reasons = text::before_putting(&choice);
        let title = "업데이트할까요?".to_string();
        self.ask(
            title,
            reasons,
            "업데이트",
            window,
            cx,
            move |page, window, cx| {
                let updated = choice
                    .puts
                    .iter()
                    .filter(|put| put.over.is_some())
                    .map(|put| (put.title.clone(), put.version.number.clone()))
                    .collect();
                let said = Said::Updated(updated, choice.along.clone());
                let puts = choice.puts.iter().cloned().map(Edit::Put);
                let on = choice.on.iter().cloned().map(Edit::On);
                page.change(puts.chain(on).collect(), said, window, cx);
            },
        );
    }

    /// Those of the tab that are shown that can be updated.
    fn updatable(&self, cx: &App) -> Vec<ItemId> {
        let items = self.items(cx).iter();
        items
            .filter(|item| can_update(item))
            .map(|item| item.at.clone())
            .collect()
    }

    /// Opens the menu of a line at `place`, or below its ⋯.
    fn open_menu(
        &mut self,
        at: ItemId,
        place: Option<Point<Pixels>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(server) = self.server.clone() else {
            return;
        };
        self.menu_asked += 1;
        let asked = self.menu_asked;
        let settings = self
            .model
            .read(cx)
            .backend()
            .content_settings(&server, at.clone());
        cx.spawn_in(window, async move |page, cx| {
            let settings = settings.await.ok().flatten();
            let _ = page.update_in(cx, |page, window, cx| {
                // Not over the menu of another line that was asked for since.
                if page.menu_asked == asked && page.server.as_ref() == Some(&server) && page.shown {
                    page.show_menu(&at, place, settings, window, cx);
                }
            });
        })
        .detach();
    }

    fn show_menu(
        &mut self,
        at: &ItemId,
        place: Option<Point<Pixels>>,
        settings: Option<Settings>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let below = self.dots.borrow().get(at).map(|dots| {
            let left = dots.right() - size::CONTEXT_MENU;
            point(left, dots.bottom() + size::CONTENT_MENU_GAP)
        });
        let (Some(place), Some(kind), Some(item)) =
            (place.or(below), self.kind(cx), self.item(at, cx))
        else {
            return;
        };
        let page = cx.entity().downgrade();
        // What came with the pack is left alone while that is exchanged.
        let exchanged = item.in_pack && self.pack_doing(cx).is_some();
        let busy = (self.busy().is_some() || exchanged).then_some("바꾸는 중입니다");
        let mut menu = context_menu(item.name.clone());
        // Not for one that already waits to be changed.
        // What a pack brought changes its version with the pack.
        let own = !item.in_pack;
        if own && matches!(item.from, From::Modrinth { .. }) && item.waiting.is_none() {
            let (page, at) = (page.clone(), at.clone());
            menu = menu.entry(
                menu_entry(
                    "content-version",
                    "버전 고르기",
                    IconName::Package,
                    move |window, cx| {
                        let _ =
                            page.update(cx, |page, cx| page.choose_version(at.clone(), window, cx));
                    },
                )
                .reason(busy),
            );
        }
        if own && let (Some(before), None) = (&item.before, &item.waiting) {
            let (page, at) = (page.clone(), at.clone());
            let label = format!("{before}{} 되돌리기", toward(before));
            menu = menu.entry(
                menu_entry("content-back", label, IconName::Undo2, move |window, cx| {
                    let _ = page.update(cx, |page, cx| {
                        let edits = vec![Edit::Back(at.clone())];
                        page.change(edits, Said::Nothing, window, cx);
                    });
                })
                .reason(busy),
            );
        }
        let none = settings.is_none().then_some("아직 설정 파일이 없습니다");
        let server = self.server.clone();
        let model = self.model.clone();
        menu = menu.entry(
            menu_entry(
                "content-settings",
                "설정 파일 열기",
                IconName::SlidersHorizontal,
                move |_, cx| {
                    let (Some(server), Some((dir, choose))) = (&server, settings.clone()) else {
                        return;
                    };
                    model.update(cx, |model, cx| {
                        model.open_files_at(server, dir, choose, cx);
                    });
                },
            )
            .reason(none),
        );
        // The page it came from; where that was not told, only that it is from
        // CurseForge, which is then searched for its name.
        let downloaded = (item.page.is_some() || item.curseforge)
            .then(|| (item.page.clone(), item.name.clone()));
        let web = match &item.from {
            From::Modrinth { slug, .. } => text::page_at(kind, slug),
            From::Own => None,
        };
        if let Some(web) = web {
            menu = menu.entry(menu_entry(
                "content-web",
                "Modrinth에서 보기",
                IconName::Globe,
                move |_, cx| cx.open_url(&web),
            ));
        }
        if let Some((page, name)) = downloaded {
            menu = menu.entry(menu_entry(
                "content-downloaded",
                "CurseForge에서 보기",
                IconName::Globe,
                move |_, cx| match &page {
                    Some(page) => cx.open_url(page),
                    None => cx.open_url(&web_files::search_for(web::address(Some(kind)), &name)),
                },
            ));
        }
        let at = at.clone();
        menu.split()
            .entry(
                menu_entry(
                    "content-out",
                    "빼기",
                    IconName::Trash,
                    move |window, cx| {
                        let _ = page.update(cx, |page, cx| page.take_out(at.clone(), window, cx));
                    },
                )
                .danger()
                .reason(busy),
            )
            .open(place, window, cx);
    }

    /// The line the keyboard stands at: the first until another is chosen.
    fn cursor_at(&self, items: &[Item]) -> usize {
        let cursor = self.cursor.as_ref();
        let found = cursor.and_then(|cursor| items.iter().position(|item| item.at == *cursor));
        found.unwrap_or(0)
    }

    fn put_cursor(&mut self, at: ItemId, of: RowsOf) {
        match of {
            RowsOf::Own => self.cursor = Some(at),
            RowsOf::Pack => self.pack.cursor = Some(at),
        }
    }

    fn move_to(&mut self, ix: usize, cx: &mut Context<Self>) {
        if let Some(item) = self.items(cx).get(ix) {
            self.cursor = Some(item.at.clone());
            self.scroll.scroll_to_item(ix, ScrollStrategy::Nearest);
            cx.notify();
        }
    }

    fn on_list_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        // A control of a line takes its own keys.
        if !self.focus.is_focused(window) {
            return;
        }
        let (key, held) = (event.keystroke.key.as_str(), event.keystroke.modifiers);
        let items = self.items(cx);
        let Some(last) = items.len().checked_sub(1) else {
            return;
        };
        let at = self.cursor_at(items);
        let item = items[at].at.clone();
        let menu = key == "menu" || (key == "f10" && held.shift);
        if held.modified() && !menu {
            return;
        }
        match key {
            "up" => self.move_to(at.saturating_sub(1), cx),
            "down" => self.move_to((at + 1).min(last), cx),
            "home" => self.move_to(0, cx),
            "end" => self.move_to(last, cx),
            "space" if self.busy().is_none() => self.toggle(item, window, cx),
            "enter" => self.open_menu(item, None, window, cx),
            _ if menu => self.open_menu(item, None, window, cx),
            _ => return,
        }
        cx.stop_propagation();
    }

    /// Does what `--demo` asks for, once the lists are there.
    fn show_demo(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.show_pack_demo(window, cx);
        let Some(demo) = self.model.update(cx, |model, _| model.take_content_demo()) else {
            return;
        };
        match demo {
            ContentDemo::Find => {
                if let Some(kind) = self.kind(cx) {
                    self.open_finding(kind, window, cx);
                }
            }
            ContentDemo::Web => {
                if let Some(kind) = self.kind(cx) {
                    self.open_finding(kind, window, cx);
                    self.choose_source(true, window, cx);
                    self.watch_web(cx);
                }
            }
            ContentDemo::Versions => {
                if let Some(at) = self.items(cx).first().map(|item| item.at.clone()) {
                    self.choose_version(at, window, cx);
                }
            }
            ContentDemo::Updated => {
                let items = self.updatable(cx);
                self.update(items, window, cx);
            }
            ContentDemo::Need => {
                let needed = self
                    .items(cx)
                    .iter()
                    .find(|item| !item.needed_by.is_empty());
                if let Some(at) = needed.map(|item| item.at.clone()) {
                    self.toggle(at, window, cx);
                }
            }
            ContentDemo::Put => self.open_put_window(window, cx),
            ContentDemo::Worlds => self.choose_tab(Tab::Worlds, window, cx),
            ContentDemo::WorldUse => {
                self.choose_tab(Tab::Worlds, window, cx);
                let other = self
                    .worlds
                    .list
                    .iter()
                    .flatten()
                    .find(|world| !world.in_use)
                    .map(|world| world.name.clone());
                if let Some(name) = other {
                    self.ask_use_world(name, window, cx);
                }
            }
            ContentDemo::Menu => {
                let Some(at) = self.items(cx).first().map(|item| item.at.clone()) else {
                    return;
                };
                // Once the lines are drawn and the window has its size, so that
                // the menu has its place.
                cx.spawn_in(window, async move |page, cx| {
                    cx.background_executor().timer(motion::TOAST / 4).await;
                    let _ = page.update_in(cx, |page, window, cx| {
                        page.open_menu(at, None, window, cx);
                    });
                })
                .detach();
            }
        }
    }

    // What is drawn

    /// A card with a few words and what can be done about them.
    fn notice_card(
        &self,
        id: &'static str,
        words: String,
        action: Option<AnyElement>,
    ) -> AnyElement {
        card()
            .flex()
            .flex_none()
            .items_center()
            .justify_between()
            .gap(size::CONTENT_GAP)
            .py(size::CONTENT_CARD_PAD)
            .pr(size::CONTENT_CARD_PAD)
            .pl(size::CONTENT_CARD_PAD_LEFT)
            .mb(size::CONTENT_GAP)
            .min_h(size::CONTROL_COMPACT + size::CONTENT_CARD_PAD * 2.)
            .child(div().text(style::HEADING).child(line(id, words)))
            .children(action)
            .into_any_element()
    }

    /// [`Self::notice_card`], which is there while there are `words` for it.
    /// `action` is what can be done about them now.
    fn noticed(
        &self,
        id: &'static str,
        words: Option<String>,
        cx: &mut Context<Self>,
        action: impl FnOnce(&Self, &mut Context<Self>) -> Option<Btn> + 'static,
    ) -> Reveal<String> {
        let page = cx.entity();
        let of = self.server.clone().unwrap_or_default();
        reveal(format!("{id}-{of}"), words, move |words, _, cx| {
            page.update(cx, |page, cx| {
                let action = action(page, cx).map(IntoElement::into_any_element);
                page.notice_card(id, words, action)
            })
        })
        .came_by_itself()
    }

    fn waiting_card(&self, cx: &mut Context<Self>) -> Reveal<String> {
        let count = self.waiting;
        let view = self.model.read(cx).current().filter(|_| count > 0);
        let words = view.map(|view| match view.state.is_off() {
            true => format!("바뀐 것 {count}개는 켜면 적용됩니다"),
            false => format!("바뀐 것 {count}개는 다시 시작하면 적용됩니다"),
        });
        self.noticed("content-waiting", words, cx, |page, cx| {
            let view = page.model.read(cx).current()?;
            let (model, server) = (page.model.clone(), page.server.clone());
            matches!(view.state, RunState::Running { .. }).then(|| {
                let asked = Wanted::Restart(server.clone().unwrap_or_default());
                let waits = page.model.read(cx).asks_rights(&asked);
                button("content-restart", "다시 시작", BtnStyle::Secondary)
                    .turns(waits, WAITS)
                    .name("다시 시작해 적용")
                    .icon(IconName::RotateCw)
                    .compact()
                    .on_click(move |_, _, cx| {
                        if let Some(server) = &server {
                            model.update(cx, |model, cx| model.restart(server, cx));
                        }
                    })
            })
        })
    }

    fn updates_card(&self, cx: &mut Context<Self>) -> Reveal<String> {
        let items = self.items(cx).iter();
        let count = items.filter(|item| can_update(item)).count();
        let words = (count > 0).then(|| format!("업데이트 {count}개"));
        self.noticed("content-updates", words, cx, |page, cx| {
            let busy = page.busy().is_some();
            let page = cx.entity().downgrade();
            let all = button("content-update-all", "모두 업데이트", BtnStyle::Secondary)
                .compact()
                .disabled(busy)
                .on_click(move |_, window, cx| {
                    let _ = page.update(cx, |page, cx| {
                        let items = page.updatable(cx);
                        page.update(items, window, cx);
                    });
                });
            Some(all)
        })
    }

    fn tab_bar(&self, tab: Tab, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let of = self.server_tabs(cx);
        let items: Vec<TabItem> = of
            .iter()
            .map(|tab| {
                let mut item = TabItem::new(text::tab_name(*tab));
                let count = match text::kind_of_tab(*tab) {
                    Some(kind) => {
                        let packed = self.pack.of(kind).len();
                        self.lists.get(&kind).map(|list| list.len() + packed)
                    }
                    None => self.worlds.list.as_ref().map(Vec::len),
                };
                item.count = count.map(|count| count as u32);
                item
            })
            .collect();
        let selected = of
            .iter()
            .position(|other| *other == tab)
            .unwrap_or_default();
        let page = cx.entity().downgrade();
        let row = tab_row("content-tabs", &items, selected)
            .name("콘텐츠 종류")
            .track_focus(&self.tab_focus)
            .on_select(move |ix, window, cx| {
                if let Some(tab) = of.get(ix).copied() {
                    let _ = page.update(cx, |page, cx| {
                        // Chosen by the user: what was being looked at is
                        // given up, also if they come back.
                        if page.tab(cx) != Some(tab) {
                            page.abandon_putting(window, cx);
                        }
                        page.choose_tab(tab, window, cx);
                    });
                }
            });
        let put = match tab {
            Tab::Worlds => "월드 넣기",
            _ => "파일 넣기",
        };
        let asked = Wanted::Content(self.server.clone().unwrap_or_default());
        let waits = self.model.read(cx).asks_rights(&asked);
        let put = button("content-put", put, BtnStyle::Secondary)
            .icon(IconName::Upload)
            .disabled(self.busy().is_some())
            .on_click(cx.listener(|page, _, window, cx| page.open_put_window(window, cx)));
        // Finding is of a kind: the worlds have none.
        let find = text::kind_of_tab(tab).map(|kind| {
            let name = format!("{} 찾기", text::kind_name(kind));
            let page = cx.entity().downgrade();
            button("content-find", name, BtnStyle::Primary)
                .icon(IconName::Search)
                // The card of what is looked at is of the list.
                .disabled(self.putting.is_some())
                .on_click(move |_, window, cx| {
                    let _ = page.update(cx, |page, cx| page.open_finding(kind, window, cx));
                })
        });
        // To the right of the tabs is what adds to them.
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(size::CONTROL_GAP)
            .min_h(size::CONTROL)
            .mb(size::CONTENT_TABS_BELOW)
            .child(div().flex_1().min_w_0().child(row))
            // What was pressed for waits while Windows is asked.
            .children(waits.then(|| turning("content-waits", WAITS)))
            .child(put)
            .children(find)
    }

    /// Says how far the look at what is being put in is, with the way out.
    fn putting_card(&self, cx: &mut Context<Self>) -> Reveal<String> {
        let words = self.putting.as_ref().map(|putting| putting.words());
        self.noticed("content-looking", words, cx, |_, cx| {
            let stop = button("content-stop", "취소", BtnStyle::Secondary)
                .name("파일 확인 취소")
                .compact()
                .on_click(cx.listener(|page, _, window, cx| page.abandon_putting(window, cx)));
            Some(stop)
        })
    }

    /// What is shown where a list could not be read.
    fn unreadable_card(&self, notice: Notice, cx: &mut Context<Self>) -> AnyElement {
        let page = cx.entity().downgrade();
        card()
            .flex()
            .flex_col()
            .gap(size::CONTENT_GAP)
            .p(size::CONTENT_CARD_PAD_LEFT)
            .items_start()
            .child(line("content-unreadable", notice.what))
            .child(
                div()
                    .text_color(color::DIM)
                    .child(line("content-unreadable-fix", notice.fix)),
            )
            .child(
                button("content-again", "다시 확인", BtnStyle::Secondary).on_click(
                    move |_, window, cx| {
                        let _ = page.update(cx, |page, cx| page.load(window, cx));
                    },
                ),
            )
            .into_any_element()
    }

    /// The line at `ix` of one of the lists of the tab, with the cursor at
    /// `cursor_at`.
    fn row(
        &self,
        ix: usize,
        cursor_at: usize,
        of: RowsOf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let (items, list_focus, row_id) = match of {
            RowsOf::Own => (self.items(cx), &self.focus, "content-row"),
            RowsOf::Pack => (self.pack.of(self.kind(cx)?), &self.pack.focus, "packed-row"),
        };
        let list_focus = list_focus.clone();
        let count = items.len();
        let item = items.get(ix)?.clone();
        let cursor = cursor_at == ix;
        let busy = self.busy();
        let receiving = item.waiting.is_none() && busy.is_some_and(|ids| ids.contains(&item.at));
        // Nothing of a pack is changed while the pack is.
        let busy = busy.is_some() || (item.in_pack && self.pack_doing(cx).is_some());
        let page = cx.entity().downgrade();
        let at = item.at.clone();
        let on = wished_on(&item);
        let said = text::subtitle(&item, receiving);
        let dimmed = if item.on { 1. } else { tokens::OFF_OPACITY };
        let tile = color::SERVER_TILES[ix % color::SERVER_TILES.len()];
        let letter: SharedString = item
            .name
            .chars()
            .next()
            .map_or_else(String::new, |first| first.to_uppercase().collect())
            .into();

        let subtitle = div()
            .id(SharedString::from(format!("content-said-{}", at.as_str())))
            .test_support()
            .role(Role::Label)
            .aria_label(SharedString::from(said.whole()))
            .flex()
            .min_w_0()
            .whitespace_nowrap()
            .text(style::CAPTION)
            .text_color(if said.warns { color::WAIT } else { color::DIM })
            .child(div().flex_none().child(said.before.clone()))
            .child(
                div()
                    .flex_none()
                    .text_color(color::TEXT)
                    .child(said.new.clone()),
            )
            .child(div().min_w_0().truncate().child(said.after.clone()));
        let update = can_update(&item).then(|| {
            let (page, at) = (page.clone(), at.clone());
            button(
                SharedString::from(format!("content-update-{}", at.as_str())),
                "업데이트",
                BtnStyle::Secondary,
            )
            .name(format!("{} 업데이트", item.name))
            .compact()
            .disabled(busy)
            .tab_stop(cursor)
            .on_click(move |_: &ClickEvent, window, cx| {
                let _ = page.update(cx, |page, cx| page.update(vec![at.clone()], window, cx));
            })
        });
        let toggle = {
            let (page, at) = (page.clone(), at.clone());
            switch(
                SharedString::from(format!("content-on-{}", at.as_str())),
                format!("{} 켜기", item.name),
                on,
            )
            .disabled(busy)
            .tab_stop(cursor)
            .on_change(move |_, window, cx| {
                let _ = page.update(cx, |page, cx| page.toggle(at.clone(), window, cx));
            })
        };
        let dots_id = SharedString::from(format!("content-menu-{}", at.as_str()));
        let dots = {
            let (page, at) = (page.clone(), at.clone());
            let drawn = self.dots.clone();
            let of = at.clone();
            div()
                .on_prepaint(move |bounds, _, _| {
                    drawn.borrow_mut().insert(of.clone(), bounds);
                })
                .child(
                    icon_button(
                        dots_id.clone(),
                        IconName::Ellipsis,
                        &format!("{} 메뉴", item.name),
                    )
                    .small()
                    .tab_stop(cursor)
                    .track_focus(&keyed_focus(&dots_id.into(), window, cx))
                    .on_click(move |_, window, cx| {
                        let _ = page.update(cx, |page, cx| {
                            page.open_menu(at.clone(), None, window, cx);
                        });
                    }),
                )
        };
        let out = size::FOCUS_LINE + size::FOCUS_GAP;
        let mark = (cursor && list_focus.is_focused(window)).then(|| {
            div()
                .absolute()
                .top(out)
                .bottom(out)
                .left(out)
                .right(out)
                .children(focus_mark(&list_focus, radius::CONTROL, window))
        });
        // The line says "off" and "on" of what waits to be turned, but not of
        // a new version that waits: there the switch is what is said.
        let is_on = match item.waiting {
            Some(Waiting::Becomes { on, .. }) => on,
            _ => item.on,
        };
        let is_on = if is_on { "켜짐" } else { "꺼짐" };
        let whole = said.whole();
        let described = match whole.is_empty() {
            true => is_on.to_string(),
            false => format!("{whole}, {is_on}"),
        };
        let row = div()
            .id((row_id, ix))
            .test_support()
            .role(Role::ListBoxOption)
            .aria_label(SharedString::from(item.name.clone()))
            .aria_description(SharedString::from(described))
            .aria_selected(cursor)
            .aria_position_in_set(ix + 1)
            .aria_size_of_set(count)
            // The list has the focus; this is what is read.
            .when(cursor, |this| this.aria_active_descendant())
            .relative()
            .h(size::CONTENT_ROW)
            .w_full()
            .flex()
            .items_center()
            .gap(size::CONTENT_ROW_GAP)
            .px(size::CONTENT_ROW_PAD_X)
            .rounded(radius::CONTROL)
            .hover(|row| row.bg(color::RAIL))
            .on_mouse_down(MouseButton::Left, {
                let (page, at) = (page.clone(), at.clone());
                move |_, _, cx| point_at(&page, &at, of, cx)
            })
            .on_mouse_down(MouseButton::Right, {
                move |event: &MouseDownEvent, window, cx| {
                    let place = event.position;
                    let _ = page.update(cx, |page, cx| {
                        page.put_cursor(at.clone(), of);
                        page.open_menu(at.clone(), Some(place), window, cx);
                    });
                }
            })
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .size(size::CONTENT_TILE)
                    .rounded(radius::CONTROL)
                    .bg(tile)
                    .opacity(dimmed)
                    .text(style::HEADING)
                    .text_color(color::NAV)
                    .child(letter),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .text(style::LABEL)
                            .truncate()
                            .opacity(dimmed)
                            .child(item.name.clone()),
                    )
                    .child(subtitle),
            )
            .child(
                div()
                    .flex()
                    .flex_none()
                    .justify_end()
                    .w(size::CONTENT_ACT)
                    .children(update),
            )
            .child(toggle)
            .child(dots)
            .children(mark);
        Some(row.into_any_element())
    }

    /// Whether the line the keyboard stands at is one of those on the screen.
    fn cursor_seen(&self, items: &[Item]) -> bool {
        let handle = self.scroll.0.borrow().base_handle.clone();
        let height = handle.bounds().size.height;
        let top = size::CONTENT_ROW * self.cursor_at(items) as f32 + handle.offset().y;
        // Before the first frame nothing is scrolled.
        height <= px(0.) || (top + size::CONTENT_ROW > px(0.) && top < height)
    }

    fn list(&self, kind: Kind, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        if let Some(notice) = self.unreadable.get(&kind).cloned() {
            return self.unreadable_card(notice, cx);
        }
        let Some(items) = self.lists.get(&kind) else {
            return div().into_any_element();
        };
        let count = items.len();
        if count == 0 {
            // With a pack above, the empty list of the user's own says itself.
            // What is in the pack says that there are some, before it is read.
            if self.pack_on(kind, cx).is_some() || !self.pack.of(kind).is_empty() {
                return div().into_any_element();
            }
            let name = text::kind_name(kind);
            let none = format!("{name}{} 없습니다", crate::pages::subject(name));
            return div()
                .flex()
                .flex_none()
                .justify_center()
                .py(size::CONTENT_CARD_PAD_LEFT)
                .text_color(color::DIM)
                .child(line("content-none", none))
                .into_any_element();
        }
        let rows = uniform_list(
            "content-rows",
            count,
            cx.processor(|page, range: std::ops::Range<usize>, window, cx| {
                let cursor = page.cursor_at(page.items(cx));
                range
                    .filter_map(|ix| page.row(ix, cursor, RowsOf::Own, window, cx))
                    .collect::<Vec<_>>()
            }),
        )
        .size_full()
        .track_scroll(&self.scroll);
        let label = format!("{} 목록", text::kind_name(kind));
        let list = div()
            .id("content-list")
            .test_support()
            .role(Role::ListBox)
            .aria_label(SharedString::from(label))
            .track_focus(&self.focus)
            .size_full()
            .min_h_0()
            .on_key_down(cx.listener(Self::on_list_key))
            .child(rows);
        // As high as its lines, and no higher than there is room for.
        let height = size::CONTENT_ROW * count as f32 + size::FILE_LIST_PAD * 2.;
        // The list shows the focus where no line can.
        let marked = !self.cursor_seen(items);
        let area = card()
            .id("content-card")
            .test_support()
            .relative()
            .size_full()
            .min_h_0()
            .p(size::FILE_LIST_PAD)
            .pr(size::BAR_ROOM)
            .child(list)
            .when(marked, |this| {
                let mark = focus_mark(&self.focus, radius::CARD, window);
                this.children(mark.map(|mark| mark.id("list-mark").test_support()))
            });
        with_scrollbar(area, "content-bar", &self.scroll, size::FILE_LIST_PAD)
            .h(height)
            .flex_shrink(1.0)
            .into_any_element()
    }
}

/// The keyboard goes on from the line the mouse was last on.
fn point_at(page: &WeakEntity<ContentPage>, at: &ItemId, of: RowsOf, cx: &mut App) {
    let _ = page.update(cx, |page, cx| {
        page.put_cursor(at.clone(), of);
        cx.notify();
    });
}

impl ContentPage {
    /// What was let go of on the page.
    fn dropped(&mut self, dropped: &ExternalPaths, window: &mut Window, cx: &mut Context<Self>) {
        // What is being found gives way to the list, where what becomes of the
        // files is seen. Not while something is under way, which is only said.
        if self.finding.is_some() && self.busy().is_none() {
            self.close_finding(window, cx);
        }
        let sources = dropped.paths().iter().cloned().map(Source::Path).collect();
        self.put_own(sources, window, cx);
    }

    /// The tabs and the list of the one in front.
    fn lists_view(&self, tab: Tab, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let kind = text::kind_of_tab(tab);
        let (server, name) = (self.server.clone(), text::tab_name(tab));
        let arrived = arriving_in("content-tab", server, name, window, cx);
        let updates = kind.map(|_| self.updates_card(cx));
        let list = match kind {
            Some(kind) => self.list(kind, window, cx),
            None => self.world_list(window, cx),
        };
        let pack = kind.map_or_else(Vec::new, |kind| self.pack_view(kind, window, cx));
        div()
            .size_full()
            .min_h_0()
            .flex()
            .flex_col()
            .child(self.tab_bar(tab, cx))
            .child(self.putting_card(cx))
            .child(self.waiting_card(cx))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .risen(arrived, size::ARRIVE)
                    .children(updates)
                    .children(pack)
                    .child(list),
            )
            .into_any_element()
    }
}

impl Render for ContentPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(tab) = self.tab(cx) else {
            return div().into_any_element();
        };
        let (server, finds) = (self.server.clone(), self.finding.is_some());
        let arrived = arriving_in("content-finds", server, finds, window, cx);
        let shown = match self.finding_view(window, cx) {
            Some(finding) => finding,
            None => self.lists_view(tab, window, cx),
        };
        // What a notice would lie over ends above it.
        let under_notice = toast_up(window, cx).then_some(());
        let room = reveal("content-notice-room", under_notice, |(), _, _| {
            div().flex_none().h(size::TOAST_ROOM)
        });
        div()
            .track_focus(&self.root)
            .size_full()
            .min_h_0()
            .flex()
            .flex_col()
            // A press beside everything leaves the focus where it is.
            .on_any_mouse_down(|_, window, _| window.prevent_default())
            // Files can be let go of anywhere on the page.
            .on_drag_move::<ExternalPaths>(|_, window, cx| pointer_is_back(window, cx))
            .drag_over::<ExternalPaths>(|style, _, _, _| style.bg(color::RAIL))
            .on_drop(cx.listener(Self::dropped))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .risen(arrived, size::ARRIVE)
                    .child(shown),
            )
            .child(room)
            .into_any_element()
    }
}
