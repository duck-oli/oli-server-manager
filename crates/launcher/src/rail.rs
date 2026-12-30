//! The rail at the left: home, the servers, of which alone the row scrolls, the button
//! for a link, and at its foot the downloads and the settings.

use std::collections::HashMap;

use gpui_kit::{
    App, Context, FocusHandle, InteractiveElement as _, IntoElement, KeyDownEvent,
    ParentElement as _, Pixels, ScrollHandle, SharedString, StatefulInteractiveElement as _,
    Styled as _, TestSupportExt as _, Window, base::Selectable as _, div,
};
use mcsm_ui::{
    Dot, IconName, Rise as _, Side, glide, icon_button, menu_area, newcomers, rail_mark,
    server_tile,
    tokens::{radius, size},
};

use crate::{
    app::{Page, ShowsMenu},
    pages::settings::TITLE,
    parts::{colour_of, first_letter, state_of},
    shell::Shell,
    shown::{Id, Update},
};

/// Above and below the row, so that the dot past the lower corner of a tile is not cut off.
fn spill() -> Pixels {
    size::SERVER_DOT_PAST + size::SERVER_DOT_RING
}

pub(crate) struct Rail {
    /// Of the button of home, which is there whatever else goes.
    pub(crate) home: FocusHandle,
    scroll: ScrollHandle,
    /// Kept by the server, so that the focus stays on a tile that moves.
    focus: HashMap<Id, FocusHandle>,
    /// The tile that was brought into view last, and whether it had the focus.
    seen: Option<Id>,
    had_focus: bool,
}

impl Rail {
    pub(crate) fn new(cx: &mut App) -> Rail {
        Rail {
            home: cx.focus_handle(),
            scroll: ScrollHandle::new(),
            focus: HashMap::new(),
            seen: None,
            had_focus: false,
        }
    }
}

/// What a tile of the rail shows.
struct Tile {
    id: Id,
    name: String,
    number: usize,
    dot: Option<Dot>,
    word: &'static str,
    ground: gpui_kit::Rgba,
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
        let servers = shown.servers().enumerate();
        let tiles: Vec<Tile> = servers
            .map(|(number, (id, manager, server))| {
                let (dot, word) = state_of(shown.offline, manager, server);
                Tile {
                    id,
                    name: server.name.clone(),
                    number,
                    dot,
                    word,
                    ground: colour_of(number, server),
                }
            })
            .collect();
        self.rail
            .focus
            .retain(|id, _| tiles.iter().any(|tile| tile.id == *id));
        self.bring_into_view(&tiles, &page, window);
        let stop = self.rail_stop(&tiles, &page, window);
        let ids = tiles.iter().map(|tile| tile.id.clone());
        let came = newcomers("rail-came", "servers", ids, window, cx);
        let tile_id = |id: &Id| SharedString::from(format!("server-{}", key(id)));
        let mark = rail_mark(match &page {
            Page::Server(id) => Some(tile_id(id)),
            _ => None,
        })
        // As round as a mark of this width can be, which a tile's own is by itself.
        .rounded_right(size::RAIL_MARK.0 / 2.);
        let ground = glide(
            "rail-ground",
            match page {
                Page::Home => Some("home"),
                Page::Settings => Some("settings"),
                Page::Server(_) => None,
            },
        )
        .rounded(radius::SERVER);
        let tiles: Vec<_> = tiles
            .into_iter()
            .map(|tile| {
                let focus = self.rail.focus.entry(tile.id.clone());
                let focus = focus.or_insert_with(|| cx.focus_handle()).clone();
                let to = tile.id.clone();
                let part = came.get(&tile.id).copied().unwrap_or(1.);
                let shown = server_tile(
                    tile_id(&tile.id),
                    first_letter(&tile.name),
                    tile.ground,
                    tile.dot.unwrap_or(Dot::Off),
                    page == Page::Server(tile.id.clone()),
                    SharedString::from(format!("{}, {}", tile.name, tile.word)),
                )
                .unknown(tile.dot.is_none())
                .mark(&mark)
                .track_focus(&focus)
                .tab_stop(stop.as_ref() == Some(&tile.id))
                .on_click(cx.listener(move |shell, _, _, cx| {
                    shell.open(Page::Server(to.clone()), cx);
                }));
                let area = SharedString::from(format!("rail-area-{}", key(&tile.id)));
                let menu = self.server_menu(&tile.id, cx);
                let demo = self.menu_demo(ShowsMenu::Rail, &tile.id, cx);
                let shown = menu_area(area, Side::Beside, shown, menu)
                    .scrolls(&self.rail.scroll)
                    .demo(demo);
                div().flex_none().risen(part, Pixels::ZERO).child(shown)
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
            .child(ground.clone())
            .child(
                div().flex_none().mb(size::RAIL_HOME_BELOW - spill()).child(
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
                    .py(spill())
                    .overflow_y_scroll()
                    .track_scroll(&self.rail.scroll)
                    .relative()
                    .on_key_down(cx.listener(Self::rail_key))
                    .child(mark)
                    .children(tiles),
            )
            .child(
                div().flex_none().mt(size::RAIL_ADD_ABOVE - spill()).child(
                    icon_button("add-server", IconName::Plus, "링크로 추가")
                        .large()
                        .on_click(cx.listener(|shell, _, window, cx| shell.ask_link(window, cx))),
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
    }

    /// The one tile at which Tab stops: where the keyboard is, or else that of the page, or
    /// the first.
    fn rail_stop(&self, tiles: &[Tile], page: &Page, window: &Window) -> Option<Id> {
        let of_page = |tile: &&Tile| *page == Page::Server(tile.id.clone());
        let has_focus = |tile: &&Tile| {
            let focus = self.rail.focus.get(&tile.id);
            focus.is_some_and(|focus| focus.is_focused(window))
        };
        let stop = tiles.iter().find(has_focus);
        let stop = stop.or_else(|| tiles.iter().find(of_page));
        stop.or(tiles.first()).map(|tile| tile.id.clone())
    }

    /// The arrows, Home and End go from server to server.
    fn rail_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.modifiers.modified() {
            return;
        }
        let ids = self.shown(cx).servers().map(|(id, ..)| id);
        let tiles: Vec<_> = ids.filter_map(|id| self.rail.focus.get(&id)).collect();
        let Some(at) = tiles.iter().position(|focus| focus.is_focused(window)) else {
            return;
        };
        let to = match event.keystroke.key.as_str() {
            "up" => at.saturating_sub(1),
            "down" => (at + 1).min(tiles.len() - 1),
            "home" => 0,
            "end" => tiles.len() - 1,
            _ => return,
        };
        tiles[to].clone().focus(window, cx);
        cx.stop_propagation();
        cx.notify();
    }

    /// Scrolls the row to the tile the keyboard has reached, or else to that of the page,
    /// when it is another than before. One that gets the focus may have been scrolled away.
    fn bring_into_view(&mut self, tiles: &[Tile], page: &Page, window: &Window) {
        let mut focused = self.rail.focus.iter();
        let focused = focused.find(|(_, focus)| focus.is_focused(window));
        let has_focus = focused.is_some();
        let got_focus = !std::mem::replace(&mut self.rail.had_focus, has_focus) && has_focus;
        let now = match (focused, page) {
            (Some((id, _)), _) => Some(id.clone()),
            (None, Page::Server(id)) => Some(id.clone()),
            _ => None,
        };
        if now != self.rail.seen || got_focus {
            let at = tiles.iter().find(|tile| Some(&tile.id) == now.as_ref());
            if let Some(tile) = at {
                let scroll = &self.rail.scroll;
                let seen = scroll.bounds().size.height;
                if seen == Pixels::ZERO {
                    // Not laid out yet. The mark of the chosen one comes before them.
                    scroll.scroll_to_item(tile.number + 1);
                } else {
                    // With the room around it for its dot and the line of the keyboard.
                    let top = (size::SERVER_TILE + size::RAIL_GAP) * tile.number as f32;
                    let high = size::SERVER_TILE + spill() * 2.;
                    let mut offset = scroll.offset();
                    offset.y = offset.y.min(seen - top - high).max(-top);
                    scroll.set_offset(offset);
                }
            }
            self.rail.seen = now;
        }
    }
}

/// What tells a server from all others, in the id of a part of the window.
pub(crate) fn key(id: &Id) -> String {
    let host: String = id.host.iter().map(|byte| format!("{byte:02x}")).collect();
    format!("{host}-{}", id.server)
}
