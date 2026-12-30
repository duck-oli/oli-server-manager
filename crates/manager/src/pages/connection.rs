//! The page of the connection: the address to give to friends, whether it was
//! found to work, what may be in the way, the ports a router has to open and the
//! address of this PC at home. What it is shown of is read anew while the page is
//! in front; what is asked outside or done to the firewall goes to the model.

mod address;
mod ports;
mod state;
mod windows;

use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    net::Ipv4Addr,
    rc::Rc,
    time::Duration,
};

use gpui_kit::{
    AnyElement, Bounds, Context, Entity, FocusHandle, InteractiveElement as _, IntoElement,
    ParentElement as _, Pixels, Render, ScrollHandle, SharedString,
    StatefulInteractiveElement as _, Styled as _, Task, TestSupportExt as _, Window, div,
};
use mcsm_core::run::RunState;
use mcsm_ui::{
    BtnStyle, IconName, button, card, toast,
    tokens::{StyledText as _, color, size, text},
    turning, with_margin_scrollbar,
};

use crate::{
    app::{AppModel, Page, ReachDemo, Told},
    backend::Connection,
    messages::{Notice, explain, kind_of},
    shell::line,
};
use state::Now;
pub(crate) use state::words_of_astray;
use windows::open_router;

pub const TITLE: &str = "연결";

/// How often it is read anew while the page is in front: the server, Windows and
/// the user can change what it shows.
const EVERY: Duration = Duration::from_secs(10);
/// How long one of a server that was chosen before is waited for.
const PATIENCE: Duration = Duration::from_secs(1);
const CANCELLED: &str = "허용을 취소했습니다";

/// What changing in the model says that it is to be read anew.
type Seen = (u64, Option<(std::mem::Discriminant<RunState>, Option<u64>)>);

pub struct ConnectionPage {
    model: Entity<AppModel>,
    /// The chosen server, if it could be read.
    server: Option<String>,
    /// What was read last: `None` before the first answer.
    read: Option<Result<Connection, Notice>>,
    /// The number of the latest reading: an answer to an earlier one is dropped.
    asked: u64,
    reading: bool,
    /// Something changed while a reading was under way.
    again: bool,
    /// How many are under way, with those of a server that was chosen before.
    under_way: usize,
    /// Runs out once one of another server was waited for long enough.
    patience: Option<Task<()>>,
    waited: bool,
    /// Whether the page is seen. Nothing is read for one that is not: it is read anew
    /// when it is.
    is_seen: bool,
    ticking: Option<Task<()>>,
    seen: Seen,
    /// Takes back that the address was copied.
    copied: Option<Task<()>>,
    /// Where the ⋯ of the address and of the ports are.
    menu_place: Rc<Cell<Bounds<Pixels>>>,
    port_places: Rc<RefCell<HashMap<SharedString, Bounds<Pixels>>>>,
    scroll: ScrollHandle,
    /// The three cards, to bring the one with the keyboard into view.
    parts: [FocusHandle; 3],
    focused: Option<usize>,
}

/// What the address of the header goes by: that of this PC at home, and the
/// one found to work from outside.
fn header_by(connection: &Connection) -> (Option<Ipv4Addr>, Option<String>) {
    let port = connection.ports.first().map_or(25565, |port| port.number);
    let outside = connection.kept.confirmed(port, connection.lan);
    (connection.lan, outside)
}

impl ConnectionPage {
    pub fn new(model: Entity<AppModel>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        cx.observe_in(&model, window, |page, _, window, cx| page.sync(window, cx))
            .detach();
        // Firewall and router can be changed elsewhere meanwhile.
        cx.observe_window_activation(window, |page, window, cx| {
            if page.ticking.is_some() && window.is_window_active() {
                page.load(window, cx);
            }
        })
        .detach();
        let mut page = ConnectionPage {
            model,
            server: None,
            read: None,
            asked: 0,
            reading: false,
            again: false,
            under_way: 0,
            patience: None,
            waited: false,
            is_seen: false,
            ticking: None,
            seen: (0, None),
            copied: None,
            menu_place: Rc::default(),
            port_places: Rc::default(),
            scroll: ScrollHandle::new(),
            parts: std::array::from_fn(|_| cx.focus_handle()),
            focused: None,
        };
        page.sync(window, cx);
        page
    }

    fn sync(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let told = self.model.update(cx, |model, _| model.take_told_of_reach());
        let model = self.model.read(cx);
        let front = model.page() == Page::Connection;
        let is_seen = front && model.window_seen();
        let selected = model.selected().filter(|item| item.view().is_some());
        let server = selected.map(|item| item.id.clone());
        let state = selected.and_then(|item| {
            let view = item.view()?;
            let run = model.run_of(&item.id);
            Some((std::mem::discriminant(&view.state), run))
        });
        let seen: Seen = (model.reach_changes(), state);

        let other = server != self.server;
        if other {
            self.server = server;
            self.read = None;
            // What one that goes on finds is of no use any more.
            self.asked += 1;
            self.reading = false;
            self.again = false;
            self.patience = None;
            self.waited = false;
            self.copied = None;
            self.scroll = ScrollHandle::new();
        }
        self.is_seen = is_seen;
        let opened = is_seen && (other || self.ticking.is_none());
        let is_new = seen != self.seen;
        self.seen = seen;
        if !is_seen {
            self.ticking = None;
        } else if opened {
            self.ticking = Some(Self::tick(window, cx));
        }
        if is_seen && (opened || is_new) {
            self.load(window, cx);
        }

        // What Windows said is of the server it was asked for.
        if let Some((of, told)) = told
            && front
            && self.server.as_ref() == Some(&of)
        {
            match told {
                Told::Cancelled => toast(CANCELLED).show(window, cx),
                Told::RuleBlocks(asked) => self.ask_to_switch_off(&of, asked, window, cx),
            }
        }
        cx.notify();
    }

    fn tick(window: &mut Window, cx: &mut Context<Self>) -> Task<()> {
        cx.spawn_in(window, async move |page, cx| {
            loop {
                cx.background_executor().timer(EVERY).await;
                let asked = page.update_in(cx, |page, window, cx| page.load(window, cx));
                if asked.is_err() {
                    break;
                }
            }
        })
    }

    /// Reads anew what is shown of the server.
    fn load(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(server) = self.server.clone().filter(|_| self.is_seen) else {
            return;
        };
        // One of another server is waited for, but not for ever, and a third never begins.
        let is_held = self.under_way > 0 && !self.waited;
        if self.reading || is_held || self.under_way > 1 {
            self.again = true;
            if !self.reading && is_held && self.patience.is_none() {
                self.patience = Some(cx.spawn_in(window, async move |page, cx| {
                    cx.background_executor().timer(PATIENCE).await;
                    let _ = page.update_in(cx, |page, window, cx| {
                        page.waited = true;
                        page.load_again(window, cx);
                    });
                }));
            }
            return;
        }
        self.reading = true;
        self.under_way += 1;
        self.asked += 1;
        let asked = self.asked;
        let connection = self.model.read(cx).backend().connection(&server);
        cx.spawn_in(window, async move |page, cx| {
            let connection = connection.await;
            let _ = page.update_in(cx, |page, window, cx| {
                page.under_way -= 1;
                if page.asked != asked {
                    page.load_again(window, cx);
                    return;
                }
                page.reading = false;
                let before = page.connection().map(header_by);
                page.read = Some(connection.map_err(|error| {
                    tracing::warn!(kind = kind_of(&error), "cannot read the connection");
                    explain(&error)
                }));
                // The button of the header goes on copying what it read, so it
                // is to read anew where this page sees that to have changed.
                let now = page.connection().map(header_by);
                if before.is_some() && before != now {
                    page.model
                        .update(cx, |model, cx| model.address_may_have_changed(cx));
                }
                page.load_again(window, cx);
                page.show_demo(window, cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// Reads what could not be read yet, but not beside one of the same server.
    fn load_again(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.reading && std::mem::take(&mut self.again) {
            self.load(window, cx);
        }
    }

    fn connection(&self) -> Option<&Connection> {
        self.read.as_ref()?.as_ref().ok()
    }

    fn server_port(&self) -> u16 {
        let port = self.connection().and_then(|read| read.ports.first());
        port.map_or(25565, |port| port.number)
    }

    /// Does what `--demo` asks for, once it is read.
    fn show_demo(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(server) = self.server.clone() else {
            return;
        };
        let Some(demo) = self.model.update(cx, |model, _| model.take_reach_demo()) else {
            return;
        };
        // Once what is under it is drawn, so that menus have their place.
        cx.spawn_in(window, async move |page, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(400))
                .await;
            let _ = page.update_in(cx, |page, window, cx| match demo {
                ReachDemo::Ask => page.press_check(&server, window, cx),
                ReachDemo::Guide => page.open_guide(window, cx),
                ReachDemo::Domain => page.ask_domain(&server, window, cx),
                ReachDemo::AddPort => page.ask_port(&server, window, cx),
                ReachDemo::Menu => page.open_demo_menu(&server, window, cx),
                ReachDemo::WebMap => {
                    let key = mcsm_core::reach::PortKey {
                        number: 8100,
                        proto: mcsm_core::reach::Proto::Tcp,
                    };
                    page.ask_web_map(&server, key, window, cx);
                }
                ReachDemo::Block | ReachDemo::Allowing => {
                    let Some(asked) = page.connection().and_then(|read| read.asked.clone()) else {
                        return;
                    };
                    if demo == ReachDemo::Block {
                        page.ask_to_switch_off(&server, asked, window, cx);
                        return;
                    }
                    page.model.update(cx, |model, cx| {
                        model.allow_in_firewall(&server, asked, false, None, cx);
                    });
                }
            });
        })
        .detach();
    }

    fn open_demo_menu(&mut self, server: &str, window: &mut Window, cx: &mut Context<Self>) {
        let port = self
            .connection()
            .and_then(|read| read.ports.get(1))
            .cloned();
        let id = self.port_places.borrow().keys().next().cloned();
        if let (Some(port), Some(id)) = (port, id) {
            self.open_port_menu(server, &port, &id, window, cx);
        }
    }

    /// The card of the address at home, and the two ways to the router.
    fn foot(&mut self, connection: &Connection, cx: &mut Context<Self>) -> AnyElement {
        let address = connection.lan.map_or_else(
            || "연결된 네트워크가 없습니다".to_string(),
            |lan| lan.to_string(),
        );
        let gateway = connection.gateway;
        let router = button("reach-router", "공유기 설정 열기", BtnStyle::Secondary)
            .icon(IconName::Globe)
            .disabled(gateway.is_none())
            .on_click(move |_, _, cx| {
                if let Some(gateway) = gateway {
                    open_router(gateway, cx);
                }
            });
        let router = match gateway {
            Some(_) => router,
            None => router.reason("공유기를 찾지 못했습니다"),
        };
        card()
            .flex()
            .flex_none()
            .items_center()
            .gap(size::ACTIONS_GAP)
            .mt(size::CARD_GAP)
            .py(size::REACH_FOOT_PAD)
            // Its buttons end where those of the other cards do.
            .pr(size::REACH_PAD)
            .pl(size::REACH_FOOT_PAD_LEFT)
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .gap(size::REACH_FOOT_NAME_GAP)
                    .child(
                        div()
                            .text_color(color::DIM)
                            .child(line("reach-lan-name", "이 PC의 주소")),
                    )
                    .child(div().tabular().child(line("reach-lan", address))),
            )
            .child(
                button("reach-guide", "여는 방법", BtnStyle::Secondary).on_click(cx.listener(
                    |page, _, window, cx| {
                        page.open_guide(window, cx);
                    },
                )),
            )
            .child(router)
            .into_any_element()
    }

    fn cannot_read(&self, notice: Notice, cx: &mut Context<Self>) -> AnyElement {
        let page = cx.entity().downgrade();
        card()
            .flex()
            .flex_col()
            .items_start()
            .gap(size::CONTENT_GAP)
            .p(size::REACH_PAD)
            .child(line("reach-unreadable", notice.what))
            .child(
                div()
                    .text_color(color::DIM)
                    .child(line("reach-unreadable-fix", notice.fix)),
            )
            .child(
                button("reach-again", "다시 확인", BtnStyle::Secondary).on_click(
                    move |_, window, cx| {
                        let _ = page.update(cx, |page, cx| page.load(window, cx));
                    },
                ),
            )
            .into_any_element()
    }
}

/// Where the page waits for its first reading.
fn waiting() -> AnyElement {
    div()
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .child(turning("reach-reading", "연결을 확인하는 중"))
        .into_any_element()
}

impl Render for ConnectionPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(server) = self.server.clone() else {
            return div().into_any_element();
        };
        let connection = match &self.read {
            None => return waiting(),
            Some(Err(notice)) => return self.cannot_read(notice.clone(), cx),
            Some(Ok(connection)) => connection.clone(),
        };
        let model = self.model.read(cx);
        let item = model.selected();
        let game = item
            .and_then(|item| item.view())
            .map_or_else(String::new, |view| view.config.game.clone());
        let status = model.status_of(&server);
        let now = Now {
            connection: &connection,
            state: status.as_ref(),
            on: model.can_check(&server),
            checking: model.reach_checking(&server),
            waits: model.reach_waits(&server),
        };

        // The keyboard can reach a card that is scrolled out of the page.
        let focused = self
            .parts
            .iter()
            .position(|part| part.contains_focused(window, cx));
        if focused != self.focused {
            self.focused = focused;
            if let Some(part) = focused
                && window.last_input_was_keyboard()
            {
                self.scroll.scroll_to_item(part);
            }
        }

        let parts = self.parts.clone();
        let address = self.address_card(&now, &game, window, cx);
        let ports = self.ports_card(&now, window, cx);
        let foot = self.foot(&connection, cx);
        let cards = div()
            .id("reach-cards")
            .test_support()
            .size_full()
            .min_h_0()
            .flex()
            .flex_col()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .text(text::BODY)
            .child(div().flex_none().track_focus(&parts[0]).child(address))
            .child(div().flex_none().track_focus(&parts[1]).child(ports))
            .child(div().flex_none().track_focus(&parts[2]).child(foot));
        with_margin_scrollbar(cards, "reach-bar", &self.scroll).into_any_element()
    }
}
