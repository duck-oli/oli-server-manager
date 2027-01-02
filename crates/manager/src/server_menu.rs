//! What can be done with one server or folder: the menu of the right button,
//! the field its name is changed in and the window for deleting it. The row of
//! servers and the home page both use these.

use std::rc::Rc;

use gpui_kit::{App, ClipboardItem, Entity, ParentElement as _, Styled as _, Window, div};
use mcsm_core::{
    files::RelPath,
    layout::{Group, Item, LayoutChange, Spot},
    run::RunState,
};
use mcsm_ui::{
    BtnStyle, IconName, MenuAt, MenuEntry, NameField, NameOf, context_menu, dialog, folder,
    menu_entry, toast,
    tokens::{StyledText as _, color, text},
    wrong_folder_name, wrong_name,
};

use crate::{
    address::copied_words,
    app::{AppModel, Content},
    backend::ServerChanges,
    messages::{explain, explain_no_address, kind_of},
    open::Place,
    pages::{
        Left, object,
        settings::{self, AskFirst},
    },
    put_off,
    shell::line,
};

const REMOVING: &str = "서버를 삭제하고 있습니다";
pub(crate) const CHECKING: &str = "서버가 켜져 있는지 확인하고 있습니다";
pub(crate) const LEFT: &str = "매니저 밖에서 켜져 있습니다";
pub(crate) const STARTING: &str = "서버를 켜는 중입니다";
const STOPPING: &str = "서버를 끄는 중입니다";

// Where a menu opens

type Handler = Rc<dyn Fn(&mut Window, &mut App)>;

/// Where the name is changed.
#[derive(Clone)]
pub enum Rename {
    /// In the row of the home page, which this has turn into a field.
    InRow(Handler),
    /// In a small field beside the tile.
    Beside,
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
    Core,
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
        offer(Act::Core, settings::not_changeable(model, id)),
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
        // That of the page that has the line of the core.
        Act::Core => IconName::SlidersHorizontal,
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
        Act::Core => ("menu-core", "코어 바꾸기"),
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
        Act::Copy => {
            let (of, to) = (model.clone(), asked.id.clone());
            ask_about(
                model,
                id,
                &asked.ask_first,
                window,
                cx,
                move |window, cx| {
                    settings::open_copy(&of, &to, window, cx);
                },
            );
        }
        Act::Core => {
            let (of, to) = (model.clone(), asked.id.clone());
            let ask_first = asked.ask_first.clone();
            ask_about(
                model,
                id,
                &asked.ask_first,
                window,
                cx,
                move |window, cx| {
                    settings::open_named_core(&of, &to, ask_first, window, cx);
                },
            );
        }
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

/// Told of a folder that was undone, for the focus.
pub type Undone = Rc<dyn Fn(&Group, &mut Window, &mut App)>;

/// The menu of the folder `group`.
pub fn group_menu(
    model: &Entity<AppModel>,
    group: &str,
    at: MenuAt,
    rename: Rename,
    undone: Undone,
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
        "폴더 삭제",
        IconName::Folder,
        move |window, cx| {
            let gone = folder(ungrouped.read(cx).layout(), &id).cloned();
            ungrouped.update(cx, |model, cx| {
                model.change_layout(LayoutChange::Ungroup { group: id.clone() }, cx);
            });
            // It is not done while the app ends, say.
            let stands = folder(ungrouped.read(cx).layout(), &id).is_some();
            if let Some(gone) = gone.filter(|_| !stands) {
                undone(&gone, window, cx);
            }
        },
    )
    .description("서버는 그대로 남습니다");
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

/// The name of `of` as the field of it has it. It cannot be changed for a server that is
/// gone, nor once another page is shown. `None` if it cannot be renamed now.
fn to_name(model: &Entity<AppModel>, of: &Named, cx: &App) -> Option<NameOf> {
    let read = model.read(cx);
    if read.quitting() {
        return None;
    }
    let page = read.page();
    let (standing, stands_of) = (model.downgrade(), of.clone());
    let (written, write_of) = (model.clone(), of.clone());
    Some(NameOf {
        label: match of {
            Named::Server(_) => "서버 이름",
            Named::Folder(_) => "폴더 이름",
        },
        was: name_of(read, of)?,
        wrong: match of {
            Named::Server(_) => wrong_name,
            Named::Folder(_) => wrong_folder_name,
        },
        stands: Rc::new(move |cx| {
            let model = standing.upgrade();
            model.is_some_and(|model| {
                let model = model.read(cx);
                !model.quitting() && model.page() == page && name_of(model, &stands_of).is_some()
            })
        }),
        write: Rc::new(move |name, cx| write(&written, &write_of, name, cx)),
    })
}

/// A field for the name of `of`. `None` if it cannot be renamed now.
pub fn name_field(
    model: &Entity<AppModel>,
    of: &Named,
    window: &mut Window,
    cx: &mut App,
) -> Option<Entity<NameField>> {
    let of = to_name(model, of, cx)?;
    Some(mcsm_ui::name_field(of, model, false, window, cx))
}

/// Opens the field beside the tile.
pub(crate) fn name_beside(
    model: &Entity<AppModel>,
    of: Named,
    at: MenuAt,
    window: &mut Window,
    cx: &mut App,
) {
    if let Some(of) = to_name(model, &of, cx) {
        mcsm_ui::name_beside(of, model, at, window, cx);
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

// Deleting

/// Does `then` once what is not saved about the server `id` has been asked
/// about: a copy is of what is saved, and the files can be others after a change
/// of the core. If the user goes on editing it is not done.
pub(crate) fn ask_about(
    model: &Entity<AppModel>,
    id: &str,
    ask_first: &AskFirst,
    window: &mut Window,
    cx: &mut App,
    then: impl FnOnce(&mut Window, &mut App) + 'static,
) {
    ask_to_leave(model, id, ask_first, window, cx, settings::once(then));
}

/// [`ask_about`], where `then` hears of it too if the user goes on editing.
pub(crate) fn ask_to_leave(
    model: &Entity<AppModel>,
    id: &str,
    ask_first: &AskFirst,
    window: &mut Window,
    cx: &mut App,
    then: Left,
) {
    let read = model.read(cx);
    // Only the page about this server holds what would be lost.
    let shown = read.page().of_a_server() && read.selected().is_some_and(|item| item.id == id);
    if shown {
        ask_first(then, window, cx);
    } else {
        then(crate::pages::Leave::Go, window, cx);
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
    let (of, to) = (model.clone(), id.to_string());
    ask_about(model, id, &ask_first, window, cx, move |window, cx| {
        delete_window(&of, to, window, cx);
    });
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
