//! The files of a tab: those that come with the server, and those for friends
//! only, which alone are chosen here.

use gpui_kit::{
    AnyElement, Context, InteractiveElement as _, IntoElement, ParentElement as _, Role,
    SharedString, StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, Window,
    base::ElementExt as _, div, point, prelude::FluentBuilder as _,
};
use mcsm_link::Place;
use mcsm_ui::{
    IconName, card, checkbox, context_menu, face, icon_button, keyed_focus, menu_entry,
    tokens::{StyledText as _, color, radius, size, text as style},
    with_scrollbar,
};

use super::{
    FriendsPage,
    text::{self, Came, Row},
};
use crate::pages::{content::find::modrinth_page, group_head, nothing_yet, people};

impl FriendsPage {
    pub(super) fn list(
        &self,
        place: Place,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (Some(choices), Some(sent)) = (self.choices(), self.sent()) else {
            return nothing_yet("friends-wait", "파일을 확인하는 중", []).into_any_element();
        };
        let (server, own) = text::rows(choices, sent, place);
        if server.is_empty() && own.is_empty() {
            return nothing_yet("friends-none", text::none_of(place), []).into_any_element();
        }
        // As high as its lines, and no higher than there is room for.
        let heads = usize::from(!server.is_empty()) + usize::from(!own.is_empty());
        let apart = match heads {
            2 => size::CONTROL_GAP,
            _ => gpui_kit::Pixels::ZERO,
        };
        let height = size::CONTENT_ROW * (server.len() + own.len()) as f32
            + size::GROUP_HEAD * heads as f32
            + apart
            + size::FILE_LIST_PAD * 2.;
        let mut lines = Vec::new();
        if !server.is_empty() {
            lines.push(group_head("friends-of-server", "서버와 함께").into_any_element());
        }
        let count = server.len();
        lines.extend(
            server
                .into_iter()
                .enumerate()
                .map(|(ix, row)| self.row(place, ix, row, window, cx)),
        );
        if !own.is_empty() {
            let head = group_head("friends-own", "친구에게만");
            let head = head.when(count > 0, |head| head.mt(size::CONTROL_GAP));
            lines.push(head.into_any_element());
        }
        lines.extend(
            own.into_iter()
                .enumerate()
                .map(|(ix, row)| self.row(place, count + ix, row, window, cx)),
        );
        let inner = div()
            .id("friends-list")
            .test_support()
            .role(Role::List)
            .aria_label("보낼 파일")
            .size_full()
            .min_h_0()
            .flex()
            .flex_col()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .children(lines);
        let area = card()
            .flex()
            .flex_col()
            .size_full()
            .min_h_0()
            .p(size::FILE_LIST_PAD)
            .pr(size::BAR_ROOM)
            .child(inner);
        with_scrollbar(area, "friends-bar", &self.scroll, size::FILE_LIST_PAD)
            .h(height)
            .flex_shrink(1.0)
            .into_any_element()
    }

    fn row(
        &self,
        place: Place,
        ix: usize,
        row: Row,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let first = row.title.chars().next();
        let first: String = first.map_or_else(String::new, |c| c.to_uppercase().collect());
        let tile = face("", people::text::tile(&row.title))
            .size(size::FRIENDS_FACE)
            .rounded(radius::CONTROL)
            .text(style::HEADING)
            .child(div().child(first));
        let under = row.under();
        let words = div()
            .flex_1()
            .min_w_0()
            .child(div().truncate().text(style::LABEL).child(row.title.clone()))
            .child(
                div()
                    .truncate()
                    .text(style::CAPTION)
                    .text_color(match (row.unsent, &row.from) {
                        (Some(_), _) | (_, Came::Web) => color::WAIT,
                        _ => color::DIM,
                    })
                    .child(under.clone()),
            );
        let line = div()
            .id(("friends-row", ix))
            .test_support()
            .role(Role::ListItem)
            .aria_label(SharedString::from(row.title.clone()))
            .aria_description(SharedString::from(under))
            .flex()
            .flex_none()
            .h(size::CONTENT_ROW)
            .items_center()
            .gap(size::CONTENT_ROW_GAP)
            .px(size::CONTENT_ROW_PAD_X)
            .child(tile)
            .child(words);
        let Some(must) = row.own else {
            // As wide as the button of a line that has one.
            return line
                .child(div().flex_none().w(size::CONTROL_SMALL))
                .into_any_element();
        };
        let (name, title) = (row.name.clone(), row.title.clone());
        let id = SharedString::from(format!("friends-must-{ix}"));
        let page = cx.entity().downgrade();
        let tick = checkbox(id, "필수", must)
            .read_as(format!("{title} 필수"))
            .on_change({
                let name = name.clone();
                move |on, _, cx| {
                    let _ = page.update(cx, |page, cx| {
                        page.set_must(place, name.clone(), on, cx);
                    });
                }
            });
        let key = format!("row-{name}");
        let places = self.places.clone();
        let of = key.clone();
        let menu_id = SharedString::from(format!("friends-menu-{ix}"));
        let more = div()
            .flex_none()
            .on_prepaint(move |bounds, _, _| {
                places.borrow_mut().insert(of.clone(), bounds);
            })
            .child(
                icon_button(
                    menu_id.clone(),
                    IconName::Ellipsis,
                    &format!("{title} 메뉴"),
                )
                .small()
                .track_focus(&keyed_focus(&menu_id.into(), window, cx))
                .on_click(cx.listener(move |page, _, window, cx| {
                    page.row_menu(place, &row, &key, window, cx);
                })),
            );
        // A shader is never required, so there is nothing to tick.
        let tick = (place != Place::Shader).then(|| div().flex_none().child(tick));
        line.children(tick).child(more).into_any_element()
    }

    /// Opens a menu below the button that is known by `key`.
    pub(super) fn below(&self, key: &str) -> Option<gpui_kit::Point<gpui_kit::Pixels>> {
        let places = self.places.borrow();
        let button = places.get(key)?;
        let left = button.right() - size::CONTEXT_MENU;
        Some(point(left, button.bottom() + size::CONTENT_MENU_GAP))
    }

    fn row_menu(
        &mut self,
        place: Place,
        row: &Row,
        key: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(at) = self.below(key) else {
            return;
        };
        let mut menu = context_menu(row.title.clone());
        let web = match &row.from {
            Came::Modrinth(project) => modrinth_page(text::section(place), project),
            _ => None,
        };
        if let Some(web) = web {
            menu = menu
                .entry(menu_entry(
                    "friends-web",
                    "Modrinth에서 보기",
                    IconName::Globe,
                    move |_, cx| cx.open_url(&web),
                ))
                .split();
        }
        let page = cx.entity().downgrade();
        let (name, title) = (row.name.clone(), row.title.clone());
        menu = menu.entry(
            menu_entry(
                "friends-remove",
                "빼기",
                IconName::Trash,
                move |window, cx| {
                    let _ = page.update(cx, |page, cx| {
                        page.remove(place, name.clone(), title.clone(), window, cx);
                    });
                },
            )
            .danger(),
        );
        menu.open(at, window, cx);
    }
}
