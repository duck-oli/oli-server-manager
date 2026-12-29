//! The rail at the left: home, the servers, of which alone the row scrolls, the button
//! for a link, and at its foot the downloads and the settings.

use std::collections::HashMap;

use gpui_kit::{
    Context, FocusHandle, InteractiveElement as _, IntoElement, ParentElement as _, ScrollHandle,
    SharedString, StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, Window,
    base::Selectable as _, div,
};
use mcsm_ui::{Dot, IconName, icon_button, server_tile, tokens::size};

use crate::{
    app::Page,
    parts::{colour_of, first_letter, state_of},
    shell::Shell,
    shown::Id,
};

#[derive(Default)]
pub(crate) struct Rail {
    scroll: ScrollHandle,
    /// Kept by the server, so that the focus stays on a tile that moves.
    focus: HashMap<Id, FocusHandle>,
    /// The tile that was brought into view last.
    seen: Option<Id>,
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
        let servers = self.shown(cx).servers().enumerate();
        let tiles: Vec<Tile> = servers
            .map(|(number, (id, manager, server))| {
                let (dot, word) = state_of(manager, server);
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
        let tiles: Vec<_> = tiles
            .into_iter()
            .map(|tile| {
                let focus = self.rail.focus.entry(tile.id.clone());
                let focus = focus.or_insert_with(|| cx.focus_handle()).clone();
                let to = tile.id.clone();
                server_tile(
                    SharedString::from(format!("server-{}", key(&tile.id))),
                    first_letter(&tile.name),
                    tile.ground,
                    tile.dot.unwrap_or(Dot::Off),
                    page == Page::Server(tile.id.clone()),
                    SharedString::from(format!("{}, {}", tile.name, tile.word)),
                )
                .unknown(tile.dot.is_none())
                .track_focus(&focus)
                .on_click(cx.listener(move |shell, _, _, cx| {
                    shell.open(Page::Server(to.clone()), cx);
                }))
            })
            .collect();
        // The dot past the lower corner of a tile is not to be cut off.
        let spill = size::SERVER_DOT_PAST + size::SERVER_DOT_RING;
        div()
            .w(size::RAIL)
            .h_full()
            .flex_none()
            .flex()
            .flex_col()
            .items_center()
            .pt(size::RAIL_PAD_TOP)
            .pb(size::RAIL_PAD_BOTTOM)
            .child(
                div().flex_none().mb(size::RAIL_HOME_BELOW - spill).child(
                    icon_button("home", IconName::House, "홈")
                        .large()
                        .selected(page == Page::Home)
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
                    .py(spill)
                    .overflow_y_scroll()
                    .track_scroll(&self.rail.scroll)
                    .children(tiles),
            )
            .child(
                div().flex_none().mt(size::RAIL_ADD_ABOVE - spill).child(
                    icon_button("add-server", IconName::Plus, "링크로 추가")
                        .large()
                        .on_click(cx.listener(|shell, _, window, cx| shell.ask_link(window, cx))),
                ),
            )
            .child(div().flex_1().min_h(size::RAIL_FOOT_GAP))
            .child(self.downloads_button(cx))
            .child(
                div().flex_none().mt(size::RAIL_FOOT_GAP).child(
                    icon_button("settings", IconName::Settings, "설정")
                        .large()
                        .selected(page == Page::Settings)
                        .on_click(cx.listener(|shell, _, _, cx| shell.open(Page::Settings, cx))),
                ),
            )
    }

    /// Scrolls the row to the tile the keyboard has reached, or else to that of the page,
    /// when it is another than before.
    fn bring_into_view(&mut self, tiles: &[Tile], page: &Page, window: &Window) {
        let mut focused = self.rail.focus.iter();
        let focused = focused.find(|(_, focus)| focus.is_focused(window));
        let now = match (focused, page) {
            (Some((id, _)), _) => Some(id.clone()),
            (None, Page::Server(id)) => Some(id.clone()),
            _ => None,
        };
        if now != self.rail.seen {
            let at = tiles.iter().find(|tile| Some(&tile.id) == now.as_ref());
            if let Some(tile) = at {
                self.rail.scroll.scroll_to_item(tile.number);
            }
            self.rail.seen = now;
        }
    }
}

/// What tells a server from all others, in the id of a part of the window.
pub(crate) fn key(id: &Id) -> String {
    let host: String = id.host[..4]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    format!("{host}-{}", id.server)
}
