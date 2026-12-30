//! What can be done with one server: the menu of the right button, by the menu key and by
//! Shift+F10, in the rail and on home, made as that of the manager.

use std::{path::PathBuf, rc::Rc};

use gpui_kit::{App, Context, Entity, Window};
use mcsm_ui::{IconName, MenuAt, Open, context_menu, menu_entry};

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
    Delete,
}

/// An entry, and why it cannot be used now.
struct Offer {
    entry: Entry,
    why: Option<String>,
}

/// The entries of the menu of a server as it is now, in their groups, while its page is
/// `in_front` or not. `None` if it is not listed.
fn offers(shown: &Shown, id: &Id, in_front: bool) -> Option<[Vec<Offer>; 3]> {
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
    Some([
        vec![offer(Entry::Main(now.big), main)],
        vec![
            offer(Entry::Settings, None),
            offer(Entry::Explorer(folder), no_folder),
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
            let offers = offers(shown, id, in_front);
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
            Entry::Delete => self.ask_to_delete(id, false, window, cx),
        }
    }
}

fn open(shell: &Entity<Shell>, id: &Id, at: MenuAt, window: &mut Window, cx: &mut App) {
    shell.update(cx, |shell, cx| {
        shell.launcher.read(cx).desk().look_for_folder(id);
        shell.menu_of = Some(id.clone());
    });
    let launcher = shell.read(cx).launcher.read(cx);
    let (shown, page) = (launcher.shown(), launcher.page());
    let Some(groups) = offers(shown, id, *page == Page::Server(id.clone())) else {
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
                    // What is known of another is no reason for this one.
                    let is_that = shown.of.get(&of).is_none_or(|of| of.folder == folder);
                    let why = folder_to_open(shown, &of).err();
                    why.filter(|_| is_that).map(Into::into)
                }),
                _ => shown.reason(why),
            };
            menu = menu.entry(shown);
        }
    }
    menu.open(at.at, window, cx);
}
