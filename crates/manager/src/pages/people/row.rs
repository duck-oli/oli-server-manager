//! One line of the page of players.

use std::time::SystemTime;

use gpui_kit::{
    AnyElement, ClickEvent, Context, InteractiveElement as _, IntoElement, MouseButton,
    MouseDownEvent, ParentElement as _, Role, SharedString, StatefulInteractiveElement as _,
    Styled as _, TestSupportExt as _, Window, base::ElementExt as _, div,
    prelude::FluentBuilder as _,
};
use mcsm_core::people::lists::List;
use mcsm_ui::{
    BtnStyle, Dot, IconName, button, face, focus_mark, icon, icon_button, keyed_focus, status_dot,
    tokens::{StyledText as _, color, radius, size, text as style},
};

use super::{PeoplePage, Shown, Tab, menu, text};
use crate::app::{Act, Doing};

/// What a line is made of, beyond the name.
struct Said {
    under: String,
    /// The dot of one who is there.
    is_there: bool,
    badges: Vec<(&'static str, bool)>,
}

fn said(shown: &Shown<'_>, tab: Tab, doing: Option<Doing>, now: SystemTime) -> Said {
    let (under, is_there, badges) = match shown {
        Shown::Address(ban) => (text::ip_ban(ban, now), false, Vec::new()),
        Shown::Person(person) => match (tab, &person.ban) {
            (Tab::Banned, Some(ban)) => (text::ban(ban, now), false, Vec::new()),
            _ => {
                let badges = [
                    (person.op.is_some(), "OP", false),
                    (person.allowed, "화이트리스트", false),
                    (person.ban.is_some(), "밴", true),
                ];
                let badges = badges.into_iter().filter(|(has, ..)| *has);
                (
                    text::when_there(person, now),
                    person.online,
                    badges.map(|(_, label, red)| (label, red)).collect(),
                )
            }
        },
    };
    match doing {
        Some(doing) => Said {
            under: text::doing(doing).to_string(),
            is_there: false,
            badges,
        },
        None => Said {
            under,
            is_there,
            badges,
        },
    }
}

impl PeoplePage {
    pub(super) fn row(
        &self,
        shown: &Shown<'_>,
        ix: usize,
        count: usize,
        cursor: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let server = self.server.clone()?;
        let tab = self.tab();
        let (name, key, line) = (shown.name().to_string(), shown.key(), shown.line());
        let read = self.model.read(cx);
        let doing = read.player_doing(&server, &line);
        let held = menu::blocked(read, &server);
        let is_running = menu::running(read, &server);
        let said = said(shown, tab, doing, SystemTime::now());
        let page = cx.entity().downgrade();

        let described = std::iter::once(said.under.as_str())
            .chain(said.badges.iter().map(|(label, _)| *label))
            .collect::<Vec<_>>()
            .join(", ");

        let letter: AnyElement = match shown {
            Shown::Address(_) => icon(IconName::Globe, size::ICON, color::NAV).into_any_element(),
            Shown::Person(_) => {
                let first = name.trim_start_matches('.').chars().next();
                let first = first.map_or_else(String::new, |c| c.to_uppercase().collect());
                div().child(first).into_any_element()
            }
        };
        let tile = face("", text::tile(&name))
            .size(size::USER_FACE)
            .text(style::HEADING)
            .child(letter);

        let under = div()
            .flex()
            .items_center()
            .gap(size::USER_BADGE_GAP)
            .min_w_0()
            .text(style::CAPTION)
            .text_color(color::DIM)
            .when(said.is_there, |this| this.child(status_dot(Dot::Run)))
            .child(div().min_w_0().truncate().child(said.under.clone()));

        // What stands at the right: the ban is taken off in its tab, and else
        // the menu has all there is to do.
        let places = self.places.clone();
        let of = key.clone();
        let trailing = div().flex_none().on_prepaint(move |bounds, _, _| {
            places.borrow_mut().insert(of.clone(), bounds);
        });
        let trailing = match tab {
            Tab::Banned => {
                let act = match shown {
                    Shown::Address(ban) => Some(Act::PardonIp(ban.ip.clone())),
                    Shown::Person(person) => person.uuid.map(|uuid| {
                        Act::Pardon(mcsm_core::people::Account {
                            name: person.name.clone(),
                            uuid,
                        })
                    }),
                };
                // The commands take no address of the new kind.
                let is_new_kind = matches!(shown, Shown::Address(ban) if ban.ip.contains(':'));
                let list = match shown {
                    Shown::Address(_) => List::BannedIps,
                    Shown::Person(_) => List::Banned,
                };
                let why = held
                    .map(str::to_string)
                    .or_else(|| self.is_unread(list).then(|| text::unreadable(list)))
                    .or_else(|| {
                        (is_new_kind && is_running)
                            .then(|| "서버를 끈 뒤에 풀 수 있습니다".to_string())
                    });
                let model = self.model.clone();
                let server = server.clone();
                let pardon = button(
                    SharedString::from(format!("user-pardon-{key}")),
                    "밴 풀기",
                    BtnStyle::Secondary,
                )
                .name(format!("{name} 밴 풀기"))
                .compact()
                .tab_stop(cursor)
                .disabled(why.is_some() || doing.is_some() || act.is_none())
                .on_click(move |_: &ClickEvent, _, cx| {
                    if let Some(act) = act.clone() {
                        model.update(cx, |model, cx| model.change_player(&server, act, cx));
                    }
                });
                let pardon = match why {
                    Some(why) => pardon.reason(why),
                    None => pardon,
                };
                trailing.child(pardon)
            }
            _ => {
                let id = SharedString::from(format!("user-menu-{key}"));
                let (page, key) = (page.clone(), key.clone());
                trailing.child(
                    icon_button(id.clone(), IconName::Ellipsis, &format!("{name} 메뉴"))
                        .small()
                        .tab_stop(cursor)
                        .track_focus(&keyed_focus(&id.into(), window, cx))
                        .on_click(move |_, window, cx| {
                            let _ = page.update(cx, |page, cx| {
                                page.open_menu(&key, None, window, cx);
                            });
                        }),
                )
            }
        };

        let badges = (tab != Tab::Banned).then(|| {
            div()
                .flex()
                .flex_none()
                .gap(size::USER_BADGE_GAP)
                .children(said.badges.iter().map(|(label, red)| {
                    div()
                        .px(size::USER_BADGE_PAD_X)
                        .py(size::USER_BADGE_PAD_Y)
                        .rounded(radius::BADGE)
                        .bg(color::RAISED)
                        .text(style::BADGE)
                        .text_color(if *red { color::FAIL } else { color::TEXT })
                        .child(*label)
                }))
        });

        let out = size::FOCUS_LINE + size::FOCUS_GAP;
        let mark = (cursor && self.focus.is_focused(window)).then(|| {
            div()
                .absolute()
                .top(out)
                .bottom(out)
                .left(out)
                .right(out)
                .children(focus_mark(&self.focus, radius::CONTROL, window))
        });

        let row = div()
            .id(("user-row", ix))
            .test_support()
            .role(Role::ListBoxOption)
            .aria_label(SharedString::from(name.clone()))
            .aria_description(SharedString::from(described))
            .aria_selected(cursor)
            .aria_position_in_set(ix + 1)
            .aria_size_of_set(count)
            // The list has the focus; this is what is read.
            .when(cursor, |this| this.aria_active_descendant())
            .relative()
            .h(size::USER_ROW)
            .w_full()
            .flex()
            .items_center()
            .gap(size::USER_ROW_GAP)
            .px(size::USER_ROW_PAD_X)
            .rounded(radius::CONTROL)
            .hover(|row| row.bg(color::RAIL))
            .on_mouse_down(MouseButton::Left, {
                let (page, key) = (page.clone(), key.clone());
                move |_, _, cx| {
                    let _ = page.update(cx, |page, cx| page.point_at(&key, cx));
                }
            })
            .on_mouse_down(MouseButton::Right, {
                move |event: &MouseDownEvent, window, cx| {
                    let place = event.position;
                    let _ = page.update(cx, |page, cx| {
                        page.point_at(&key, cx);
                        page.open_menu(&key, Some(place), window, cx);
                    });
                }
            })
            .child(tile)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(div().text(style::LABEL).truncate().child(name))
                    .child(under),
            )
            .children(badges)
            .child(trailing)
            // Where the ⋯ is in the other tabs.
            .when(tab == Tab::Banned, |this| {
                this.child(div().flex_none().w(size::ICON_BUTTON_SMALL))
            })
            .children(mark);
        Some(row.into_any_element())
    }
}
