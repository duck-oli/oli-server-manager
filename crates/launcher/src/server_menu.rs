//! What can be done with one server or folder: the menu of the right button, by the menu key and by
//! Shift+F10, in the rail and on home, made as that of the manager.

use std::{path::PathBuf, rc::Rc};

use gpui_kit::{App, Context, Entity, FocusHandle, Window};
use mcsm_core::layout::{Layout, LayoutChange, Spot};
use mcsm_ui::{
    IconName, MenuAt, NameOf, Open, ServerRow as _, context_menu, folder, folder_of, heirs,
    menu_entry, name_beside, stops, wrong_folder_name,
};

use crate::{
    app::{Page, ShowsMenu, Tab},
    line::{Big, Mark, SIZE, line},
    pages::own::{busy, folder_to_open},
    shell::Shell,
    shown::{Id, Shown},
};

const DELETE: &str = "삭제";

/// An entry of the menu.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Entry {
    /// What the big button of the server is.
    Main(Big),
    Settings,
    /// The folder that is opened, and no other.
    Explorer(PathBuf),
    LeaveFolder,
    NewFolder,
    Delete,
}

/// Where the name of a folder is changed.
#[derive(Clone)]
pub(crate) enum Rename {
    /// In its heading on home, which has this focus.
    InRow(FocusHandle),
    /// In a small field beside its tile.
    Beside,
}

/// An entry, and why it cannot be used now.
struct Offer {
    entry: Entry,
    why: Option<String>,
}

/// The entries of the menu of a server as it is now, in their groups, while its page is
/// `in_front` or not. `None` if it is not listed.
fn offers(shown: &Shown, layout: &Layout, id: &Id, in_front: bool) -> Option<[Vec<Offer>; 3]> {
    shown.find(id)?;
    let offer = |entry, why: Option<String>| Offer { entry, why };
    let now = line(shown, id);
    let main = match now.big {
        Big::SignIn | Big::Get { .. } | Big::Play => None,
        // Its page asks how much that is. There is nothing more to do there.
        Big::Sizing { .. } if in_front => Some(SIZE.into()),
        Big::Sizing { .. } => None,
        // A number says not why.
        Big::Busy(word) if matches!(now.mark, Mark::Players | Mark::Bar(_)) => Some(word.into()),
        Big::Busy(_) | Big::Dead => Some(now.text),
    };
    // Also where it is not there now: it can come while the menu is open.
    let folder = shown.of.get(id).map(|of| of.folder.clone());
    let folder = folder.unwrap_or_default();
    let no_folder = folder_to_open(shown, id).err().map(str::to_string);
    let place = match folder_of(layout, &id.key()) {
        Some(_) => Entry::LeaveFolder,
        None => Entry::NewFolder,
    };
    Some([
        vec![offer(Entry::Main(now.big), main)],
        vec![
            offer(Entry::Settings, None),
            offer(Entry::Explorer(folder), no_folder),
            offer(place, None),
        ],
        vec![offer(Entry::Delete, busy(shown, id).map(str::to_string))],
    ])
}

impl Entry {
    fn part(&self) -> (&'static str, &'static str, IconName) {
        match self {
            Entry::Main(Big::SignIn) => ("menu-main", Big::SignIn.word(), IconName::Users),
            Entry::Main(big @ (Big::Get { early: true } | Big::Sizing { early: true })) => {
                ("menu-main", big.word(), IconName::Download)
            }
            Entry::Main(big) => ("menu-main", big.word(), IconName::Play),
            Entry::Settings => ("menu-settings", "설정", IconName::Settings),
            Entry::Explorer(_) => ("menu-explorer", "탐색기로 열기", IconName::FolderOpen),
            Entry::LeaveFolder => ("menu-leave-folder", "폴더에서 빼기", IconName::Folder),
            Entry::NewFolder => ("menu-new-folder", "새 폴더에 넣기", IconName::FolderPlus),
            Entry::Delete => ("menu-delete", DELETE, IconName::Trash),
        }
    }
}

impl Shell {
    /// What opens the menu of a server.
    pub(crate) fn server_menu(
        &self,
        id: &Id,
        cx: &mut Context<Self>,
    ) -> impl Fn(MenuAt, &mut Window, &mut App) + use<> {
        let (shell, id) = (cx.entity(), id.clone());
        move |at, window, cx| open(&shell, &id, at, window, cx)
    }

    /// What `--demo` does at this `place` of a server once it is drawn.
    pub(crate) fn menu_demo(
        &self,
        place: ShowsMenu,
        id: &Id,
        cx: &mut Context<Self>,
    ) -> Option<Open> {
        let (of, shows) = self.launcher.read(cx).shows_menu.as_ref()?;
        match *shows {
            _ if of != id => None,
            // The question is asked once, from the rail.
            ShowsMenu::Delete { bin } if place == ShowsMenu::Rail => {
                let (shell, id) = (cx.entity(), id.clone());
                Some(Rc::new(move |_, window, cx| {
                    shell.update(cx, |shell, cx| shell.ask_to_delete(&id, bin, window, cx));
                }))
            }
            shows if shows == place => Some(Rc::new(self.server_menu(id, cx))),
            _ => None,
        }
    }

    /// The server can be another than when the menu opened: it is looked at again, and an
    /// entry that does not fit any more does nothing.
    fn use_entry(&mut self, id: &Id, entry: Entry, window: &mut Window, cx: &mut Context<Self>) {
        // The desk may be ahead of what is on the screen.
        let desk = self.launcher.read(cx).desk().clone();
        let in_front = *self.launcher.read(cx).page() == Page::Server(id.clone());
        let fits = |shown: &Shown| {
            let offers = offers(shown, &shown.layout(), id, in_front);
            let mut offers = offers.iter().flatten().flatten();
            offers.any(|offer| offer.entry == entry && offer.why.is_none())
        };
        if !fits(self.shown(cx)) || !fits(&desk.shown().borrow()) {
            return;
        }
        // What had the focus goes with the page before.
        let by_keyboard = window.last_input_was_keyboard();
        match entry {
            Entry::Main(big) => {
                let agrees = matches!(big, Big::Get { .. } | Big::Sizing { .. });
                self.launcher
                    .update(cx, |launcher, cx| launcher.press_of(id, big, cx));
                // There it is read what comes, and pressed.
                if agrees || by_keyboard {
                    self.server.go.focus(window, cx);
                }
            }
            Entry::Settings => {
                self.open(Page::Server(id.clone()), cx);
                self.launcher
                    .update(cx, |launcher, cx| launcher.choose(Tab::Settings, cx));
                if by_keyboard {
                    self.server.tab.focus(window, cx);
                }
            }
            Entry::Explorer(folder) => desk.open_folder(id, &folder),
            Entry::LeaveFolder => {
                let key = id.key();
                let Some(group) = folder_of(self.layout(cx), &key) else {
                    return;
                };
                let to = Spot::After(group.id.clone());
                self.change_if_it_moves(LayoutChange::Move { id: key, to }, cx);
            }
            Entry::NewFolder => {
                self.change_if_it_moves(LayoutChange::new_group(id.key()), cx);
            }
            Entry::Delete => self.ask_to_delete(id, false, window, cx),
        }
    }

    /// What opens the menu of a folder.
    pub(crate) fn folder_menu(
        &self,
        id: &str,
        rename: Rename,
        cx: &mut Context<Self>,
    ) -> impl Fn(MenuAt, &mut Window, &mut App) + use<> {
        let (shell, id) = (cx.entity(), id.to_string());
        move |at, window, cx| open_folder_menu(&shell, &id, rename.clone(), at, window, cx)
    }

    /// The name of a folder, for the field it is changed in. `None` if there is no such
    /// folder.
    pub(crate) fn name_of_folder(&self, id: &str, cx: &Context<Self>) -> Option<NameOf> {
        let was = folder(self.layout(cx), id)?.name.clone();
        let page = self.launcher.read(cx).page().clone();
        let (standing, written) = (self.launcher.downgrade(), self.launcher.clone());
        let (stands_of, write_of) = (id.to_string(), id.to_string());
        Some(NameOf {
            label: "폴더 이름",
            was,
            wrong: wrong_folder_name,
            stands: Rc::new(move |cx| {
                let launcher = standing.upgrade();
                launcher.is_some_and(|launcher| {
                    let launcher = launcher.read(cx);
                    *launcher.page() == page && folder(launcher.layout(), &stands_of).is_some()
                })
            }),
            write: Rc::new(move |name, cx| {
                let group = write_of.clone();
                let change = LayoutChange::Rename { group, name };
                written.update(cx, |launcher, cx| launcher.change_layout(change, cx));
            }),
        })
    }
}

fn open(shell: &Entity<Shell>, id: &Id, at: MenuAt, window: &mut Window, cx: &mut App) {
    shell.update(cx, |shell, cx| {
        shell.launcher.read(cx).desk().look_for_folder(id);
        shell.menu_of = Some(id.clone());
    });
    let shell_now = shell.read(cx);
    let launcher = shell_now.launcher.read(cx);
    let (shown, page) = (launcher.shown(), launcher.page());
    let in_front = *page == Page::Server(id.clone());
    let Some(groups) = offers(shown, shell_now.layout(cx), id, in_front) else {
        return;
    };
    let mut menu = context_menu(format!("{} 메뉴", shown.name(id)));
    for (number, group) in groups.into_iter().enumerate() {
        if number > 0 {
            menu = menu.split();
        }
        for Offer { entry, why } in group {
            let (part, word, sign) = entry.part();
            let (shell, id) = (shell.downgrade(), id.clone());
            let (is_delete, offered) = (entry == Entry::Delete, entry.clone());
            let (seen_by, of) = (shell.clone(), id.clone());
            let shown = menu_entry(part, word, sign, move |window, cx| {
                let entry = entry.clone();
                let _ = shell.update(cx, |shell, cx| shell.use_entry(&id, entry, window, cx));
            });
            let shown = match is_delete {
                true => shown.danger(),
                false => shown,
            };
            let shown = match offered {
                // Whether it is there is told once that was looked at.
                Entry::Explorer(folder) => shown.live_reason(move |cx| {
                    let shell = seen_by.upgrade()?;
                    let shown = shell.read(cx).shown(cx);
                    match shown.of.get(&of) {
                        Some(of) if of.folder != folder => Some("게임 폴더가 바뀌었습니다".into()),
                        _ => folder_to_open(shown, &of).err().map(Into::into),
                    }
                }),
                _ => shown.reason(why),
            };
            menu = menu.entry(shown);
        }
    }
    menu.open(at.at, window, cx);
}

fn open_folder_menu(
    shell: &Entity<Shell>,
    id: &str,
    rename: Rename,
    at: MenuAt,
    window: &mut Window,
    cx: &mut App,
) {
    let Some(name) = folder(shell.read(cx).layout(cx), id).map(|group| group.name.clone()) else {
        return;
    };
    // As it is now: what is in the folder can go from the page while the menu is open.
    let seen: Vec<String> = match &rename {
        Rename::Beside => {
            let tiles = stops(shell.read(cx).layout(cx)).into_iter();
            tiles.map(Into::into).collect()
        }
        Rename::InRow(_) => shell.read(cx).rows_of_home().to_vec(),
    };
    let (renames, of) = (shell.downgrade(), id.to_string());
    let shown_at = rename.clone();
    let change_name = menu_entry(
        "menu-rename",
        "이름 바꾸기",
        IconName::Pencil,
        move |window, cx| {
            let _ = renames.update(cx, |shell, cx| match &shown_at {
                Rename::InRow(_) => shell.rename_heading(&of, window, cx),
                Rename::Beside => {
                    if let Some(name) = shell.name_of_folder(&of, cx) {
                        name_beside(name, &shell.launcher.clone(), at, window, cx);
                    }
                }
            });
        },
    );
    let (deletes, of) = (shell.downgrade(), id.to_string());
    // The servers stay in the list, so it is not in the red of what takes something away.
    let delete = menu_entry(
        "menu-ungroup",
        "폴더 삭제",
        IconName::Folder,
        move |window, cx| {
            let _ = deletes.update(cx, |shell, cx| {
                let Some(gone) = folder(shell.layout(cx), &of).cloned() else {
                    return;
                };
                let change = LayoutChange::Ungroup { group: of.clone() };
                if !shell.change_if_it_moves(change, cx) {
                    return;
                }
                match &rename {
                    Rename::Beside => shell.folder_went(&gone, &seen, cx),
                    Rename::InRow(heading) if heading.is_focused(window) => {
                        shell.focus_one_of(heirs(&seen, &gone), cx);
                    }
                    Rename::InRow(_) => {}
                }
            });
        },
    );
    context_menu(format!("{name} 메뉴"))
        .entry(change_name)
        .entry(delete)
        .open(at.at, window, cx);
}
