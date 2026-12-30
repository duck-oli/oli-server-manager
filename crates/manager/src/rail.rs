//! The row of servers at the left of the window: home, the servers and their
//! folders, and the buttons below. How they are put in order is in `mcsm_ui::order`.

use std::{collections::HashMap, rc::Rc};

use gpui_kit::{
    AnyElement, App, ClickEvent, Context, Div, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Pixels, StatefulInteractiveElement as _, Styled as _, TestSupportExt as _,
    Window,
    base::{ElementExt as _, Selectable as _},
    div,
};
use mcsm_core::layout::{Group, Item, Layout, LayoutChange};
use mcsm_ui::{
    Dot, Glide, Held, IconName, MenuAt, Mini, Open, Rise as _, RowState, ServerRow, Side,
    coming_or_going, folder, folder_face, folder_tile, glide, icon_button, menu_area, newcomers,
    rail_mark, row_spill, server_face, server_tile, tile_of,
    tokens::{color, radius, size},
};

use crate::{
    app::{AppModel, HomeDemo, Page, ServerItem},
    downloads,
    pages::home,
    server_menu::{Named, Rename, Undone, group_menu, name_beside, server_menu},
    shell::{Shell, letter, state_word},
};

/// The folder that `--demo many-*` shows the menu and the like of.
const DEMO_FOLDER: &str = "group-past";
const DEMO_OPEN_FOLDER: &str = "group-mods";

/// What the rail keeps between two frames.
#[derive(Default)]
pub(crate) struct RailState {
    row: RowState,
    demo_shown: bool,
    /// How much there is of each server, of which a new one fades in.
    came: HashMap<String, f32>,
}

/// What is shown of a server, both on its tile and on that of its folder.
struct Shown {
    letter: String,
    color: gpui_kit::Rgba,
    image: Option<std::sync::Arc<gpui_kit::Image>>,
    dot: Dot,
    word: &'static str,
}

fn shown(model: &AppModel, ix: usize, item: &ServerItem) -> Shown {
    let (word, dot) = state_word(model.status(item).as_ref());
    let color = item
        .view()
        .map_or(ix, |view| usize::from(view.config.color));
    Shown {
        letter: letter(item),
        color: color::SERVER_TILES[color % color::SERVER_TILES.len()],
        image: item.icon.clone(),
        dot,
        word,
    }
}

fn find<'a>(model: &'a AppModel, id: &str) -> Option<(usize, &'a ServerItem)> {
    let mut servers = model.servers().iter().enumerate();
    servers.find(|(_, item)| item.id == id)
}

fn mini(model: &AppModel, id: &str) -> Option<Mini> {
    let (ix, item) = find(model, id)?;
    let shown = shown(model, ix, item);
    Some(Mini {
        letter: shown.letter.into(),
        color: shown.color,
        image: shown.image,
    })
}

impl Shell {
    pub(crate) fn rail(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        self.forget_what_is_gone(cx);
        let layout = self.model.read(cx).layout().clone();
        let jobs = self.model.read(cx).making();
        let jobs: Vec<_> = jobs.map(|job| format!("job-{}", job.id)).collect();
        self.rail.row.forget(&layout, &jobs);
        let mark = rail_mark(self.marked(&layout, cx));
        let servers = layout.servers().into_iter().map(str::to_string);
        let listed = servers.chain(jobs.iter().cloned());
        let loaded = if self.model.read(cx).loaded() {
            "all"
        } else {
            ""
        };
        self.rail.came = newcomers("rail-came", loaded, listed, window, cx);
        let tiles: Vec<AnyElement> = layout
            .items
            .iter()
            .filter_map(|item| match item {
                Item::Server(id) => self.server_row(id, false, &mark, cx),
                Item::Group(group) => Some(self.folder_block(group, &mark, window, cx)),
            })
            .collect();
        let made = self.made(&mark, cx);

        let model = self.model.read(cx);
        let page = model.page();
        let watching = model.watching().map(|job| job.id);
        let button = match page {
            Page::Home => Some("home"),
            Page::AddServer if watching.is_none() => Some("add-server"),
            Page::AppSettings => Some("app-settings"),
            _ => None,
        };
        let ground = glide("rail-ground", button).rounded(radius::SERVER);
        let to_home = self.model.clone();
        let to_add = self.model.clone();
        let to_settings = self.model.clone();
        let new_version = model.has_update();
        let app_settings = if new_version {
            "구동기 설정, 새 버전 있음"
        } else {
            "구동기 설정"
        };
        let spill = row_spill();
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
                div().flex_none().mb(size::RAIL_HOME_BELOW - spill).child(
                    icon_button("home", IconName::House, "홈")
                        .large()
                        .selected(page == Page::Home)
                        .mark(&ground)
                        .on_click(move |_, _, cx| {
                            to_home.update(cx, |model, cx| model.open(Page::Home, cx));
                        }),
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
                    .track_scroll(&self.rail.row.scroll)
                    .relative()
                    .child(mark)
                    .children(tiles)
                    .children(made),
            )
            .child(
                div().flex_none().mt(size::RAIL_ADD_ABOVE - spill).child(
                    icon_button("add-server", IconName::Plus, "서버 추가")
                        .large()
                        .selected(page == Page::AddServer && watching.is_none())
                        .mark(&ground)
                        .on_click(move |_, _, cx| {
                            to_add.update(cx, |model, cx| model.open(Page::AddServer, cx));
                        }),
                ),
            )
            .child(div().flex_1().min_h(size::RAIL_FOOT_GAP))
            .child(downloads::button(self, cx))
            .child(
                div().flex_none().mt(size::RAIL_FOOT_GAP).child(
                    icon_button("app-settings", IconName::Settings, app_settings)
                        .large()
                        .dot(new_version.then_some(Dot::New))
                        .selected(page == Page::AppSettings)
                        .mark(&ground)
                        .on_click(move |_, _, cx| {
                            to_settings.update(cx, |model, cx| model.press_app_settings(cx));
                        }),
                ),
            )
            .children(self.drag_layer(cx))
    }

    /// The servers that are being made come after those that are listed, which
    /// is where they will be. They are not dragged.
    fn made(&mut self, mark: &Glide, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let jobs: Vec<_> = self
            .model
            .read(cx)
            .making()
            .map(|job| (job.id, job.title.clone()))
            .collect();
        jobs.into_iter()
            .enumerate()
            .map(|(ix, (id, title))| {
                let key = format!("job-{id}");
                let focus = self.rail.row.focus_of(&key, cx);
                let model = self.model.read(cx);
                let color = (model.servers().len() + ix) % color::SERVER_TILES.len();
                let doing = if model.add_form().read(cx).adds_folder(id) {
                    "추가하는 중"
                } else {
                    "만드는 중"
                };
                let chosen = model.watching().is_some_and(|job| job.id == id);
                let watched = self.model.clone();
                let tile = server_tile(
                    key.clone(),
                    title.chars().take(1).collect::<String>(),
                    color::SERVER_TILES[color],
                    Dot::Wait,
                    chosen,
                    format!("{title}, {doing}"),
                )
                .mark(mark)
                .track_focus(&focus)
                .on_click(move |_, _, cx| {
                    watched.update(cx, |model, cx| model.watch_job(id, cx));
                });
                let came = self.rail.came.get(&key).copied().unwrap_or(1.);
                div()
                    .flex_none()
                    .risen(came, Pixels::ZERO)
                    .on_prepaint(self.rail.row.drawn_at(&key))
                    .child(tile)
                    .into_any_element()
            })
            .collect()
    }

    fn server_row(
        &mut self,
        id: &str,
        in_folder: bool,
        mark: &Glide,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let focus = self.rail.row.focus_of(id, cx);
        let (dragged, quiet) = self.rail.row.dragging(id);
        let ask_first = Shell::asks_first(cx);
        let model = self.model.read(cx);
        let (ix, item) = find(model, id)?;
        let shown = shown(model, ix, item);
        let chosen =
            model.page().of_a_server() && model.selected().is_some_and(|item| item.id == id);
        let chosen_model = self.model.clone();
        let pressed = id.to_string();
        let tile = server_tile(
            format!("server-{id}"),
            shown.letter,
            shown.color,
            shown.dot,
            chosen,
            format!("{}, {}", item.name, shown.word),
        )
        .image(shown.image)
        .in_folder(in_folder)
        .dragged(dragged)
        .quiet(quiet)
        .mark(mark)
        .track_focus(&focus)
        .on_click(cx.listener(move |shell, event: &ClickEvent, _, cx| {
            if shell.rail.row.ends_a_drag(event) {
                return;
            }
            chosen_model.update(cx, |model, cx| model.select(&pressed, cx));
        }));
        let menu = || {
            let (model, id) = (self.model.clone(), id.to_string());
            let ask_first = ask_first.clone();
            move |at: MenuAt, window: &mut Window, cx: &mut App| {
                let ask_first = ask_first.clone();
                server_menu(&model, &id, at, Rename::Beside, ask_first, window, cx);
            }
        };
        let demo = demo_of_server(model, &self.model, id, menu());
        let area = menu_area(format!("rail-area-{id}"), Side::Beside, tile, menu())
            .scrolls(&self.rail.row.scroll)
            .demo(demo);
        let came = self.rail.came.get(id).copied().unwrap_or(1.);
        Some(
            self.held_row(Held::Server(id.to_string()), area, cx)
                .risen(came, Pixels::ZERO)
                .into_any_element(),
        )
    }

    /// The tile that has the mark: that of the server that is looked at, or of
    /// the closed folder it is in, or of the one that is being made.
    fn marked(&self, layout: &Layout, cx: &App) -> Option<gpui_kit::SharedString> {
        let model = self.model.read(cx);
        if let Some(job) = model.watching() {
            return Some(format!("job-{}", job.id).into());
        }
        let chosen = model.selected().filter(|_| model.page().of_a_server())?;
        Some(tile_of(layout, &chosen.id).to_string().into())
    }

    /// The row of a folder's tile, and of its servers if it is open.
    fn folder_block(
        &mut self,
        group: &Group,
        mark: &Glide,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = group.id.as_str();
        let focus = self.rail.row.focus_of(id, cx);
        let (dragged, quiet) = self.rail.row.dragging(id);
        let model = self.model.read(cx);
        let states = group.servers.iter().filter_map(|id| {
            let (_, item) = find(model, id)?;
            model.status(item)
        });
        let running = states
            .filter(|state| {
                matches!(
                    state,
                    mcsm_core::run::RunState::Running { .. }
                        | mcsm_core::run::RunState::Left { .. }
                )
            })
            .count();
        let name = format!(
            "{} 폴더, 서버 {}개, 켜짐 {running}",
            group.name,
            group.servers.len()
        );
        let hides_chosen = !group.open
            && model.page().of_a_server()
            && model
                .selected()
                .is_some_and(|item| group.servers.contains(&item.id));
        let minis = group.servers.iter().take(4);
        let minis = minis.filter_map(|id| mini(model, id)).collect();
        let (toggled, open) = (id.to_string(), group.open);
        let tile = folder_tile(
            format!("folder-{id}"),
            name,
            group.name.clone(),
            group.open,
            minis,
        )
        .chosen(hides_chosen)
        .dragged(dragged)
        .quiet(quiet)
        .mark(mark)
        .track_focus(&focus)
        .on_click(cx.listener(move |shell, event: &ClickEvent, _, cx| {
            shell.press_folder(&toggled, open, event, cx);
        }));
        let menu = || {
            let (model, id) = (self.model.clone(), id.to_string());
            let shell = cx.entity().downgrade();
            let undone: Undone = Rc::new(move |gone, window, cx| {
                let _ = shell.update(cx, |shell, cx| shell.hand_focus_on(gone, window, cx));
            });
            move |at: MenuAt, window: &mut Window, cx: &mut App| {
                let undone = undone.clone();
                group_menu(&model, &id, at, Rename::Beside, undone, window, cx);
            }
        };
        let demo = demo_of_folder(model, &self.model, id);
        let area = menu_area(format!("rail-area-{id}"), Side::Beside, tile, menu())
            .scrolls(&self.rail.row.scroll)
            .demo(demo);
        let head = self.held_row(Held::Folder(id.to_string()), area, cx);
        let opened = format!("folder-opened-{id}");
        let opened = coming_or_going(opened, group.open, window, cx);
        let servers: Vec<_> = group
            .servers
            .iter()
            .filter(|_| group.open || opened > 0.)
            .filter_map(|id| self.server_row(id, true, mark, cx))
            .collect();
        self.folder_box(group, opened, head, servers)
    }
}

impl ServerRow for Shell {
    fn row(&self) -> &RowState {
        &self.rail.row
    }

    fn row_mut(&mut self) -> &mut RowState {
        &mut self.rail.row
    }

    fn layout<'a>(&self, cx: &'a App) -> &'a Layout {
        self.model.read(cx).layout()
    }

    fn change_layout(&mut self, change: LayoutChange, cx: &mut Context<Self>) {
        self.model
            .update(cx, |model, cx| model.change_layout(change, cx));
    }

    fn ghost(&self, held: &Held, cx: &App) -> Option<Div> {
        let model = self.model.read(cx);
        match held {
            Held::Server(id) => {
                let (ix, item) = find(model, id)?;
                let shown = shown(model, ix, item);
                Some(server_face(
                    shown.letter,
                    shown.color,
                    shown.image,
                    shown.dot,
                ))
            }
            Held::Folder(id) => {
                let group = folder(model.layout(), id)?;
                let minis = group.servers.iter().take(4);
                let minis = minis.filter_map(|id| mini(model, id)).collect();
                Some(folder_face(group.open, minis))
            }
        }
    }

    /// What `--demo many-drag-*` and `many-rail-folder` do once the row has its
    /// places.
    fn placed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.rail.demo_shown {
            return;
        }
        let row = &mut self.rail.row;
        let shown = match self.model.read(cx).home_demo() {
            Some(HomeDemo::DragBar) => row.show_drag("s3", "s0", false),
            Some(HomeDemo::DragFolder) => row.show_drag("s3", "s1", true),
            Some(HomeDemo::FolderOpen) => row.show_folder(DEMO_OPEN_FOLDER),
            _ => return,
        };
        if shown {
            self.rail.demo_shown = true;
            cx.notify();
            window.defer(cx, |window, _| window.refresh());
        }
    }
}

/// What `--demo many-rail-*` does once the tile of a server has its place.
fn demo_of_server(
    read: &AppModel,
    model: &Entity<AppModel>,
    id: &str,
    menu: impl Fn(MenuAt, &mut Window, &mut App) + 'static,
) -> Option<Open> {
    let demo = read.home_demo().filter(|_| id == home::DEMO_SERVER)?;
    match demo {
        HomeDemo::RailMenu => Some(Rc::new(menu)),
        HomeDemo::RailRename => Some(rename_beside(model, Named::Server(id.to_string()))),
        _ => None,
    }
}

/// And that of a folder.
fn demo_of_folder(read: &AppModel, model: &Entity<AppModel>, id: &str) -> Option<Open> {
    read.home_demo()
        .filter(|demo| *demo == HomeDemo::FolderRename && id == DEMO_FOLDER)?;
    Some(rename_beside(model, Named::Folder(id.to_string())))
}

fn rename_beside(model: &Entity<AppModel>, of: Named) -> Open {
    let model = model.clone();
    Rc::new(move |at, window, cx| name_beside(&model, of.clone(), at, window, cx))
}
