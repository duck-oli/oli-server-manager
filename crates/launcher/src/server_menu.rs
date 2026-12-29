//! What can be done with one server: the menu of the right button, by the menu key and by
//! Shift+F10, in the rail and on home, made as that of the manager.

use std::rc::Rc;

use gpui_kit::{App, Context, Entity, Window};
use mcsm_ui::{IconName, MenuAt, Open, context_menu, menu_entry};

use crate::{
    app::{Page, ShowsMenu, Tab},
    line::{Big, Mark, line},
    pages::own::busy,
    shell::Shell,
    shown::{Id, Shown},
};

const DELETE: &str = "삭제";

/// An entry of the menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Entry {
    /// What the big button of the server is.
    Main(Big),
    Settings,
    Explorer,
    Delete,
}

/// An entry, and why it cannot be used now.
struct Offer {
    entry: Entry,
    why: Option<String>,
}

/// The entries of the menu of a server as it is now, in their groups. `None` if it is not
/// listed.
fn offers(shown: &Shown, id: &Id) -> Option<[Vec<Offer>; 3]> {
    shown.find(id)?;
    let offer = |entry, why: Option<String>| Offer { entry, why };
    let now = line(shown, id);
    let main = match now.big {
        Big::SignIn | Big::Get { .. } | Big::Play => None,
        // Its page asks how much that is.
        Big::Sizing { .. } => None,
        // A number says not why.
        Big::Busy(word) if matches!(now.mark, Mark::Players | Mark::Bar(_)) => Some(word.into()),
        Big::Busy(_) | Big::Dead => Some(now.text),
    };
    let has_folder = shown
        .of
        .get(id)
        .is_some_and(|of| of.fitted || of.own.folder.is_some() || !of.mine.files.is_empty());
    let no_folder = (!has_folder).then(|| "게임 폴더가 아직 없습니다".to_string());
    Some([
        vec![offer(Entry::Main(now.big), main)],
        vec![
            offer(Entry::Settings, None),
            offer(Entry::Explorer, no_folder),
        ],
        vec![offer(Entry::Delete, busy(shown, id).map(str::to_string))],
    ])
}

impl Entry {
    fn part(self) -> (&'static str, &'static str, IconName) {
        match self {
            Entry::Main(Big::SignIn) => ("menu-main", Big::SignIn.word(), IconName::Users),
            Entry::Main(big @ (Big::Get { early: true } | Big::Sizing { early: true })) => {
                ("menu-main", big.word(), IconName::Download)
            }
            Entry::Main(big) => ("menu-main", big.word(), IconName::Play),
            Entry::Settings => ("menu-settings", "설정", IconName::Settings),
            Entry::Explorer => ("menu-explorer", "탐색기로 열기", IconName::FolderOpen),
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
        let fits = |shown: &Shown| {
            let offers = offers(shown, id);
            let mut offers = offers.iter().flatten().flatten();
            offers.any(|offer| offer.entry == entry && offer.why.is_none())
        };
        if !fits(self.shown(cx)) || !fits(&desk.shown().borrow()) {
            return;
        }
        match entry {
            Entry::Main(big) => {
                let agrees = matches!(big, Big::Get { .. } | Big::Sizing { .. });
                self.launcher
                    .update(cx, |launcher, cx| launcher.press_of(id, big, cx));
                if agrees {
                    // There it is read what comes, and pressed.
                    self.server.go.focus(window, cx);
                }
            }
            Entry::Settings => {
                self.open(Page::Server(id.clone()), cx);
                self.launcher
                    .update(cx, |launcher, cx| launcher.choose(Tab::Settings, cx));
            }
            Entry::Explorer => desk.open_folder(id),
            Entry::Delete => self.ask_to_delete(id, false, window, cx),
        }
    }
}

fn open(shell: &Entity<Shell>, id: &Id, at: MenuAt, window: &mut Window, cx: &mut App) {
    let shown = shell.read(cx).shown(cx);
    let Some(groups) = offers(shown, id) else {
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
            let shown = menu_entry(part, word, sign, move |window, cx| {
                let _ = shell.update(cx, |shell, cx| shell.use_entry(&id, entry, window, cx));
            });
            let shown = match entry {
                Entry::Delete => shown.danger(),
                _ => shown,
            };
            menu = menu.entry(shown.reason(why));
        }
    }
    menu.open(at.at, window, cx);
}
