//! What the server has of a kind, in the order the design gives: what the owner sends
//! before all else. What the game may be without has a switch.

use gpui_kit::{
    AnyElement, Context, FocusHandle, InteractiveElement as _, IntoElement, KeyDownEvent,
    MouseButton, ParentElement as _, Role, ScrollStrategy, SharedString,
    StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, UniformListScrollHandle,
    Window, div, prelude::FluentBuilder as _, uniform_list,
};
use mcsm_link::{File, Place, Source};
use mcsm_ui::{
    card, focus_mark, switch,
    tokens::{self, StyledText as _, color, radius, size, text},
    with_scrollbar,
};

use crate::{
    fit::{self, Ask},
    line::with,
    pages::server::name_of,
    parts::{cut, said, tile},
    shell::Shell,
    shown::{Files, Id, Shown},
};

pub(crate) struct Contents {
    focus: FocusHandle,
    /// The line the keyboard stands at.
    cursor: usize,
    /// The list that is of.
    of: Option<(Id, Place)>,
    scroll: UniformListScrollHandle,
}

impl Contents {
    pub(crate) fn new(cx: &mut Context<Shell>) -> Contents {
        Contents {
            focus: cx.focus_handle(),
            cursor: 0,
            of: None,
            scroll: UniformListScrollHandle::new(),
        }
    }
}

/// A line of the list.
struct Row {
    file: File,
    said: String,
    /// It says what the friend has to do.
    warns: bool,
    /// The owner sent it since the friend agreed last.
    is_new: bool,
    /// `None` for what the game may not be without.
    on: Option<bool>,
}

/// `None` while the list of the server is not known.
fn rows(shown: &Shown, id: &Id, place: Place) -> Option<Vec<Row>> {
    let of = shown.of.get(id)?;
    let plan = match &of.files {
        Files::Known(known) => Some(&known.plan),
        _ => None,
    };
    let is_new = |file: &File| {
        plan.is_some_and(|plan| {
            matches!(plan.ask, Ask::NewFromHost(_)) && plan.from_host.contains(&file.sha512)
        })
    };
    let by_hand = |file: &File| {
        plan.is_some_and(|plan| plan.by_hand.iter().any(|web| web.sha512 == file.sha512))
    };
    let files = of.pack.as_ref()?.files.iter();
    let mut rows: Vec<Row> = files
        .filter(|file| file.place == place)
        .map(|file| {
            let warns = by_hand(file);
            let from = match file.from {
                Source::Host => "서버 주인이 보냄",
                Source::Modrinth { .. } => "Modrinth",
                Source::Web { .. } => "CurseForge",
            };
            let said = match (warns, &file.number) {
                (true, _) => "직접 받아야 합니다".to_string(),
                (false, Some(number)) => format!("{number}, {from}"),
                (false, None) => from.to_string(),
            };
            Row {
                said,
                warns,
                is_new: is_new(file),
                on: (!fit::must(file)).then(|| !of.own.is_off(place, &file.name)),
                file: file.clone(),
            }
        })
        .collect();
    // The others stay as they come.
    rows.sort_by_key(|row| !matches!(row.file.from, Source::Host));
    Some(rows)
}

impl Shell {
    pub(crate) fn contents_list(
        &mut self,
        id: &Id,
        place: Place,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let list = Some((id.clone(), place));
        if self.server.contents.of != list {
            self.server.contents.of = list;
            self.server.contents.cursor = 0;
            self.server
                .contents
                .scroll
                .scroll_to_item(0, ScrollStrategy::Top);
        }
        let name = name_of(place);
        let Some(count) = rows(self.shown(cx), id, place).map(|rows| rows.len()) else {
            return div().into_any_element();
        };
        if count == 0 {
            return div()
                .flex()
                .justify_center()
                .py(size::FOUND_NONE_PAD_Y)
                .text_color(color::DIM)
                .child(said(
                    "contents-none",
                    format!("{} 없습니다", with(name, "이", "가")),
                ))
                .into_any_element();
        }
        self.server.contents.cursor = self.server.contents.cursor.min(count - 1);
        let of = (id.clone(), place);
        let lines = uniform_list(
            "contents-rows",
            count,
            cx.processor(move |shell, range: std::ops::Range<usize>, window, cx| {
                let rows = rows(shell.shown(cx), &of.0, of.1).unwrap_or_default();
                let count = rows.len();
                let rows = rows.into_iter().enumerate();
                rows.skip(range.start)
                    .take(range.len())
                    .map(|(at, row)| shell.contents_row(&of.0, at, count, row, window, cx))
                    .collect::<Vec<_>>()
            }),
        )
        .size_full()
        .track_scroll(&self.server.contents.scroll);
        let list = div()
            .id("contents-list")
            .test_support()
            .role(Role::ListBox)
            .aria_label(SharedString::from(format!("{name} 목록")))
            .track_focus(
                &self
                    .server
                    .contents
                    .focus
                    .clone()
                    .tab_index(0)
                    .tab_stop(true),
            )
            .size_full()
            .on_key_down(cx.listener(move |shell, event, _, cx| {
                shell.contents_key(event, count, cx);
            }))
            .child(lines);
        let high = size::CONTENT_ROW * count as f32;
        let list = with_scrollbar(
            list,
            "contents-bar",
            &self.server.contents.scroll,
            gpui_kit::Pixels::ZERO,
        );
        card()
            .flex()
            .flex_col()
            .min_h_0()
            .p(size::FILE_LIST_PAD)
            .child(
                div()
                    .flex_none()
                    .px(size::CONTENT_ROW_PAD_X)
                    .text(text::CAPTION)
                    .text_color(color::DIM)
                    .pb(size::SETTINGS_GROUP_BELOW)
                    .pt(size::SETTINGS_GROUP_BELOW)
                    .child(said("contents-of-server", "서버")),
            )
            .child(list.h(high).flex_shrink(1.))
            .into_any_element()
    }

    fn contents_row(
        &self,
        id: &Id,
        at: usize,
        count: usize,
        row: Row,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let list = &self.server.contents;
        let cursor = list.cursor == at;
        let focused = cursor && list.focus.is_focused(window) && window.last_input_was_keyboard();
        let Row {
            file,
            said: says,
            warns,
            is_new,
            on,
        } = row;
        let title = file.title.clone();
        let dimmed = match on {
            Some(false) => tokens::OFF_OPACITY,
            _ => 1.,
        };
        let ground = color::SERVER_TILES[at % color::SERVER_TILES.len()];
        let is_on = match on {
            Some(true) => ", 켜짐",
            Some(false) => ", 꺼짐",
            None => "",
        };
        let new = if is_new { "새 모드, " } else { "" };
        let toggle = on.map(|on| {
            let (id, name) = (id.clone(), file.name.clone());
            let launcher = self.launcher.clone();
            let place = file.place;
            switch(
                SharedString::from(format!("content-on-{}", file.name)),
                format!("{title} 켜기"),
                on,
            )
            .tab_stop(cursor)
            .on_change(move |on, _, cx| {
                launcher.read(cx).desk().turn(&id, place, &name, on);
            })
        });
        div()
            .id(("contents-row", at))
            .test_support()
            .role(Role::ListBoxOption)
            .aria_label(SharedString::from(title.clone()))
            .aria_description(SharedString::from(format!("{new}{says}{is_on}")))
            .aria_selected(cursor)
            .aria_position_in_set(at + 1)
            .aria_size_of_set(count)
            // The list has the focus; this is what is read.
            .when(cursor, |this| this.aria_active_descendant())
            .relative()
            .h(size::CONTENT_ROW)
            .w_full()
            .flex()
            .items_center()
            .gap(size::CONTENT_ROW_GAP)
            .pl(size::CONTENT_ROW_PAD_X)
            // The menu of a line has its place here, as the friend's own have one.
            .pr(size::CONTENT_ROW_PAD_X + size::CONTENT_ROW_GAP + size::ICON_BUTTON_SMALL)
            .rounded(radius::CONTROL)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |shell, _, _, cx| {
                    shell.server.contents.cursor = at;
                    cx.notify();
                }),
            )
            .child(tile(&title, ground, size::CONTENT_TILE).opacity(dimmed))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(div().opacity(dimmed).child(cut(
                        ("content-name", at),
                        title,
                        text::LABEL,
                        focused,
                    )))
                    .child(
                        div()
                            .text(text::CAPTION)
                            .text_color(if warns { color::WAIT } else { color::DIM })
                            .truncate()
                            .child(says),
                    ),
            )
            .when(is_new, |this| {
                this.child(
                    div()
                        .flex_none()
                        .px(size::BADGE_PAD_X)
                        .py(size::BADGE_PAD_Y)
                        .rounded(radius::BADGE)
                        .bg(color::ACCENT)
                        .text(text::BADGE)
                        .text_color(color::ON_ACCENT)
                        .child("새 모드"),
                )
            })
            .children(toggle)
            .when(focused, |this| {
                let out = size::FOCUS_LINE + size::FOCUS_GAP;
                let mark = focus_mark(&list.focus, radius::CONTROL, window);
                this.child(
                    div()
                        .absolute()
                        .top(out)
                        .bottom(out)
                        .left(out)
                        .right(out)
                        .children(mark),
                )
            })
            .into_any_element()
    }

    /// The arrows go from line to line, and Space turns what the line is of on or off.
    fn contents_key(&mut self, event: &KeyDownEvent, count: usize, cx: &mut Context<Self>) {
        if event.keystroke.modifiers.modified() {
            return;
        }
        let list = &mut self.server.contents;
        let last = count.saturating_sub(1);
        list.cursor = match event.keystroke.key.as_str() {
            "down" => (list.cursor + 1).min(last),
            "up" => list.cursor.saturating_sub(1),
            "home" => 0,
            "end" => last,
            "space" if !event.is_held => return self.turn_at_cursor(cx),
            _ => return,
        };
        list.scroll
            .scroll_to_item(list.cursor, ScrollStrategy::Nearest);
        cx.stop_propagation();
        cx.notify();
    }

    fn turn_at_cursor(&mut self, cx: &mut Context<Self>) {
        let list = &self.server.contents;
        let Some((id, place)) = list.of.clone() else {
            return;
        };
        let rows = rows(self.shown(cx), &id, place).unwrap_or_default();
        let row = rows.get(list.cursor);
        if let Some((row, on)) = row.and_then(|row| Some((row, row.on?))) {
            cx.stop_propagation();
            let desk = self.launcher.read(cx).desk();
            desk.turn(&id, place, &row.file.name, !on);
        }
    }
}
