//! The rail at the left: home, the servers and their folders, of which alone the row
//! scrolls, the button for a link, and at its foot the downloads and the settings. How the
//! servers are put in order is in `mcsm_ui::order`.

use std::collections::HashMap;

use gpui_kit::{
    AnyElement, App, ClickEvent, Context, Div, FocusHandle, InteractiveElement as _, IntoElement,
    KeyDownEvent, ParentElement as _, Pixels, SharedString, StatefulInteractiveElement as _,
    Styled as _, TestSupportExt as _, Window,
    base::{ElementExt as _, Selectable as _},
    div,
};
use mcsm_core::layout::{Group, Item, Layout, LayoutChange};
use mcsm_ui::{
    Dot, Glide, Held, IconName, Mini, Rise as _, RowState, ServerRow, Side, coming_or_going,
    folder, folder_face, folder_tile, glide, icon_button, menu_area, newcomers, rail_mark,
    row_spill, server_face, server_tile, tile_of,
    tokens::{radius, size},
};

use crate::{
    app::{Page, ShowsMenu},
    pages::settings::TITLE,
    parts::{colour_of, first_letter, state_of},
    server_menu::Rename,
    shell::Shell,
    shown::{Id, Shown, Update},
};

pub(crate) struct Rail {
    /// Of the button of home, which is there whatever else goes.
    pub(crate) home: FocusHandle,
    row: RowState,
    /// The tile that was brought into view last, and whether it had the focus.
    seen: Option<String>,
    had_focus: bool,
}

impl Rail {
    pub(crate) fn new(cx: &mut App) -> Rail {
        Rail {
            home: cx.focus_handle(),
            row: RowState::default(),
            seen: None,
            had_focus: false,
        }
    }
}

/// What a tile of the rail shows.
struct Tile {
    id: Id,
    name: String,
    dot: Option<Dot>,
    word: &'static str,
    ground: gpui_kit::Rgba,
}

impl Tile {
    fn mini(&self) -> Mini {
        Mini {
            letter: first_letter(&self.name),
            color: self.ground,
            image: None,
        }
    }
}

/// The servers by their keys.
fn tiles(shown: &Shown) -> HashMap<String, Tile> {
    let servers = shown.servers().enumerate();
    let tiles = servers.map(|(number, (id, manager, server))| {
        let (dot, word) = state_of(shown.offline, manager, server);
        let tile = Tile {
            name: server.name.clone(),
            dot,
            word,
            ground: colour_of(number, server),
            id,
        };
        (tile.id.key(), tile)
    });
    tiles.collect()
}

/// The tiles that are drawn, in their order.
fn stops(layout: &Layout) -> Vec<&str> {
    let mut all = Vec::new();
    for item in &layout.items {
        match item {
            Item::Server(id) => all.push(id.as_str()),
            Item::Group(group) => {
                all.push(&group.id);
                let inside = group.servers.iter().filter(|_| group.open);
                all.extend(inside.map(String::as_str));
            }
        }
    }
    all
}

/// What all tiles of one frame have in common.
struct Frame {
    tiles: HashMap<String, Tile>,
    mark: Glide,
    /// The one tile at which Tab stops.
    stop: Option<String>,
    came: HashMap<String, f32>,
}

impl ServerRow for Shell {
    fn row(&self) -> &RowState {
        &self.rail.row
    }

    fn row_mut(&mut self) -> &mut RowState {
        &mut self.rail.row
    }

    fn layout<'a>(&self, cx: &'a App) -> &'a Layout {
        self.launcher.read(cx).layout()
    }

    fn change_layout(&mut self, change: LayoutChange, cx: &mut Context<Self>) {
        self.launcher
            .update(cx, |launcher, cx| launcher.change_layout(change, cx));
    }

    fn ghost(&self, held: &Held, cx: &App) -> Option<Div> {
        let tiles = tiles(self.shown(cx));
        match held {
            Held::Server(id) => {
                let tile = tiles.get(id)?;
                let letter = first_letter(&tile.name);
                Some(server_face(letter, tile.ground, None, tile.dot))
            }
            Held::Folder(id) => {
                let group = folder(self.layout(cx), id)?;
                Some(folder_face(group.open, minis(group, &tiles)))
            }
        }
    }

    /// What `--demo folder-drag` and the like show once the row has its places.
    fn placed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let show = self
            .launcher
            .update(cx, |launcher, _| launcher.take_shown_order());
        let Some(show) = show else {
            return;
        };
        if show(&mut self.rail.row) {
            cx.notify();
            window.defer(cx, |window, _| window.refresh());
        } else {
            self.launcher
                .update(cx, |launcher, _| launcher.show_order(Some(show)));
        }
    }
}

fn minis(group: &Group, tiles: &HashMap<String, Tile>) -> Vec<Mini> {
    let servers = group.servers.iter().take(4);
    let servers = servers.filter_map(|id| tiles.get(id));
    servers.map(Tile::mini).collect()
}

impl Shell {
    pub(crate) fn rail(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let page = self.launcher.read(cx).page().clone();
        let shown = self.shown(cx);
        let is_new = matches!(shown.update, Update::New(_));
        let settings = match is_new {
            true => format!("{TITLE}, 새 버전 있음"),
            false => TITLE.to_string(),
        };
        let tiles = tiles(shown);
        let layout = self.layout(cx).clone();
        self.rail.row.forget(&layout, &[]);
        self.follow_the_page(&layout, &page, window);
        let ids = layout.servers().into_iter().map(str::to_string);
        let came = newcomers("rail-came", "servers", ids, window, cx);
        let chosen = match &page {
            Page::Server(id) => Some(id.key()),
            _ => None,
        };
        let chosen = chosen.map(|id| SharedString::from(tile_of(&layout, &id).to_string()));
        let frame = Frame {
            tiles,
            // As round as a mark of this width can be, which a tile's own is by itself.
            mark: rail_mark(chosen).rounded_right(size::RAIL_MARK.0 / 2.),
            stop: self.rail_stop(&layout, &page, window),
            came,
        };
        let ground = glide(
            "rail-ground",
            match page {
                Page::Home => Some("home"),
                Page::Settings => Some("settings"),
                Page::Server(_) => None,
            },
        )
        .rounded(radius::SERVER);
        let tiles: Vec<AnyElement> = layout
            .items
            .iter()
            .filter_map(|item| match item {
                Item::Server(id) => self.server_row(id, false, &frame, &page, cx),
                Item::Group(group) => Some(self.folder_block(group, &frame, &page, window, cx)),
            })
            .collect();
        div()
            .relative()
            .w(size::RAIL)
            .h_full()
            .flex_none()
            .flex()
            .flex_col()
            .items_center()
            .pt(size::RAIL_PAD_TOP)
            .pb(size::RAIL_PAD_BOTTOM)
            .on_prepaint(self.rail.row.drawn_in())
            .child(ground.clone())
            .child(
                div()
                    .flex_none()
                    .mb(size::RAIL_HOME_BELOW - row_spill())
                    .child(
                        icon_button("home", IconName::House, "홈")
                            .large()
                            .selected(page == Page::Home)
                            .mark(&ground)
                            .track_focus(&self.rail.home)
                            .on_click(cx.listener(|shell, _, _, cx| shell.open(Page::Home, cx))),
                    ),
            )
            .child(
                div()
                    .id("servers")
                    .test_support()
                    .w(size::RAIL)
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(size::RAIL_GAP)
                    .py(row_spill())
                    .overflow_y_scroll()
                    .track_scroll(&self.rail.row.scroll)
                    .relative()
                    .on_key_down(cx.listener(Self::rail_key))
                    .child(frame.mark)
                    .children(tiles),
            )
            .child(
                div()
                    .flex_none()
                    .mt(size::RAIL_ADD_ABOVE - row_spill())
                    .child(
                        icon_button("add-server", IconName::Plus, "링크로 추가")
                            .large()
                            .on_click(
                                cx.listener(|shell, _, window, cx| shell.ask_link(window, cx)),
                            ),
                    ),
            )
            .child(div().flex_1().min_h(size::RAIL_FOOT_GAP))
            .child(self.downloads_button(cx))
            .child(
                div().flex_none().mt(size::RAIL_FOOT_GAP).child(
                    icon_button("settings", IconName::Settings, &settings)
                        .large()
                        .dot(is_new.then_some(Dot::New))
                        .selected(page == Page::Settings)
                        .mark(&ground)
                        .on_click(cx.listener(|shell, _, _, cx| shell.open(Page::Settings, cx))),
                ),
            )
            .children(self.drag_layer(cx))
    }

    fn server_row(
        &mut self,
        id: &str,
        in_folder: bool,
        frame: &Frame,
        page: &Page,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let tile = frame.tiles.get(id)?;
        let focus = self.rail.row.focus_of(id, cx);
        let (dragged, quiet) = self.rail.row.dragging(id);
        let to = tile.id.clone();
        let shown = server_tile(
            format!("server-{id}"),
            first_letter(&tile.name),
            tile.ground,
            tile.dot.unwrap_or(Dot::Off),
            *page == Page::Server(tile.id.clone()),
            format!("{}, {}", tile.name, tile.word),
        )
        .unknown(tile.dot.is_none())
        .in_folder(in_folder)
        .dragged(dragged)
        .quiet(quiet)
        .mark(&frame.mark)
        .track_focus(&focus)
        .tab_stop(frame.stop.as_deref() == Some(id))
        .on_click(cx.listener(move |shell, event: &ClickEvent, _, cx| {
            if !shell.rail.row.ends_a_drag(event) {
                shell.open(Page::Server(to.clone()), cx);
            }
        }));
        let menu = self.server_menu(&tile.id, cx);
        let area = menu_area(format!("rail-area-{id}"), Side::Beside, shown, menu)
            .scrolls(&self.rail.row.scroll)
            .demo(self.menu_demo(ShowsMenu::Rail, &tile.id, cx));
        let came = frame.came.get(id).copied().unwrap_or(1.);
        Some(
            self.held_row(Held::Server(id.to_string()), area, cx)
                .risen(came, Pixels::ZERO)
                .into_any_element(),
        )
    }

    /// The row of a folder's tile, and of its servers if it is open.
    fn folder_block(
        &mut self,
        group: &Group,
        frame: &Frame,
        page: &Page,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = group.id.as_str();
        let focus = self.rail.row.focus_of(id, cx);
        let (dragged, quiet) = self.rail.row.dragging(id);
        let inside = || group.servers.iter().filter_map(|id| frame.tiles.get(id));
        let mut name = format!("{} 폴더, 서버 {}개", group.name, group.servers.len());
        // Nobody knows it of one whose manager is away, nor then how many are on.
        if inside().all(|tile| tile.dot.is_some()) {
            let on = inside().filter(|tile| tile.dot == Some(Dot::Run)).count();
            name += &format!(", 켜짐 {on}");
        }
        let hides_chosen =
            !group.open && inside().any(|tile| *page == Page::Server(tile.id.clone()));
        let (pressed, open) = (group.id.clone(), group.open);
        let minis = minis(group, &frame.tiles);
        let tile = folder_tile(
            format!("folder-{id}"),
            name,
            group.name.clone(),
            open,
            minis,
        )
        .chosen(hides_chosen)
        .dragged(dragged)
        .quiet(quiet)
        .mark(&frame.mark)
        .track_focus(&focus)
        .tab_stop(frame.stop.as_deref() == Some(id))
        .on_click(cx.listener(move |shell, event: &ClickEvent, _, cx| {
            shell.press_folder(&pressed, open, event, cx);
        }));
        let menu = self.folder_menu(id, Rename::Beside, cx);
        let area = menu_area(format!("rail-area-{id}"), Side::Beside, tile, menu)
            .scrolls(&self.rail.row.scroll);
        let head = self.held_row(Held::Folder(id.to_string()), area, cx);
        let opened = coming_or_going(format!("folder-opened-{id}"), open, window, cx);
        let servers = group.servers.iter().filter(|_| open || opened > 0.);
        let servers = servers.filter_map(|id| self.server_row(id, true, frame, page, cx));
        let servers = servers.collect();
        self.folder_box(group, opened, head, servers)
    }

    /// The one tile at which Tab stops: where the keyboard is, or else that of the page, or
    /// the first.
    fn rail_stop(&self, layout: &Layout, page: &Page, window: &Window) -> Option<String> {
        let stops = stops(layout);
        let focused = self.rail.row.focused(window);
        let focused = focused.filter(|id| stops.contains(id));
        let of_page = match page {
            Page::Server(id) => Some(id.key()),
            _ => None,
        };
        let of_page = of_page.as_deref().map(|id| tile_of(layout, id));
        let of_page = of_page.filter(|id| stops.contains(id));
        let stop = focused.or(of_page).or(stops.first().copied());
        stop.map(str::to_string)
    }

    /// The arrows, Home and End go from tile to tile.
    fn rail_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.modifiers.modified() {
            return;
        }
        let stops = stops(self.layout(cx));
        let focused = self.rail.row.focused(window);
        let Some(at) = stops.iter().position(|id| Some(*id) == focused) else {
            return;
        };
        let to = match event.keystroke.key.as_str() {
            "up" => at.saturating_sub(1),
            "down" => (at + 1).min(stops.len() - 1),
            "home" => 0,
            "end" => stops.len() - 1,
            _ => return,
        };
        let to = stops[to].to_string();
        self.rail.row.focus_of(&to, cx).focus(window, cx);
        cx.stop_propagation();
        cx.notify();
    }

    /// Scrolls the row to the tile the keyboard has reached, or else to that of the page,
    /// when it is another than before. One that gets the focus may have been scrolled away.
    fn follow_the_page(&mut self, layout: &Layout, page: &Page, window: &Window) {
        let focused = self.rail.row.focused(window).map(str::to_string);
        let has_focus = focused.is_some();
        let got_focus = !std::mem::replace(&mut self.rail.had_focus, has_focus) && has_focus;
        let now = match (focused, page) {
            (Some(id), _) => Some(id),
            (None, Page::Server(id)) => Some(tile_of(layout, &id.key()).to_string()),
            _ => None,
        };
        if now != self.rail.seen || got_focus {
            if let Some(id) = &now {
                self.rail.row.reveal(id);
            }
            self.rail.seen = now;
        }
    }
}

/// What tells a server from all others, in the id of a part of the window.
pub(crate) fn key(id: &Id) -> String {
    id.key()
}
