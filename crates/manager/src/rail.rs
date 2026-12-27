//! The row of servers at the left of the window.

use std::rc::Rc;

use gpui_kit::{
    AnyElement, App, Context, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, Styled as _, Window, base::Selectable as _, div,
};
use mcsm_ui::{
    Dot, IconName, icon_button, server_tile,
    tokens::{color, size},
};

use crate::{
    app::{AppModel, HomeDemo, Page},
    downloads,
    pages::home,
    server_menu::{MenuAt, Named, Open, Rename, Side, menu_area, name_beside, server_menu},
    shell::{Shell, letter, state_word},
};

impl Shell {
    pub(crate) fn rail(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let ask_first = Shell::asks_first(cx);
        let model = self.model.read(cx);
        let page = model.page();
        let selected = model.selected().map(|item| item.id.clone());
        let watching = model.watching().map(|job| job.id);
        let tiles: Vec<AnyElement> = model
            .servers()
            .iter()
            .enumerate()
            .map(|(ix, item)| {
                let state = model.status(item);
                let (word, dot) = state_word(state.as_ref());
                let color = item
                    .view()
                    .map_or(ix, |view| usize::from(view.config.color));
                let chosen = page.of_a_server() && selected.as_deref() == Some(&item.id);
                let (chosen_model, id) = (self.model.clone(), item.id.clone());
                let tile = server_tile(
                    SharedString::from(format!("server-{}", item.id)),
                    letter(item),
                    color::SERVER_TILES[color % color::SERVER_TILES.len()],
                    dot,
                    chosen,
                    format!("{}, {word}", item.name),
                )
                .image(item.icon.clone())
                .on_click(move |_, _, cx| {
                    chosen_model.update(cx, |model, cx| model.select(&id, cx));
                });
                let menu = || {
                    let (model, id) = (self.model.clone(), item.id.clone());
                    let ask_first = ask_first.clone();
                    move |at: MenuAt, window: &mut Window, cx: &mut App| {
                        let ask_first = ask_first.clone();
                        server_menu(&model, &id, at, Rename::Beside, ask_first, window, cx);
                    }
                };
                let demo = demo_of_rail(model, &self.model, &item.id, menu());
                menu_area(format!("rail-area-{}", item.id), Side::Beside, tile, menu())
                    .demo(demo)
                    .into_any_element()
            })
            .collect();
        // The servers that are being made come after those that are listed,
        // which is where they will be.
        let made: Vec<AnyElement> = model
            .making()
            .enumerate()
            .map(|(ix, job)| {
                let color = (model.servers().len() + ix) % color::SERVER_TILES.len();
                let doing = if model.add_form().read(cx).adds_folder(job.id) {
                    "추가하는 중"
                } else {
                    "만드는 중"
                };
                let chosen = model.watching().is_some_and(|other| other.id == job.id);
                let (model, id) = (self.model.clone(), job.id);
                server_tile(
                    SharedString::from(format!("job-{id}")),
                    job.title.chars().take(1).collect::<String>(),
                    color::SERVER_TILES[color],
                    Dot::Wait,
                    chosen,
                    format!("{}, {doing}", job.title),
                )
                .on_click(move |_, _, cx| {
                    model.update(cx, |model, cx| model.watch_job(id, cx));
                })
                .into_any_element()
            })
            .collect();

        let to_home = self.model.clone();
        let to_add = self.model.clone();
        let to_settings = self.model.clone();
        let new_version = model.has_update();
        let app_settings = if new_version {
            "구동기 설정, 새 버전 있음"
        } else {
            "구동기 설정"
        };
        // A list that scrolls cuts at its edges, and the dot of a tile and the
        // mark of the focus reach past the tile: the list gets that much room
        // and gives it back to the rail.
        let spill = size::SERVER_DOT_PAST + size::SERVER_DOT_RING;
        div()
            .w(size::RAIL)
            .h_full()
            .flex_none()
            .flex()
            .flex_col()
            .items_center()
            .gap(size::RAIL_GAP)
            .pt(size::RAIL_PAD_TOP)
            .pb(size::RAIL_PAD_BOTTOM)
            .child(
                icon_button("home", IconName::House, "홈")
                    .large()
                    .selected(page == Page::Home)
                    .on_click(move |_, _, cx| {
                        to_home.update(cx, |model, cx| model.open(Page::Home, cx));
                    }),
            )
            .child(
                div()
                    .id("servers")
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .gap(size::RAIL_GAP)
                    .py(spill)
                    .my(-spill)
                    .overflow_y_scroll()
                    .children(tiles)
                    .children(made),
            )
            .child(
                icon_button("add-server", IconName::Plus, "서버 추가")
                    .large()
                    .selected(page == Page::AddServer && watching.is_none())
                    .on_click(move |_, _, cx| {
                        to_add.update(cx, |model, cx| model.open(Page::AddServer, cx));
                    }),
            )
            .child(div().flex_1())
            .child(downloads::button(self, cx))
            .child(
                icon_button("app-settings", IconName::Settings, app_settings)
                    .large()
                    .dot(new_version.then_some(Dot::New))
                    .selected(page == Page::AppSettings)
                    .on_click(move |_, _, cx| {
                        to_settings.update(cx, |model, cx| model.open(Page::AppSettings, cx));
                    }),
            )
    }
}

/// What `--demo many-rail-*` does once the tile has its place.
fn demo_of_rail(
    read: &AppModel,
    model: &Entity<AppModel>,
    id: &str,
    menu: impl Fn(MenuAt, &mut Window, &mut App) + 'static,
) -> Option<Open> {
    let demo = read.home_demo().filter(|_| id == home::DEMO_SERVER)?;
    match demo {
        HomeDemo::RailMenu => Some(Rc::new(menu)),
        HomeDemo::RailRename => {
            let (model, of) = (model.clone(), Named::Server(id.to_string()));
            Some(Rc::new(move |at, window, cx| {
                name_beside(&model, of.clone(), at, window, cx);
            }))
        }
        _ => None,
    }
}
