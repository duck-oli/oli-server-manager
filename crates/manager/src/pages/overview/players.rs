//! Who is on the server. Each of them opens the menu a player has on the page of
//! players.

use std::{cell::RefCell, collections::HashMap, rc::Rc};

use gpui_kit::{
    App, Bounds, ClickEvent, Context, FocusHandle, InteractiveElement as _, IntoElement,
    KeyDownEvent, MouseButton, MouseDownEvent, ParentElement as _, Pixels, Point, Role,
    ScrollHandle, SharedString, StatefulInteractiveElement as _, Styled as _, TestSupportExt as _,
    WeakEntity, Window, base::ElementExt as _, div, point, prelude::FluentBuilder as _,
};
use mcsm_core::{ping::Players, run::RunState};
use mcsm_ui::{
    Rise as _, card, face, focus_mark, newcomers, progress_bar,
    tokens::{StyledText as _, color, radius, size, text},
};

use super::{OverviewPage, plain::plain};
use crate::{app::Doing, pages::people::text::tile, shell::line};

/// Where the user is in the list, which can be longer than the card.
pub(super) struct Roster {
    scroll: ScrollHandle,
    focus: FocusHandle,
    /// Who the keyboard stands at: the first until another is chosen.
    cursor: Option<String>,
    /// Where they were listed last, for when they are gone.
    at: usize,
    /// Who was there at the last look.
    names: Vec<String>,
    /// Where each of them that was drawn is.
    places: Rc<RefCell<HashMap<usize, Bounds<Pixels>>>>,
}

impl Roster {
    pub(super) fn new(cx: &mut App) -> Roster {
        Roster {
            scroll: ScrollHandle::new(),
            focus: cx.focus_handle(),
            cursor: None,
            at: 0,
            names: Vec::new(),
            places: Rc::default(),
        }
    }

    pub(super) fn clear(&mut self) {
        self.scroll = ScrollHandle::new();
        self.cursor = None;
        self.at = 0;
        self.names.clear();
        self.places.borrow_mut().clear();
    }

    /// Takes over who is there: the keyboard stays with who it is at, or moves
    /// on to the neighbour of one who left.
    pub(super) fn keep(&mut self, names: &[String], window: &Window) {
        // A list that has the keyboard is at someone, if only at the top.
        if self.cursor.is_none() && self.focus.is_focused(window) {
            self.cursor = self.names.first().cloned();
            self.at = 0;
        }
        if let Some(cursor) = &self.cursor {
            match names.iter().position(|name| name == cursor) {
                Some(at) => self.at = at,
                None => {
                    self.at = self.at.min(names.len().saturating_sub(1));
                    self.cursor = names.get(self.at).cloned();
                }
            }
        }
        self.names = names.to_vec();
    }

    pub(super) fn point_at(&mut self, name: &str, names: &[String]) {
        if let Some(at) = names.iter().position(|other| other == name) {
            self.cursor = Some(name.to_string());
            self.at = at;
        }
    }

    /// Where the keyboard stands among `names`.
    fn index(&self, names: &[String]) -> usize {
        let cursor = self.cursor.as_ref();
        let found = cursor.and_then(|cursor| names.iter().position(|name| name == cursor));
        found.unwrap_or(0)
    }

    /// Below the first of those who are listed, if that is drawn.
    pub(super) fn first_place(&self) -> Option<Point<Pixels>> {
        let places = self.places.borrow();
        places.get(&0).map(|at| point(at.left(), at.bottom()))
    }

    /// The keys of the list: it gives the name whose menu is to open, and where.
    pub(super) fn key(
        &mut self,
        event: &KeyDownEvent,
        names: &[String],
        window: &mut Window,
    ) -> (bool, Option<(String, Point<Pixels>)>) {
        let (key, held) = (event.keystroke.key.as_str(), event.keystroke.modifiers);
        let menu = key == "menu" || (key == "f10" && held.shift);
        if held.modified() && !menu {
            return (false, None);
        }
        let Some(last) = names.len().checked_sub(1) else {
            return (false, None);
        };
        let at = self.index(names);
        let to = match key {
            "up" => at.saturating_sub(1),
            "down" => (at + 1).min(last),
            "home" => 0,
            "end" => last,
            _ if menu || key == "enter" => {
                let places = self.places.borrow();
                let place = places.get(&at).map(|at| point(at.left(), at.bottom()));
                return (true, place.map(|place| (names[at].clone(), place)));
            }
            _ => return (false, None),
        };
        self.point_at(&names[to], names);
        // With the last one comes what is said below the names.
        match to == last {
            true => self.scroll.scroll_to_bottom(),
            false => self.scroll.scroll_to_item(to),
        }
        window.refresh();
        (true, None)
    }

    pub(super) fn view(
        &self,
        server: &str,
        state: &RunState,
        players: &Players,
        // What goes on with each of those who are named.
        busy: &[Option<Doing>],
        window: &mut Window,
        cx: &mut Context<OverviewPage>,
    ) -> impl IntoElement + use<> {
        let page = cx.entity().downgrade();
        let on = matches!(state, RunState::Running { .. } | RunState::Stopping { .. });
        let online = if on { players.online } else { 0 };
        let count = match players.max {
            // Not known of a server that does not run.
            0 => "—".to_string(),
            max => format!("{online} / {max}"),
        };
        let fraction = online as f32 / players.max.max(1) as f32;
        let spoken = match players.max {
            0 => "접속자 없음".to_string(),
            _ => format!("접속자 {count}"),
        };

        let note = |text: &'static str| {
            div()
                .py(size::PLAYER_PAD_Y)
                .text_color(color::DIM)
                .child(line("players-note", text))
                .into_any_element()
        };
        // One who joins fades in; those of another server, or of a server that
        // has only just come on, stand.
        let of = format!("{server}-{on}");
        let came = newcomers("players-came", of, players.names.clone(), window, cx);
        let mut rows = Vec::new();
        match state {
            RunState::Stopped | RunState::Crashed { .. } => rows.push(note("서버를 켜면 보입니다")),
            RunState::Starting { .. } => rows.push(note("서버를 켜는 중입니다")),
            RunState::Left { .. } => rows.push(note("구동기 밖에서 켜져 있어 알 수 없습니다")),
            RunState::Unknown => rows.push(note("확인하고 있습니다")),
            _ if online == 0 => rows.push(note("아직 아무도 없습니다")),
            _ => {
                let cursor = self.index(&players.names);
                let focused = self.focus.is_focused(window);
                for (ix, name) in players.names.iter().enumerate() {
                    let said = busy.get(ix).copied().flatten().map(|doing| match doing {
                        Doing::Changing => "바꾸는 중",
                        Doing::SendingAway => "내보내는 중",
                    });
                    let row = PlayerRow {
                        ix,
                        count: players.names.len(),
                        name: name.clone(),
                        said,
                        cursor: cursor == ix,
                        focused,
                    };
                    let part = came.get(name).copied().unwrap_or(1.);
                    let row = self.row(row, page.clone(), window);
                    let shown = div().flex_none().risen(part, Pixels::ZERO).child(row);
                    rows.push(shown.into_any_element());
                }
                let others = (online as usize).saturating_sub(players.names.len());
                if players.names.is_empty() {
                    rows.push(note("이름을 알 수 없습니다"));
                } else if others > 0 {
                    rows.push(
                        div()
                            .py(size::PLAYER_PAD_Y)
                            .text_color(color::DIM)
                            .child(line("players-others", format!("그 밖에 {others}명")))
                            .into_any_element(),
                    );
                }
            }
        }

        let focus = self.focus.clone().tab_index(0).tab_stop(true);
        let scroll = self.scroll.clone();
        // The line the keyboard stands at shows the focus, where there is one.
        let has_lines = on && online > 0 && !players.names.is_empty();
        card()
            .w(size::PLAYERS)
            .flex_none()
            .min_h_0()
            .flex()
            .flex_col()
            .px(size::PLAYERS_PAD_X)
            .py(size::PLAYERS_PAD_Y)
            .child(
                div()
                    .flex()
                    .justify_between()
                    .child(
                        div()
                            .text(text::HEADING)
                            .child(line("players-title", "접속자")),
                    )
                    .child(
                        div()
                            .tabular()
                            .text_color(color::DIM)
                            .child(line("players-count", count)),
                    ),
            )
            .child(
                div()
                    .flex_none()
                    .mt(size::PLAYERS_BAR_ABOVE)
                    .mb(size::PLAYERS_BAR_BELOW)
                    .child(
                        progress_bar(fraction, spoken.into()).id(format!("players-bar-{server}")),
                    ),
            )
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .child(
                        div()
                            .id("players")
                            .test_support()
                            .role(Role::ListBox)
                            .aria_label("접속자 이름")
                            .track_focus(&focus)
                            .size_full()
                            .flex()
                            .flex_col()
                            .overflow_y_scroll()
                            .track_scroll(&self.scroll)
                            .on_key_down(move |event: &KeyDownEvent, window, cx| {
                                if has_lines {
                                    let _ = page.update(cx, |page, cx| {
                                        page.on_players_key(event, window, cx);
                                    });
                                    return;
                                }
                                let step = size::CONSOLE_STEP;
                                let by = match event.keystroke.key.as_str() {
                                    "up" => step,
                                    "down" => -step,
                                    _ => return,
                                };
                                cx.stop_propagation();
                                let offset = scroll.offset();
                                let least = -scroll.max_offset().y;
                                let y = (offset.y + by).max(least).min(gpui_kit::px(0.));
                                scroll.set_offset(point(offset.x, y));
                                window.refresh();
                            })
                            .children(rows),
                    )
                    .when(!has_lines, |this| {
                        this.children(focus_mark(&self.focus, radius::BADGE, window))
                    }),
            )
    }

    fn row(
        &self,
        row: PlayerRow,
        page: WeakEntity<OverviewPage>,
        window: &mut Window,
    ) -> gpui_kit::AnyElement {
        let PlayerRow {
            ix,
            count,
            name,
            said,
            cursor,
            focused,
        } = row;
        let shown = plain(&name);
        let letter: String = shown.chars().take(1).collect();
        // The same color for the same name, whoever else is there.
        let color_of = tile(&shown);
        let places = self.places.clone();
        let mark = (cursor && focused).then(|| {
            div()
                .absolute()
                .top_0()
                .bottom_0()
                .left_0()
                .right_0()
                .children(focus_mark(&self.focus, radius::BADGE, window))
        });
        let open = |page: &WeakEntity<OverviewPage>,
                    name: &str,
                    place: Point<Pixels>,
                    window: &mut Window,
                    cx: &mut App| {
            let _ = page.update(cx, |page, cx| {
                page.open_player_menu(name.to_string(), place, window, cx);
            });
        };
        let (left, right) = (name.clone(), name);
        let right_page = page.clone();
        div()
            .id(("player-row", ix))
            .test_support()
            .role(Role::ListBoxOption)
            .aria_label(SharedString::from(shown.clone()))
            .aria_selected(cursor)
            .aria_position_in_set(ix + 1)
            .aria_size_of_set(count)
            .when(cursor, |this| this.aria_active_descendant())
            .relative()
            .flex()
            .flex_none()
            .items_center()
            .gap(size::PLAYER_GAP)
            .py(size::PLAYER_PAD_Y)
            .rounded(radius::BADGE)
            .cursor_pointer()
            .hover(|row| row.bg(color::RAIL))
            .on_prepaint(move |bounds, _, _| {
                places.borrow_mut().insert(ix, bounds);
            })
            .on_click(move |event: &ClickEvent, window, cx| {
                open(&page, &left, event.position(), window, cx);
            })
            .on_mouse_down(
                MouseButton::Right,
                move |event: &MouseDownEvent, window, cx| {
                    open(&right_page, &right, event.position, window, cx);
                },
            )
            .child(face(letter, color_of))
            .child(div().flex_1().min_w_0().truncate().child(shown))
            .children(said.map(|said| {
                div()
                    .flex_none()
                    .text(text::CAPTION)
                    .text_color(color::DIM)
                    .child(line(("player-doing", ix), said))
            }))
            .children(mark)
            .into_any_element()
    }
}

/// What a line of the list is drawn from.
struct PlayerRow {
    ix: usize,
    count: usize,
    /// As the server gives it, which is shown without what hides or colors it.
    name: String,
    said: Option<&'static str>,
    cursor: bool,
    focused: bool,
}
