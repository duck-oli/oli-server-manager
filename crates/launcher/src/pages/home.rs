//! Home: every server in a line, which opens it. Its button plays where nothing stands in
//! the way.

use std::collections::HashMap;

use gpui_kit::{
    AnyElement, AppContext as _, ClickEvent, Context, Entity, InteractiveElement as _, IntoElement,
    KeyDownEvent, ParentElement as _, Pixels, ScrollHandle, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, TestSupportExt as _, Window,
    base::Button, div, prelude::FluentBuilder as _,
};
use mcsm_core::{
    layout::{Item, Layout},
    update::LAUNCHER_SETUP,
};
use mcsm_link::Who;
use mcsm_ui::{
    BtnStyle, Dot, Ended, HomePart, IconName, InputState, MenuAt, NameField, Place, Rise as _,
    ServerRow as _, Side, Surface, arriving, button, card, clearing,
    fields::InputEvent,
    focus_mark, folder_heading, icon, icon_button, keyed_focus, menu_area, name_field, newcomers,
    nothing_found, progress_bar, reveal_drawn, segmented, status_dot, text_input,
    tokens::{StyledText as _, color, radius, size, text},
    with_margin_scrollbar,
};

use crate::{
    app::{Page, ShowsMenu},
    backend::Reach,
    line::{self, Big, Mark, kind_and_version, line, of_manager, so_far},
    parts::{chip, colour_of, cut, header, how_many_on, nothing_here, said, state_of, tile},
    rail::key,
    server_menu::Rename,
    shell::{Shell, go_on_at},
    shown::{Bytes, Id, Shown},
};

/// From so many servers on they can be searched.
const MANY: usize = 8;

pub(crate) struct Home {
    search: Entity<InputState>,
    only_on: bool,
    scroll: ScrollHandle,
    /// The folder of which the name is changed in its heading.
    renaming: Option<(String, Entity<NameField>, Subscription)>,
    /// Of which servers the first that is shown gets the focus.
    to_focus: Option<Vec<String>>,
    /// What was shown last, in its order.
    parts: Vec<HomePart>,
    _typed: Subscription,
}

impl Home {
    pub(crate) fn new(window: &mut Window, cx: &mut Context<Shell>) -> Home {
        let search =
            cx.new(|cx| InputState::new(window, cx).placeholder("이름, 종류, 버전으로 찾기"));
        let typed = cx.subscribe(&search, |_, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        });
        Home {
            search,
            only_on: false,
            scroll: ScrollHandle::new(),
            renaming: None,
            to_focus: None,
            parts: Vec::new(),
            _typed: typed,
        }
    }
}

/// What a line of home shows.
struct Row {
    id: Id,
    name: String,
    kind: String,
    ground: gpui_kit::Rgba,
    dot: Option<Dot>,
    word: &'static str,
    players: String,
    act: Act,
    /// The server that was played on last.
    is_last: bool,
}

/// A card of the list: servers that are in no folder, or those of one.
struct Section {
    /// The id and the name of the folder.
    folder: Option<(String, String)>,
    rows: Vec<Row>,
}

/// The rows as the rail has them. A folder without any is left out, but for `kept`, of
/// which the name is being changed.
fn sections(layout: &Layout, rows: Vec<Row>, kept: Option<&str>) -> Vec<Section> {
    let mut rows: HashMap<String, Row> = rows.into_iter().map(|row| (key(&row.id), row)).collect();
    let mut sections: Vec<Section> = Vec::new();
    for item in &layout.items {
        match item {
            Item::Server(id) => {
                let Some(row) = rows.remove(id) else {
                    continue;
                };
                match sections.last_mut() {
                    Some(last) if last.folder.is_none() => last.rows.push(row),
                    _ => sections.push(Section {
                        folder: None,
                        rows: vec![row],
                    }),
                }
            }
            Item::Group(group) => {
                let inside = group.servers.iter().filter_map(|id| rows.remove(id));
                let inside: Vec<Row> = inside.collect();
                if !inside.is_empty() || kept == Some(&*group.id) {
                    sections.push(Section {
                        folder: Some((group.id.clone(), group.name.clone())),
                        rows: inside,
                    });
                }
            }
        }
    }
    sections
}

enum Act {
    Play,
    /// It opens the server, and says this.
    Open(&'static str),
}

/// Without spaces and capitals.
fn folded(text: &str) -> String {
    let small = text.to_lowercase();
    small.chars().filter(|c| !c.is_whitespace()).collect()
}

/// What home says while there is no server to show, and what can be done then.
struct Nothing {
    text: String,
    bar: Option<Bytes>,
    acts: Vec<line::Act>,
    /// The manager that is told of.
    host: [u8; 32],
}

fn no_server(shown: &Shown) -> Nothing {
    let says = |text: &str, acts: Vec<line::Act>| Nothing {
        text: text.into(),
        bar: None,
        acts,
        host: [0; 32],
    };
    if shown.managers.is_empty() {
        return says("받은 초대 링크를 누르세요", vec![line::Act::AddLink]);
    }
    let mut all = shown.managers.iter();
    if all.any(|one| one.reach == Reach::Connecting) {
        return says("연결하는 중", Vec::new());
    }
    // Of more than one that is not reached the one that can be reached soonest is told, and
    // that a manager shows nothing only where nothing is to be done for another.
    let first = shown.managers.iter().min_by_key(|one| match one.reach {
        Reach::Away => 0,
        Reach::Refused => 1,
        Reach::Outdated(Who::Launcher) => 2,
        Reach::Outdated(Who::Manager) => 3,
        Reach::There { .. } | Reach::Connecting => 4,
    });
    // The same as on the page of a server.
    let told = first.and_then(|one| Some((one.host, of_manager(shown, one.reach)?)));
    let Some((host, line)) = told else {
        return says("보이는 서버가 없습니다", vec![line::Act::AddLink]);
    };
    let (text, bar) = match line.mark {
        Mark::Bar(bytes) => (line.aside, Some(bytes)),
        _ => (line.text, None),
    };
    Nothing {
        text,
        bar,
        acts: line.acts,
        host,
    }
}

fn rows(shown: &Shown) -> Vec<Row> {
    let servers = shown.servers().enumerate();
    let row = |(number, (id, manager, server)): (usize, (Id, &_, &_))| {
        let (dot, word) = state_of(shown.offline, manager, server);
        let now = line(shown, &id);
        let act = match now.big {
            // What went wrong the last time is told on the page.
            Big::Play if now.acts.is_empty() => Act::Play,
            Big::Busy(word) if shown.does(&id) || shown.plays(&id) => Act::Open(word),
            _ => Act::Open("열기"),
        };
        let online = server.card.as_ref().filter(|_| dot == Some(Dot::Run));
        let players = online.map(|card| match card.max {
            0 => card.online.to_string(),
            max => format!("{} / {max}", card.online),
        });
        Row {
            is_last: shown.last.as_ref() == Some(&id),
            id,
            name: server.name.clone(),
            kind: kind_and_version(server),
            ground: colour_of(number, server),
            dot,
            word,
            players: players.unwrap_or_default(),
            act,
        }
    };
    servers.map(row).collect()
}

impl Shell {
    pub(crate) fn home_page(
        &mut self,
        arrived: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let shown = self.shown(cx);
        let rows = rows(shown);
        if rows.is_empty() {
            return self.no_server_page(no_server(shown), arrived, cx);
        }
        let count = match how_many_on(rows.iter().map(|row| row.dot)) {
            Some(on) => format!("{}개, 켜짐 {on}", rows.len()),
            None => format!("{}개", rows.len()),
        };
        let title = div().text(text::TITLE).child(said("title", "서버"));
        // One button is blue: that which plays, where there is one below.
        let style = match rows.iter().any(|row| matches!(row.act, Act::Play)) {
            true => BtnStyle::Secondary,
            false => BtnStyle::Primary,
        };
        let add = button("home-add-link", line::Act::AddLink.word(), style)
            .icon(IconName::Plus)
            .on_click(cx.listener(|shell, _, window, cx| shell.ask_link(window, cx)));
        let head = header(title, Some(chip("home-count", None, count)), Some(add));

        let many = rows.len() >= MANY;
        let wanted = match many {
            true => folded(&self.home.search.read(cx).value()),
            false => String::new(),
        };
        let only_on = many && self.home.only_on;
        let fits = |row: &Row| {
            (!only_on || row.dot == Some(Dot::Run))
                && folded(&format!("{} {}", row.name, row.kind)).contains(&wanted)
        };
        let filtered = arriving("home-filtered", only_on, window, cx);
        let rows: Vec<Row> = rows.into_iter().filter(fits).collect();
        // What the choice above or the words that are typed bring in stands at once.
        let of = format!("{only_on}-{wanted}");
        let ids = rows.iter().map(|row| row.id.clone());
        let came = newcomers("home-came", of, ids, window, cx);
        let kept = self.home.renaming.as_ref().map(|(id, ..)| id.as_str());
        let sections = sections(self.layout(cx), rows, kept);
        let parts = sections.iter().map(|section| {
            let folder = section.folder.as_ref().map(|(id, _)| id.clone());
            let rows = section.rows.iter().map(|row| key(&row.id));
            (folder, rows.collect())
        });
        self.home.parts = parts.collect();
        if let Some(of) = self.home.to_focus.take()
            && let Some(id) = of
                .iter()
                .find(|id| self.home.parts.iter().any(|(_, rows)| rows.contains(id)))
        {
            let open = SharedString::from(format!("home-open-{id}"));
            keyed_focus(&open.into(), window, cx).focus(window, cx);
        }
        let cards: Vec<AnyElement> = sections
            .into_iter()
            .map(|section| self.home_section(section, &came, window, cx))
            .collect();
        let list = if cards.is_empty() {
            let clear = clearing(&self.home.search, cx);
            nothing_found("home-none", "찾는 서버가 없습니다", clear).into_any_element()
        } else {
            let list = div()
                .id("home-list")
                .test_support()
                .overflow_y_scroll()
                .track_scroll(&self.home.scroll)
                .flex()
                .flex_col()
                .gap(size::CARD_GAP)
                .children(cards);
            with_margin_scrollbar(list, "home-scroll", &self.home.scroll).into_any_element()
        };
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .child(head)
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .risen(arrived, size::ARRIVE)
                    .child(reveal_drawn(
                        "home-search",
                        many.then(|| self.home_search(cx)),
                    ))
                    .child(
                        div()
                            .flex_1()
                            .min_h_0()
                            .flex()
                            .flex_col()
                            .risen(filtered, size::ARRIVE)
                            .child(list),
                    ),
            )
            .into_any_element()
    }

    fn no_server_page(
        &self,
        Nothing {
            text,
            bar,
            acts,
            host,
        }: Nothing,
        arrived: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let bar = bar.map(|bytes| {
            let far = so_far(bytes);
            let part = bytes.done as f32 / bytes.total.max(1) as f32;
            div()
                .w(size::DOWNLOADS)
                .flex()
                .flex_col()
                .items_center()
                .gap(size::FORM_GAP)
                .child(progress_bar(part, format!("{text} {far}").into()).id("update-bar"))
                .child(
                    div()
                        .text(text::CAPTION)
                        .text_color(color::DIM)
                        .tabular()
                        .child(said("update-far", far)),
                )
        });
        let acts = acts.into_iter().map(|act| {
            let style = match act {
                line::Act::StopUpdate => BtnStyle::Secondary,
                _ => BtnStyle::Primary,
            };
            // What it does and for whom is part of its id, as in the line of a server.
            let id = match act {
                line::Act::AddLink => "home-add".into(),
                _ => SharedString::from(format!("home-{host:?}-{}", act.key(&text))),
            };
            let shown = button(id, act.word(), style);
            let shown = match act {
                line::Act::AddLink => shown.icon(IconName::Plus),
                _ => shown,
            };
            shown.on_click(cx.listener(move |shell, _, window, cx| {
                let desk = shell.launcher.read(cx).desk().clone();
                match act {
                    line::Act::AddLink => shell.ask_link(window, cx),
                    line::Act::GetSetup => cx.open_url(LAUNCHER_SETUP),
                    line::Act::Again => desk.reach_again(host),
                    line::Act::Update | line::Act::UpdateAgain => desk.update(),
                    line::Act::StopUpdate => desk.stop_update(),
                    _ => {}
                }
            }))
        });
        let acts: Vec<_> = acts.collect();
        nothing_here("empty", text)
            .risen(arrived, size::ARRIVE)
            .children(bar)
            .children(acts)
            .into_any_element()
    }

    fn home_search(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let shell = cx.entity().downgrade();
        div()
            .flex_none()
            .flex()
            .items_center()
            .gap(size::HOME_SEARCH_GAP)
            .mb(size::HOME_SEARCH_BELOW)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .capture_key_down(cx.listener(|shell, event: &KeyDownEvent, window, cx| {
                        let search = &shell.home.search;
                        if event.keystroke.key == "escape" && !search.read(cx).value().is_empty() {
                            cx.stop_propagation();
                            search.update(cx, |input, cx| input.set_value("", window, cx));
                            cx.notify();
                        }
                    }))
                    .child(
                        text_input(&self.home.search, "서버 찾기", Surface::Main)
                            .icon(IconName::Search),
                    ),
            )
            .child(
                segmented(
                    "home-filter",
                    &["전체", "켜짐"],
                    usize::from(self.home.only_on),
                )
                .name("보기")
                .on(Surface::Main)
                .on_select(move |at, _, cx| {
                    let _ = shell.update(cx, |shell, cx| {
                        shell.home.only_on = at == 1;
                        cx.notify();
                    });
                }),
            )
    }

    fn home_section(
        &mut self,
        section: Section,
        came: &HashMap<Id, f32>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let lines: Vec<AnyElement> = section
            .rows
            .into_iter()
            .map(|row| {
                let part = came.get(&row.id).copied().unwrap_or(1.);
                self.home_row(row, part, window, cx)
            })
            .collect();
        let card = card()
            .flex_none()
            .flex()
            .flex_col()
            .p(size::HOME_LIST_PAD)
            .children(lines);
        let Some((id, name)) = section.folder else {
            return card.into_any_element();
        };
        let renaming = self.home.renaming.as_ref();
        let field = renaming.filter(|(of, ..)| *of == id);
        let field = field.map(|(_, field, _)| field.clone());
        let is_named = field.is_none();
        let head = folder_heading(format!("home-group-{id}"), name, field, window, cx);
        let heading = SharedString::from(format!("home-group-{id}"));
        let heading = keyed_focus(&heading.into(), window, cx);
        let menu = self.folder_menu(&id, Rename::InRow(heading), cx);
        let head = match is_named {
            true => menu_area(format!("home-group-area-{id}"), Side::Below, head, menu)
                .scrolls(&self.home.scroll)
                .into_any_element(),
            false => head.into_any_element(),
        };
        div()
            .flex_none()
            .flex()
            .flex_col()
            .child(head)
            .child(card)
            .into_any_element()
    }

    /// Where the heading of a folder stands now.
    pub(crate) fn place_on_home(&self, folder: &str) -> Place {
        Place::on_home(&self.home.parts, folder)
    }

    /// Has the first of these servers that is shown get the focus, once it is drawn.
    pub(crate) fn focus_one_of(&mut self, servers: Vec<String>, cx: &mut Context<Self>) {
        self.home.to_focus = Some(servers);
        cx.notify();
    }

    /// Changes the name of a folder where it stands over its servers.
    pub(crate) fn rename_heading(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        // The menu that asked can outlive the page.
        if *self.launcher.read(cx).page() != Page::Home {
            return;
        }
        let Some(name) = self.name_of_folder(id, cx) else {
            return;
        };
        let field = name_field(name, &self.launcher.clone(), false, window, cx);
        let ended = cx.subscribe(&field, |shell: &mut Shell, field, _: &Ended, cx| {
            let renaming = shell.home.renaming.as_ref();
            if renaming.is_some_and(|(_, of, _)| *of == field) {
                shell.home.renaming = None;
                cx.notify();
            }
        });
        self.home.renaming = Some((id.to_string(), field, ended));
        cx.notify();
    }

    fn home_row(
        &self,
        row: Row,
        came: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let of = key(&row.id);
        let part = |what: &str| SharedString::from(format!("home-{what}-{of}"));
        let open_id = part("open");
        let focus = keyed_focus(&open_id.clone().into(), window, cx);
        let spoken = [&row.name, &row.kind, row.word, &row.players]
            .iter()
            .filter(|text| !text.is_empty())
            .map(|text| text.to_string())
            .collect::<Vec<_>>()
            .join(", ");
        let state = div()
            .w(size::HOME_STATE)
            .flex_none()
            .flex()
            .items_center()
            .gap(size::HOME_META_GAP)
            .children(row.dot.map(status_dot))
            .child(row.word);
        let players = div()
            .w(size::HOME_PLAYERS)
            .flex_none()
            .flex()
            .items_center()
            .gap(size::HOME_META_GAP)
            .tabular()
            .when(!row.players.is_empty(), |this| {
                this.child(icon(IconName::Users, size::HOME_META_ICON, color::DIM))
                    .child(row.players.clone())
            });
        let to = row.id.clone();
        let named = focus.is_focused(window) && window.last_input_was_keyboard();
        let opens = Button::new(open_id)
            .track_focus(&focus)
            .accessibility_label(spoken)
            .relative()
            .flex_1()
            .min_w_0()
            .h(size::HOME_ROW)
            .justify_start()
            .gap(size::HOME_ROW_GAP)
            .rounded(radius::CONTROL)
            .cursor_pointer()
            .child(tile(&row.name, row.ground, size::HOME_TILE))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .text_left()
                    .child(cut(part("name"), row.name.clone(), text::LABEL, named))
                    .child(
                        div()
                            .text(text::CAPTION)
                            .text_color(color::DIM)
                            .truncate()
                            .child(row.kind.clone()),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_none()
                    .gap(size::HOME_ROW_GAP)
                    .text(text::CAPTION)
                    .text_color(color::DIM)
                    .child(state)
                    .child(players),
            )
            .child({
                // Inside the row above and below, where it lies against the others.
                let out = size::FOCUS_LINE + size::FOCUS_GAP;
                div()
                    .absolute()
                    .top(out)
                    .bottom(out)
                    .left_0()
                    .right_0()
                    .children(focus_mark(&focus, radius::CONTROL, window))
            })
            .on_click(cx.listener(move |shell, event, window, cx| {
                shell.open(Page::Server(to.clone()), cx);
                go_on_at(&shell.server.go, event, window, cx);
            }));
        let to = row.id.clone();
        let (word, plays) = match row.act {
            Act::Play => ("플레이", true),
            Act::Open(word) => (word, false),
        };
        let style = match plays && row.is_last {
            true => BtnStyle::Primary,
            false => BtnStyle::Secondary,
        };
        // What it does is part of its id, so a press that began on [열기] does nothing once
        // [플레이] is there.
        let acts = button(part(if plays { "play" } else { "go" }), word, style)
            .name(format!("{} {word}", row.name))
            .small()
            .width(size::LAUNCHER_ROW_BUTTON)
            .on_click(cx.listener(move |shell, event, window, cx| {
                let to = to.clone();
                match plays {
                    true => shell
                        .launcher
                        .update(cx, |launcher, cx| launcher.play_at(to, cx)),
                    false => shell.open(Page::Server(to), cx),
                }
                go_on_at(&shell.server.go, event, window, cx);
            }));
        let menu = self.server_menu(&row.id, cx);
        let more = icon_button(
            part("more"),
            IconName::Ellipsis,
            &format!("{} 메뉴", row.name),
        )
        .small()
        .on_click({
            let scroll = self.home.scroll.clone();
            move |event: &ClickEvent, window, cx| {
                menu(MenuAt::of_button(event, &scroll, window), window, cx);
            }
        });
        let line = div()
            .id(part("row"))
            .test_support()
            .w_full()
            .flex()
            .items_center()
            .gap(size::HOME_ROW_GAP)
            .px(size::HOME_ROW_PAD_X)
            .rounded(radius::CONTROL)
            .hover(|row| row.bg(color::RAIL))
            .child(opens)
            .child(acts)
            .child(more);
        let menu = self.server_menu(&row.id, cx);
        let demo = self.menu_demo(ShowsMenu::Home, &row.id, cx);
        div()
            .flex_none()
            .risen(came, Pixels::ZERO)
            .child(
                menu_area(part("area"), Side::Below, line, menu)
                    .full()
                    .scrolls(&self.home.scroll)
                    .demo(demo),
            )
            .into_any_element()
    }
}
