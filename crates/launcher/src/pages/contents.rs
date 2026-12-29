//! What there is of a kind: first what the friend put in, which can be turned off all at
//! once. Then what the server has, what the owner sends before all else, and where the game
//! may be without it with a switch.

use std::{cell::Cell, collections::HashSet, rc::Rc};

use gpui_kit::{
    AnyElement, Context, Div, ExternalPaths, FocusHandle, InteractiveElement as _, IntoElement,
    KeyDownEvent, MouseButton, MouseDownEvent, ParentElement as _, Pixels, Point, Role,
    ScrollHandle, SharedString, StatefulInteractiveElement as _, Styled as _, TestSupportExt as _,
    Window, base::ElementExt as _, div, point, prelude::FluentBuilder as _,
};
use mcsm_link::{File, Place, Source};
use mcsm_ui::{
    IconName, card, context_menu,
    find::modrinth_page,
    focus_mark, icon_button, menu_entry, pointer_is_back, switch,
    tokens::{self, StyledText as _, color, radius, size, text},
    with_scrollbar,
};

use crate::{
    backend::Reach,
    fit::{self, Ask},
    line::with,
    own::Mine,
    pages::{find::section, server::name_of},
    parts::{cut, nothing_here, said, tile},
    shell::Shell,
    shown::{Files, Id, Shown},
};

pub(crate) struct Contents {
    focus: FocusHandle,
    /// The line the keyboard stands at.
    cursor: usize,
    /// The list that is of.
    of: Option<(Id, Place)>,
    /// The lines it had last, and where they were.
    was: Option<(Vec<Line>, Places)>,
    scroll: ScrollHandle,
    /// Below the button of the menu of the line the keyboard stands at.
    below: Below,
}

/// How many lines are drawn before it is known how many are seen.
const FIRST: usize = 24;

impl Contents {
    pub(crate) fn new(cx: &mut Context<Shell>) -> Contents {
        Contents {
            focus: cx.focus_handle(),
            cursor: 0,
            of: None,
            was: None,
            scroll: ScrollHandle::new(),
            below: Rc::default(),
        }
    }

    /// Keeps the lines that are read, and the one of the keyboard, where they are when others
    /// come or go. A line that went leaves its place to the next. A list at its top stays
    /// there.
    fn keep_place(&mut self, rows: &[Row], places: Places, has_focus: bool) {
        let now: Vec<Line> = rows.iter().map(Row::line).collect();
        let Some((was, stood)) = self.was.replace((now, places)) else {
            return;
        };
        let now = self.was.as_ref().map_or(&[][..], |(now, _)| now);
        if was == now {
            return;
        }
        // Of the line `at` before, or of the next that is still there: both places.
        let goes_on = |at: usize| {
            let mut left = was.iter().enumerate().skip(at);
            left.find_map(|(at, line)| Some((at, now.iter().position(|one| one == line)?)))
        };
        if (self.cursor > 0 || has_focus)
            && let Some((_, to)) = goes_on(self.cursor)
        {
            self.cursor = to;
        }
        let mut offset = self.scroll.offset();
        let first = (0..was.len()).find(|at| stood.top(*at) + size::CONTENT_ROW > -offset.y);
        if offset.y < Pixels::ZERO
            && let Some((from, to)) = first.and_then(goes_on)
        {
            offset.y = (offset.y + stood.top(from) - places.top(to)).min(Pixels::ZERO);
            self.scroll.set_offset(offset);
        }
    }
}

/// What a line is told from the others by: whether it is the friend's own, and its key.
type Line = (bool, String);

/// A line of the list.
struct Row {
    title: String,
    /// The name of its file.
    name: String,
    /// By this its parts are told apart: of two files that have one name while they are
    /// on the second has another.
    key: String,
    said: String,
    /// It says what the friend has to do.
    warns: bool,
    /// The owner sent it since the friend agreed last.
    is_new: bool,
    /// `None` for what the game may not be without.
    on: Option<bool>,
    /// What the friend put in.
    mine: Option<Mine>,
}

impl Row {
    fn line(&self) -> Line {
        (self.mine.is_some(), self.key.clone())
    }
}

/// Whether the list of the server is still to come: its manager is reached, and nothing went
/// wrong.
pub(crate) fn waits(shown: &Shown, id: &Id) -> bool {
    let of = shown.of.get(id);
    let is_reached = shown
        .find(id)
        .is_some_and(|(manager, _)| matches!(manager.reach, Reach::There { .. }));
    is_reached && of.is_none_or(|of| of.pack.is_none() && matches!(of.files, Files::Unknown))
}

/// Said in place of what is still to come.
pub(crate) fn waiting() -> Div {
    nothing_here("contents-wait", "파일을 확인하는 중")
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
    // What the friend put in is known also before the list of the server is.
    let mut names = HashSet::new();
    let mine = of.mine.of(place).map(|one| {
        let from = match one.project {
            Some(_) => "Modrinth",
            None => "직접 넣음",
        };
        let reason = one.reason();
        Row {
            title: one.title.clone(),
            name: one.name.clone(),
            key: match names.insert(&one.name) {
                true => one.name.clone(),
                false => format!("{}-off", one.name),
            },
            warns: reason.is_some(),
            said: reason.unwrap_or_else(|| match &one.number {
                Some(number) => format!("{number}, {from}"),
                None => from.to_string(),
            }),
            is_new: false,
            on: Some(one.on && one.bad.is_none()),
            mine: Some(one.clone()),
        }
    });
    let mine: Vec<Row> = mine.collect();
    if of.pack.is_none() && mine.is_empty() {
        return None;
    }
    let files = of.pack.iter().flat_map(|pack| &pack.files);
    let mut files: Vec<&File> = files.filter(|file| file.place == place).collect();
    // The others stay as they come.
    files.sort_by_key(|file| !matches!(file.from, Source::Host));
    let rows = files.into_iter().map(|file| {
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
            title: file.title.clone(),
            name: file.name.clone(),
            key: file.name.clone(),
            mine: None,
        }
    });
    Some(mine.into_iter().chain(rows).collect())
}

/// How high all of a list is, and where each of its lines begins. Only those that are
/// seen are drawn.
#[derive(Clone, Copy)]
struct Places {
    own: usize,
    servers: usize,
}

impl Places {
    fn of(rows: &[Row]) -> Places {
        let own = rows.iter().filter(|row| row.mine.is_some()).count();
        Places {
            own,
            servers: rows.len() - own,
        }
    }

    /// Where the words over what the server has begin.
    fn group(self) -> Pixels {
        match self.own {
            0 => Pixels::ZERO,
            _ => self.top(self.own - 1) + size::CONTENT_ROW + size::LAUNCHER_GROUP_ABOVE,
        }
    }

    fn top(self, at: usize) -> Pixels {
        match at.checked_sub(self.own) {
            None => size::LAUNCHER_GROUP_OWN + size::CONTENT_ROW * at as f32,
            Some(at) => self.group() + size::LAUNCHER_GROUP + size::CONTENT_ROW * at as f32,
        }
    }

    fn high(self) -> Pixels {
        self.top(self.own + self.servers - 1) + size::CONTENT_ROW
    }

    /// Those that lie between these two heights.
    fn between(self, from: Pixels, to: Pixels) -> impl Iterator<Item = usize> {
        (0..self.servers + self.own).filter(move |at| {
            let top = self.top(*at);
            top + size::CONTENT_ROW >= from && top <= to
        })
    }
}

/// Where a menu opens: at the mouse, or below its button.
type Below = Rc<Cell<Option<Point<Pixels>>>>;

impl Shell {
    /// The list, into which files can be let go.
    pub(crate) fn contents_area(
        &mut self,
        id: &Id,
        place: Place,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let list = self.contents_list(id, place, window, cx);
        let id = id.clone();
        div()
            .id("contents-area")
            .test_support()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .rounded(radius::CARD)
            .on_drag_move::<ExternalPaths>(|_, window, cx| pointer_is_back(window, cx))
            .drag_over::<ExternalPaths>(|style, _, _, _| style.bg(color::RAIL))
            .on_drop(cx.listener(move |shell, dropped: &ExternalPaths, _, cx| {
                shell.put_files(&id, place, dropped.paths().to_vec(), cx);
            }))
            .child(list)
            .into_any_element()
    }

    fn contents_list(
        &mut self,
        id: &Id,
        place: Place,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let list = Some((id.clone(), place));
        if self.server.contents.of != list {
            self.server.contents.of = list;
            self.server.contents.cursor = 0;
            self.server.contents.was = None;
            self.server.contents.scroll = ScrollHandle::new();
        }
        let name = name_of(place);
        let Some(rows) = rows(self.shown(cx), id, place) else {
            self.server.contents.was = None;
            return match waits(self.shown(cx), id) {
                true => waiting().into_any_element(),
                false => div().into_any_element(),
            };
        };
        let count = rows.len();
        if count == 0 {
            self.server.contents.was = None;
            let words = format!("{} 없습니다", with(name, "이", "가"));
            return nothing_here("contents-none", words).into_any_element();
        }
        let places = Places::of(&rows);
        let has_focus = self.server.contents.focus.contains_focused(window, cx);
        let list = &mut self.server.contents;
        list.keep_place(&rows, places, has_focus);
        list.cursor = list.cursor.min(count - 1);
        let scroll = self.server.contents.scroll.clone();
        // Until it was laid out once, what the largest window shows.
        let seen = match scroll.bounds().size.height {
            Pixels::ZERO => size::CONTENT_ROW * FIRST as f32,
            seen => seen,
        };
        let from = -scroll.offset().y;
        let drawn: HashSet<usize> = places
            .between(from - size::CONTENT_ROW, from + seen + size::CONTENT_ROW)
            // What the keyboard stands at is read also while it is not seen.
            .chain([self.server.contents.cursor])
            .collect();
        let of = self.shown(cx).of.get(id);
        let all_off = of.is_some_and(|of| of.mine.is_all_off(place));
        let mut lines = Vec::new();
        for (at, row) in rows.into_iter().enumerate() {
            if drawn.contains(&at) {
                let line = self.contents_row(id, at, count, row, all_off, window, cx);
                lines.push(
                    div()
                        .absolute()
                        .left_0()
                        .right_0()
                        .top(places.top(at))
                        .child(line),
                );
            }
        }
        let all = div()
            .relative()
            .flex_none()
            .w_full()
            .h(places.high())
            .when(places.own > 0, |this| {
                let (launcher, id) = (self.launcher.clone(), id.clone());
                let words = match all_off {
                    true => "내가 넣은 것, 모두 꺼짐",
                    false => "내가 넣은 것",
                };
                this.child(
                    group(size::LAUNCHER_GROUP_OWN)
                        .top_0()
                        .child(div().flex_1().child(said("contents-own", words)))
                        .child(
                            switch("contents-all", "내가 넣은 것 모두 켜기", !all_off).on_change(
                                move |on, _, cx| {
                                    launcher.read(cx).desk().turn_all(&id, place, on);
                                },
                            ),
                        ),
                )
            })
            .when(places.servers > 0, |this| {
                this.child(
                    group(size::LAUNCHER_GROUP)
                        .top(places.group())
                        .child(said("contents-of-server", "서버")),
                )
            })
            .children(lines);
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
            .overflow_y_scroll()
            .track_scroll(&scroll)
            .on_key_down(cx.listener(move |shell, event, window, cx| {
                shell.contents_key(event, places, window, cx);
            }))
            .child(all);
        let area = card()
            .flex()
            .flex_col()
            .size_full()
            .min_h_0()
            .p(size::FILE_LIST_PAD)
            // The scroll bar has its place beside the lines.
            .pr(size::BAR_ROOM)
            .child(list);
        with_scrollbar(area, "contents-bar", &scroll, size::FILE_LIST_PAD)
            .h(places.high() + size::FILE_LIST_PAD * 2.)
            .flex_shrink(1.)
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn contents_row(
        &self,
        id: &Id,
        at: usize,
        count: usize,
        row: Row,
        all_off: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let list = &self.server.contents;
        let cursor = list.cursor == at;
        let focused = cursor && list.focus.is_focused(window) && window.last_input_was_keyboard();
        let Row {
            title,
            name,
            key,
            said: says,
            warns,
            is_new,
            on,
            mine,
        } = row;
        // It is off as long as all are. What it is in itself is kept, and comes back.
        let rests = mine.is_some() && all_off;
        let on = on.map(|on| on && !rests);
        let is_bad = mine.as_ref().is_some_and(|one| one.bad.is_some());
        let dimmed = match on {
            Some(false) => tokens::OFF_OPACITY,
            Some(true) | None => 1.,
        };
        let ground = color::tile_of(&title);
        let is_on = match on {
            Some(true) => ", 켜짐",
            Some(false) => ", 꺼짐",
            None => "",
        };
        let new = if is_new { "새 모드, " } else { "" };
        let toggle = on.map(|on| {
            let (id, name) = (id.clone(), name.clone());
            let launcher = self.launcher.clone();
            let of = match mine {
                Some(_) => "mine",
                None => "content",
            };
            let own = mine.as_ref().map(|one| one.at.clone());
            let place = list.of.as_ref().map(|(_, place)| *place);
            switch(
                SharedString::from(format!("{of}-on-{key}")),
                format!("{title} 켜기"),
                on,
            )
            .disabled(is_bad || rests)
            .tab_stop(cursor)
            .on_change(move |on, _, cx| {
                let desk = launcher.read(cx).desk();
                match (&own, place) {
                    (Some(at), _) => desk.turn_mine(&id, at, on),
                    (None, Some(place)) => desk.turn(&id, place, &name, on),
                    _ => {}
                }
            })
        });
        let below: Below = match cursor {
            true => list.below.clone(),
            false => Rc::default(),
        };
        let dots = mine.as_ref().map(|one| {
            let (drawn, opens) = (below.clone(), below.clone());
            let (id, one) = (id.clone(), one.clone());
            let button = icon_button(
                SharedString::from(format!("mine-menu-{key}")),
                IconName::Ellipsis,
                &format!("{title} 메뉴"),
            )
            .small()
            .tab_stop(cursor)
            .on_click(cx.listener(move |shell, _, window, cx| {
                if let Some(at) = opens.get() {
                    shell.show_menu(&id, &one, at, window, cx);
                }
            }));
            div()
                .flex_none()
                .child(button)
                .on_prepaint(move |bounds, _, _| {
                    let left = bounds.right() - size::CONTEXT_MENU;
                    drawn.set(Some(point(left, bounds.bottom() + size::CONTENT_MENU_GAP)));
                })
        });
        let menu_of = mine.clone().map(|one| (id.clone(), one));
        let pad = match dots {
            Some(_) => size::CONTENT_MENU_PAD,
            // The menu of a line has its place here, as the friend's own have one.
            None => size::CONTENT_MENU_PAD + size::CONTENT_ROW_GAP + size::ICON_BUTTON_SMALL,
        };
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
            .pr(pad)
            .rounded(radius::CONTROL)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |shell, _, _, cx| {
                    shell.server.contents.cursor = at;
                    cx.notify();
                }),
            )
            .when_some(menu_of, |this, (id, one)| {
                this.on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |shell, event: &MouseDownEvent, window, cx| {
                        shell.server.contents.cursor = at;
                        shell.show_menu(&id, &one, event.position, window, cx);
                        cx.notify();
                    }),
                )
            })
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
            .children(dots)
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
    fn contents_key(
        &mut self,
        event: &KeyDownEvent,
        places: Places,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (pressed, held) = (event.keystroke.key.as_str(), event.keystroke.modifiers);
        if pressed == "menu" || (pressed == "f10" && held.shift) {
            return self.menu_at_cursor(window, cx);
        }
        // A button of a line takes its own keys.
        if held.modified() || !self.server.contents.focus.is_focused(window) {
            return;
        }
        let list = &mut self.server.contents;
        let last = (places.servers + places.own).saturating_sub(1);
        list.cursor = match pressed {
            "down" => (list.cursor + 1).min(last),
            "up" => list.cursor.saturating_sub(1),
            "home" => 0,
            "end" => last,
            "space" if !event.is_held => return self.turn_at_cursor(cx),
            _ => return,
        };
        // Into view, with the words over the first of each group.
        let (top, seen) = (places.top(list.cursor), list.scroll.bounds().size.height);
        let above = match list.cursor {
            0 => top,
            at if at == places.own => size::LAUNCHER_GROUP,
            _ => Pixels::ZERO,
        };
        let mut offset = list.scroll.offset();
        offset.y = offset
            .y
            .min(seen - top - size::CONTENT_ROW)
            .max(above - top);
        list.scroll.set_offset(offset);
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
            let shown = self.shown(cx).of.get(&id);
            let rests = shown.is_some_and(|of| of.mine.is_all_off(place));
            let desk = self.launcher.read(cx).desk();
            match &row.mine {
                None => desk.turn(&id, place, &row.name, !on),
                Some(one) if one.bad.is_none() && !rests => {
                    desk.turn_mine(&id, &one.at, !on);
                }
                Some(_) => {}
            }
        }
    }

    fn menu_at_cursor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let list = &self.server.contents;
        let Some((id, place)) = list.of.clone() else {
            return;
        };
        let rows = rows(self.shown(cx), &id, place).unwrap_or_default();
        let one = rows.into_iter().nth(list.cursor).and_then(|row| row.mine);
        if let (Some(one), Some(at)) = (one, list.below.get()) {
            cx.stop_propagation();
            self.show_menu(&id, &one, at, window, cx);
        }
    }

    fn show_menu(
        &mut self,
        id: &Id,
        one: &Mine,
        at: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut menu = context_menu(one.title.clone());
        let project = one.project.as_ref();
        let page = project.and_then(|project| modrinth_page(section(one.place), &project.slug));
        if let Some(page) = page {
            let see = menu_entry("mine-page", "Modrinth에서 보기", IconName::Globe, {
                move |_, cx| cx.open_url(&page)
            });
            menu = menu.entry(see).split();
        }
        let (launcher, id) = (self.launcher.clone(), id.clone());
        let at_file = one.at.clone();
        let out = menu_entry("mine-out", "빼기", IconName::Trash, move |_, cx| {
            launcher.read(cx).desk().take_out_mine(&id, &at_file);
        });
        menu.entry(out.danger()).open(at, window, cx);
    }
}

/// The words over a part of the list.
fn group(high: Pixels) -> Div {
    div()
        .absolute()
        .left_0()
        .right_0()
        .h(high)
        .flex()
        .items_center()
        .gap(size::CONTENT_ROW_GAP)
        .pl(size::CONTENT_ROW_PAD_X)
        // Its switch stands over those of the lines.
        .pr(size::CONTENT_MENU_PAD + size::CONTENT_ROW_GAP + size::ICON_BUTTON_SMALL)
        .text(text::CAPTION)
        .text_color(color::DIM)
}
