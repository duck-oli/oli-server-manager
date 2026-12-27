//! The home page: every listed server in the order of `layout()`, grouped by
//! folder, with search, running filter, live players/memory for running
//! servers, and per-row start/stop.

use std::{collections::HashMap, sync::Arc, time::Duration};

use gpui_kit::{
    AnyElement, AppContext as _, Context, Div, Entity, Image, InteractiveElement as _, IntoElement,
    KeyDownEvent, ParentElement as _, Pixels, Render, Role, ScrollHandle, SharedString,
    StatefulInteractiveElement as _, Styled as _, StyledImage as _, Subscription, Task,
    TestSupportExt as _, Window, base::Button, component::input::InputEvent, div, img,
    prelude::FluentBuilder as _,
};
use mcsm_core::{layout::Item, run::RunState};
use mcsm_ui::{
    BtnStyle, Dot, IconName, InputState, Surface, button, card, focus_mark, icon, keyed_focus,
    segmented, status_dot, text_input,
    tokens::{StyledText as _, color, radius, size, text},
    with_scrollbar,
};

use crate::{
    app::{AppModel, Content, HomeDemo, Page, ServerItem},
    shell::{kind_name, lasting, letter, line, state_word},
};

pub const TITLE: &str = "서버";

/// How often running durations are refreshed while on the home page.
const TICK: Duration = Duration::from_secs(60);

pub struct HomePage {
    model: Entity<AppModel>,
    search: Entity<InputState>,
    only_running: bool,
    scroll: ScrollHandle,
    demo_applied: bool,
    _search_sub: Subscription,
    _tick: Task<()>,
}

/// Normalizes text for search: trimmed, lowercased, with all whitespace removed.
fn normalize(raw: &str) -> String {
    raw.trim()
        .to_lowercase()
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect()
}

fn matches_query(item: &ServerItem, query: &str) -> bool {
    if query.is_empty() {
        return true;
    }
    let name = normalize(&item.name);
    if name.contains(query) {
        return true;
    }
    let Some(view) = item.view() else {
        return false;
    };
    let kind_ver = normalize(&format!(
        "{} {}",
        kind_name(view.config.kind),
        view.config.game
    ));
    if kind_ver.contains(query) {
        return true;
    }
    let combined = format!("{name}{kind_ver}");
    combined.contains(query)
}

fn matches_running(state: Option<&RunState>) -> bool {
    matches!(
        state,
        Some(
            RunState::Running { .. }
                | RunState::Starting { .. }
                | RunState::Stopping { .. }
                | RunState::Left { .. }
        )
    )
}

/// Snapshot of everything needed to render one server row.
struct RowData {
    id: String,
    name: String,
    kind_ver: Option<String>,
    letter: String,
    tile_color: gpui_kit::Rgba,
    icon: Option<Arc<Image>>,
    broken_reason: Option<String>,
    dot: Dot,
    state_text: String,
    state_fail: bool,
    players: Option<String>,
    memory: Option<String>,
    action: RowAction,
}

enum RowAction {
    Start {
        disabled: bool,
        reason: Option<String>,
    },
    Stop {
        disabled: bool,
        reason: Option<String>,
    },
    ForceStop,
}

impl RowAction {
    fn label(&self) -> &'static str {
        match self {
            RowAction::Start { .. } => "켜기",
            RowAction::Stop { .. } => "끄기",
            RowAction::ForceStop => "강제로 끄기",
        }
    }

    fn disabled(&self) -> bool {
        match self {
            RowAction::Start { disabled, .. } | RowAction::Stop { disabled, .. } => *disabled,
            RowAction::ForceStop => false,
        }
    }

    fn reason(&self) -> Option<&str> {
        match self {
            RowAction::Start { reason, .. } | RowAction::Stop { reason, .. } => reason.as_deref(),
            RowAction::ForceStop => None,
        }
    }
}

impl RowData {
    fn from_item(model: &AppModel, ix: usize, item: &ServerItem) -> RowData {
        let color_ix = item
            .view()
            .map_or(ix, |view| usize::from(view.config.color));
        let tile_color = color::SERVER_TILES[color_ix % color::SERVER_TILES.len()];
        let removing = model.removing(&item.id);
        let state = model.status(item);

        if let Content::Broken(notice) = &item.content {
            let reason = if removing {
                "서버를 삭제하고 있습니다".to_string()
            } else {
                notice.what.clone()
            };
            return RowData {
                id: item.id.clone(),
                name: item.name.clone(),
                kind_ver: None,
                letter: letter(item),
                tile_color,
                icon: item.icon.clone(),
                broken_reason: Some(notice.what.clone()),
                dot: Dot::Fail,
                state_text: notice.what.clone(),
                state_fail: true,
                players: None,
                memory: None,
                action: RowAction::Start {
                    disabled: true,
                    reason: Some(reason),
                },
            };
        }

        let view = item.view().expect("non-broken item has a view");
        let kind_ver = Some(format!(
            "{} {}",
            kind_name(view.config.kind),
            view.config.game
        ));

        let (dot, state_text, state_fail) = if let Some(unread) = item.unread() {
            (Dot::Fail, unread.what.clone(), true)
        } else {
            let (word, dot) = state_word(state.as_ref());
            let (text, fail) = match state.as_ref() {
                Some(RunState::Starting { .. }) if model.waits_for_backup(&item.id) => {
                    ("백업이 끝나면 켭니다".to_string(), false)
                }
                Some(RunState::Running { since }) => {
                    (format!("{word}, {}", lasting(*since)), false)
                }
                Some(RunState::Crashed { .. }) => (word.to_string(), true),
                _ => (word.to_string(), false),
            };
            (dot, text, fail)
        };

        let running = matches!(state, Some(RunState::Running { .. }));
        let players = running
            .then_some(&view.overview.players)
            .and_then(|p| (p.max > 0).then(|| format!("{} / {}", p.online, p.max)));
        let memory = running
            .then_some(view.overview.usage)
            .flatten()
            .map(|usage| format!("{:.1} GB", usage.memory_mb as f32 / 1024.));

        let action = if removing {
            let idle = state
                .as_ref()
                .is_none_or(|s| s.is_off() || *s == RunState::Unknown);
            let reason = Some("서버를 삭제하고 있습니다".to_string());
            if idle {
                RowAction::Start {
                    disabled: true,
                    reason,
                }
            } else {
                RowAction::Stop {
                    disabled: true,
                    reason,
                }
            }
        } else {
            match state.as_ref() {
                None => RowAction::Start {
                    disabled: true,
                    reason: Some("서버를 읽을 수 없습니다".to_string()),
                },
                Some(RunState::Unknown) => RowAction::Start {
                    disabled: true,
                    reason: Some("서버가 켜져 있는지 확인하고 있습니다".to_string()),
                },
                Some(s) if s.is_off() => RowAction::Start {
                    disabled: false,
                    reason: None,
                },
                Some(RunState::Left { .. }) => RowAction::ForceStop,
                Some(RunState::Stopping { .. }) => RowAction::Stop {
                    disabled: true,
                    reason: Some("서버를 끄는 중입니다".to_string()),
                },
                Some(_) => RowAction::Stop {
                    disabled: false,
                    reason: None,
                },
            }
        };

        RowData {
            id: item.id.clone(),
            name: item.name.clone(),
            kind_ver,
            letter: letter(item),
            tile_color,
            icon: item.icon.clone(),
            broken_reason: None,
            dot,
            state_text,
            state_fail,
            players,
            memory,
            action,
        }
    }

    fn spoken_summary(&self) -> String {
        let mut parts = vec![self.name.clone()];
        if let Some(kind) = &self.kind_ver {
            parts.push(kind.clone());
        }
        parts.push(self.state_text.clone());
        if let Some(players) = &self.players {
            parts.push(format!("접속자 {players}"));
        }
        if let Some(memory) = &self.memory {
            parts.push(memory.clone());
        }
        parts.join(", ")
    }
}

enum Section {
    Loose(Vec<RowData>),
    Group {
        id: String,
        name: String,
        rows: Vec<RowData>,
    },
}

impl HomePage {
    pub fn new(model: Entity<AppModel>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search =
            cx.new(|cx| InputState::new(window, cx).placeholder("이름, 종류, 버전으로 찾기"));
        let search_sub = cx.subscribe(&search, |_, _, event: &InputEvent, cx| {
            if matches!(
                event,
                InputEvent::Change | InputEvent::Focus | InputEvent::Blur
            ) {
                cx.notify();
            }
        });
        cx.observe(&model, |_, _, cx| cx.notify()).detach();
        let tick = cx.spawn(async move |page, cx| {
            loop {
                cx.background_executor().timer(TICK).await;
                let keep = page.update(cx, |page, cx| {
                    let model = page.model.read(cx);
                    let active = model.page() == Page::Home
                        && model.servers().iter().any(|item| {
                            matches!(model.status(item), Some(RunState::Running { .. }))
                        });
                    if active {
                        cx.notify();
                    }
                });
                if keep.is_err() {
                    break;
                }
            }
        });
        HomePage {
            model,
            search,
            only_running: false,
            scroll: ScrollHandle::new(),
            demo_applied: false,
            _search_sub: search_sub,
            _tick: tick,
        }
    }

    fn apply_demo(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.demo_applied {
            return;
        }
        let Some(demo) = self.model.read(cx).home_demo() else {
            return;
        };
        self.demo_applied = true;
        match demo {
            HomeDemo::Search(query) => {
                self.search.update(cx, |input, cx| {
                    input.set_value(query, window, cx);
                });
            }
            HomeDemo::Running => {
                self.only_running = true;
            }
        }
    }

    fn sections(&self, cx: &Context<Self>) -> Vec<Section> {
        let model = self.model.read(cx);
        let query = normalize(&self.search.read(cx).value());
        let only_running = self.only_running;

        let by_id: HashMap<&str, (usize, &ServerItem)> = model
            .servers()
            .iter()
            .enumerate()
            .map(|(ix, item)| (item.id.as_str(), (ix, item)))
            .collect();

        let matches = |id: &str| -> Option<RowData> {
            let &(ix, item) = by_id.get(id)?;
            if !matches_query(item, &query) {
                return None;
            }
            if only_running && !matches_running(model.status(item).as_ref()) {
                return None;
            }
            Some(RowData::from_item(model, ix, item))
        };

        let mut sections = Vec::new();
        let mut loose = Vec::new();
        let flush = |sections: &mut Vec<Section>, loose: &mut Vec<RowData>| {
            if !loose.is_empty() {
                sections.push(Section::Loose(std::mem::take(loose)));
            }
        };

        for item in &model.layout().items {
            match item {
                Item::Server(id) => {
                    if let Some(row) = matches(id) {
                        loose.push(row);
                    }
                }
                Item::Group(group) => {
                    let rows: Vec<RowData> =
                        group.servers.iter().filter_map(|id| matches(id)).collect();
                    if !rows.is_empty() {
                        flush(&mut sections, &mut loose);
                        sections.push(Section::Group {
                            id: group.id.clone(),
                            name: group.name.clone(),
                            rows,
                        });
                    }
                }
            }
        }
        flush(&mut sections, &mut loose);
        sections
    }

    fn render_row(&self, row: RowData, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let id = row.id.clone();
        let open_id = SharedString::from(format!("home-row-{id}"));
        let open_focus = keyed_focus(&open_id.clone().into(), window, cx);
        let spoken = row.spoken_summary();

        let tile = div()
            .size(size::HOME_TILE)
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .rounded(radius::CONTROL)
            .bg(row.tile_color)
            .text(text::HEADING)
            .text_color(color::NAV)
            .map(|this| match row.icon {
                Some(image) => this.child(
                    img(image)
                        .size(size::HOME_TILE)
                        .rounded(radius::CONTROL)
                        .with_fallback(|| div().into_any_element()),
                ),
                None => this.child(row.letter),
            });

        let name_col = div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .text_left()
            .child(
                div()
                    .text(text::LABEL)
                    .text_color(color::TEXT)
                    .truncate()
                    .child(line(
                        SharedString::from(format!("home-name-{id}")),
                        row.name.clone(),
                    )),
            )
            .when_some(row.kind_ver, |this, kind_ver| {
                this.child(
                    div()
                        .text(text::CAPTION)
                        .text_color(color::DIM)
                        .truncate()
                        .child(line(
                            SharedString::from(format!("home-kind-{id}")),
                            kind_ver,
                        )),
                )
            });

        let state_color = if row.state_fail {
            color::FAIL
        } else {
            color::DIM
        };

        let meta_cols: Vec<AnyElement> = if let Some(reason) = row.broken_reason {
            let wide =
                size::HOME_STATE + size::HOME_PLAYERS + size::HOME_MEMORY + size::HOME_ROW_GAP * 2.;
            vec![
                div()
                    .w(wide)
                    .flex_none()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap(size::HOME_META_GAP)
                    .child(status_dot(Dot::Fail))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text(text::CAPTION)
                            .text_color(color::FAIL)
                            .child(line(SharedString::from(format!("home-state-{id}")), reason)),
                    )
                    .into_any_element(),
            ]
        } else {
            let state_col = div()
                .w(size::HOME_STATE)
                .flex_none()
                .min_w_0()
                .flex()
                .items_center()
                .gap(size::HOME_META_GAP)
                .child(status_dot(row.dot))
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text(text::CAPTION)
                        .text_color(state_color)
                        .child(line(
                            SharedString::from(format!("home-state-{id}")),
                            row.state_text,
                        )),
                );
            let players_col = div()
                .w(size::HOME_PLAYERS)
                .flex_none()
                .flex()
                .items_center()
                .gap(size::HOME_META_GAP)
                .text(text::CAPTION)
                .text_color(color::DIM)
                .tabular()
                .when_some(row.players, |this, players| {
                    this.child(icon(IconName::Users, size::HOME_META_ICON, color::DIM))
                        .child(line(
                            SharedString::from(format!("home-players-{id}")),
                            players,
                        ))
                });
            let memory_col = div()
                .w(size::HOME_MEMORY)
                .flex_none()
                .flex()
                .items_center()
                .text(text::CAPTION)
                .text_color(color::DIM)
                .tabular()
                .when_some(row.memory, |this, memory| {
                    this.child(line(
                        SharedString::from(format!("home-memory-{id}")),
                        memory,
                    ))
                });
            vec![
                state_col.into_any_element(),
                players_col.into_any_element(),
                memory_col.into_any_element(),
            ]
        };

        let open_model = self.model.clone();
        let open_server_id = id.clone();
        let open_row = Button::new(open_id)
            .track_focus(&open_focus)
            .accessibility_label(spoken)
            .relative()
            .flex_1()
            .min_w_0()
            .min_h(size::HOME_ROW)
            .flex()
            .items_center()
            .justify_start()
            .gap(size::HOME_ROW_GAP)
            .rounded(radius::CONTROL)
            .cursor_pointer()
            .child(tile)
            .child(name_col)
            .children(meta_cols)
            .children(focus_mark(&open_focus, radius::CONTROL, window))
            .on_click(move |_, _, cx| {
                open_model.update(cx, |model, cx| model.show(&open_server_id, cx));
            });

        let label = row.action.label();
        let disabled = row.action.disabled();
        let reason = row.action.reason().map(str::to_string);
        let action_model = self.model.clone();
        let action_server_id = id.clone();
        let is_start = matches!(row.action, RowAction::Start { .. });
        let is_force = matches!(row.action, RowAction::ForceStop);
        let action_btn = button(
            SharedString::from(format!("home-power-{id}")),
            label,
            BtnStyle::Secondary,
        )
        .name(format!("{} {label}", row.name))
        .small()
        .disabled(disabled)
        .when_some(reason, |btn, reason| btn.reason(reason))
        .on_click(move |_, _, cx| {
            cx.stop_propagation();
            action_model.update(cx, |model, cx| {
                if is_start {
                    model.start(&action_server_id, false, cx);
                } else if is_force {
                    model.ask_left(&action_server_id, cx);
                } else {
                    model.stop(&action_server_id, cx);
                }
            });
        });

        div()
            .w_full()
            .min_h(size::HOME_ROW)
            .px(size::HOME_ROW_PAD_X)
            .flex()
            .items_center()
            .gap(size::HOME_ROW_GAP)
            .rounded(radius::CONTROL)
            .hover(|style| style.bg(color::RAIL))
            .child(open_row)
            .child(
                div()
                    .w(size::HOME_ACTION)
                    .flex_none()
                    .flex()
                    .justify_end()
                    .child(action_btn),
            )
    }
}

impl Render for HomePage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.apply_demo(window, cx);

        let search_bar = div()
            .flex_none()
            .flex()
            .items_center()
            .gap(size::HOME_SEARCH_GAP)
            .mb(size::HOME_SEARCH_BELOW)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .capture_key_down(cx.listener(|page, event: &KeyDownEvent, window, cx| {
                        if event.keystroke.key == "escape"
                            && !event.keystroke.modifiers.modified()
                            && !page.search.read(cx).value().is_empty()
                        {
                            cx.stop_propagation();
                            page.search.update(cx, |input, cx| {
                                input.set_value("", window, cx);
                            });
                            cx.notify();
                        }
                    }))
                    .child(
                        text_input(&self.search, "서버 찾기", Surface::Main).icon(IconName::Search),
                    ),
            )
            .child(
                segmented(
                    "home-filter",
                    &["전체", "켜짐"],
                    usize::from(self.only_running),
                )
                .name("상태 필터")
                .on(Surface::Main)
                .on_select({
                    let page = cx.entity().downgrade();
                    move |ix, _, cx| {
                        let _ = page.update(cx, |page, cx| {
                            page.only_running = ix == 1;
                            cx.notify();
                        });
                    }
                }),
            );

        let sections = self.sections(cx);
        let content: AnyElement = if sections.is_empty() {
            div()
                .w_full()
                .py(size::HOME_EMPTY_PAD_Y)
                .flex()
                .justify_center()
                .text_color(color::DIM)
                .child(line("home-empty", "찾는 서버가 없습니다"))
                .into_any_element()
        } else {
            let items: Vec<AnyElement> = sections
                .into_iter()
                .map(|section| match section {
                    Section::Loose(rows) => card()
                        .flex_none()
                        .p(size::HOME_LIST_PAD)
                        .flex()
                        .flex_col()
                        .children(rows.into_iter().map(|row| self.render_row(row, window, cx)))
                        .into_any_element(),
                    Section::Group { id, name, rows } => div()
                        .flex_none()
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .id(SharedString::from(format!("home-group-{id}")))
                                .test_support()
                                .role(Role::Heading)
                                .aria_label(name.clone())
                                .flex()
                                .items_center()
                                .gap(size::CONTROL_GAP)
                                .px(size::HOME_GROUP_PAD_X)
                                .mb(size::HOME_GROUP_BELOW)
                                .text(text::BADGE)
                                .text_color(color::DIM)
                                .child(icon(IconName::Folder, size::HOME_GROUP_ICON, color::DIM))
                                .child(name),
                        )
                        .child(
                            card().p(size::HOME_LIST_PAD).flex().flex_col().children(
                                rows.into_iter().map(|row| self.render_row(row, window, cx)),
                            ),
                        )
                        .into_any_element(),
                })
                .collect();

            let list = div()
                .id("home-list")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .track_scroll(&self.scroll)
                .flex()
                .flex_col()
                .gap(size::CARD_GAP)
                .children(items);

            with_scrollbar(list, "home-scroll", &self.scroll, Pixels::ZERO)
                .flex_1()
                .min_h_0()
                .into_any_element()
        };

        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .child(search_bar)
            .child(content)
    }
}
