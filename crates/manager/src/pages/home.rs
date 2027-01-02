//! The home page: every listed server in the order of `layout()`, grouped by
//! folder, with search, running filter, live players/memory for running
//! servers, and per-row start/stop.

use std::{collections::HashMap, rc::Rc, sync::Arc, time::Duration};

use gpui_kit::{
    AnyElement, App, AppContext as _, ClickEvent, Context, Div, Entity, Image,
    InteractiveElement as _, IntoElement, KeyDownEvent, ParentElement as _, Pixels, Render,
    ScrollHandle, SharedString, StatefulInteractiveElement as _, Styled as _, StyledImage as _,
    Subscription, Task, TestSupportExt as _, Window, base::Button, component::input::InputEvent,
    div, img, prelude::FluentBuilder as _,
};
use mcsm_core::{layout::Item, metrics::Overview, run::RunState};
use mcsm_ui::{
    BtnStyle, Dot, Ended, HomePart, IconName, InputState, MenuAt, NameField, Open, Place,
    Rise as _, Side, Surface, arriving, button, card, focus_mark, folder_heading, heirs, icon,
    icon_button, keyed_focus, menu_area, newcomers, segmented, status_dot, text_input,
    tokens::{StyledText as _, color, radius, size, text},
    with_margin_scrollbar,
};

use crate::{
    app::{AppModel, Content, HomeDemo, Page, ServerItem, WAITS, Wanted},
    pages::{clearing, nothing_found, settings::AskFirst},
    put_off,
    server_menu::{Named, Rename, Undone, ask_delete, group_menu, name_field, server_menu},
    shell::{kind_name, lasting, letter, line, state_word},
};

pub const TITLE: &str = "서버";

/// How often running durations are refreshed while on the home page.
const TICK: Duration = Duration::from_secs(60);

/// The server that `--demo many-*` shows the menu and the like of.
pub(crate) const DEMO_SERVER: &str = "s2";

pub struct HomePage {
    model: Entity<AppModel>,
    search: Entity<InputState>,
    only_running: bool,
    scroll: ScrollHandle,
    demo_applied: bool,
    /// The name that is being changed in its row or heading.
    renaming: Option<(Named, Entity<NameField>, Subscription)>,
    /// Of which servers the first that is shown gets the focus.
    to_focus: Option<Vec<String>>,
    /// What was shown last, in its order.
    parts: Vec<HomePart>,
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
                Some(RunState::Starting { .. }) if model.waits_as(&item.id).is_some() => {
                    let waits = model.waits_as(&item.id).unwrap_or_default();
                    (waits.to_string(), false)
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
        let (players, memory) = if running {
            shown_of(&view.overview)
        } else {
            Default::default()
        };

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

/// What a row says of a server that runs: who is there and its memory.
pub(crate) fn shown_of(overview: &Overview) -> (Option<String>, Option<String>) {
    let players = &overview.players;
    let players = (players.max > 0).then(|| format!("{} / {}", players.online, players.max));
    let memory = overview.usage.map(|usage| usage.memory_mb as f32 / 1024.);
    (players, memory.map(|memory| format!("{memory:.1} GB")))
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
            renaming: None,
            to_focus: None,
            parts: Vec::new(),
            _search_sub: search_sub,
            _tick: tick,
        }
    }

    fn apply_demo(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.demo_applied {
            return;
        }
        let model = self.model.read(cx);
        let Some(demo) = model.home_demo() else {
            return;
        };
        // What is about a server waits for the list.
        let about_a_server = matches!(demo, HomeDemo::Rename | HomeDemo::Delete);
        if about_a_server && !model.servers().iter().any(|item| item.id == DEMO_SERVER) {
            return;
        }
        self.demo_applied = true;
        match demo {
            // The row, the tile or the row of servers shows these itself.
            HomeDemo::Menu
            | HomeDemo::RailMenu
            | HomeDemo::RailRename
            | HomeDemo::FolderOpen
            | HomeDemo::FolderRename
            | HomeDemo::DragBar
            | HomeDemo::DragFolder => {}
            HomeDemo::Rename => {
                let page = cx.entity().downgrade();
                window.defer(cx, move |window, cx| {
                    let of = Named::Server(DEMO_SERVER.to_string());
                    let _ = page.update(cx, |page, cx| page.rename(of, window, cx));
                });
            }
            HomeDemo::Delete => {
                let model = self.model.clone();
                window.defer(cx, move |window, cx| {
                    ask_delete(&model, DEMO_SERVER, nothing_to_ask(), window, cx);
                });
            }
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

    /// Changes a name where it is shown.
    fn rename(&mut self, of: Named, window: &mut Window, cx: &mut Context<Self>) {
        // The menu that asked can outlive the page.
        if self.model.read(cx).page() != Page::Home {
            return;
        }
        let Some(field) = name_field(&self.model, &of, window, cx) else {
            return;
        };
        let ended = cx.subscribe(&field, |page: &mut HomePage, field, _: &Ended, cx| {
            if page
                .renaming
                .as_ref()
                .is_some_and(|(_, of, _)| *of == field)
            {
                page.renaming = None;
                cx.notify();
            }
        });
        self.renaming = Some((of, field, ended));
        cx.notify();
    }

    /// How the menu has the name of `of` changed on this page.
    fn in_row(&self, of: Named, cx: &mut Context<Self>) -> Rename {
        let page = cx.entity().downgrade();
        Rename::InRow(Rc::new(move |window: &mut Window, cx: &mut App| {
            let _ = page.update(cx, |page, cx| page.rename(of.clone(), window, cx));
        }))
    }

    /// Opens the menu of a server at what asked for it.
    fn menu_of(
        &self,
        id: &str,
        cx: &mut Context<Self>,
    ) -> impl Fn(MenuAt, &mut Window, &mut App) + use<> {
        let rename = self.in_row(Named::Server(id.to_string()), cx);
        let (model, id) = (self.model.clone(), id.to_string());
        move |at, window, cx| {
            let rename = rename.clone();
            server_menu(&model, &id, at, rename, nothing_to_ask(), window, cx);
        }
    }

    /// The field for the name of `of`, if it is the one being changed.
    fn field_for(&self, of: &Named) -> Option<Entity<NameField>> {
        let (named, field, _) = self.renaming.as_ref()?;
        (named == of).then(|| field.clone())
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

        let renamed = self.renaming.as_ref().map(|(of, ..)| of);
        let matches = |id: &str| -> Option<RowData> {
            let &(ix, item) = by_id.get(id)?;
            // Its field must not leave the page while something is typed in it.
            let kept = matches!(renamed, Some(Named::Server(of)) if of == id);
            if !kept && !matches_query(item, &query) {
                return None;
            }
            if !kept && only_running && !matches_running(model.status(item).as_ref()) {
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
                    let kept = matches!(renamed, Some(Named::Folder(of)) if *of == group.id);
                    if kept || !rows.is_empty() {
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

    /// The row of a server, as much of it as has come.
    fn listed_row(
        &self,
        row: RowData,
        came: &HashMap<String, f32>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let part = came.get(&row.id).copied().unwrap_or(1.);
        let row = self.render_row(row, window, cx);
        div().flex_none().risen(part, Pixels::ZERO).child(row)
    }

    fn render_row(&self, row: RowData, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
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

        let field = self.field_for(&Named::Server(id.clone()));
        let renaming = field.is_some();
        let name_col = div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .text_left()
            .when_some(field, |this, field| this.child(field))
            .when(!renaming, |this| {
                this.child(
                    div()
                        .text(text::LABEL)
                        .text_color(color::TEXT)
                        .truncate()
                        .child(line(
                            SharedString::from(format!("home-name-{id}")),
                            row.name.clone(),
                        )),
                )
            })
            .when_some(row.kind_ver.filter(|_| !renaming), |this, kind_ver| {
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

        // A field in a button would press it: while the name is typed, the row
        // does not open.
        let open_row = if renaming {
            open_box(div())
                .child(tile)
                .child(name_col)
                .children(meta_cols)
                .into_any_element()
        } else {
            let open_model = self.model.clone();
            let open_server_id = id.clone();
            open_box(
                Button::new(open_id)
                    .track_focus(&open_focus)
                    .accessibility_label(spoken),
            )
            .cursor_pointer()
            .child(tile)
            .child(name_col)
            .children(meta_cols)
            .children(focus_mark(&open_focus, radius::CONTROL, window))
            .on_click(move |_, _, cx| {
                open_model.update(cx, |model, cx| model.show(&open_server_id, cx));
            })
            .into_any_element()
        };

        let label = row.action.label();
        let disabled = row.action.disabled();
        let reason = row.action.reason().map(str::to_string);
        let action_model = self.model.clone();
        let action_server_id = id.clone();
        let is_start = matches!(row.action, RowAction::Start { .. });
        let is_force = matches!(row.action, RowAction::ForceStop);
        let waits = is_start && self.model.read(cx).asks_rights(&Wanted::Start(id.clone()));
        // What it does is part of its key, so a press that began on [끄기] does
        // nothing once [켜기] is there. The keyboard stays on it all the same.
        let power_id = SharedString::from(format!("home-power-{id}"));
        let power_focus = keyed_focus(&power_id.into(), window, cx);
        let action_btn = button(
            SharedString::from(format!("home-power-{label}-{id}")),
            label,
            BtnStyle::Secondary,
        )
        .track_focus(&power_focus)
        .name(format!("{} {label}", row.name))
        .small()
        .disabled(disabled)
        .turns(waits, WAITS)
        .when_some(reason, |btn, reason| btn.reason(reason))
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            if is_start {
                action_model.update(cx, |model, cx| model.press_start(&action_server_id, cx));
            } else if is_force {
                action_model.update(cx, |model, cx| model.ask_left(&action_server_id, cx));
            } else {
                put_off::stop(&action_model, &action_server_id, window, cx);
            }
        });

        let menu = self.menu_of(&id, cx);
        let more = icon_button(
            SharedString::from(format!("home-more-{id}")),
            IconName::Ellipsis,
            &format!("{} 메뉴", row.name),
        )
        .small()
        .on_click({
            let scroll = self.scroll.clone();
            move |event: &ClickEvent, window, cx| {
                cx.stop_propagation();
                menu(MenuAt::of_button(event, &scroll, window), window, cx);
            }
        });

        let shown = div()
            .id(SharedString::from(format!("home-line-{id}")))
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
            .child(more);
        let demo = self.model.read(cx).home_demo() == Some(HomeDemo::Menu) && id == DEMO_SERVER;
        menu_area(
            format!("home-area-{id}"),
            Side::Below,
            shown,
            self.menu_of(&id, cx),
        )
        .full()
        .scrolls(&self.scroll)
        .demo(demo.then(|| Rc::new(self.menu_of(&id, cx)) as Open))
        .into_any_element()
    }

    /// The name of a folder, over its servers. Its menu is here until the row
    /// of servers draws the folders.
    fn render_heading(
        &self,
        id: &str,
        name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let field = self.field_for(&Named::Folder(id.to_string()));
        let renaming = field.is_some();
        let head = folder_heading(format!("home-group-{id}"), name, field, window, cx);
        if renaming {
            return head.into_any_element();
        }
        let rename = self.in_row(Named::Folder(id.to_string()), cx);
        let (model, group) = (self.model.clone(), id.to_string());
        let heading = SharedString::from(format!("home-group-{id}"));
        let heading = keyed_focus(&heading.into(), window, cx);
        let page = cx.entity().downgrade();
        menu_area(
            format!("home-group-area-{id}"),
            Side::Below,
            head,
            move |at, window, cx| {
                // As it is now: what is in the folder can go from the page while the menu
                // is open.
                let place = page.read_with(cx, |page, _| Place::on_home(&page.parts, &group));
                let place = place.unwrap_or_default();
                let (rename, heading, page) = (rename.clone(), heading.clone(), page.clone());
                let undone: Undone = Rc::new(move |gone, window, cx| {
                    if heading.is_focused(window) {
                        let _ = page.update(cx, |page, cx| {
                            page.to_focus = Some(heirs(&place, gone));
                            cx.notify();
                        });
                    }
                });
                group_menu(&model, &group, at, rename, undone, window, cx);
            },
        )
        .scrolls(&self.scroll)
        .into_any_element()
    }
}

/// The look of the part of a row that opens its server.
fn open_box<E: gpui_kit::Styled>(element: E) -> E {
    element
        .relative()
        .flex_1()
        .min_w_0()
        .min_h(size::HOME_ROW)
        .flex()
        .items_center()
        .justify_start()
        .gap(size::HOME_ROW_GAP)
        .rounded(radius::CONTROL)
}

/// The home page holds nothing that is not saved.
fn nothing_to_ask() -> AskFirst {
    Rc::new(|left, window, cx| left(crate::pages::Leave::Go, window, cx))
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

        let arrived = arriving("home-filtered", self.only_running, window, cx);
        let sections = self.sections(cx);
        // A server that is new in the list fades in. What the choice above or a
        // name typed brings in stands at once.
        let ids = sections.iter().flat_map(|section| match section {
            Section::Loose(rows) | Section::Group { rows, .. } => rows.iter(),
        });
        let ids: Vec<String> = ids.map(|row| row.id.clone()).collect();
        let parts = sections.iter().map(|section| match section {
            Section::Loose(rows) => (None, rows),
            Section::Group { id, rows, .. } => (Some(id.clone()), rows),
        });
        let parts = parts.map(|(id, rows)| (id, rows.iter().map(|row| row.id.clone()).collect()));
        self.parts = parts.collect();
        if let Some(of) = self.to_focus.take()
            && let Some(id) = of.iter().find(|id| ids.contains(id))
        {
            let row = SharedString::from(format!("home-row-{id}"));
            keyed_focus(&row.into(), window, cx).focus(window, cx);
        }
        let query = normalize(&self.search.read(cx).value());
        let of = format!("{}-{query}", self.only_running);
        let came = newcomers("home-came", of, ids, window, cx);
        let content: AnyElement = if sections.is_empty() {
            nothing_found(
                "home-empty",
                "찾는 서버가 없습니다",
                clearing(&self.search, cx),
            )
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
                        .children(
                            rows.into_iter()
                                .map(|row| self.listed_row(row, &came, window, cx)),
                        )
                        .into_any_element(),
                    Section::Group { id, name, rows } => div()
                        .flex_none()
                        .flex()
                        .flex_col()
                        .child(self.render_heading(&id, name, window, cx))
                        .child(
                            card().p(size::HOME_LIST_PAD).flex().flex_col().children(
                                rows.into_iter()
                                    .map(|row| self.listed_row(row, &came, window, cx)),
                            ),
                        )
                        .into_any_element(),
                })
                .collect();

            let list = div()
                .id("home-list")
                .test_support()
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .track_scroll(&self.scroll)
                .flex()
                .flex_col()
                .gap(size::CARD_GAP)
                .children(items);

            with_margin_scrollbar(list, "home-scroll", &self.scroll)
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
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .risen(arrived, size::ARRIVE)
                    .child(content),
            )
    }
}
