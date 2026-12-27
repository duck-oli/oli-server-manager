//! Who is on the server.

use gpui_kit::{
    App, FocusHandle, InteractiveElement as _, IntoElement, KeyDownEvent, ParentElement as _, Role,
    ScrollHandle, StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, Window, div,
    point,
};
use mcsm_core::{ping::Players, run::RunState};
use mcsm_ui::{
    card, face, focus_mark, progress_bar,
    tokens::{StyledText as _, color, radius, size, text},
};

use super::plain::plain;
use crate::shell::line;

/// Where the user is in the list, which can be longer than the card.
pub(super) struct Roster {
    scroll: ScrollHandle,
    focus: FocusHandle,
}

impl Roster {
    pub(super) fn new(cx: &mut App) -> Roster {
        Roster {
            scroll: ScrollHandle::new(),
            focus: cx.focus_handle(),
        }
    }

    pub(super) fn clear(&mut self) {
        self.scroll = ScrollHandle::new();
    }

    pub(super) fn view(
        &self,
        state: &RunState,
        players: &Players,
        window: &mut Window,
    ) -> impl IntoElement + use<> {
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
        let mut rows = Vec::new();
        match state {
            RunState::Stopped | RunState::Crashed { .. } => rows.push(note("서버를 켜면 보입니다")),
            RunState::Starting { .. } => rows.push(note("서버를 켜는 중입니다")),
            RunState::Left { .. } => rows.push(note("구동기 밖에서 켜져 있어 알 수 없습니다")),
            RunState::Unknown => rows.push(note("확인하고 있습니다")),
            _ if online == 0 => rows.push(note("아직 아무도 없습니다")),
            _ => {
                for (ix, name) in players.names.iter().enumerate() {
                    let name = plain(name);
                    let letter: String = name.chars().take(1).collect();
                    // The same color for the same name, whoever else is there.
                    let sum = name.bytes().fold(0usize, |sum, byte| {
                        sum.wrapping_mul(31).wrapping_add(byte.into())
                    });
                    let tile = color::SERVER_TILES[sum % color::SERVER_TILES.len()];
                    rows.push(
                        div()
                            .flex()
                            .flex_none()
                            .items_center()
                            .gap(size::PLAYER_GAP)
                            .py(size::PLAYER_PAD_Y)
                            .child(face(letter, tile))
                            .child(div().min_w_0().truncate().child(line(("player", ix), name)))
                            .into_any_element(),
                    );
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
                    .child(progress_bar(fraction, spoken.into())),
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
                            .role(Role::List)
                            .aria_label("접속자 이름")
                            .track_focus(&focus)
                            .size_full()
                            .flex()
                            .flex_col()
                            .overflow_y_scroll()
                            .track_scroll(&self.scroll)
                            .on_key_down(move |event: &KeyDownEvent, window, cx| {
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
                    .children(focus_mark(&self.focus, radius::BADGE, window)),
            )
    }
}
