//! The card of the ports that a router has to open, with what was found of each
//! and its menu.

use gpui_kit::{
    AnyElement, ClickEvent, Context, Div, InteractiveElement as _, IntoElement, ParentElement as _,
    Role, SharedString, StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, Window,
    base::ElementExt as _, div, point, prelude::FluentBuilder as _,
};
use mcsm_core::reach::{Port, PortKey, Proto, What};
use mcsm_ui::{
    BtnStyle, IconName, button, card, icon_button, keyed_focus, menu_entry,
    tokens::{self, StyledText as _, color, radius, size, text},
    turning,
};

use super::{ConnectionPage, address::ASKED, state::Now};
use crate::{backend::ConnectionChange, shell::line, win};

/// The manager's own port, which friends with the launcher come to. They also do
/// where no router lets it through.
pub(super) const FRIENDS: &str = "친구 연결";
pub(super) const OPTIONAL: &str = "선택";
const LEFT_OPEN: &str = "Windows 방화벽에는 열려 있습니다";

pub(super) fn proto_name(proto: Proto) -> &'static str {
    match proto {
        Proto::Tcp => "TCP",
        Proto::Udp => "UDP",
    }
}

fn key_of(port: &Port) -> PortKey {
    PortKey {
        number: port.number,
        proto: port.proto,
    }
}

/// What is said of a port that is not to be open and that the app's own rule still
/// lets in.
fn left_open_words() -> Div {
    // In a narrow window it takes two lines: it is to be read as a whole.
    div()
        .min_w_0()
        .text(text::CAPTION)
        .text_color(color::DIM)
        .child(LEFT_OPEN)
}

/// The name of the menu of a port: with its number where the name alone is of
/// more than one.
fn menu_name(ports: &[Port], port: &Port) -> String {
    let same = ports.iter().filter(|other| other.name == port.name).count();
    match same {
        1 => format!("{} 메뉴", port.name),
        _ => format!(
            "{} {} {} 메뉴",
            port.name,
            port.number,
            proto_name(port.proto)
        ),
    }
}

/// The line of the port that friends come to. It is the manager's and of no server, so
/// there is nothing to change of it.
fn friends_row(number: u16) -> AnyElement {
    let proto = proto_name(Proto::Udp);
    div()
        .id("reach-port-friends")
        .test_support()
        .role(Role::ListItem)
        .aria_label(FRIENDS)
        .aria_description(SharedString::from(format!("{number}, {proto}, {OPTIONAL}")))
        .flex()
        .items_center()
        .gap(size::PORT_COLUMNS)
        .min_h(size::PORT_ROW)
        .pl(size::PORTS_HEAD_PAD)
        .pr(size::PORTS_HEAD_PAD)
        .rounded(radius::CONTROL)
        .hover(|row| row.bg(color::RAIL))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text(text::LABEL)
                .child(FRIENDS),
        )
        .child(
            div()
                .flex_none()
                .w(size::PORT_NUMBER)
                .tabular()
                .child(number.to_string()),
        )
        .child(
            div()
                .flex_none()
                .w(size::PORT_PROTO)
                .text(text::CAPTION)
                .text_color(color::DIM)
                .child(proto),
        )
        // Where the other lines have their state and their menu.
        .child(
            div()
                .flex_none()
                .w(size::PORT_STATE + size::PORT_COLUMNS + size::ICON_BUTTON_SMALL)
                .text(text::CAPTION)
                .text_color(color::DIM)
                .child(OPTIONAL),
        )
        .into_any_element()
}

impl ConnectionPage {
    pub(super) fn ports_card(
        &mut self,
        now: &Now<'_>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let server = self.server.clone().unwrap_or_default();
        let add = {
            let id = server.clone();
            button("reach-add", "포트 추가", BtnStyle::Secondary)
                .icon(IconName::Plus)
                .compact()
                .on_click(cx.listener(move |page, _: &ClickEvent, window, cx| {
                    page.ask_port(&id, window, cx);
                }))
        };
        let count = now.connection.ports.len();
        let rows: Vec<AnyElement> = (0..count)
            .filter_map(|ix| self.port_row(now, ix, &server, window, cx))
            .collect();
        let ports = &now.connection.ports;
        let gone = now.connection.left_open.iter().copied();
        let gone: Vec<PortKey> = gone
            .filter(|key| !ports.iter().any(|port| key_of(port) == *key))
            .collect();
        let gone: Vec<AnyElement> = gone
            .iter()
            .map(|key| {
                // With its protocol where the number alone is of two lines.
                let same = gone.iter().filter(|other| other.number == key.number);
                let name = match same.count() {
                    1 => format!("포트 {}", key.number),
                    _ => format!("포트 {} {}", key.number, proto_name(key.proto)),
                };
                self.gone_row(now, *key, name, &server, cx)
            })
            .collect();
        card()
            .flex_none()
            .pt(size::PORTS_PAD_TOP)
            .px(size::PORTS_PAD)
            .pb(size::PORTS_PAD)
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .pl(size::PORTS_HEAD_PAD)
                    // Its button ends where those of the other cards do.
                    .pr(size::PORTS_HEAD_PAD)
                    .pb(size::PORTS_PAD)
                    .child(
                        div()
                            .text(text::HEADING)
                            .child(line("reach-ports", "공유기에서 열 포트")),
                    )
                    .child(add),
            )
            .child(
                div()
                    .id("reach-port-list")
                    .test_support()
                    .role(Role::List)
                    .aria_label("포트 목록")
                    .flex()
                    .flex_col()
                    .children(rows)
                    .children(now.connection.friends.map(friends_row))
                    .children(gone),
            )
            .into_any_element()
    }

    /// Has the app's own rule for a port taken away: none while a server listens
    /// there. `name` is what the port is called.
    fn close_button(
        &self,
        now: &Now<'_>,
        key: PortKey,
        name: &str,
        server: &str,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let asked = now.connection.asked.clone()?;
        // It would cut off who is there now.
        if now.connection.left_in_use.contains(&key) {
            return None;
        }
        let model = self.model.read(cx);
        let (closing, any) = (model.reach_closing(server, key), model.reach_any_allowing());
        let id = format!("reach-close-{}-{}", key.number, proto_name(key.proto));
        let server = server.to_string();
        let close = button(SharedString::from(id), "닫기", BtnStyle::Secondary)
            .name(format!("{name} 닫기"))
            .compact()
            .disabled(any)
            .on_click(cx.listener(move |page, _: &ClickEvent, _, cx| {
                let (owner, asked) = (win::own_window(), asked.clone());
                page.model.update(cx, |model, cx| {
                    model.close_in_firewall(&server, asked, key, owner, cx);
                });
            }));
        Some(
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(size::CHIP_GAP)
                .children(closing.then(|| turning("reach-closing", ASKED)))
                .child(close)
                .into_any_element(),
        )
    }

    /// The line of a port that was taken out of the list while the app's own rule
    /// lets it in still.
    fn gone_row(
        &self,
        now: &Now<'_>,
        key: PortKey,
        name: String,
        server: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let proto = proto_name(key.proto);
        let close = self.close_button(now, key, &name, server, cx);
        div()
            .id(SharedString::from(format!(
                "reach-gone-{}-{proto}",
                key.number
            )))
            .test_support()
            .role(Role::ListItem)
            .aria_label(SharedString::from(name.clone()))
            .aria_description(LEFT_OPEN)
            .flex()
            .items_center()
            .gap(size::PORT_COLUMNS)
            .min_h(size::PORT_ROW)
            .pl(size::PORTS_HEAD_PAD)
            .pr(size::PORTS_HEAD_PAD)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .truncate()
                            .text(text::LABEL)
                            .opacity(tokens::OFF_OPACITY)
                            .child(name),
                    )
                    .child(left_open_words()),
            )
            .child(
                div()
                    .flex_none()
                    .w(size::PORT_NUMBER)
                    .tabular()
                    .opacity(tokens::OFF_OPACITY)
                    .child(key.number.to_string()),
            )
            .child(
                div()
                    .flex_none()
                    .w(size::PORT_PROTO)
                    .text(text::CAPTION)
                    .text_color(color::DIM)
                    .child(proto),
            )
            // Where the other lines have their state and their menu.
            .child(
                div()
                    .flex()
                    .flex_none()
                    .justify_end()
                    .w(size::PORT_STATE + size::PORT_COLUMNS + size::ICON_BUTTON_SMALL)
                    .children(close),
            )
            .into_any_element()
    }

    fn port_row(
        &self,
        now: &Now<'_>,
        ix: usize,
        server: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let ports = &now.connection.ports;
        let port = ports.get(ix)?;
        let said = now.port_said(ix);
        let number = port.number.to_string();
        let proto = proto_name(port.proto);
        let key = key_of(port);
        let left_open = !port.open && now.connection.left_open.contains(&key);
        let described = [number.as_str(), proto]
            .into_iter()
            .chain(said.as_ref().map(|(said, _)| said.as_str()))
            .chain(left_open.then_some(LEFT_OPEN))
            .collect::<Vec<_>>()
            .join(", ");

        // The port of the game is always to be opened.
        let menu = (ix != 0).then(|| {
            let name = menu_name(ports, port);
            let id = SharedString::from(format!("reach-port-menu-{ix}-{number}-{proto}"));
            let places = self.port_places.clone();
            let of = id.clone();
            let server = server.to_string();
            let port = port.clone();
            let focus = keyed_focus(&id.clone().into(), window, cx);
            let at = id.clone();
            div()
                .flex_none()
                .on_prepaint(move |bounds, _, _| {
                    places.borrow_mut().insert(of.clone(), bounds);
                })
                .child(
                    icon_button(id, IconName::Ellipsis, &name)
                        .small()
                        .track_focus(&focus)
                        .on_click(cx.listener(move |page, _: &ClickEvent, window, cx| {
                            page.open_port_menu(&server, &port, &at, window, cx);
                        })),
                )
        });

        let off = !port.open;
        let close = left_open
            .then(|| self.close_button(now, key, &port.name, server, cx))
            .flatten();
        let row = div()
            .id(("reach-port", ix))
            .test_support()
            .role(Role::ListItem)
            .aria_label(SharedString::from(port.name.clone()))
            .aria_description(SharedString::from(described))
            .flex()
            .items_center()
            .gap(size::PORT_COLUMNS)
            .min_h(size::PORT_ROW)
            .pl(size::PORTS_HEAD_PAD)
            .pr(size::PORTS_HEAD_PAD)
            .rounded(radius::CONTROL)
            .hover(|row| row.bg(color::RAIL))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .truncate()
                            .text(text::LABEL)
                            .when(off, |this| this.opacity(tokens::OFF_OPACITY))
                            .child(port.name.clone()),
                    )
                    .children(left_open.then(left_open_words)),
            )
            .child(
                div()
                    .flex_none()
                    .w(size::PORT_NUMBER)
                    .tabular()
                    .when(off, |this| this.opacity(tokens::OFF_OPACITY))
                    .child(number),
            )
            .child(
                div()
                    .flex_none()
                    .w(size::PORT_PROTO)
                    .text(text::CAPTION)
                    .text_color(color::DIM)
                    .child(proto),
            )
            .child({
                let (words, warns) = said.unwrap_or_default();
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(size::CHIP_GAP)
                    .w(size::PORT_STATE)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text(text::CAPTION)
                            .text_color(if warns { color::WAIT } else { color::DIM })
                            .child(words),
                    )
                    // At the right end, before the menu of the line.
                    .children(close)
            })
            .child(div().flex_none().w(size::ICON_BUTTON_SMALL).children(menu));
        Some(row.into_any_element())
    }

    pub(super) fn open_port_menu(
        &mut self,
        server: &str,
        port: &Port,
        at: &SharedString,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(at) = self.port_places.borrow().get(at).copied() else {
            return;
        };
        let place = point(
            at.right() - size::CONTEXT_MENU,
            at.bottom() + size::CONTENT_MENU_GAP,
        );
        let key = key_of(port);
        let entry = if port.open {
            let (model, server) = (self.model.clone(), server.to_string());
            menu_entry(
                "reach-port-off",
                "열지 않기",
                IconName::Ban,
                move |_, cx| {
                    model.update(cx, |model, cx| {
                        model.change_connection(
                            &server,
                            ConnectionChange::OpenPort(key, false),
                            cx,
                        );
                    });
                },
            )
        } else {
            let (model, page) = (self.model.clone(), cx.entity().downgrade());
            let server = server.to_string();
            let web = matches!(port.what, What::BlueMap | What::Dynmap);
            menu_entry(
                "reach-port-on",
                "열기",
                IconName::Check,
                move |window, cx| {
                    // Whoever has the address can look at a web map.
                    if web {
                        let _ = page.update(cx, |page, cx| {
                            page.ask_web_map(&server, key, window, cx);
                        });
                        return;
                    }
                    model.update(cx, |model, cx| {
                        model.change_connection(&server, ConnectionChange::OpenPort(key, true), cx);
                    });
                },
            )
        };
        let mut menu = mcsm_ui::context_menu(format!("{} 메뉴", port.name)).entry(entry);
        if port.what == What::Own {
            let (model, server) = (self.model.clone(), server.to_string());
            let remove = menu_entry(
                "reach-port-remove",
                "빼기",
                IconName::Trash,
                move |_, cx| {
                    model.update(cx, |model, cx| {
                        model.change_connection(&server, ConnectionChange::RemovePort(key), cx);
                    });
                },
            );
            menu = menu.split().entry(remove.danger());
        }
        menu.open(place, window, cx);
    }
}
