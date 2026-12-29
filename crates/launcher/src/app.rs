//! The window of the launcher, as `docs/design/launcher.html` frames it: the rail
//! with home, the servers of the managers and the button for a link, and the
//! downloads and settings at its foot. Home is empty so far. The pages of a
//! server, of the downloads and of the settings come in Task 10, which gives the
//! tiles and the two buttons at the foot something to do.

use std::{rc::Rc, sync::Arc};

use gpui_kit::{
    AnyWindowHandle, App, AppContext as _, Bounds, Context, ElementId, Entity,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, Rgba, Role, ScrollHandle,
    SharedString, StatefulInteractiveElement as _, Styled as _, Subscription, Task,
    TestSupportExt as _, Window, base::Selectable as _, div, prelude::FluentBuilder as _, size,
};
use mcsm_link::{Invite, State, Who};
use mcsm_ui::{
    BtnStyle, Dot, IconName, InputState, Surface, WindowButtons, button, card, dialog,
    fields::InputEvent,
    icon_button, server_tile, text_input,
    title_bar::TitleActions,
    title_bar_with_actions, toast,
    tokens::{StyledText as _, color, radius, size as sizes, text},
    window_options,
};

use crate::{
    Error,
    backend::{Backend, Manager, Reach, Server},
    one::Taken,
    paths::APP_NAME,
};

const NO_SERVER: &str = "아직 서버가 없습니다";
const CONNECTING: &str = "연결하는 중입니다";
const AWAY: &str = "서버 주인의 구동기가 꺼져 있거나 인터넷이 안 됩니다";
const REFUSED: &str = "이 링크는 더 쓸 수 없습니다. 새 링크를 받으세요";
const OLD_LAUNCHER: &str = "런처를 업데이트해 주세요";
const OLD_MANAGER: &str = "서버 주인이 구동기를 업데이트해야 합니다";
const NOT_A_LINK: &str = "초대 링크가 아닙니다";
const SET_ASIDE: &str =
    "저장해 둔 서버 목록을 읽지 못해 따로 두었습니다. 초대 링크를 다시 넣어 주세요.";
const TOO_MANY: &str = "서버를 더 추가할 수 없습니다";
const NOT_ADDED: &str = "저장하지 못했습니다. 디스크의 남은 공간을 확인해 주세요.";

/// What the window shows, and what it asks of the managers.
pub struct Launcher {
    backend: Arc<dyn Backend>,
    /// As the backend showed it last.
    managers: Vec<Manager>,
    window: Option<AnyWindowHandle>,
    scroll: ScrollHandle,
    _watching: Task<()>,
}

impl Launcher {
    pub fn new(backend: Arc<dyn Backend>, cx: &mut Context<Self>) -> Launcher {
        let mut list = backend.managers();
        let managers = list.borrow_and_update().clone();
        let watching = cx.spawn(async move |this, cx| {
            while list.changed().await.is_ok() {
                // Copied and let go: the backend writes to it from its own threads.
                let now = list.borrow_and_update().clone();
                let shown = this.update(cx, |this, cx| {
                    this.managers = now;
                    cx.notify();
                });
                if shown.is_err() {
                    break;
                }
            }
        });
        Launcher {
            backend,
            managers,
            window: None,
            scroll: ScrollHandle::new(),
            _watching: watching,
        }
    }

    pub fn window(&self) -> Option<AnyWindowHandle> {
        self.window
    }

    /// Adds the manager of a link, however it came.
    pub fn add(&mut self, invite: Invite, cx: &mut Context<Self>) {
        self.add_for(invite, None, cx);
    }

    /// Adds the manager of a link that a second start handed over, and answers it.
    pub fn take(&mut self, invite: Invite, taken: Taken, cx: &mut Context<Self>) {
        self.add_for(invite, Some(taken), cx);
    }

    fn add_for(&mut self, invite: Invite, taken: Option<Taken>, cx: &mut Context<Self>) {
        let backend = self.backend.clone();
        cx.spawn(async move |this, cx| {
            let added = backend.add(invite).await;
            if let Some(taken) = taken {
                match &added {
                    Ok(()) => taken.answer(),
                    // One that came while closing is not answered: the second
                    // start then tries again.
                    Err(Error::Closed) => {}
                    // The user reads why in this window.
                    Err(_) => taken.refuse(),
                }
            }
            let Err(error) = added else {
                return;
            };
            let said = match error {
                Error::Closed => return,
                Error::TooMany => TOO_MANY,
                _ => NOT_ADDED,
            };
            tracing::warn!("a manager was not added");
            let _ = this.update(cx, |this, cx| {
                if let Some(window) = this.window {
                    let _ = window.update(cx, |_, window, cx| toast(said).show(window, cx));
                }
            });
        })
        .detach();
    }

    /// Brings the window to the front.
    pub fn show(&mut self, cx: &mut Context<Self>) {
        if let Some(window) = self.window {
            let _ = window.update(cx, |_, window, _| window.activate_window());
            cx.activate(true);
        }
    }

    /// The window of [+]: a field for a link.
    fn ask_link(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("초대 링크"));
        let form = cx.new(|cx| AddLink {
            _typed: cx.subscribe(&input, AddLink::typed),
            input: input.clone(),
            wrong: false,
        });
        let (body, state, answered) = (form.clone(), input.clone(), form);
        let launcher = cx.entity();
        dialog("링크로 추가")
            .body(move |_, _| body.clone())
            .checked_action(
                move |cx| ("추가".into(), !state.read(cx).value().trim().is_empty()),
                BtnStyle::Primary,
                move |window, cx| {
                    let typed = answered.read(cx).input.read(cx).value();
                    let Some(invite) = Invite::read(&typed) else {
                        answered.update(cx, |form, cx| {
                            form.wrong = true;
                            cx.notify();
                            // Back to the field, to be typed anew.
                            form.input.update(cx, |input, cx| input.focus(window, cx));
                        });
                        return false;
                    };
                    launcher.update(cx, |launcher, cx| launcher.add(invite, cx));
                    true
                },
            )
            .open(window, cx);
        input.update(cx, |input, cx| input.focus(window, cx));
    }

    fn rail(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let servers: Vec<(usize, &Server)> = self
            .managers
            .iter()
            .enumerate()
            .flat_map(|(at, manager)| manager.servers.iter().map(move |server| (at, server)))
            .collect();
        let tiles = servers
            .iter()
            .enumerate()
            .map(|(number, (manager, server))| {
                let (dot, word) = state_of(server);
                let letter = server.name.chars().next().unwrap_or(' ').to_string();
                server_tile(
                    SharedString::from(format!("server-{manager}-{}", server.id)),
                    letter,
                    tile_colour(number, server),
                    dot,
                    false,
                    SharedString::from(format!("{}, {word}", server.name)),
                )
            });
        // The dot past the lower corner of a tile is not to be cut off.
        let spill = sizes::SERVER_DOT_PAST + sizes::SERVER_DOT_RING;
        div()
            .w(sizes::RAIL)
            .h_full()
            .flex_none()
            .flex()
            .flex_col()
            .items_center()
            .pt(sizes::RAIL_PAD_TOP)
            .pb(sizes::RAIL_PAD_BOTTOM)
            .child(
                div().flex_none().mb(sizes::RAIL_HOME_BELOW - spill).child(
                    icon_button("home", IconName::House, "홈")
                        .large()
                        // The one page there is so far.
                        .selected(true),
                ),
            )
            .child(
                div()
                    .id("servers")
                    .w(sizes::RAIL)
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(sizes::RAIL_GAP)
                    .py(spill)
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .children(tiles),
            )
            .child(
                div().flex_none().mt(sizes::RAIL_ADD_ABOVE - spill).child(
                    icon_button("add-server", IconName::Plus, "링크로 추가")
                        .large()
                        .on_click(cx.listener(|this, _, window, cx| this.ask_link(window, cx))),
                ),
            )
            .child(div().flex_1().min_h(sizes::RAIL_FOOT_GAP))
            .child(icon_button("downloads", IconName::Download, "다운로드").large())
            .child(
                div()
                    .flex_none()
                    .mt(sizes::RAIL_FOOT_GAP)
                    .child(icon_button("settings", IconName::Settings, "설정").large()),
            )
    }

    fn home(&self, cx: &mut Context<Self>) -> impl IntoElement {
        // What stands in the middle while there is no server to show.
        let empty = self.managers.iter().all(|one| one.servers.is_empty());
        let (said, offers) = no_server(&self.managers);
        div()
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .flex_col()
            .gap(sizes::CARD_GAP)
            .bg(color::MAIN)
            .rounded_tl(radius::NAV)
            .pt(sizes::PAGE_PAD_TOP)
            .px(sizes::PAGE_PAD_X)
            .pb(sizes::PAGE_PAD_BOTTOM)
            .when(self.backend.list_set_aside(), |this| {
                this.child(warning("set-aside", SET_ASIDE))
            })
            .when(self.managers.iter().any(|one| one.unsaved), |this| {
                this.child(warning("unsaved", NOT_ADDED))
            })
            .when(!empty, |this| {
                this.child(
                    div()
                        .flex_none()
                        .text(text::TITLE)
                        .child(line("home-title", "서버")),
                )
            })
            .when(empty, |this| {
                this.child(
                    div()
                        .flex_1()
                        .flex()
                        .flex_col()
                        .items_center()
                        .justify_center()
                        .gap(sizes::DIALOG_PAD)
                        .child(div().text(text::SERVER_NAME).child(line("empty", said)))
                        .when(offers, |this| {
                            this.child(
                                button("home-add", "링크로 추가", BtnStyle::Primary)
                                    .icon(IconName::Plus)
                                    .on_click(
                                        cx.listener(|this, _, window, cx| {
                                            this.ask_link(window, cx)
                                        }),
                                    ),
                            )
                        }),
                )
            })
    }
}

impl Render for Launcher {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let actions = TitleActions {
            close: Rc::new(|window, _| window.remove_window()),
            restore: None,
        };
        let bar =
            title_bar_with_actions(APP_NAME.into(), WindowButtons::NoMaximize, window, actions);
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(color::RAIL)
            .text(text::BODY)
            .text_color(color::TEXT)
            .child(bar)
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .child(self.rail(cx))
                    .child(self.home(cx)),
            )
    }
}

/// The field of the window for a link, and what is wrong with what was given.
struct AddLink {
    input: Entity<InputState>,
    wrong: bool,
    _typed: Subscription,
}

impl AddLink {
    fn typed(&mut self, _: Entity<InputState>, event: &InputEvent, cx: &mut Context<Self>) {
        if matches!(event, InputEvent::Change) {
            self.wrong = false;
            cx.notify();
        }
    }
}

impl Render for AddLink {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let input = text_input(&self.input, "초대 링크", Surface::Card).mono();
        match self.wrong {
            true => input.invalid(NOT_A_LINK),
            false => input,
        }
    }
}

/// What home says while no server is known, and whether it offers to add a link.
fn no_server(managers: &[Manager]) -> (&'static str, bool) {
    let any = |reach: fn(Reach) -> bool| managers.iter().any(|one| reach(one.reach));
    if any(|reach| reach == Reach::Connecting) {
        (CONNECTING, false)
    } else if any(|reach| reach == Reach::Away) {
        (AWAY, false)
    } else if managers.is_empty() || any(|reach| matches!(reach, Reach::There { .. })) {
        // There is none to show.
        (NO_SERVER, true)
    } else if any(|reach| reach == Reach::Refused) {
        (REFUSED, true)
    } else if any(|reach| reach == Reach::Outdated(Who::Launcher)) {
        (OLD_LAUNCHER, false)
    } else {
        (OLD_MANAGER, false)
    }
}

/// The ground of the tile of the server that is so far down the rail.
fn tile_colour(number: usize, server: &Server) -> Rgba {
    let place = server.color.map_or(number, usize::from);
    color::SERVER_TILES[place % color::SERVER_TILES.len()]
}

/// The dot of a server, and its state in words.
fn state_of(server: &Server) -> (Dot, &'static str) {
    match server.card.as_ref().map(|card| card.state) {
        Some(State::On) => (Dot::Run, "켜짐"),
        Some(State::Starting) => (Dot::Wait, "켜는 중"),
        Some(State::Off) | None => (Dot::Off, "꺼짐"),
    }
}

/// What went wrong with what is kept, above all else at home.
fn warning(id: &'static str, text: &'static str) -> impl IntoElement {
    card()
        .flex_none()
        .p(sizes::CARD_GAP)
        .text_color(color::WAIT)
        .child(line(id, text))
}

/// A text that is read aloud as it is written.
fn line(id: impl Into<ElementId>, text: &'static str) -> impl IntoElement {
    div()
        .id(id.into())
        .test_support()
        .role(Role::Label)
        .aria_label(text)
        .child(text)
}

/// Opens the one window of the launcher. Closing it ends the launcher.
pub fn open_window(launcher: &Entity<Launcher>, cx: &mut App) {
    let at = size(sizes::WINDOW.0, sizes::WINDOW.1);
    let min = size(sizes::WINDOW_MIN.0, sizes::WINDOW_MIN.1);
    let mut options = window_options(Bounds::centered(None, at, cx), Some(min));
    if let Some(titlebar) = &mut options.titlebar {
        titlebar.title = Some(APP_NAME.into());
    }
    let launcher = launcher.clone();
    gpui_kit::open_window(options, cx, move |window, cx| {
        let handle = window.window_handle();
        launcher.update(cx, |launcher, _| launcher.window = Some(handle));
        launcher
    })
    .detach();
    cx.activate(true);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::demo::Demo;

    #[test]
    fn the_tiles_of_the_demo_have_the_colours_of_the_draft() {
        let managers = Demo::new("").managers().borrow().clone();
        let tiles: Vec<Rgba> = managers[0]
            .servers
            .iter()
            .enumerate()
            .map(|(number, server)| tile_colour(number, server))
            .collect();
        // The first is blue, the second yellow.
        assert_eq!(tiles, [color::SERVER_TILES[1], color::SERVER_TILES[0]]);
    }
}
