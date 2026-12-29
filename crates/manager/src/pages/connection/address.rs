//! The card of the address to give to friends: what it is, whether it was found
//! to work, and what may be in the way where it was not.

use std::time::{Duration, SystemTime};

use gpui_kit::{
    AnyElement, ClickEvent, ClipboardItem, Context, Entity, IntoElement, ParentElement as _,
    SharedString, Styled as _, WeakEntity, Window, base::ElementExt as _, div,
    prelude::FluentBuilder as _,
};
use mcsm_core::{
    reach::{Wall, firewall::Asked},
    run::RunState,
};
use mcsm_ui::{
    BtnStyle, IconName, button, card, icon, icon_button, keyed_focus, menu_entry, reveal,
    status_dot,
    tokens::{StyledText as _, color, radius, size, text},
    turning,
};

use super::{
    ConnectionPage,
    state::{HOME_MOVED, Headline, Now, ONLY_HERE},
};
use crate::{
    app::{AppModel, Page},
    backend::ConnectionChange,
    shell::line,
    win,
};

/// How long the button says that the address was copied.
const SAID: Duration = Duration::from_secs(2);

const NO_STATUS: &str = "서버 상태 응답이 꺼져 있어 접속이 되어도 확인할 수 없습니다";

/// While Windows asks the user.
pub(super) const ASKED: &str = "Windows의 확인을 기다리는 중";

/// What a line of the card says of one thing that may be in the way.
enum Found {
    Fine,
    Wrong,
    /// It cannot be told.
    Unsure,
}

/// What may be in the way, as it is said; it goes on saying it while it closes.
#[derive(Clone)]
struct Why {
    server: String,
    only_here: bool,
    answers: bool,
    asked: Option<Asked>,
    wall: Option<Wall>,
    allowing: bool,
    any_allowing: bool,
    router: Option<String>,
}

/// The lines of what may be in the way.
fn why_rows(
    said: Why,
    page: WeakEntity<ConnectionPage>,
    model: Entity<AppModel>,
) -> impl IntoElement + use<> {
    let settings = || {
        let model = model.clone();
        button("reach-settings", "설정 열기", BtnStyle::Secondary)
            .compact()
            .on_click(move |_, _, cx| {
                model.update(cx, |model, cx| model.open(Page::Settings, cx));
            })
            .into_any_element()
    };
    let (found, words, action) = if said.only_here {
        (Found::Wrong, ONLY_HERE, Some(settings()))
    } else if !said.answers {
        (Found::Wrong, NO_STATUS, Some(settings()))
    } else {
        (Found::Fine, "켜져 있습니다", None)
    };
    let server_row = why("reach-why-server", found, "서버", words, action);
    let server = said.server.clone();
    let firewall = firewall_row(&said, page.clone());

    let router = reveal(
        format!("reach-why-router-{server}"),
        said.router,
        move |words, _, _| {
            let page = page.clone();
            let guide = button("reach-why-guide", "여는 방법", BtnStyle::Secondary)
                .compact()
                .on_click(move |_: &ClickEvent, window, cx| {
                    let _ = page.update(cx, |page, cx| page.open_guide(window, cx));
                })
                .into_any_element();
            why(
                "reach-why-router",
                Found::Wrong,
                "공유기",
                words,
                Some(guide),
            )
        },
    )
    .gap(size::WHY_GAP);

    div()
        .flex()
        .flex_col()
        .gap(size::WHY_GAP)
        .mt(size::WHY_ABOVE)
        .child(server_row)
        .child(firewall)
        .child(router)
}

fn firewall_row(said: &Why, page: WeakEntity<ConnectionPage>) -> AnyElement {
    const NAME: &str = "Windows 방화벽";
    let (found, words) = match said.wall {
        _ if said.asked.is_none() => (Found::Unsure, "Java를 찾을 수 없습니다"),
        None => (Found::Unsure, "확인하는 중"),
        Some(Wall::Open) => (Found::Fine, "허용되어 있습니다"),
        Some(Wall::Blocked { .. }) => (Found::Wrong, "막고 있습니다"),
        Some(Wall::Unknown) => (Found::Unsure, "알 수 없습니다"),
    };
    let by_rule = said.wall == Some(Wall::Blocked { by_rule: true });
    let offers = matches!(said.wall, Some(Wall::Blocked { .. } | Wall::Unknown));
    let (allowing, any) = (said.allowing, said.any_allowing);
    let action = said
        .asked
        .clone()
        .filter(|_| offers || allowing)
        .map(|asked| {
            let id = said.server.clone();
            let label = match allowing {
                true => "허용하는 중",
                false => "허용하기",
            };
            let allow = button("reach-allow", label, BtnStyle::Secondary)
                .compact()
                .disabled(any)
                .on_click(move |_: &ClickEvent, window, cx| {
                    let asked = asked.clone();
                    let _ = page.update(cx, |page, cx| {
                        if by_rule {
                            page.ask_to_switch_off(&id, asked, window, cx);
                        } else {
                            let owner = win::own_window();
                            page.model.update(cx, |model, cx| {
                                model.allow_in_firewall(&id, asked, false, owner, cx);
                            });
                        }
                    });
                });
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(size::CHIP_GAP)
                .children(allowing.then(|| turning("reach-turning", ASKED)))
                .child(allow)
                .into_any_element()
        });
    why("reach-why-wall", found, NAME, words, action)
}

/// A line of what may be in the way.
fn why(
    id: &'static str,
    found: Found,
    name: &'static str,
    said: impl Into<SharedString>,
    action: Option<AnyElement>,
) -> AnyElement {
    let mark = match found {
        Found::Fine => Some((IconName::Check, color::RUN)),
        Found::Wrong => Some((IconName::X, color::FAIL)),
        Found::Unsure => None,
    };
    div()
        .flex()
        .items_center()
        .gap(size::WHY_COLUMNS)
        .min_h(size::WHY_ROW)
        .pl(size::WHY_PAD_LEFT)
        .pr(size::WHY_PAD_RIGHT)
        .rounded(radius::CONTROL)
        .bg(color::MAIN)
        .child(
            div()
                .flex_none()
                .w(size::WHY_ICON)
                .children(mark.map(|(name, color)| icon(name, size::ICON, color))),
        )
        .child(
            div()
                .flex_none()
                .w(size::WHY_NAME)
                .text(text::LABEL)
                .child(line((id, 0usize), name)),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_color(color::DIM)
                .child(line((id, 1usize), said)),
        )
        .children(action)
        .into_any_element()
}

impl ConnectionPage {
    pub(super) fn address_card(
        &mut self,
        now: &Now<'_>,
        game: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let server = self.server.clone().unwrap_or_default();
        let headline = now.headline();
        let port = now.server_port();
        let address = now.connection.kept.address(port);
        let known = address.is_some();
        let bad = headline == Headline::Closed;
        // While the header offers to start the server, that is the blue button.
        let starts = now
            .state
            .is_some_and(|state| state.is_off() || *state == RunState::Unknown);

        let big = match &address {
            Some(address) => div()
                .text(text::NUMBER)
                .tabular()
                .child(line("reach-address", address.clone())),
            None => div()
                .text(text::SERVER_NAME)
                .text_color(color::DIM)
                .child(line("reach-address", "확인하면 나옵니다")),
        };

        let copy = known.then(|| {
            let copied = self.copied.is_some();
            let (label, icon) = match copied {
                true => ("복사했습니다", IconName::Check),
                false => ("복사", IconName::Copy),
            };
            let style = match bad || starts {
                true => BtnStyle::Secondary,
                false => BtnStyle::Primary,
            };
            button("reach-copy", label, style)
                .icon(icon)
                .on_click(cx.listener(move |page, _: &ClickEvent, _, cx| page.copy(cx)))
        });

        let label = match now.connection.kept.checked(port) {
            Some(_) => "다시 확인",
            None => "확인",
        };
        let style = match known && !bad || starts {
            true => BtnStyle::Secondary,
            false => BtnStyle::Primary,
        };
        let check = {
            let id = server.clone();
            let why = match headline {
                Headline::Checking => Some("확인하는 중"),
                Headline::NotOn(why) => Some(why),
                _ if !now.on => Some("서버를 켜면 확인할 수 있습니다"),
                _ => None,
            };
            let check = button("reach-check", label, style)
                .disabled(why.is_some() || now.waits.is_some())
                .on_click(cx.listener(move |page, _: &ClickEvent, window, cx| {
                    page.press_check(&id, window, cx);
                }));
            match why {
                Some(why) => check.reason(why),
                None => check,
            }
        };

        let place = self.menu_place.clone();
        let menu = {
            let id = server.clone();
            let own_domain = now.connection.kept.domain.is_some();
            let focus = keyed_focus(&"reach-address-menu".into(), window, cx);
            div()
                .flex_none()
                .on_prepaint(move |bounds, _, _| place.set(bounds))
                .child(
                    icon_button("reach-address-menu", IconName::Ellipsis, "주소 메뉴")
                        .track_focus(&focus)
                        .on_click(cx.listener(move |page, _: &ClickEvent, window, cx| {
                            page.open_address_menu(&id, own_domain, window, cx);
                        })),
                )
        };

        let said = {
            let dot = headline.dot();
            let when = now.when(SystemTime::now());
            let after = match headline {
                Headline::Moved => Some("친구에게 새 주소를 알려 주세요".to_string()),
                _ => when,
            };
            let waits = now.waits.map(|left| format!("{left}초 뒤 다시 확인"));
            div()
                .flex()
                .items_center()
                .gap(size::CHIP_GAP)
                .min_h(size::REACH_SAID)
                .children(dot.map(status_dot))
                .child(
                    div()
                        .min_w_0()
                        .when(dot.is_some(), |this| this.text(text::LABEL))
                        .when(dot.is_none(), |this| this.text_color(color::DIM))
                        .child(line("reach-status", headline.words())),
                )
                .children(
                    after
                        .into_iter()
                        .chain(waits)
                        .enumerate()
                        .map(|(ix, said)| {
                            div()
                                .text(text::CAPTION)
                                .text_color(color::DIM)
                                .child(line(("reach-when", ix), said))
                        }),
                )
        };

        // Below the headline, unless it is what the headline says.
        let moved = now.connection.kept.moved.is_some() && headline != Headline::Moved;
        let home = now.moved_at_home() && headline != Headline::HomeMoved;
        let notes = [
            now.astray(),
            moved.then_some(Headline::Moved.words()),
            home.then_some(HOME_MOVED),
        ];
        // They are counted as they are seen.
        let mut count = 0..;
        let notes = notes.into_iter().enumerate().map(|(ix, note)| {
            let note = note.and_then(|note| Some((count.next()?, note)));
            reveal(
                format!("reach-noted-{ix}-{server}"),
                note,
                |(ix, note): (usize, &'static str), _, _| {
                    div()
                        .flex()
                        .items_center()
                        .gap(size::CHIP_GAP)
                        .min_h(size::REACH_SAID)
                        .child(status_dot(mcsm_ui::Dot::Wait))
                        .child(div().min_w_0().child(line(("reach-note", ix), note)))
                },
            )
        });

        let model = self.model.clone();
        let anyone = reveal(
            format!("reach-anyone-{server}"),
            now.anyone(game),
            move |words, _, _| {
                div()
                    .flex()
                    .items_center()
                    .gap(size::CHIP_GAP)
                    .mt(size::WHY_ABOVE)
                    .child(
                        div()
                            .min_w_0()
                            .text_color(color::WAIT)
                            .child(line("reach-anyone", words)),
                    )
                    .child(
                        button("reach-whitelist", "화이트리스트", BtnStyle::Secondary)
                            .compact()
                            .on_click(move |_, _, cx| {
                                model.update(cx, |model, cx| model.open_whitelist(cx));
                            }),
                    )
            },
        );

        let rows = now.shows_why().then(|| {
            let model = self.model.read(cx);
            Why {
                server: server.clone(),
                only_here: now.connection.says.only_here,
                answers: now.connection.says.answers,
                asked: now.connection.asked.clone(),
                wall: now.connection.wall,
                allowing: model.reach_allowing(&server),
                any_allowing: model.reach_any_allowing(),
                router: now.router(),
            }
        });
        let (page, model) = (cx.entity().downgrade(), self.model.clone());

        card()
            .flex_none()
            .p(size::REACH_PAD)
            .mb(size::CARD_GAP)
            .child(
                div()
                    .text(text::HEADING)
                    .child(line("reach-title", "친구에게 줄 주소")),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(size::ACTIONS_GAP)
                    .mt(size::REACH_LINE_ABOVE)
                    .mb(size::REACH_LINE_BELOW)
                    .child(div().flex_1().min_w_0().truncate().child(big))
                    .children(copy)
                    .child(check)
                    .child(menu),
            )
            .child(said)
            .children(notes)
            .child(anyone)
            .child(reveal(
                format!("reach-why-{server}"),
                rows,
                move |rows, _, _| why_rows(rows, page, model),
            ))
            .into_any_element()
    }

    fn copy(&mut self, cx: &mut Context<Self>) {
        let port = self.server_port();
        let address = self
            .connection()
            .and_then(|connection| connection.kept.address(port));
        let Some(address) = address else {
            return;
        };
        cx.write_to_clipboard(ClipboardItem::new_string(address));
        self.copied = Some(cx.spawn(async move |page, cx| {
            cx.background_executor().timer(SAID).await;
            let _ = page.update(cx, |page, cx| {
                page.copied = None;
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn open_address_menu(
        &mut self,
        server: &str,
        own_domain: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let at = self.menu_place.get();
        let place = gpui_kit::point(
            at.right() - size::CONTEXT_MENU,
            at.bottom() + size::CONTENT_MENU_GAP,
        );
        let entry = if own_domain {
            let (model, server) = (self.model.clone(), server.to_string());
            menu_entry(
                "reach-domain-off",
                "인터넷 주소 쓰기",
                IconName::Undo2,
                move |_, cx| {
                    model.update(cx, |model, cx| {
                        model.change_connection(&server, ConnectionChange::Domain(None), cx);
                    });
                },
            )
        } else {
            let (page, server) = (cx.entity().downgrade(), server.to_string());
            menu_entry(
                "reach-domain-on",
                "내 도메인 쓰기",
                IconName::Globe,
                move |window, cx| {
                    let _ = page.update(cx, |page, cx| page.ask_domain(&server, window, cx));
                },
            )
        };
        mcsm_ui::context_menu("주소 메뉴")
            .entry(entry)
            .open(place, window, cx);
    }
}
