//! The row of servers at the left of the window: home, the servers and their
//! folders, and the buttons below. Servers and folders are put in order by
//! dragging them, or with Alt and the arrows.
//!
//! Dragging is done here rather than with `on_drag`, which begins at two
//! pixels and would make a press of a shaky hand move a server.

use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    rc::Rc,
    time::Duration,
};

use gpui_kit::{
    AnyElement, App, Bounds, ClickEvent, ContentMask, Context, DispatchPhase, Div, Entity,
    FocusHandle, InteractiveElement as _, IntoElement, KeyDownEvent, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, ParentElement as _, Pixels, Point, ScrollEvent, ScrollHandle,
    StatefulInteractiveElement as _, Styled as _, Subscription, Task, TestSupportExt as _, Window,
    anchored,
    base::{ElementExt as _, Selectable as _},
    canvas,
    component::WindowExt as _,
    deferred, div, fill, outline, point,
    prelude::FluentBuilder as _,
    px, size as extent,
};
use mcsm_core::layout::{Group, Item, Layout, LayoutChange};
use mcsm_ui::{
    Dot, Glide, IconName, MenuAt, Mini, Open, Rise as _, Side, coming_or_going, folder_face,
    folder_tile, glide, icon_button, menu_area, mix, newcomers, rail_mark, reveal, server_face,
    server_tile,
    tokens::{self, color, radius, size},
};

mod aim;

use crate::{
    app::{AppModel, HomeDemo, Page, ServerItem},
    downloads,
    pages::home,
    server_menu::{Named, Rename, group_menu, name_beside, server_menu},
    shell::{Shell, letter, state_word},
};
use aim::{Aimed, Mark, aim, blocks, dropped, mark, one_step, square};

/// How often the row moves on while the mouse holds something near its end.
const SCROLL_EVERY: Duration = Duration::from_millis(16);
/// The folder that `--demo many-*` shows the menu and the like of.
const DEMO_FOLDER: &str = "group-past";
const DEMO_OPEN_FOLDER: &str = "group-mods";

/// What the row keeps between two frames.
#[derive(Default)]
pub(crate) struct RailState {
    scroll: ScrollHandle,
    drawn: Rc<RefCell<Drawn>>,
    /// Kept by id, so that the focus stays on a tile that goes into a folder.
    focus: HashMap<String, FocusHandle>,
    press: Option<Press>,
    /// Set from the moment a press becomes a drag until it is let go: that
    /// release presses nothing.
    dragged: bool,
    /// The tile to bring into view once it is drawn.
    reveal: Option<String>,
    /// The tile the keyboard was on when the row was last drawn.
    reached: Option<String>,
    scrolling: Option<Task<()>>,
    demo_shown: bool,
    /// How much there is of each server, of which a new one fades in.
    came: HashMap<String, f32>,
}

/// Where things were drawn last.
#[derive(Default)]
struct Drawn {
    rail: Bounds<Pixels>,
    /// The rows of the tiles, by the id of the server or folder.
    rows: HashMap<String, Bounds<Pixels>>,
    /// An open folder with all that is in it.
    folders: HashMap<String, Bounds<Pixels>>,
}

/// What the left button holds.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Held {
    Server(String),
    Folder(String),
}

impl Held {
    fn id(&self) -> &str {
        match self {
            Held::Server(id) | Held::Folder(id) => id,
        }
    }

    fn listed(&self, layout: &Layout) -> bool {
        match self {
            Held::Server(id) => layout.servers().contains(&id.as_str()),
            Held::Folder(id) => folder(layout, id).is_some(),
        }
    }
}

struct Press {
    what: Held,
    from: Point<Pixels>,
    /// Where the mouse is now.
    at: Point<Pixels>,
    stage: Stage,
    /// Takes Escape while it drags.
    escape: Option<Subscription>,
    /// Set by `--demo`: the mouse and the front window leave it as it is.
    pinned: bool,
    /// What the mark showed last.
    aimed: Option<Aimed>,
    /// The row was scrolled since it was aimed.
    scrolled: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Stage {
    Pressed,
    Dragging,
    /// Nothing comes of it, but the button is still down.
    GivenUp,
}

impl RailState {
    /// The mouse moves without the button: it was let go where that was not
    /// heard of, and nothing of the press stays.
    fn let_go_unheard(&mut self, button: Option<MouseButton>) -> bool {
        let held = self.press.as_ref().is_some_and(|press| !press.pinned);
        let unheard = held && button != Some(MouseButton::Left);
        if unheard {
            (self.press, self.dragged, self.scrolling) = (None, false, None);
        }
        unheard
    }

    /// What is kept by id goes with what it is of: a server or folder that is
    /// gone, an install that is done. A server in a closed folder is not drawn,
    /// so it has no place.
    fn forget(&mut self, layout: &Layout, jobs: &[String]) {
        let mut drawn: HashSet<&str> = jobs.iter().map(String::as_str).collect();
        let (mut open, mut hidden) = (HashSet::new(), HashSet::new());
        for item in &layout.items {
            match item {
                Item::Server(id) => {
                    drawn.insert(id);
                }
                Item::Group(group) => {
                    drawn.insert(&group.id);
                    let servers = group.servers.iter().map(String::as_str);
                    if group.open {
                        open.insert(group.id.as_str());
                        drawn.extend(servers);
                    } else {
                        hidden.extend(servers);
                    }
                }
            }
        }
        let listed = |id: &str| drawn.contains(id) || hidden.contains(id);
        self.focus.retain(|id, _| listed(id));
        let mut places = self.drawn.borrow_mut();
        places.rows.retain(|id, _| drawn.contains(id.as_str()));
        places.folders.retain(|id, _| open.contains(id.as_str()));
    }
}

fn folder<'a>(layout: &'a Layout, id: &str) -> Option<&'a Group> {
    layout.items.iter().find_map(|item| match item {
        Item::Group(group) if group.id == id => Some(group),
        _ => None,
    })
}

/// Applies `change` if it changes what is shown now.
fn change_if_it_moves(model: &Entity<AppModel>, change: LayoutChange, cx: &mut App) -> bool {
    let moves = model.read(cx).layout().clone().apply(&change);
    if moves {
        model.update(cx, |model, cx| model.change_layout(change, cx));
    }
    moves
}

/// The most urgent of the states of the servers in a folder. `None` if all of
/// them are off.
fn most_urgent(dots: impl Iterator<Item = Dot>) -> Option<Dot> {
    let urgency = |dot: Dot| match dot {
        Dot::Fail => 3,
        Dot::Wait => 2,
        Dot::Run => 1,
        Dot::Off | Dot::New => 0,
    };
    dots.max_by_key(|dot| urgency(*dot))
        .filter(|dot| urgency(*dot) > 0)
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
        self.rail.forget(&layout, &jobs);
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
        // A list that scrolls cuts at its edges, and the dot of a tile and the
        // marks of the focus and of a drag reach past the tile: the list gets
        // that much room and gives it back to the rail.
        let spill = size::SERVER_DOT_PAST + size::SERVER_DOT_RING;
        let drawn = self.rail.drawn.clone();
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
            .on_prepaint(move |bounds, _, _| drawn.borrow_mut().rail = bounds)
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
                    .track_scroll(&self.rail.scroll)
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
                let focus = self.focus_of(&key, cx);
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
                let drawn = self.rail.drawn.clone();
                let came = self.rail.came.get(&key).copied().unwrap_or(1.);
                div()
                    .flex_none()
                    .risen(came, Pixels::ZERO)
                    .on_prepaint(move |bounds, _, _| {
                        drawn.borrow_mut().rows.insert(key.clone(), bounds);
                    })
                    .child(tile)
                    .into_any_element()
            })
            .collect()
    }

    /// Whether the thing held by `id` is being dragged, and whether anything is.
    fn dragging(&self, id: &str) -> (bool, bool) {
        let press = self.rail.press.as_ref();
        let press = press.filter(|press| press.stage == Stage::Dragging);
        (
            press.is_some_and(|press| press.what.id() == id),
            press.is_some(),
        )
    }

    fn focus_of(&mut self, id: &str, cx: &mut Context<Self>) -> FocusHandle {
        let focus = self.rail.focus.entry(id.to_string());
        focus.or_insert_with(|| cx.focus_handle()).clone()
    }

    fn server_row(
        &mut self,
        id: &str,
        in_folder: bool,
        mark: &Glide,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let focus = self.focus_of(id, cx);
        let (dragged, quiet) = self.dragging(id);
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
            if shell.ends_a_drag(event) {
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
            .scrolls(&self.rail.scroll)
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
        let closed = layout.items.iter().find_map(|item| match item {
            Item::Group(group) if !group.open && group.servers.contains(&chosen.id) => {
                Some(group.id.clone())
            }
            _ => None,
        });
        Some(closed.unwrap_or_else(|| chosen.id.clone()).into())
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
        let focus = self.focus_of(id, cx);
        let (dragged, quiet) = self.dragging(id);
        let model = self.model.read(cx);
        let states = group.servers.iter().filter_map(|id| {
            let (ix, item) = find(model, id)?;
            Some((model.status(item), shown(model, ix, item).dot))
        });
        let states: Vec<_> = states.collect();
        let running = states
            .iter()
            .filter(|(state, _)| {
                matches!(
                    state,
                    Some(mcsm_core::run::RunState::Running { .. })
                        | Some(mcsm_core::run::RunState::Left { .. })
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
        .dot(most_urgent(states.iter().map(|(_, dot)| *dot)))
        .chosen(hides_chosen)
        .dragged(dragged)
        .quiet(quiet)
        .mark(mark)
        .track_focus(&focus)
        .on_click(cx.listener(move |shell, event: &ClickEvent, _, cx| {
            if shell.ends_a_drag(event) {
                return;
            }
            let change = LayoutChange::Open {
                group: toggled.clone(),
                open: !open,
            };
            change_if_it_moves(&shell.model, change, cx);
        }));
        let menu = || {
            let (model, id) = (self.model.clone(), id.to_string());
            move |at: MenuAt, window: &mut Window, cx: &mut App| {
                group_menu(&model, &id, at, Rename::Beside, window, cx);
            }
        };
        let demo = demo_of_folder(model, &self.model, id);
        let area = menu_area(format!("rail-area-{id}"), Side::Beside, tile, menu())
            .scrolls(&self.rail.scroll)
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
        let inside = div()
            .flex()
            .flex_col()
            .items_center()
            .gap(size::FOLDER_GAP)
            .children(servers);
        let inside = reveal(
            format!("folder-inside-{id}"),
            group.open.then_some(()),
            move |(), _, _| inside,
        )
        .gap(size::FOLDER_GAP);
        let (drawn, id, open) = (self.rail.drawn.clone(), id.to_string(), group.open);
        div()
            .flex()
            .flex_none()
            .flex_col()
            .items_center()
            .w(size::SERVER_TILE + size::FOLDER_PAD * 2.)
            .pt(size::FOLDER_PAD * opened)
            .px(size::FOLDER_PAD)
            .pb(size::FOLDER_PAD_BOTTOM * opened)
            .gap(size::FOLDER_GAP)
            .rounded(radius::FOLDER)
            .when(opened > 0., |this| {
                this.bg(mix(color::RAIL, color::RAISED, opened))
            })
            .on_prepaint(move |bounds, _, _| {
                if open {
                    drawn.borrow_mut().folders.insert(id.clone(), bounds);
                }
            })
            .child(head)
            .child(inside)
            .into_any_element()
    }

    /// A row that the left button takes hold of, and Alt with an arrow moves.
    fn held_row(&self, held: Held, child: impl IntoElement, cx: &mut Context<Self>) -> Div {
        let (drawn, id) = (self.rail.drawn.clone(), held.id().to_string());
        let (taken, moved) = (held.clone(), held);
        div()
            .flex_none()
            .on_prepaint(move |bounds, _, _| {
                drawn.borrow_mut().rows.insert(id.clone(), bounds);
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |shell, event: &MouseDownEvent, _, _| {
                    shell.take_hold(taken.clone(), event.position);
                }),
            )
            .on_key_down(cx.listener(move |shell, event: &KeyDownEvent, _, cx| {
                let held = event.keystroke.modifiers;
                let alt = held.alt && !held.control && !held.shift && !held.platform;
                let up = match event.keystroke.key.as_str() {
                    "up" if alt => true,
                    "down" if alt => false,
                    _ => return,
                };
                cx.stop_propagation();
                shell.step_row(&moved, up, cx);
            }))
            .child(child)
    }

    fn step_row(&mut self, held: &Held, up: bool, cx: &mut Context<Self>) {
        let Some(change) = one_step(self.model.read(cx).layout(), held, up) else {
            return;
        };
        if change_if_it_moves(&self.model, change, cx) {
            self.rail.reveal = Some(held.id().to_string());
        }
    }

    fn take_hold(&mut self, what: Held, at: Point<Pixels>) {
        // A row is as wide as the rail, the tile in it is not.
        let drawn = self.rail.drawn.borrow();
        let on_tile = drawn.rows.get(what.id()).is_some_and(|row| {
            let tile = square(*row);
            at.x >= tile.left() && at.x < tile.right()
        });
        drop(drawn);
        if !on_tile {
            return;
        }
        self.rail.dragged = false;
        self.rail.press = Some(Press {
            what,
            from: at,
            at,
            stage: Stage::Pressed,
            escape: None,
            pinned: false,
            aimed: None,
            scrolled: false,
        });
    }

    /// Whether this click is the release of a drag, which presses nothing.
    fn ends_a_drag(&self, event: &ClickEvent) -> bool {
        self.rail.dragged && matches!(event, ClickEvent::Mouse(_))
    }

    /// A drag of what is not listed any more is over.
    fn forget_what_is_gone(&mut self, cx: &mut Context<Self>) {
        let layout = self.model.read(cx).layout();
        let gone = self.rail.press.as_ref();
        if gone.is_some_and(|press| !press.what.listed(layout)) {
            self.give_up_drag(cx);
        }
    }

    /// Nothing comes of what is held.
    pub(crate) fn give_up_drag(&mut self, cx: &mut Context<Self>) {
        let Some(press) = self.rail.press.as_mut() else {
            return;
        };
        if press.pinned || press.stage == Stage::GivenUp {
            return;
        }
        press.stage = Stage::GivenUp;
        press.escape = None;
        self.rail.scrolling = None;
        cx.notify();
    }

    fn pointer_moved(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        if self.rail.let_go_unheard(event.pressed_button) {
            cx.notify();
            return;
        }
        let Some(press) = self.rail.press.as_mut() else {
            return;
        };
        if press.pinned || press.stage == Stage::GivenUp {
            return;
        }
        press.at = event.position;
        if press.stage == Stage::Pressed {
            let moved = (press.at - press.from).magnitude();
            if moved <= f64::from(f32::from(size::DRAG_START)) {
                return;
            }
            press.stage = Stage::Dragging;
            let shell = cx.entity().downgrade();
            press.escape = Some(cx.intercept_keystrokes(move |event, _, cx| {
                if event.keystroke.key == "escape" {
                    cx.stop_propagation();
                    let _ = shell.update(cx, |shell, cx| shell.give_up_drag(cx));
                }
            }));
            self.rail.dragged = true;
        }
        self.aim_again(cx);
        self.scroll_near_an_end(cx);
        cx.notify();
    }

    fn pointer_released(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(press) = self.rail.press.take() else {
            return;
        };
        self.rail.scrolling = None;
        if self.rail.dragged {
            // The click of this release comes first.
            let shell = cx.entity();
            window.defer(cx, move |_, cx| {
                shell.update(cx, |shell, _| shell.rail.dragged = false);
            });
            cx.notify();
        }
        // A question that came meanwhile is answered first.
        if press.stage != Stage::Dragging || window.has_active_dialog(cx) {
            return;
        }
        let layout = self.model.read(cx).layout();
        let spot = press.aimed.as_ref().and_then(|aimed| aimed.spot(layout));
        // Only what has its mark on the screen is done.
        let Some(spot) = spot.filter(|_| self.mark(&press, cx).is_some()).cloned() else {
            return;
        };
        change_if_it_moves(&self.model, dropped(&press.what, spot), cx);
    }

    /// Looks at what the mouse is over: nothing, far from the row. Only when
    /// the mouse moves or the row is scrolled, not when the list changes.
    fn aim_again(&mut self, cx: &App) {
        let Some(press) = self.rail.press.as_mut() else {
            return;
        };
        if press.stage != Stage::Dragging {
            return;
        }
        let layout = self.model.read(cx).layout();
        let drawn = self.rail.drawn.borrow();
        let spot = (!far(drawn.rail, press.at)).then(|| {
            let blocks = blocks(layout, &drawn, self.rail.scroll.bounds());
            aim(&blocks, &press.what, press.at.y)
        });
        press.aimed = spot.flatten().and_then(|spot| Aimed::new(layout, spot));
        press.scrolled = false;
    }

    /// The mark of what was aimed at, where that is drawn now, if any of it
    /// is within the list. The painting and the drop both go by this.
    fn mark(&self, press: &Press, cx: &App) -> Option<Mark> {
        let layout = self.model.read(cx).layout();
        let spot = press.aimed.as_ref()?.spot(layout)?;
        let drawn = self.rail.drawn.borrow();
        let view = self.rail.scroll.bounds();
        mark(&blocks(layout, &drawn, view), spot).filter(|mark| mark.bounds().intersects(&view))
    }

    /// The next frame aims anew, once the tiles have their new places.
    fn row_scrolled(&mut self) {
        if let Some(press) = self.rail.press.as_mut() {
            press.scrolled = true;
        }
    }

    /// Which way the row has to move for the mouse near one of its ends: 1
    /// towards its beginning, -1 towards its end, or not at all.
    fn pull(&self) -> Option<f32> {
        let press = self.rail.press.as_ref()?;
        if press.stage != Stage::Dragging || far(self.rail.drawn.borrow().rail, press.at) {
            return None;
        }
        let view = self.rail.scroll.bounds();
        if press.at.y < view.top() + size::DRAG_SCROLL_NEAR {
            Some(1.)
        } else if press.at.y > view.bottom() - size::DRAG_SCROLL_NEAR {
            Some(-1.)
        } else {
            None
        }
    }

    fn scroll_near_an_end(&mut self, cx: &mut Context<Self>) {
        if self.pull().is_none() {
            self.rail.scrolling = None;
            return;
        }
        if self.rail.scrolling.is_some() {
            return;
        }
        self.rail.scrolling = Some(cx.spawn(async move |shell, cx| {
            loop {
                cx.background_executor().timer(SCROLL_EVERY).await;
                let on = shell.update(cx, |shell, cx| shell.scroll_on(cx));
                if !on.unwrap_or(false) {
                    break;
                }
            }
        }));
    }

    /// Moves the row on by a step. `false` once there is nothing left to do.
    fn scroll_on(&mut self, cx: &mut Context<Self>) -> bool {
        let moved = self.pull().is_some_and(|way| {
            let step = size::DRAG_SCROLL_STEP * way;
            self.scroll_row_by(step)
        });
        if moved {
            self.row_scrolled();
            cx.notify();
        } else {
            self.rail.scrolling = None;
        }
        moved
    }

    fn scroll_row_by(&self, step: Pixels) -> bool {
        let scroll = &self.rail.scroll;
        let (offset, most) = (scroll.offset(), scroll.max_offset().y);
        let y = (offset.y + step).clamp(-most, px(0.));
        scroll.set_offset(point(offset.x, y));
        y != offset.y
    }

    /// Brings the tile into view that the keyboard reached or moved.
    fn reveal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let focused = window.focused(cx);
        let reached = focused.and_then(|focused| {
            let mut tiles = self.rail.focus.iter();
            tiles.find_map(|(id, focus)| (*focus == focused).then(|| id.clone()))
        });
        if reached != self.rail.reached && window.last_input_was_keyboard() {
            self.rail.reveal = reached.clone();
        }
        self.rail.reached = reached;
        let Some(id) = self.rail.reveal.take() else {
            return;
        };
        let Some(row) = self.rail.drawn.borrow().rows.get(&id).copied() else {
            return;
        };
        let view = self.rail.scroll.bounds();
        // With the room that the marks around the tile take.
        let spill = size::SERVER_DOT_PAST + size::SERVER_DOT_RING;
        let above = view.top() - (row.top() - spill);
        let below = row.bottom() + spill - view.bottom();
        let step = if above > px(0.) {
            above
        } else if below > px(0.) {
            -below
        } else {
            return;
        };
        if self.scroll_row_by(step) {
            window.defer(cx, |window, _| window.refresh());
        }
    }

    /// What lies over the row: what hears the mouse, the marks of a drag and
    /// the copy that follows the mouse.
    fn drag_layer(&mut self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let shell = cx.entity();
        let layer = canvas(
            move |_, window, cx| {
                shell.update(cx, |shell, cx| {
                    shell.reveal(window, cx);
                    shell.stage_demo(window, cx);
                    if shell
                        .rail
                        .press
                        .as_ref()
                        .is_some_and(|press| press.scrolled)
                    {
                        shell.aim_again(cx);
                    }
                });
                shell
            },
            |_, shell, window, _| listen(&shell, window),
        )
        .absolute()
        .size_0()
        .into_any_element();

        let mut layers = vec![layer];
        let press = self.rail.press.as_ref();
        let Some(press) = press.filter(|press| press.stage == Stage::Dragging) else {
            return layers;
        };
        let half = size::SERVER_TILE / 2.;
        let at = point(press.at.x - half, press.at.y - half);
        if let Some(ghost) = self.ghost(&press.what, cx) {
            let ghost = div().opacity(tokens::GHOST_OPACITY).child(ghost);
            layers.push(deferred(anchored().position(at).child(ghost)).into_any_element());
        }
        // Over the copy, which would hide the mark it stands on.
        let shell = cx.entity();
        let marks = canvas(
            move |_, _, cx| {
                let shell = shell.read(cx);
                let press = shell.rail.press.as_ref();
                let mark = press.and_then(|press| shell.mark(press, cx));
                (mark, shell.rail.scroll.bounds())
            },
            |_, (mark, view), window, _| {
                // Cut where the list ends above and below, but not at its sides.
                let wide = window.viewport_size().width;
                let shown = extent(wide, view.size.height);
                let bounds = Bounds::new(point(px(0.), view.top()), shown);
                window.with_content_mask(Some(ContentMask { bounds }), |window| {
                    paint_mark(mark, window)
                });
            },
        )
        .absolute()
        .size_0();
        layers.push(deferred(marks).with_priority(1).into_any_element());
        layers
    }

    /// The copy of what is dragged.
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
                let dots = group.servers.iter().filter_map(|id| {
                    let (ix, item) = find(model, id)?;
                    Some(shown(model, ix, item).dot)
                });
                let minis = group.servers.iter().take(4);
                let minis = minis.filter_map(|id| mini(model, id)).collect();
                Some(folder_face(group.open, minis, most_urgent(dots)))
            }
        }
    }

    /// What `--demo many-drag-*` and `many-rail-folder` do once the row has its
    /// places.
    fn stage_demo(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.rail.demo_shown {
            return;
        }
        let (held, over) = match self.model.read(cx).home_demo() {
            Some(HomeDemo::DragBar) => ("s3", "s0"),
            Some(HomeDemo::DragFolder) => ("s3", "s1"),
            Some(HomeDemo::FolderOpen) => ("", DEMO_OPEN_FOLDER),
            _ => return,
        };
        let drawn = self.rail.drawn.borrow();
        if held.is_empty() {
            let Some(folder) = drawn.folders.get(over).copied() else {
                return;
            };
            drop(drawn);
            let top = self.rail.scroll.bounds().top();
            self.rail.demo_shown = true;
            self.scroll_row_by(top - folder.top());
        } else {
            let (Some(from), Some(to)) = (drawn.rows.get(held), drawn.rows.get(over)) else {
                return;
            };
            let (from, to) = (from.center(), square(*to));
            drop(drawn);
            // To the right of the middle, so that the mark shows beside the copy.
            let across = to.center().x + size::SERVER_TILE / 2.;
            let down = match self.model.read(cx).home_demo() {
                Some(HomeDemo::DragFolder) => to.center().y,
                _ => to.bottom() - size::DROP_BAR_BELOW,
            };
            self.rail.demo_shown = true;
            self.rail.press = Some(Press {
                what: Held::Server(held.to_string()),
                from,
                at: point(across, down),
                stage: Stage::Dragging,
                escape: None,
                pinned: true,
                aimed: None,
                scrolled: true,
            });
        }
        cx.notify();
        window.defer(cx, |window, _| window.refresh());
    }
}

/// Whether the mouse is so far from the row that a drop there is none.
fn far(rail: Bounds<Pixels>, at: Point<Pixels>) -> bool {
    let across = (rail.left() - at.x).max(at.x - rail.right());
    let down = (rail.top() - at.y).max(at.y - rail.bottom());
    across.max(down) > size::DRAG_GIVE_UP
}

/// The mouse is heard wherever it is, for as long as the frame stands.
fn listen(shell: &Entity<Shell>, window: &mut Window) {
    let moved = shell.clone();
    window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
        if phase == DispatchPhase::Capture {
            moved.update(cx, |shell, cx| shell.pointer_moved(event, cx));
        }
    });
    let released = shell.clone();
    window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
        if phase == DispatchPhase::Capture && event.button == MouseButton::Left {
            released.update(cx, |shell, cx| shell.pointer_released(window, cx));
        }
    });
    let scrolled = shell.clone();
    window.on_mouse_event(move |_: &ScrollEvent, phase, _, cx| {
        if phase == DispatchPhase::Capture {
            scrolled.update(cx, |shell, _| shell.row_scrolled());
        }
    });
    let other = shell.clone();
    window.on_mouse_event(move |event: &MouseDownEvent, phase, _, cx| {
        if phase == DispatchPhase::Capture && event.button != MouseButton::Left {
            other.update(cx, |shell, cx| shell.give_up_drag(cx));
        }
    });
}

fn paint_mark(mark: Option<Mark>, window: &mut Window) {
    let Some(mark) = mark else {
        return;
    };
    let shown = mark.bounds();
    match mark {
        Mark::Bar(_) => {
            window.paint_quad(fill(shown, color::BAR).corner_radii(radius::DROP_BAR));
        }
        Mark::Around(_) => {
            let outside = size::DROP_GAP + size::DROP_LINE;
            let line = outline(shown, color::BAR, gpui_kit::BorderStyle::Solid)
                .border_widths(size::DROP_LINE)
                .corner_radii(radius::SERVER + outside);
            window.paint_quad(line);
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

#[cfg(test)]
mod tests {
    use gpui_kit::TestAppContext;

    use super::*;

    #[test]
    fn a_release_that_was_not_heard_is_noticed_also_after_a_drag_was_given_up() {
        let mut rail = RailState {
            press: Some(Press {
                what: Held::Server("a".to_string()),
                from: Point::default(),
                at: Point::default(),
                stage: Stage::GivenUp,
                escape: None,
                pinned: false,
                aimed: None,
                scrolled: false,
            }),
            dragged: true,
            ..RailState::default()
        };
        assert!(!rail.let_go_unheard(Some(MouseButton::Left)));
        assert!(rail.press.is_some());
        assert!(rail.let_go_unheard(None));
        assert!(rail.press.is_none() && !rail.dragged);
    }

    #[gpui_kit::test]
    fn what_is_kept_by_id_goes_with_what_it_is_of(cx: &mut TestAppContext) {
        let group = |id: &str, open, server: &str| {
            Item::Group(Group {
                id: id.to_string(),
                name: id.to_string(),
                open,
                servers: vec![server.to_string()],
            })
        };
        let layout = Layout {
            items: vec![
                Item::Server("a".to_string()),
                group("open", true, "b"),
                group("closed", false, "c"),
            ],
        };
        let all = ["a", "b", "c", "open", "closed", "job-1", "job-2", "gone"];
        let mut rail = RailState::default();
        for id in all {
            let focus = cx.update(|cx| cx.focus_handle());
            rail.focus.insert(id.to_string(), focus);
            let mut drawn = rail.drawn.borrow_mut();
            drawn.rows.insert(id.to_string(), Bounds::default());
            drawn.folders.insert(id.to_string(), Bounds::default());
        }
        rail.forget(&layout, &["job-1".to_string()]);

        let sorted = |ids: Vec<&String>| {
            let mut ids: Vec<_> = ids.into_iter().map(String::as_str).collect();
            ids.sort_unstable();
            ids.join(" ")
        };
        assert_eq!(
            sorted(rail.focus.keys().collect()),
            "a b c closed job-1 open"
        );
        // Of a closed folder only itself is drawn.
        let drawn = rail.drawn.borrow();
        assert_eq!(sorted(drawn.rows.keys().collect()), "a b closed job-1 open");
        assert_eq!(sorted(drawn.folders.keys().collect()), "open");
    }
}
