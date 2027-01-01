//! The windows of the page: the question before anything is asked outside, the
//! domain, a new port, the question before a web map is opened or a blocking
//! rule switched off, and how a port is opened.

use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Pixels, Render, Role, ScrollHandle, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, TestSupportExt as _, Window,
    component::input::InputEvent, div,
};
use mcsm_core::reach::{OwnPort, PortKey, Proto, firewall::Asked, split_domain};
use mcsm_ui::{
    BtnStyle, InputState, Surface, dialog, keyboard_scroll, segmented, text_input,
    tokens::{StyledText as _, color, radius, size, text},
    with_scrollbar,
};

use super::{
    ConnectionPage,
    ports::{FRIENDS, OPTIONAL, proto_name},
};
use crate::{backend::ConnectionChange, shell::line, win};

const ASK_TITLE: &str = "밖에서 접속되는지 확인할까요?";
const ASK_TEXT: &str = "ipify.org에서 이 PC의 인터넷 주소를 알아내고, 그 주소와 포트를 mcstatus.io에 보냅니다. 그다음부터는 저절로도 확인합니다.";
const WRONG_DOMAIN: &str = "mc.example.com 같은 주소를 적으세요";
const ADDED: &str = "이미 있는 포트입니다";
const WRONG_NUMBER: &str = "1~65535 사이 번호를 적으세요";
const LONG_NAME: &str = "이름은 40자까지 적을 수 있습니다";
/// The longest name a port of the user's can have.
const LONGEST_NAME: usize = 40;
/// The steps before the last, which names the button of the address card.
const STEPS: [&str; 3] = [
    "[공유기 설정 열기]를 눌러 로그인합니다.",
    "\"포트포워딩\" 메뉴를 찾습니다.",
    "아래 내용대로 추가합니다.",
];
const BEHIND: &str = "공유기의 인터넷 주소(WAN)가 위 주소와 다르면 통신사나 다른 공유기가 하나 \
                      더 있는 것입니다. 이때는 포트를 열어도 접속되지 않습니다.";

/// The router's own page, which the gateway of the PC serves.
pub(super) fn open_router(gateway: std::net::Ipv4Addr, cx: &mut App) {
    cx.open_url(&format!("http://{gateway}/"));
}

fn field(label: &'static str, input: impl IntoElement) -> AnyElement {
    div()
        .flex()
        .flex_col()
        .gap(size::FIELD_ERROR_GAP)
        .child(
            div()
                .text(text::CAPTION)
                .text_color(color::DIM)
                .child(label),
        )
        .child(input)
        .into_any_element()
}

/// Goes anew by what is typed.
fn heard<T: 'static>(input: &Entity<InputState>, cx: &mut Context<T>) -> Subscription {
    cx.subscribe(input, |_, _, event: &InputEvent, cx| {
        if matches!(event, InputEvent::Change) {
            cx.notify();
        }
    })
}

fn typed(input: &Entity<InputState>, cx: &App) -> String {
    input.read(cx).value().trim().to_string()
}

/// The window of the domain.
struct Domain {
    input: Entity<InputState>,
    _heard: Subscription,
}

impl Domain {
    fn given(&self, cx: &App) -> Option<(String, Option<u16>)> {
        split_domain(self.input.read(cx).value().as_ref())
    }
}

impl Render for Domain {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let wrong = !typed(&self.input, cx).is_empty() && self.given(cx).is_none();
        let input = text_input(&self.input, "도메인", Surface::Card);
        match wrong {
            true => input.invalid(WRONG_DOMAIN),
            false => input,
        }
    }
}

/// The window of a new port.
struct NewPort {
    name: Entity<InputState>,
    number: Entity<InputState>,
    proto: Proto,
    /// Those there already.
    there: Vec<(u16, Proto)>,
    _heard: [Subscription; 2],
}

impl NewPort {
    fn number(&self, cx: &App) -> Option<u16> {
        let number = typed(&self.number, cx);
        // `parse` would take a sign.
        let digits = number.bytes().all(|byte| byte.is_ascii_digit());
        number.parse().ok().filter(|number| digits && *number > 0)
    }

    fn is_there(&self, cx: &App) -> bool {
        self.number(cx)
            .is_some_and(|number| self.there.contains(&(number, self.proto)))
    }

    fn is_long(&self, cx: &App) -> bool {
        typed(&self.name, cx).chars().count() > LONGEST_NAME
    }

    /// What is wrong with the number, once something is typed.
    fn wrong_number(&self, cx: &App) -> Option<&'static str> {
        if self.number(cx).is_none() {
            return (!typed(&self.number, cx).is_empty()).then_some(WRONG_NUMBER);
        }
        self.is_there(cx).then_some(ADDED)
    }

    /// The port that can be added as typed.
    fn given(&self, cx: &App) -> Option<OwnPort> {
        let name = typed(&self.name, cx);
        let fine = !name.is_empty() && !self.is_long(cx) && !name.chars().any(char::is_control);
        let number = self.number(cx)?;
        (fine && !self.is_there(cx)).then_some(OwnPort {
            name,
            number,
            proto: self.proto,
        })
    }
}

impl Render for NewPort {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let name = text_input(&self.name, "이름", Surface::Card);
        let name = match self.is_long(cx) {
            true => name.invalid(LONG_NAME),
            false => name,
        };
        let number = text_input(&self.number, "번호", Surface::Card);
        let number = match self.wrong_number(cx) {
            Some(wrong) => number.invalid(wrong),
            None => number,
        };
        let new_port = cx.entity().downgrade();
        let chosen = usize::from(self.proto == Proto::Udp);
        let proto = segmented("reach-proto", &["TCP", "UDP"], chosen)
            .name("종류")
            .on_select(move |ix, _, cx| {
                let _ = new_port.update(cx, |new_port, cx| {
                    new_port.proto = match ix {
                        0 => Proto::Tcp,
                        _ => Proto::Udp,
                    };
                    cx.notify();
                });
            });
        div()
            .flex()
            .flex_col()
            .gap(size::DIALOG_GAP)
            .child(field("이름", name))
            .child(
                div()
                    .flex()
                    .gap(size::CONTENT_GAP)
                    .child(div().flex_1().child(field("번호", number)))
                    .child(
                        div()
                            .flex_none()
                            .child(field("종류", div().flex().child(proto))),
                    ),
            )
    }
}

/// The line of one port of the guide's table: the number that goes in and out
/// is the same, and the address is that of this PC.
fn guide_row(
    ix: usize,
    name: &str,
    number: String,
    proto: &'static str,
    address: &str,
) -> impl IntoElement {
    let label = SharedString::from(format!("{name}, {number}, {proto}, {address}"));
    div()
        .id(("reach-guide-row", ix))
        .test_support()
        .role(Role::Label)
        .aria_label(label)
        .flex()
        .gap(size::GUIDE_CELL_GAP)
        .py(size::GUIDE_CELL_PAD)
        .child(
            div()
                .id(("reach-guide-name", ix))
                .test_support()
                .flex_1()
                .min_w_0()
                .child(name.to_string()),
        )
        .child(div().flex_none().w(size::GUIDE_NUMBER).child(number))
        .child(div().flex_none().w(size::GUIDE_PROTO).child(proto))
        .child(
            div()
                .flex_none()
                .w(size::GUIDE_ADDRESS)
                .child(address.to_string()),
        )
}

impl ConnectionPage {
    /// Asks outside, after the user agreed once.
    pub(super) fn press_check(
        &mut self,
        server: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.model.read(cx).asked_outside() {
            self.model
                .update(cx, |model, cx| model.check_reach(server, false, cx));
            return;
        }
        self.model.update(cx, |model, cx| model.puts_question(cx));
        let (model, server) = (self.model.clone(), server.to_string());
        dialog(ASK_TITLE)
            .text(ASK_TEXT)
            .cancel_first()
            .action("확인", BtnStyle::Primary, move |_, cx| {
                model.update(cx, |model, cx| model.agree_and_check(&server, cx));
                true
            })
            .open(window, cx);
    }

    pub(super) fn ask_domain(&mut self, server: &str, window: &mut Window, cx: &mut Context<Self>) {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("mc.example.com"));
        let domain = cx.new(|cx| Domain {
            _heard: heard(&input, cx),
            input: input.clone(),
        });
        let (state, answered) = (domain.clone(), domain.clone());
        let (model, server) = (self.model.clone(), server.to_string());
        dialog("내 도메인 쓰기")
            .body(move |_, _| domain.clone())
            .checked_action(
                move |cx| ("쓰기".into(), state.read(cx).given(cx).is_some()),
                BtnStyle::Primary,
                move |_, cx| {
                    let Some(given) = answered.read(cx).given(cx) else {
                        return false;
                    };
                    model.update(cx, |model, cx| {
                        let change = ConnectionChange::Domain(Some(given));
                        model.change_connection(&server, change, cx);
                    });
                    true
                },
            )
            .open(window, cx);
        input.update(cx, |input, cx| input.focus(window, cx));
    }

    pub(super) fn ask_port(&mut self, server: &str, window: &mut Window, cx: &mut Context<Self>) {
        let there = self
            .connection()
            .map(|connection| {
                let ports = connection.ports.iter();
                ports.map(|port| (port.number, port.proto)).collect()
            })
            .unwrap_or_default();
        let name = cx.new(|cx| InputState::new(window, cx));
        let number = cx.new(|cx| InputState::new(window, cx));
        let new_port = cx.new(|cx| NewPort {
            _heard: [heard(&name, cx), heard(&number, cx)],
            name: name.clone(),
            number: number.clone(),
            proto: Proto::Tcp,
            there,
        });
        let (state, answered) = (new_port.clone(), new_port.clone());
        let (model, server) = (self.model.clone(), server.to_string());
        dialog("포트 추가")
            .body(move |_, _| new_port.clone())
            .checked_action(
                move |cx| ("추가".into(), state.read(cx).given(cx).is_some()),
                BtnStyle::Primary,
                move |_, cx| {
                    let Some(port) = answered.read(cx).given(cx) else {
                        return false;
                    };
                    model.update(cx, |model, cx| {
                        model.change_connection(&server, ConnectionChange::AddPort(port), cx);
                    });
                    true
                },
            )
            .open(window, cx);
        name.update(cx, |name, cx| name.focus(window, cx));
    }

    pub(super) fn ask_web_map(
        &mut self,
        server: &str,
        key: PortKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (model, server) = (self.model.clone(), server.to_string());
        dialog("웹 지도를 열까요?")
            .text("주소를 아는 사람은 누구나 볼 수 있습니다.")
            .cancel_first()
            .action("열기", BtnStyle::Primary, move |_, cx| {
                model.update(cx, |model, cx| {
                    model.change_connection(&server, ConnectionChange::OpenPort(key, true), cx);
                });
                true
            })
            .open(window, cx);
    }

    /// Before a rule of Windows that blocks the server's Java is switched off. The
    /// answer is about what was `asked`, whatever the page shows by then.
    pub(super) fn ask_to_switch_off(
        &mut self,
        server: &str,
        asked: Asked,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (model, server) = (self.model.clone(), server.to_string());
        dialog("막는 규칙을 끌까요?")
            .text("규칙은 지우지 않고 끕니다.")
            .cancel_first()
            .action("끄고 허용하기", BtnStyle::Primary, move |_, cx| {
                let (owner, asked) = (win::own_window(), asked.clone());
                model.update(cx, |model, cx| {
                    model.allow_in_firewall(&server, asked, true, owner, cx);
                });
                true
            })
            .open(window, cx);
    }

    /// How a port is opened in a router, for the ports that are to be open.
    pub(super) fn open_guide(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(connection) = self.connection() else {
            return;
        };
        let address = connection
            .lan
            .map_or_else(|| "—".to_string(), |lan| lan.to_string());
        let ports: Vec<(String, String, &'static str)> = connection
            .ports
            .iter()
            .filter(|port| port.open)
            .map(|port| {
                (
                    port.name.clone(),
                    port.number.to_string(),
                    proto_name(port.proto),
                )
            })
            .chain(connection.friends.map(|number| {
                let name = format!("{FRIENDS} ({OPTIONAL})");
                (name, number.to_string(), proto_name(Proto::Udp))
            }))
            .collect();
        let server_port = connection.ports.first().map_or(25565, |port| port.number);
        // What that button is called by now.
        let check = match connection.kept.checked(server_port) {
            Some(_) => "다시 확인",
            None => "확인",
        };
        let last = format!("저장한 뒤 여기서 [{check}]을 누릅니다.");
        // Where it was tried more than twice, the router may not be the only one.
        let behind = connection.kept.fails > 2;
        let gateway = connection.gateway;
        // A long table scrolls; the steps and the buttons stay.
        let (scroll, focus) = (ScrollHandle::new(), cx.focus_handle());
        let guide = dialog("공유기에서 포트 열기")
            .cancel_label("닫기")
            .body(move |window, _| {
                let rows = ports.iter().enumerate().map(|(ix, (name, number, proto))| {
                    guide_row(ix, name, number.clone(), proto, &address)
                });
                // What the window has room for beside all the rest.
                let rest = match behind {
                    true => size::GUIDE_REST + size::GUIDE_BEHIND,
                    false => size::GUIDE_REST,
                };
                let room = (window.viewport_size().height - rest).max(size::GUIDE_TABLE);
                let rows = div()
                    .id("reach-guide-table")
                    .test_support()
                    .max_h(room)
                    .flex()
                    .flex_col()
                    .overflow_y_scroll()
                    .track_scroll(&scroll)
                    .children(rows);
                let rows = keyboard_scroll(
                    // The bar stands at the right of the lines.
                    rows.pr(size::BAR_ROOM),
                    "공유기에서 열 포트",
                    radius::CONTROL,
                    &scroll,
                    &focus,
                    window,
                );
                let head = div()
                    .flex()
                    .flex_none()
                    .gap(size::GUIDE_CELL_GAP)
                    .pr(size::BAR_ROOM)
                    .text_color(color::DIM)
                    .py(size::GUIDE_CELL_PAD)
                    .child(div().flex_1().child("이름"))
                    .child(
                        div()
                            .flex_none()
                            .w(size::GUIDE_NUMBER)
                            .child("포트(안, 밖 같게)"),
                    )
                    .child(div().flex_none().w(size::GUIDE_PROTO).child("종류"))
                    .child(div().flex_none().w(size::GUIDE_ADDRESS).child("PC 주소"));
                // The bar stands in the margin of the window, so that the
                // columns have the whole width of the step.
                let table = div()
                    .flex()
                    .flex_col()
                    .mr(-size::BAR_ROOM)
                    .text(text::CAPTION)
                    .child(head)
                    .child(with_scrollbar(
                        rows,
                        "reach-guide-bar",
                        &scroll,
                        Pixels::ZERO,
                    ));
                let mut table = Some(table);
                let steps = STEPS.map(SharedString::from).into_iter();
                let steps = steps.chain([SharedString::from(last.clone())]);
                let steps = steps.enumerate().map(|(ix, step)| {
                    div()
                        .flex()
                        .gap(size::GUIDE_STEP_GAP)
                        .child(
                            div()
                                .flex()
                                .flex_none()
                                .items_center()
                                .justify_center()
                                .size(size::GUIDE_NUMBER_BOX)
                                .rounded(radius::BADGE)
                                .bg(color::RAISED)
                                .text(text::BADGE)
                                .child(SharedString::from((ix + 1).to_string())),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(line(("reach-step", ix), step))
                                // Below the third step is what to add.
                                .children(if ix == 2 { table.take() } else { None }),
                        )
                });
                div()
                    .flex()
                    .flex_col()
                    .gap(size::GUIDE_STEPS_GAP)
                    .children(steps)
                    .children(behind.then(|| {
                        div()
                            .text_color(color::DIM)
                            .child(line("reach-behind", BEHIND))
                    }))
            });
        match gateway {
            Some(gateway) => guide
                .action(
                    "공유기 설정 열기",
                    BtnStyle::Primary,
                    move |_, cx| {
                        open_router(gateway, cx);
                        false
                    },
                )
                .open(window, cx),
            None => guide.open(window, cx),
        };
    }
}
