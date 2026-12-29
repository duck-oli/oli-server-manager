//! Over the tab of all: who came with the launcher and is not on the whitelist.
//! One of them is put on it, or taken off this card.

use std::time::SystemTime;

use gpui_kit::{
    AnyElement, ClickEvent, Context, InteractiveElement as _, IntoElement, ParentElement as _,
    Role, SharedString, StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, div,
};
use mcsm_ui::{
    BtnStyle, IconName, button, card, face, icon_button,
    tokens::{StyledText as _, color, size, text as style},
    with_scrollbar,
};

use super::{PeoplePage, menu, text};
use crate::{app::Line, pages::group_head};

impl PeoplePage {
    pub(super) fn asked_card(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let server = self.server.clone()?;
        let read = self.model.read(cx);
        let asked = read.asked().to_vec();
        if asked.is_empty() {
            return None;
        }
        let now = SystemTime::now();
        let rows = asked.into_iter().map(|one| {
            // A line and its buttons are known by who it is: the keyboard stays
            // with them as others come and go. A name is in the list once.
            let key =
                |part: &str| SharedString::from(format!("asked-{part}-{server}/{}", one.name));
            let line = Line::Player(one.name.clone());
            let doing = read.player_doing(&server, &line);
            let held = menu::held(read, &server, &line);
            let under = match doing {
                Some(doing) => text::doing(doing).to_string(),
                None => text::came_at(one.at, now),
            };
            let first = one.name.trim_start_matches('.').chars().next();
            let first: String = first.map_or_else(String::new, |c| c.to_uppercase().collect());
            let tile = face("", text::tile(&one.name))
                .size(size::USER_FACE)
                .text(style::HEADING)
                .child(div().child(first));
            let add = button(key("add"), "화이트리스트에 추가", BtnStyle::Secondary)
                .name(format!("{} 화이트리스트에 추가", one.name))
                .compact()
                .disabled(held.is_some() || doing.is_some())
                .on_click({
                    let (model, server, one) = (self.model.clone(), server.clone(), one.clone());
                    move |_: &ClickEvent, _, cx| {
                        model.update(cx, |model, cx| model.admit(&server, &one, cx));
                    }
                });
            let add = match held {
                Some(why) => add.reason(why),
                None => add,
            };
            let gone = icon_button(key("off"), IconName::X, &format!("{} 지우기", one.name))
                .small()
                .disabled(doing.is_some())
                .on_click({
                    let (model, server) = (self.model.clone(), server.clone());
                    let name = one.name.clone();
                    move |_, _, cx| {
                        model.update(cx, |model, cx| model.turn_away(&server, &name, cx));
                    }
                });
            div()
                .id(key("row"))
                .test_support()
                .role(Role::Group)
                .aria_label(SharedString::from(one.name.clone()))
                .aria_description(SharedString::from(under.clone()))
                .flex()
                .flex_none()
                .h(size::USER_ROW)
                .items_center()
                .gap(size::USER_ROW_GAP)
                .px(size::USER_ROW_PAD_X)
                .child(tile)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(div().truncate().child(one.name.clone()))
                        .child(
                            div()
                                .truncate()
                                .text(style::CAPTION)
                                .text_color(color::DIM)
                                .child(under),
                        ),
                )
                .child(add)
                .child(gone)
        });
        let rows: Vec<_> = rows.collect();
        let list = div()
            .id("asked-rows")
            .max_h(size::USER_ROW * size::ASKED_ROWS)
            .overflow_y_scroll()
            .track_scroll(&self.asked_scroll)
            .flex()
            .flex_col()
            .children(rows);
        Some(
            card()
                .flex()
                .flex_col()
                .flex_none()
                .p(size::FILE_LIST_PAD)
                .pr(size::BAR_ROOM)
                .mb(size::CARD_GAP)
                .child(group_head("asked-head", "접속하려는 사람"))
                .child(with_scrollbar(
                    list,
                    "asked-bar",
                    &self.asked_scroll,
                    gpui_kit::Pixels::ZERO,
                ))
                .into_any_element(),
        )
    }
}
