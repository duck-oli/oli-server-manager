//! What can be done with one server or folder: the menu of the right button,
//! the field its name is changed in and the window for deleting it. The row of
//! servers and the home page both use these.

use std::{cell::Cell, rc::Rc};

use gpui_kit::{
    AnyElement, App, AppContext as _, Bounds, ClipboardItem, Context, ElementId, Entity,
    EventEmitter, FocusHandle, Focusable as _, InteractiveElement as _, IntoElement, KeyDownEvent,
    MouseButton, ParentElement as _, Pixels, Point, Render, RenderOnce, SharedString, Styled as _,
    Subscription, Window, base::ElementExt as _, component::input::InputEvent, div, point,
    prelude::FluentBuilder as _,
};
use mcsm_core::{
    files::RelPath,
    layout::{Item, LayoutChange, Spot},
    run::RunState,
};
use mcsm_ui::{
    BtnStyle, IconName, InputState, MenuEntry, Surface, close_panel, context_menu, dialog,
    menu_entry, open_panel, text_input, toast,
    tokens::{StyledText as _, color, radius, size, text},
};

use crate::{
    address::copied_words,
    app::{AppModel, Content, Page},
    backend::ServerChanges,
    messages::{explain, explain_no_address, kind_of},
    open::Place,
    pages::{
        Left, object,
        settings::{self, AskFirst, wrong_name},
    },
    put_off,
    shell::line,
};

const REMOVING: &str = "서버를 삭제하고 있습니다";
pub(crate) const CHECKING: &str = "서버가 켜져 있는지 확인하고 있습니다";
pub(crate) const LEFT: &str = "구동기 밖에서 켜져 있습니다";
const STARTING: &str = "서버를 켜는 중입니다";
const STOPPING: &str = "서버를 끄는 중입니다";

// Where a menu opens

/// Where the menu goes, and what it is about.
#[derive(Debug, Clone, Copy)]
pub struct MenuAt {
    /// The corner of the menu.
    pub at: Point<Pixels>,
    /// The row or tile, beside which a field of its name goes.
    pub of: Bounds<Pixels>,
}

type Handler = Rc<dyn Fn(&mut Window, &mut App)>;

/// Where the name is changed.
#[derive(Clone)]
pub enum Rename {
    /// In the row of the home page, which this has turn into a field.
    InRow(Handler),
    /// In a small field beside the tile.
    Beside,
}

/// Where the menu goes that was asked for with the keyboard.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Side {
    /// Under the right end of a row.
    Below,
    /// Right of a tile.
    Beside,
}

impl Side {
    fn place(self, of: Bounds<Pixels>) -> Point<Pixels> {
        match self {
            Side::Below => point(of.right() - size::CONTEXT_MENU, of.bottom()),
            Side::Beside => point(of.right(), of.top()),
        }
    }
}

/// The menu key, or Shift+F10.
fn asks_for_menu(event: &KeyDownEvent) -> bool {
    let (key, held) = (event.keystroke.key.as_str(), event.keystroke.modifiers);
    match key {
        "menu" => !held.modified(),
        "f10" => held.shift && !held.control && !held.alt && !held.platform,
        _ => false,
    }
}

pub(crate) type Open = Rc<dyn Fn(MenuAt, &mut Window, &mut App)>;

/// What opens a menu: the right button on it, and the menu key or Shift+F10
/// while the focus is in it.
#[derive(IntoElement)]
pub(crate) struct MenuArea {
    key: SharedString,
    child: AnyElement,
    side: Side,
    open: Open,
    /// Done once it has its place, for `--demo`.
    demo: Option<Open>,
    full: bool,
}

pub(crate) fn menu_area(
    key: impl Into<SharedString>,
    side: Side,
    child: impl IntoElement,
    open: impl Fn(MenuAt, &mut Window, &mut App) + 'static,
) -> MenuArea {
    MenuArea {
        key: key.into(),
        child: child.into_any_element(),
        side,
        open: Rc::new(open),
        demo: None,
        full: false,
    }
}

impl MenuArea {
    /// As wide as what it is in.
    pub(crate) fn full(mut self) -> Self {
        self.full = true;
        self
    }

    pub(crate) fn demo(mut self, demo: Option<Open>) -> Self {
        self.demo = demo;
        self
    }
}

impl RenderOnce for MenuArea {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let key = ElementId::from(self.key);
        let bounds = window
            .use_keyed_state((key.clone(), "bounds"), cx, |_, _| {
                Rc::new(Cell::new(Bounds::default()))
            })
            .read(cx)
            .clone();
        let shown = window.use_keyed_state((key, "shown"), cx, |_, _| false);
        let demo = self.demo.filter(|_| !*shown.read(cx));
        let (open, keys, side) = (self.open.clone(), self.open, self.side);
        let (by_mouse, by_key) = (bounds.clone(), bounds.clone());
        div()
            .relative()
            .flex_none()
            .when(self.full, |this| this.w_full())
            .on_prepaint(move |of, window, cx| {
                bounds.set(of);
                if let Some(demo) = demo {
                    shown.update(cx, |shown, _| *shown = true);
                    let at = MenuAt {
                        at: side.place(of),
                        of,
                    };
                    window.defer(cx, move |window, cx| demo(at, window, cx));
                }
            })
            .on_mouse_up(MouseButton::Right, move |event, window, cx| {
                cx.stop_propagation();
                let of = by_mouse.get();
                open(
                    MenuAt {
                        at: event.position,
                        of,
                    },
                    window,
                    cx,
                );
            })
            .on_key_down(move |event: &KeyDownEvent, window, cx| {
                if asks_for_menu(event) {
                    cx.stop_propagation();
                    let of = by_key.get();
                    keys(
                        MenuAt {
                            at: side.place(of),
                            of,
                        },
                        window,
                        cx,
                    );
                }
            })
            .child(self.child)
    }
}

// The menu of a server

/// What an entry of the menu of a server does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Act {
    Start,
    Stop,
    Restart,
    Address,
    Rename,
    Copy,
    Explorer,
    LeaveFolder,
    NewFolder,
    Delete,
}

/// An entry, and why it cannot be used now.
struct Offer {
    act: Act,
    why: Option<String>,
}

/// What a menu of a server was opened with.
struct Asked {
    model: Entity<AppModel>,
    id: String,
    at: MenuAt,
    rename: Rename,
    ask_first: AskFirst,
}

/// The entries of the menu of the server `id` as it is now, in their groups.
/// `None` if it is not listed.
fn offers(model: &AppModel, id: &str) -> Option<[Vec<Offer>; 3]> {
    let item = model.servers().iter().find(|item| item.id == id)?;
    let state = model.status(item);
    let removing = model.removing(id).then(|| REMOVING.to_string());
    // A server that cannot be read, also one that still runs.
    let broken = match &item.content {
        Content::Broken(notice) => Some(notice.what.clone()),
        Content::Server(_) => item.unread().map(|notice| notice.what.clone()),
    };
    let needs_reading = removing.clone().or_else(|| broken.clone());
    let offer = |act, why: Option<String>| Offer { act, why };

    let on = state
        .as_ref()
        .is_some_and(|state| !state.is_off() && *state != RunState::Unknown);
    let power_why = removing.clone().or_else(|| match &state {
        // Only one that runs can be stopped although it cannot be read.
        None => broken.clone(),
        Some(RunState::Unknown) => Some(CHECKING.to_string()),
        Some(RunState::Left { .. }) => Some(LEFT.to_string()),
        Some(RunState::Stopping { .. }) => Some(STOPPING.to_string()),
        Some(state) if state.is_off() => broken.clone(),
        Some(_) => None,
    });
    let mut run = vec![offer(if on { Act::Stop } else { Act::Start }, power_why)];
    if on {
        let why = needs_reading.clone().or_else(|| match &state {
            Some(RunState::Left { .. }) => Some(LEFT.to_string()),
            Some(RunState::Stopping { .. }) => Some(STOPPING.to_string()),
            Some(RunState::Running { .. }) if !model.busy_starting(id) => None,
            _ => Some(STARTING.to_string()),
        });
        run.push(offer(Act::Restart, why));
    }
    run.push(offer(Act::Address, needs_reading.clone()));

    let folder = match group_of(model, id) {
        Some(_) => Act::LeaveFolder,
        None => Act::NewFolder,
    };
    let kept = vec![
        offer(Act::Rename, needs_reading.clone()),
        offer(Act::Copy, settings::not_copyable(model, id)),
        offer(Act::Explorer, removing.clone()),
        offer(folder, needs_reading),
    ];

    let delete_why = removing.or_else(|| settings::held(model, id).map(str::to_string));
    Some([run, kept, vec![offer(Act::Delete, delete_why)]])
}

/// The folder the server is in.
fn group_of(model: &AppModel, server: &str) -> Option<String> {
    model.layout().items.iter().find_map(|item| match item {
        Item::Group(group) if group.servers.iter().any(|id| id == server) => Some(group.id.clone()),
        _ => None,
    })
}

/// The menu of the server `id`: by the right button, by ⋯, by the menu key and
/// by Shift+F10. `ask_first` is asked before deleting a server whose settings
/// are not saved.
pub fn server_menu(
    model: &Entity<AppModel>,
    id: &str,
    at: MenuAt,
    rename: Rename,
    ask_first: AskFirst,
    window: &mut Window,
    cx: &mut App,
) {
    let read = model.read(cx);
    let Some(groups) = offers(read, id) else {
        return;
    };
    let mut menu = context_menu(format!("{} 메뉴", read.name_of(id)));
    let asked = Rc::new(Asked {
        model: model.clone(),
        id: id.to_string(),
        at,
        rename,
        ask_first,
    });
    for (number, group) in groups.into_iter().enumerate() {
        if number > 0 {
            menu = menu.split();
        }
        for Offer { act, why } in group {
            let asked = asked.clone();
            let entry = entry(act, move |window, cx| use_entry(&asked, act, window, cx));
            menu = menu.entry(entry.reason(why));
        }
    }
    menu.open(at.at, window, cx);
}

pub(crate) fn sign(act: Act) -> IconName {
    match act {
        Act::Start | Act::Stop => IconName::Power,
        Act::Restart => IconName::RotateCw,
        Act::Address => IconName::Copy,
        Act::Rename => IconName::Pencil,
        Act::Copy => IconName::CopyPlus,
        Act::Explorer => IconName::FolderOpen,
        Act::LeaveFolder => IconName::Folder,
        Act::NewFolder => IconName::FolderPlus,
        Act::Delete => IconName::Trash,
    }
}

fn entry(act: Act, on_use: impl Fn(&mut Window, &mut App) + 'static) -> MenuEntry {
    let (id, label) = match act {
        Act::Start => ("menu-start", "켜기"),
        Act::Stop => ("menu-stop", "끄기"),
        Act::Restart => ("menu-restart", "다시 시작"),
        Act::Address => ("menu-address", "주소 복사"),
        Act::Rename => ("menu-rename", "이름 바꾸기"),
        Act::Copy => ("menu-copy", "서버 복사"),
        Act::Explorer => ("menu-explorer", "탐색기로 열기"),
        Act::LeaveFolder => ("menu-leave-folder", "폴더에서 빼기"),
        Act::NewFolder => ("menu-new-folder", "새 폴더에 넣기"),
        Act::Delete => ("menu-delete", "삭제"),
    };
    let entry = menu_entry(id, label, sign(act), on_use);
    match act {
        Act::Delete => entry.danger(),
        _ => entry,
    }
}

/// The server can be another than when the menu opened: it is looked at again,
/// and an entry that does not fit any more does nothing.
fn use_entry(asked: &Asked, act: Act, window: &mut Window, cx: &mut App) {
    let (model, id) = (&asked.model, asked.id.as_str());
    let read = model.read(cx);
    let fits = offers(read, id).is_some_and(|groups| {
        groups
            .iter()
            .flatten()
            .any(|offer| offer.act == act && offer.why.is_none())
    });
    if read.quitting() || !fits {
        return;
    }
    match act {
        Act::Start => model.update(cx, |model, cx| model.press_start(id, cx)),
        Act::Stop => put_off::stop(model, id, window, cx),
        Act::Restart => put_off::restart(model, id, window, cx),
        Act::Address => copy_address(model, id, window, cx),
        Act::Rename => match &asked.rename {
            Rename::InRow(in_row) => in_row(window, cx),
            Rename::Beside => {
                let of = Named::Server(asked.id.clone());
                name_beside(model, of, asked.at, window, cx);
            }
        },
        Act::Copy => ask_copy(model, id, asked.ask_first.clone(), window, cx),
        Act::Explorer => model.update(cx, |model, cx| {
            model.open_place(id, Place::Folder(RelPath::root()), cx);
        }),
        Act::LeaveFolder => {
            let Some(group) = group_of(read, id) else {
                return;
            };
            let change = LayoutChange::Move {
                id: id.to_string(),
                to: Spot::After(group),
            };
            model.update(cx, |model, cx| model.change_layout(change, cx));
        }
        Act::NewFolder => model.update(cx, |model, cx| {
            model.change_layout(LayoutChange::new_group(id), cx);
        }),
        Act::Delete => ask_delete(model, id, asked.ask_first.clone(), window, cx),
    }
}

/// Asks the server's address and puts it on the clipboard, and says so.
fn copy_address(model: &Entity<AppModel>, id: &str, window: &mut Window, cx: &mut App) {
    let address = model.read(cx).backend().address(id);
    window
        .spawn(cx, async move |cx| {
            let address = address.await;
            let _ = cx.update(|window, cx| {
                let said = match address {
                    Ok(address) => {
                        let words = copied_words(&address);
                        cx.write_to_clipboard(ClipboardItem::new_string(address));
                        words
                    }
                    Err(why) => explain_no_address(why),
                };
                toast(said).show(window, cx);
            });
        })
        .detach();
}

// The menu of a folder

fn folder_name(model: &AppModel, group: &str) -> Option<String> {
    model.layout().items.iter().find_map(|item| match item {
        Item::Group(found) if found.id == group => Some(found.name.clone()),
        _ => None,
    })
}

/// The menu of the folder `group`.
pub fn group_menu(
    model: &Entity<AppModel>,
    group: &str,
    at: MenuAt,
    rename: Rename,
    window: &mut Window,
    cx: &mut App,
) {
    let Some(name) = folder_name(model.read(cx), group) else {
        return;
    };
    let (renamed, id) = (model.clone(), group.to_string());
    let change_name = menu_entry(
        "menu-rename",
        "이름 바꾸기",
        IconName::Pencil,
        move |window, cx| match &rename {
            Rename::InRow(in_row) => in_row(window, cx),
            Rename::Beside => name_beside(&renamed, Named::Folder(id.clone()), at, window, cx),
        },
    );
    let (ungrouped, id) = (model.clone(), group.to_string());
    let ungroup = menu_entry(
        "menu-ungroup",
        "폴더 풀기",
        IconName::Folder,
        move |_, cx| {
            ungrouped.update(cx, |model, cx| {
                model.change_layout(LayoutChange::Ungroup { group: id.clone() }, cx);
            });
        },
    );
    context_menu(format!("{name} 메뉴"))
        .entry(change_name)
        .entry(ungroup)
        .open(at.at, window, cx);
}

// Renaming

/// What a name is of.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Named {
    Server(String),
    Folder(String),
}

/// The name of a server or folder that can be renamed now.
fn name_of(model: &AppModel, of: &Named) -> Option<String> {
    match of {
        Named::Server(id) => {
            let item = model.servers().iter().find(|item| item.id == *id)?;
            let readable = item.view().is_some() && item.unread().is_none();
            (readable && !model.removing(id)).then(|| item.name.clone())
        }
        Named::Folder(id) => folder_name(model, id),
    }
}

/// The field is done with: it is to be taken away.
pub struct Ended;

/// The field both places change a name in. Enter and leaving it save, Escape
/// does not. It saves nothing for a server that is gone, or once another page
/// is shown.
pub struct NameField {
    model: Entity<AppModel>,
    of: Named,
    was: String,
    /// The page it was opened on.
    page: Page,
    input: Entity<InputState>,
    wrong: Option<&'static str>,
    done: bool,
    /// Beside a tile, with a box of its own.
    boxed: bool,
    /// What had the focus before.
    before: Option<FocusHandle>,
    _heard: [Subscription; 2],
}

impl EventEmitter<Ended> for NameField {}

/// A field for the name of `of`, which has the focus and all of it chosen.
/// `None` if it cannot be renamed now.
pub fn name_field(
    model: &Entity<AppModel>,
    of: Named,
    boxed: bool,
    window: &mut Window,
    cx: &mut App,
) -> Option<Entity<NameField>> {
    if model.read(cx).quitting() {
        return None;
    }
    let was = name_of(model.read(cx), &of)?;
    let before = window.focused(cx);
    let page = model.read(cx).page();
    let field = cx.new(|cx| {
        let input = cx.new(|cx| InputState::new(window, cx).default_value(was.clone()));
        let heard = cx.subscribe_in(&input, window, NameField::heard);
        let watched = cx.observe_in(model, window, |field: &mut NameField, model, window, cx| {
            if !field.stands(model.read(cx)) {
                field.end(window, cx);
            }
        });
        NameField {
            model: model.clone(),
            of,
            was,
            page,
            input,
            wrong: None,
            done: false,
            boxed,
            before,
            _heard: [heard, watched],
        }
    });
    let input = field.read(cx).input.clone();
    input.update(cx, |input, cx| {
        input.focus(window, cx);
        input.select_all(window, cx);
    });
    Some(field)
}

/// Opens the field beside the tile.
pub(crate) fn name_beside(
    model: &Entity<AppModel>,
    of: Named,
    at: MenuAt,
    window: &mut Window,
    cx: &mut App,
) {
    let Some(field) = name_field(model, of, true, window, cx) else {
        return;
    };
    window
        .subscribe(&field, cx, |field, _: &Ended, window, cx| {
            close_panel(field.entity_id(), window, cx);
        })
        .detach();
    let at = point(at.of.right() + size::BESIDE_GAP, at.of.top());
    open_panel(field, at, window, cx);
}

impl NameField {
    pub fn of(&self) -> &Named {
        &self.of
    }

    fn stands(&self, model: &AppModel) -> bool {
        !model.quitting() && model.page() == self.page && name_of(model, &self.of).is_some()
    }

    fn heard(
        &mut self,
        input: &Entity<InputState>,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            InputEvent::PressEnter { .. } => self.save(false, window, cx),
            // Another window that comes to the front leaves the focus here.
            InputEvent::Blur if !input.focus_handle(cx).is_focused(window) => {
                self.save(true, window, cx);
            }
            InputEvent::Change => {
                if self.wrong.take().is_some() {
                    cx.notify();
                }
            }
            _ => {}
        }
    }

    /// Saves what is typed, if it is a name and another one. `left`: the user
    /// went elsewhere, so nothing is asked of them again.
    fn save(&mut self, left: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.done {
            return;
        }
        if !self.stands(self.model.read(cx)) {
            self.end(window, cx);
            return;
        }
        let name = self.input.read(cx).value().trim().to_string();
        if let Some(wrong) = wrong_name(&name) {
            if left {
                self.end(window, cx);
            } else {
                self.wrong = Some(wrong);
                cx.notify();
            }
            return;
        }
        if name != self.was {
            write(&self.model, &self.of, name, cx);
        }
        self.end(window, cx);
    }

    fn end(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if std::mem::replace(&mut self.done, true) {
            return;
        }
        // Where the focus was, unless the user has taken it elsewhere.
        if self.input.focus_handle(cx).is_focused(window)
            && let Some(before) = &self.before
        {
            before.focus(window, cx);
        }
        cx.emit(Ended);
        cx.notify();
    }
}

fn write(model: &Entity<AppModel>, of: &Named, name: String, cx: &mut App) {
    match of {
        Named::Folder(group) => {
            let group = group.clone();
            model.update(cx, |model, cx| {
                model.change_layout(LayoutChange::Rename { group, name }, cx);
            });
        }
        Named::Server(id) => {
            let id = id.clone();
            model.update(cx, |model, cx| {
                let changes = ServerChanges {
                    name: Some(name),
                    ..ServerChanges::default()
                };
                let done = model.backend().update(&id, changes.clone());
                let at_work = model.at_work();
                cx.spawn(async move |model, cx| {
                    let done = done.await;
                    let _ = model.update(cx, |model, cx| match done {
                        Ok(()) => {
                            model.wrote_server(&id, &changes, cx);
                            model.reload(cx);
                        }
                        Err(error) => {
                            tracing::warn!(kind = kind_of(&error), "cannot rename a server");
                            let title = "이름을 바꾸지 못했습니다";
                            model.fail(title, vec![explain(&error)], cx);
                        }
                    });
                    drop(at_work);
                })
                .detach();
            });
        }
    }
}

impl Render for NameField {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let label = match self.of {
            Named::Server(_) => "서버 이름",
            Named::Folder(_) => "폴더 이름",
        };
        let field = text_input(&self.input, label, Surface::Card);
        let field = match self.wrong {
            Some(wrong) => field.invalid(wrong),
            None => field,
        };
        let body = div()
            .w_full()
            .capture_key_down(cx.listener(|field, event: &KeyDownEvent, window, cx| {
                if event.keystroke.key == "escape" && !event.keystroke.modifiers.modified() {
                    cx.stop_propagation();
                    field.end(window, cx);
                }
            }))
            // The menu of the row it is in would take the focus, which saves.
            .on_key_down(|event, _, cx| {
                if asks_for_menu(event) {
                    cx.stop_propagation();
                }
            })
            .on_mouse_up(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            // A press on what takes no focus is leaving the field as well.
            .on_mouse_down_out(cx.listener(|field, _, window, cx| {
                if field.input.focus_handle(cx).is_focused(window) {
                    field.save(true, window, cx);
                }
            }))
            .child(field);
        if !self.boxed {
            return body.into_any_element();
        }
        div()
            .occlude()
            .w(size::CONTEXT_MENU)
            .p(size::CONTEXT_PAD)
            .rounded(radius::CONTROL)
            .bg(color::RAISED)
            .child(body)
            .into_any_element()
    }
}

// Deleting

/// Opens the window for copying the server, once what is not saved about it has
/// been asked about: the copy is of what is saved.
fn ask_copy(
    model: &Entity<AppModel>,
    id: &str,
    ask_first: AskFirst,
    window: &mut Window,
    cx: &mut App,
) {
    let read = model.read(cx);
    // Only the page about this server holds what would be lost.
    let shown = read.page().of_a_server() && read.selected().is_some_and(|item| item.id == id);
    let (model, id) = (model.clone(), id.to_string());
    let then: Left = settings::once(move |window, cx| settings::open_copy(&model, &id, window, cx));
    if shown {
        ask_first(then, window, cx);
    } else {
        then(true, window, cx);
    }
}

/// Asks about deleting the server: what is not saved about it first, then the
/// one window with both ways.
pub(crate) fn ask_delete(
    model: &Entity<AppModel>,
    id: &str,
    ask_first: AskFirst,
    window: &mut Window,
    cx: &mut App,
) {
    let read = model.read(cx);
    // Only the page about this server holds what would be lost.
    let shown = read.page().of_a_server() && read.selected().is_some_and(|item| item.id == id);
    let (model, id) = (model.clone(), id.to_string());
    let then: Left = settings::once(move |window, cx| delete_window(&model, id, window, cx));
    if shown {
        ask_first(then, window, cx);
    } else {
        then(true, window, cx);
    }
}

/// Each answer is the last one, so it takes a press made after a look.
fn delete_window(model: &Entity<AppModel>, id: String, window: &mut Window, cx: &mut App) {
    let read = model.read(cx);
    // It can have been started while what is not saved was asked about.
    let item = read.servers().iter().find(|item| item.id == id);
    let can = !read.quitting() && settings::removable(read, &id);
    let Some(item) = item.filter(|_| can) else {
        return;
    };
    let (name, folder) = (item.name.clone(), item.dir.display().to_string());
    let (forgot, forgotten) = (model.clone(), id.clone());
    let model = model.clone();
    dialog(format!("'{name}'{} 삭제할까요?", object(&name)))
        .body(move |_, _| {
            div()
                .text(text::CONSOLE)
                .text_color(color::DIM)
                .child(line("delete-folder", folder.clone()))
        })
        .careful_action("목록에서 빼기", BtnStyle::Secondary, move |_, cx| {
            settings::forget(&forgot, forgotten.clone(), None, cx);
            true
        })
        .careful_action(
            "휴지통으로 보내기",
            BtnStyle::Danger,
            move |_, cx| {
                settings::trash(&model, id.clone(), settings::no_inline(), cx);
                true
            },
        )
        .open(window, cx);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_address_has_one_sign_and_a_copy_of_the_server_another() {
        // The header of a server copies its address under the copy sign.
        assert_eq!(sign(Act::Address), IconName::Copy);
        assert_eq!(sign(Act::Copy), IconName::CopyPlus);
    }
}
