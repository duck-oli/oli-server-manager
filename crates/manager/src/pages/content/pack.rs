//! The modpack of the server on the page of contents: one line with what is in
//! it behind it, its update and the way back, and what an update set aside of
//! the user's own.

use std::{cell::Cell, collections::HashMap, rc::Rc};

use gpui_kit::{
    AnyElement, App, AppContext as _, Bounds, Context, FocusHandle, InteractiveElement as _,
    IntoElement, KeyDownEvent, ParentElement as _, Pixels, Role, ScrollHandle, ScrollStrategy,
    SharedString, StatefulInteractiveElement as _, Styled as _, TestSupportExt as _,
    UniformListScrollHandle, Window, base::ElementExt as _, component::WindowExt as _, div, point,
    prelude::FluentBuilder as _, uniform_list,
};
use mcsm_core::{
    content::{ChangeId, Item, ItemId, Kind, modrinth::Version},
    core_change::Concern,
    model::ServerKind,
    packs::{Leave, PackChanged, PackUndo},
};
use mcsm_ui::{
    BtnStyle, IconName, button, card, context_menu, dialog, icon_button, keyboard_scroll,
    keyed_focus, menu_entry,
    tokens::{StyledText as _, color, motion, radius, size, text as style},
    with_margin_scrollbar, with_scrollbar,
};

use super::{ContentPage, RowsOf, text, versions::VersionList};
use crate::{
    app::{AskPack, CanPack, PackChange, PackDemo, Page, ServerPack, WAITS, Wanted, numbers},
    downloads::backup_doing,
    messages::{explain, kind_of},
    pages::{
        settings::{JAVA, OLDER, WOULD_EXCEED, unheld, warning},
        toward,
    },
    shell::line,
    stops::{Refused, Stands, ask_again, of_run},
};

/// The part of the page that the modpack of the server has.
pub(super) struct PackPart {
    /// What of each tab came with the pack.
    pub(super) items: HashMap<Kind, Vec<Item>>,
    pub(super) open: bool,
    /// The line of the list inside the pack that the keyboard stands at.
    pub(super) cursor: Option<ItemId>,
    pub(super) focus: FocusHandle,
    pub(super) scroll: UniformListScrollHandle,
    /// Where the ⋯ of the pack is.
    dots: Rc<Cell<Option<Bounds<Pixels>>>>,
    /// It is being asked what waits, before the question of an update.
    asking_update: bool,
}

impl PackPart {
    pub(super) fn new(cx: &mut Context<ContentPage>) -> PackPart {
        PackPart {
            items: HashMap::new(),
            open: false,
            cursor: None,
            focus: cx.focus_handle().tab_stop(true),
            scroll: UniformListScrollHandle::new(),
            dots: Rc::default(),
            asking_update: false,
        }
    }

    /// Everything that belongs to one server.
    pub(super) fn forget(&mut self) {
        self.items.clear();
        self.open = false;
        self.cursor = None;
        self.scroll = UniformListScrollHandle::new();
        self.dots.set(None);
    }

    pub(super) fn of(&self, kind: Kind) -> &[Item] {
        self.items.get(&kind).map_or(&[], Vec::as_slice)
    }
}

/// What the files that were set aside are called, by their places.
fn file_names(places: &[String]) -> String {
    let names: Vec<&str> = places
        .iter()
        .map(|place| place.rsplit('/').next().unwrap_or(place))
        .collect();
    names.join(", ")
}

/// What an update changed that the user is told of, a line for each.
fn changed_lines(changed: &PackChanged) -> Vec<(&'static str, String)> {
    let mut lines = Vec::new();
    let settings = changed.settings_kept.len();
    if settings > 0 {
        lines.push((
            "pack-settings",
            format!("고친 설정 파일 {settings}개가 새것으로 바뀌었습니다"),
        ));
    }
    if !changed.mods_kept.is_empty() {
        let names = file_names(&changed.mods_kept);
        lines.push((
            "pack-mine",
            format!("모드팩에도 있어 치운 내 파일: {names}"),
        ));
    }
    if !changed.mods_off.is_empty() {
        let names = file_names(&changed.mods_off);
        lines.push(("pack-off", format!("모드 로더가 바뀌어 끈 모드: {names}")));
    }
    lines
}

/// The window of what was set aside: the settings files, and by name what else.
struct Kept {
    /// By the pack that was left: each file by the place it had, with the
    /// name under which it is kept.
    packs: Vec<(String, Vec<(String, String)>)>,
    /// In the list of everything, each mod that was set aside, on a line of its
    /// own.
    mods: Vec<String>,
    others: Vec<(&'static str, String)>,
}

/// The pack that was left and the place the kept file `name` had.
fn kept_place(name: &str) -> (&str, &str) {
    name.split_once('/').unwrap_or(("", name))
}

/// The line of the kept file `name` among those of every update: the pack that
/// was left, then the place it had, so that no two lines are the same.
fn kept_line(name: &str) -> String {
    match kept_place(name) {
        ("", place) => place.to_string(),
        (left, place) => format!("{left} · {place}"),
    }
}

/// What the last update set aside, or with `all` everything that was kept and
/// is still there.
fn kept_window(pack: &ServerPack, all: bool) -> Kept {
    // A mod that was off has the ending of one, too.
    let is_jar = |place: &str| {
        let place = place.to_ascii_lowercase();
        place.ends_with(".jar") || place.ends_with(".jar.disabled")
    };
    let last = pack.changed.as_ref().filter(|_| !all);
    let (names, others, mods) = match last {
        Some(changed) => {
            let mut others = changed_lines(changed);
            others.retain(|(id, _)| *id != "pack-settings");
            (&pack.kept_last, others, Vec::new())
        }
        None => {
            let jars = pack.kept.iter().filter(|name| is_jar(name));
            let mods = jars.map(|name| kept_line(name)).collect();
            (&pack.kept, Vec::new(), mods)
        }
    };
    let mut packs: Vec<(String, Vec<(String, String)>)> = Vec::new();
    for name in names.iter().filter(|name| !is_jar(name)) {
        // Among everything each line says for itself which update it is of.
        let (left, place) = match last {
            Some(_) => {
                let (left, place) = kept_place(name);
                (left, place.to_string())
            }
            None => ("", kept_line(name)),
        };
        let file = (place, name.clone());
        match packs.last_mut().filter(|(pack, _)| pack == left) {
            Some((_, files)) => files.push(file),
            None => packs.push((left.to_string(), vec![file])),
        }
    }
    Kept {
        packs,
        mods,
        others,
    }
}

impl ContentPage {
    /// Does what `--demo` asks of the pack, once the page is drawn.
    pub(super) fn show_pack_demo(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(demo) = self.model.update(cx, |model, _| model.take_pack_demo()) else {
            return;
        };
        cx.spawn_in(window, async move |page, cx| {
            let pause = motion::TOAST / 4;
            cx.background_executor().timer(pause).await;
            let _ = page.update_in(cx, |page, window, cx| {
                let Some(server) = page.server.clone() else {
                    return;
                };
                let pack = page.model.read(cx).server_pack(&server);
                let newer = pack.and_then(|pack| pack.newer.clone());
                match (demo, newer) {
                    (PackDemo::Open, _) => page.pack.open = true,
                    (PackDemo::Update, Some(to)) => page.ask_update(to, window, cx),
                    (PackDemo::Kept, _) => page.show_kept(true, window, cx),
                    (PackDemo::Settings, Some(to)) => {
                        page.model.update(cx, |model, cx| {
                            model.change_pack(&server, PackChange::Update(to), false, cx);
                        });
                    }
                    _ => {}
                }
                cx.notify();
            });
            if demo == PackDemo::Settings {
                cx.background_executor().timer(pause).await;
                let _ = page.update_in(cx, |page, window, cx| page.show_kept(false, window, cx));
            }
        })
        .detach();
    }

    /// The pack that has a place on the tab `kind`: on the first one, and on
    /// every one that has something of it.
    pub(super) fn pack_on<'a>(&self, kind: Kind, cx: &'a App) -> Option<&'a ServerPack> {
        let server = self.server.as_ref()?;
        let first = self.kinds(cx).first() == Some(&kind);
        self.model
            .read(cx)
            .server_pack(server)
            .filter(|_| first || !self.pack.of(kind).is_empty())
    }

    /// What is done with the pack right now, if anything is.
    pub(super) fn pack_doing(&self, cx: &App) -> Option<String> {
        use mcsm_core::{backup::Work, jobs::JobState};
        let server = self.server.as_ref()?;
        let model = self.model.read(cx);
        let job = model.backup_job_of(server).filter(|job| {
            matches!(job.state, JobState::Active) && matches!(job.work, Work::Pack | Work::Restore)
        });
        if let Some(job) = job {
            return Some(backup_doing(job));
        }
        model
            .server_pack(server)
            .is_some_and(|pack| pack.busy)
            .then(|| "바꾸는 중".to_string())
    }

    /// The cards above the list of the user's own: what an update changed, the
    /// pack, and the name of the list below it.
    pub(super) fn pack_view(
        &self,
        kind: Kind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let Some(pack) = self.pack_on(kind, cx) else {
            return Vec::new();
        };
        let changed = pack.changed.clone();
        let mut shown = Vec::new();
        if let Some(changed) = changed {
            shown.push(self.changed_card(&changed, cx));
        }
        shown.extend(self.pack_card(kind, window, cx));
        if !self.items(cx).is_empty() {
            let name = format!("따로 넣은 {}", text::kind_name(kind));
            shown.push(
                div()
                    .flex_none()
                    .mb(size::CONTROL_GAP)
                    .ml(size::PACK_PAD_X)
                    .text(style::CAPTION)
                    .text_color(color::DIM)
                    .child(line("pack-own", name))
                    .into_any_element(),
            );
        }
        shown
    }

    fn changed_card(&self, changed: &PackChanged, cx: &mut Context<Self>) -> AnyElement {
        let page = cx.entity().downgrade();
        let server = self.server.clone();
        let action = if changed.settings_kept.is_empty() {
            let model = self.model.clone();
            button("pack-seen", "확인", BtnStyle::Secondary)
                .compact()
                .on_click(move |_, _, cx| {
                    if let Some(server) = &server {
                        model.update(cx, |model, cx| model.seen_pack_changes(server, cx));
                    }
                })
        } else {
            button("pack-see", "보기", BtnStyle::Secondary)
                .name("바뀐 설정 파일 보기")
                .compact()
                .on_click(move |_, window, cx| {
                    let _ = page.update(cx, |page, cx| page.show_kept(false, window, cx));
                })
        };
        card()
            .flex()
            .flex_none()
            .items_center()
            .justify_between()
            .gap(size::CONTENT_GAP)
            .py(size::CONTENT_CARD_PAD)
            .pr(size::CONTENT_CARD_PAD)
            .pl(size::CONTENT_CARD_PAD_LEFT)
            .mb(size::CARD_GAP)
            .child(
                div().flex_1().min_w_0().text(style::HEADING).children(
                    changed_lines(changed)
                        .into_iter()
                        .map(|(id, said)| line(id, said)),
                ),
            )
            .child(action)
            .into_any_element()
    }

    /// The line of the pack, and below it what is in it if that is open.
    fn pack_card(
        &self,
        kind: Kind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let pack = self.pack_on(kind, cx)?;
        let about = pack.about.as_ref()?;
        let name = about.name.clone();
        let count = self.pack.of(kind).len();
        let what = format!("{} {count}개", text::kind_name(kind));
        let number = about.number.clone();
        let newer = pack.newer.clone();
        // What a file of the user's own brought has no version and no page.
        let has_menu = about.project.is_some() || pack.undo.is_some() || !pack.kept.is_empty();
        let doing = self.pack_doing(cx);
        let busy = doing.is_some() || self.busy().is_some();
        let (before, new, after) = match (&doing, &number, &newer) {
            (Some(doing), _, _) => (doing.clone(), String::new(), String::new()),
            (None, Some(number), Some(newer)) => (
                format!("{number} → "),
                newer.number.clone(),
                format!(", {what}"),
            ),
            (None, Some(number), None) => {
                (format!("{number}, {what}"), String::new(), String::new())
            }
            (None, None, _) => (what, String::new(), String::new()),
        };
        let said = format!("{before}{new}{after}");
        let open = self.pack.open;
        let page = cx.entity().downgrade();

        let letter: SharedString = name
            .chars()
            .next()
            .map_or_else(String::new, |first| first.to_uppercase().collect())
            .into();
        let held = self
            .server
            .as_ref()
            .and_then(|server| unheld(self.model.read(cx), server));
        let update = newer.filter(|_| doing.is_none()).map(|newer| {
            let page = page.clone();
            let asked = Wanted::Pack(self.server.clone().unwrap_or_default());
            let waits = self.model.read(cx).asks_rights(&asked);
            button("pack-update", "업데이트", BtnStyle::Secondary)
                .name(format!("{name} 업데이트"))
                .compact()
                .disabled(busy || held.is_some())
                .turns(waits, WAITS)
                .when_some(held, |this, why| this.reason(why))
                .on_click(move |_, window, cx| {
                    let _ = page.update(cx, |page, cx| {
                        page.ask_update(newer.clone(), window, cx);
                    });
                })
        });
        let toggle = {
            let page = page.clone();
            let icon = match open {
                true => IconName::ChevronUp,
                false => IconName::ChevronDown,
            };
            let label = format!("모드팩에 든 {}", text::kind_name(kind));
            icon_button("pack-open", icon, &label)
                .small()
                .expanded(open)
                .on_click(move |_, _, cx| {
                    let _ = page.update(cx, |page, cx| {
                        page.pack.open = !page.pack.open;
                        cx.notify();
                    });
                })
        };
        let drawn = self.pack.dots.clone();
        let dots_focus = keyed_focus(&"pack-menu".into(), window, cx);
        let dots = has_menu.then(|| {
            let page = page.clone();
            div()
                .on_prepaint(move |bounds, _, _| drawn.set(Some(bounds)))
                .child(
                    icon_button("pack-menu", IconName::Ellipsis, "모드팩 메뉴")
                        .small()
                        .track_focus(&dots_focus)
                        .on_click(move |_, window, cx| {
                            let _ = page.update(cx, |page, cx| page.pack_menu(window, cx));
                        }),
                )
        });
        let row = div()
            .id("pack-row")
            .test_support()
            .role(Role::Group)
            .aria_label(SharedString::from(name.clone()))
            .aria_description(SharedString::from(said))
            .flex()
            .flex_none()
            .items_center()
            .h(size::CONTENT_ROW)
            .gap(size::CONTENT_ROW_GAP)
            .px(size::CONTENT_ROW_PAD_X)
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .size(size::CONTENT_TILE)
                    .rounded(radius::CONTROL)
                    .bg(color::tile_of(&name))
                    .text(style::HEADING)
                    .text_color(color::NAV)
                    .child(letter),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .text(style::LABEL)
                            .truncate()
                            .child(line("pack-name", name)),
                    )
                    .child(
                        div()
                            .id("pack-said")
                            .test_support()
                            .role(Role::Label)
                            .aria_label(SharedString::from(format!("{before}{new}{after}")))
                            .flex()
                            .min_w_0()
                            .whitespace_nowrap()
                            .text(style::CAPTION)
                            .text_color(color::DIM)
                            .child(div().flex_none().child(before))
                            .child(div().flex_none().text_color(color::TEXT).child(new))
                            .child(div().min_w_0().truncate().child(after)),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_none()
                    .justify_end()
                    .w(size::CONTENT_ACT)
                    .children(update),
            )
            .child(toggle)
            .children(dots);
        let inside = (open && count > 0).then(|| self.inside(kind, window, cx));
        Some(
            card()
                .id("pack-part")
                .test_support()
                .flex()
                .flex_col()
                // Its list gives way in a low window, as that below it does.
                .min_h_0()
                .px(size::PACK_PAD_X)
                // Where the bar of its list stands, open or not.
                .pr(size::BAR_ROOM)
                .py(size::PACK_PAD_Y)
                .mb(size::CARD_GAP)
                .child(row)
                .children(inside)
                .into_any_element(),
        )
    }

    /// The list of what came with the pack, moved through as the other is.
    fn inside(&self, kind: Kind, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let count = self.pack.of(kind).len();
        let rows = uniform_list(
            "pack-rows",
            count,
            cx.processor(move |page, range: std::ops::Range<usize>, window, cx| {
                let items = page.pack.of(kind);
                let cursor = page.pack.cursor.as_ref();
                let cursor = cursor
                    .and_then(|cursor| items.iter().position(|item| item.at == *cursor))
                    .unwrap_or(0);
                range
                    .filter_map(|ix| page.row(ix, cursor, RowsOf::Pack, window, cx))
                    .collect::<Vec<_>>()
            }),
        )
        .size_full()
        .track_scroll(&self.pack.scroll);
        let label = format!("모드팩에 든 {} 목록", text::kind_name(kind));
        let list = div()
            .id("pack-list")
            .test_support()
            .role(Role::ListBox)
            .aria_label(SharedString::from(label))
            .track_focus(&self.pack.focus)
            .size_full()
            .min_h_0()
            .on_key_down(cx.listener(Self::on_pack_key))
            .child(rows);
        let height = (size::CONTENT_ROW * count as f32).min(size::PACK_INSIDE);
        let _ = window;
        // The bar stands in the card's room at the right: the lines end where
        // that of the pack does.
        with_margin_scrollbar(
            div().h_full().min_h_0().child(list),
            "pack-bar",
            &self.pack.scroll,
        )
        .h(height)
        .flex_shrink(1.0)
        .into_any_element()
    }

    fn on_pack_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if !self.pack.focus.is_focused(window) {
            return;
        }
        let Some(kind) = self.kind(cx) else {
            return;
        };
        let (key, held) = (event.keystroke.key.as_str(), event.keystroke.modifiers);
        let items = self.pack.of(kind);
        let Some(last) = items.len().checked_sub(1) else {
            return;
        };
        let at = self
            .pack
            .cursor
            .as_ref()
            .and_then(|cursor| items.iter().position(|item| item.at == *cursor))
            .unwrap_or(0);
        let item = items[at].at.clone();
        let menu = key == "menu" || (key == "f10" && held.shift);
        if held.modified() && !menu {
            return;
        }
        let to = match key {
            "up" => Some(at.saturating_sub(1)),
            "down" => Some((at + 1).min(last)),
            "home" => Some(0),
            "end" => Some(last),
            _ => None,
        };
        if let Some(to) = to {
            self.pack.cursor = Some(items[to].at.clone());
            self.pack.scroll.scroll_to_item(to, ScrollStrategy::Nearest);
            cx.notify();
        } else {
            match key {
                "space" if self.busy().is_none() && self.pack_doing(cx).is_none() => {
                    self.toggle(item, window, cx)
                }
                "enter" => self.open_menu(item, None, window, cx),
                _ if menu => self.open_menu(item, None, window, cx),
                _ => return,
            }
        }
        cx.stop_propagation();
    }

    fn pack_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(server) = self.server.clone() else {
            return;
        };
        let Some(pack) = self.model.read(cx).server_pack(&server) else {
            return;
        };
        let Some(about) = &pack.about else {
            return;
        };
        let Some(dots) = self.pack.dots.get() else {
            return;
        };
        let place = point(
            dots.right() - size::CONTEXT_MENU,
            dots.bottom() + size::CONTENT_MENU_GAP,
        );
        let busy =
            (self.pack_doing(cx).is_some() || self.busy().is_some()).then_some("바꾸는 중입니다");
        let busy = busy.or_else(|| unheld(self.model.read(cx), &server));
        let page = cx.entity().downgrade();
        let mut menu = context_menu(about.name.clone());
        let project = about.project.clone();
        if project.is_some() {
            let page = page.clone();
            menu = menu.entry(
                menu_entry(
                    "pack-version",
                    "버전 고르기",
                    IconName::Package,
                    move |window, cx| {
                        let _ = page.update(cx, |page, cx| page.choose_pack_version(window, cx));
                    },
                )
                .reason(busy),
            );
        }
        if let Some(undo) = pack.undo.clone() {
            let page = page.clone();
            let of = undo.number.clone().unwrap_or_else(|| undo.name.clone());
            let label = format!("{of}{} 되돌리기", toward(&of));
            let unreachable = (!undo.reachable).then_some("백업이 있는 드라이브를 확인해 주세요");
            menu = menu.entry(
                menu_entry("pack-back", label, IconName::Undo2, move |window, cx| {
                    let _ = page.update(cx, |page, cx| {
                        page.ask_undo(undo.clone(), None, window, cx);
                    });
                })
                .reason(busy.or(unreachable)),
            );
        }
        if let Some(project) = project {
            let web = format!("https://modrinth.com/modpack/{project}");
            menu = menu.entry(menu_entry(
                "pack-web",
                "웹 페이지 보기",
                IconName::Globe,
                move |_, cx| cx.open_url(&web),
            ));
        }
        if !pack.kept.is_empty() {
            menu = menu.entry(menu_entry(
                "pack-kept",
                "보관한 내 파일",
                IconName::FileText,
                move |window, cx| {
                    let _ = page.update(cx, |page, cx| page.show_kept(true, window, cx));
                },
            ));
        }
        menu.open(place, window, cx);
    }

    /// Asks about an update to `to`. What waits for the next start is asked
    /// about first: the pack is looked at only once that was given up.
    fn ask_update(&mut self, to: Version, window: &mut Window, cx: &mut Context<Self>) {
        let Some(server) = self.server.clone() else {
            return;
        };
        // One question, also for a second press.
        if std::mem::replace(&mut self.pack.asking_update, true) {
            return;
        }
        // What an earlier question was answered counts for none after it.
        self.model
            .update(cx, |model, _| model.forget_can_update(&server));
        let waiting = self.model.read(cx).backend().content_waits(&server);
        cx.spawn_in(window, async move |page, cx| {
            let waits = waiting.await;
            let _ = page.update_in(cx, |page, window, cx| {
                page.pack.asking_update = false;
                // Only over the page it was asked from.
                if page.server.as_ref() != Some(&server) || !page.shown {
                    return;
                }
                let stands = Self::stands(&server, PackChange::Update(to.clone()), cx);
                match waits.0 {
                    0 => {
                        page.open_update(to, None, window, cx);
                    }
                    _ => page.model.clone().update(cx, |model, cx| {
                        model.ask_update_waits(&server, waits, to, stands, cx);
                    }),
                }
            });
        })
        .detach();
    }

    /// Asks about the kept files, now that they are others than were asked about.
    pub(super) fn ask_wanted_forget(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(server) = self.server.clone().filter(|_| self.shown) else {
            return;
        };
        if self.model.read(cx).has_forget_wanted(&server)
            && self
                .model
                .update(cx, |model, _| model.take_forget_wanted(&server))
        {
            // The files are others now: older ones are told of again.
            self.ask_forget(server.clone(), true, window, cx);
        }
    }

    /// Asks about a change of the pack: now that the user said that what waits
    /// for the next start may go, or if the server was started again meanwhile.
    pub(super) fn ask_wanted_change(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let server = self.server.as_deref().filter(|_| self.shown);
        if !self.model.read(cx).has_pack_wanted(server) {
            return;
        }
        let ask = self.model.update(cx, |model, _| model.take_pack_wanted());
        let Some(ask) = ask else {
            return;
        };
        let AskPack {
            server,
            change,
            gives_up,
            waits,
            refused,
        } = ask;
        let (page, model) = (cx.entity().downgrade(), self.model.clone());
        // Once the page is itself again, which this is asked of.
        window.defer(cx, move |window, cx| {
            let ask = move |refused: Option<Refused>, window: &mut Window, cx: &mut App| {
                let asked = page.update(cx, |page, cx| {
                    if !page.can_change_pack(&server, &change, cx) {
                        return false;
                    }
                    match (waits, change) {
                        (Some((waits, may_stop)), change) => {
                            let stands = Self::stands(&server, change.clone(), cx);
                            page.model.update(cx, |model, cx| {
                                model.ask_waits(server, waits, (change, may_stop), stands, cx);
                            });
                            true
                        }
                        (None, PackChange::Update(to)) => {
                            page.open_update(to, gives_up, window, cx)
                        }
                        (None, PackChange::Undo(undo)) => page.ask_undo(undo, gives_up, window, cx),
                    }
                });
                if let Some(refused) = refused.filter(|_| asked.unwrap_or(false)) {
                    refused.asked();
                }
            };
            match refused {
                None => ask(None, window, cx),
                Some(refused) => ask_again(&model, refused, window, cx, |refused, window, cx| {
                    ask(Some(refused), window, cx);
                }),
            }
        });
    }

    /// Whether the user has this page of the server before them, with what `change`
    /// is about, whenever that is asked.
    fn stands(server: &str, change: PackChange, cx: &Context<Self>) -> Stands {
        let (page, server) = (cx.entity().downgrade(), server.to_string());
        Rc::new(move |cx| {
            page.upgrade().is_some_and(|page| {
                let page = page.read(cx);
                let here = (Page::Content, Some(server.clone()));
                page.model.read(cx).page_in_front() == here
                    && page.can_change_pack(&server, &change, cx)
            })
        })
    }

    /// Whether the page has this server, and what `change` is about.
    fn can_change_pack(&self, server: &str, change: &PackChange, cx: &App) -> bool {
        self.server.as_deref() == Some(server)
            && match change {
                PackChange::Update(_) => {
                    let pack = self.model.read(cx).server_pack(server);
                    pack.is_some_and(|pack| pack.about.is_some())
                }
                PackChange::Undo(undo) => self.has_pack_undo(server, undo, cx),
            }
    }

    /// Whether this is what [되돌리기] of the pack would do now.
    fn has_pack_undo(&self, server: &str, undo: &PackUndo, cx: &App) -> bool {
        let pack = self.model.read(cx).server_pack(server);
        pack.is_some_and(|pack| pack.undo.as_ref() == Some(undo))
    }

    /// Asks before the pack is exchanged for `to`, says what is to be known
    /// of that version first, and if the server is stopped for it. `gives_up`
    /// is what the user said may go with it. Gives whether there is still
    /// something to ask about.
    fn open_update(
        &mut self,
        to: Version,
        gives_up: Option<ChangeId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(server) = self.server.clone() else {
            return false;
        };
        let Some(name) = self
            .model
            .read(cx)
            .server_pack(&server)
            .and_then(|pack| Some(pack.about.as_ref()?.name.clone()))
        else {
            return false;
        };
        let title = format!("{name} {}{} 업데이트할까요?", to.number, toward(&to.number));
        let (model, of, told) = (self.model.clone(), server.clone(), to.id.clone());
        let anew = {
            let (page, of, to) = (cx.entity().downgrade(), server.clone(), to.clone());
            let gives_up = gives_up.clone();
            move |window: &mut Window, cx: &mut App| {
                let _ = page.update(cx, |page, cx| {
                    if page.server.as_ref() == Some(&of) {
                        page.open_update(to.clone(), gives_up.clone(), window, cx);
                    }
                });
            }
        };
        let (question, shown) = of_run(dialog(title), &self.model, &server, anew, cx);
        let label = move |cx: &App| {
            let label = shown.words("끄고 업데이트", "업데이트");
            // Not before it is known what is to be said of it.
            let pack = model.read(cx).server_pack(&of);
            let can = pack.and_then(|pack| pack.can.as_ref());
            let is_told = can
                .is_some_and(|(asked, can)| *asked == told && matches!(can, CanPack::Yes { .. }));
            (
                label.into(),
                is_told && shown.waits().is_none() && unheld(model.read(cx), &of).is_none(),
            )
        };
        let model = self.model.clone();
        // What is to be said of it first, as before a change of the core.
        let (quieted, look) = self.model.update(cx, |model, cx| {
            let quieted = model.ask_can_update(&server, &to, gives_up.clone(), cx);
            (quieted, model.pack_look(&server))
        });
        let (said, of, version) = (self.model.clone(), server.clone(), to.id.clone());
        let (closed, of_closed) = (self.model.clone(), server.clone());
        let (page, waited, wanted) = (cx.entity().downgrade(), server.clone(), to.clone());
        // Quilt loads the mods of Fabric: those stay on.
        let now = self.model.read(cx).selected();
        let now = now.and_then(|item| Some(item.view()?.config.kind));
        let only = |loaders: &[&str]| to.loaders.iter().all(|loader| loaders.contains(&&**loader));
        let stay_on = now == Some(ServerKind::Fabric)
            && to.loaders.iter().any(|loader| loader == "quilt")
            && only(&["quilt", "fabric"]);
        let other_loader = match stay_on {
            true => "다른 모드 로더용입니다.",
            false => "다른 모드 로더용입니다. 내 모드는 꺼집니다.",
        };
        let asked = question
            .body(move |_, cx| {
                let pack = said.read(cx).server_pack(&of);
                let can = pack.and_then(|pack| pack.can.as_ref());
                let can = can.filter(|(asked, _)| *asked == version);
                let warnings = match can.map(|(_, can)| can) {
                    None => Vec::new(),
                    Some(CanPack::Asking) => vec![
                        div()
                            .text_color(color::DIM)
                            .child(line("pack-reading", "모드팩 파일을 읽는 중")),
                    ],
                    Some(CanPack::No(why)) => {
                        vec![warning("pack-refused", format!("{} {}", why.what, why.fix))]
                    }
                    Some(CanPack::Yes {
                        concerns,
                        may_exceed,
                    }) => {
                        let concerns = concerns.iter().map(|concern| match concern {
                            Concern::ContentStops => warning("pack-loader", other_loader),
                            Concern::OlderVersion => warning("pack-older", OLDER),
                            Concern::JavaDoesNotFit => warning("pack-java", JAVA),
                        });
                        let exceeds = may_exceed.then(|| warning("pack-exceeds", WOULD_EXCEED));
                        concerns.chain(exceeds).collect()
                    }
                };
                div()
                    .flex()
                    .flex_col()
                    .gap(size::PACK_PAD_Y)
                    .child(
                        div()
                            .text_color(color::DIM)
                            .child(line("pack-backup", "서버 전체를 먼저 백업합니다.")),
                    )
                    .children(warnings)
                    .children(shown.waits().map(|why| warning("pack-waits", why)))
            })
            .on_cancel(move |_, cx| {
                // Nobody waits for the look any more.
                closed.update(cx, |model, _| model.forget_can_update(&of_closed));
            })
            .live_action(label, BtnStyle::Primary, move |_, cx| {
                model.update(cx, |model, cx| {
                    let change = PackChange::Update(to.clone());
                    let leave = Leave {
                        may_stop: shown.leave(),
                        gives_up: gives_up.clone(),
                    };
                    model.change_pack(&server, change, leave, cx);
                });
                true
            });
        let asked = asked.open(window, cx);
        // A look that ends quietly takes its question with it. One that found that
        // something else waits by now has that asked about in its place.
        window
            .spawn(cx, async move |cx| {
                let Ok(waits) = quieted.await else {
                    return;
                };
                let _ = cx.update(|window, cx| {
                    let _ = page.update(cx, |page, cx| {
                        // The question was closed, or another took its place,
                        // since that was sent: it is an answer to nobody.
                        if page.model.read(cx).pack_look(&waited) != look {
                            return;
                        }
                        window.close_dialog_by_id(asked, cx);
                        let is_here = page.shown && page.server.as_ref() == Some(&waited);
                        let change = PackChange::Update(wanted.clone());
                        let stands = Self::stands(&waited, change, cx);
                        page.model.update(cx, |model, cx| {
                            model.forget_can_update(&waited);
                            if let Some(waits) = waits.filter(|_| is_here) {
                                model.ask_update_waits(&waited, waits, wanted, stands, cx);
                            }
                        });
                    });
                });
            })
            .detach();
        true
    }

    /// Asks about `undo` in the same way.
    fn ask_undo(
        &mut self,
        undo: PackUndo,
        gives_up: Option<ChangeId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(server) = self.server.clone() else {
            return false;
        };
        let of = undo.number.clone().unwrap_or_else(|| undo.name.clone());
        let title = format!("{of}{} 되돌릴까요?", toward(&of));
        let (model, of) = (self.model.clone(), server.clone());
        let anew = {
            let (page, of, undo) = (cx.entity().downgrade(), server.clone(), undo.clone());
            let gives_up = gives_up.clone();
            move |window: &mut Window, cx: &mut App| {
                let _ = page.update(cx, |page, cx| {
                    if page.server.as_ref() == Some(&of) && page.has_pack_undo(&of, &undo, cx) {
                        page.ask_undo(undo.clone(), gives_up.clone(), window, cx);
                    }
                });
            }
        };
        let (question, shown) = of_run(dialog(title), &self.model, &server, anew, cx);
        let label = move |cx: &App| {
            let label = shown.words("끄고 되돌리기", "되돌리기");
            let held = shown.waits().or(unheld(model.read(cx), &of));
            (label.into(), held.is_none())
        };
        let model = self.model.clone();
        question
            .body(move |_, _| {
                div()
                    .flex()
                    .flex_col()
                    .gap(size::DIALOG_GAP)
                    .child(warning(
                        "pack-lost",
                        "업데이트한 뒤 플레이한 내용이 사라집니다.",
                    ))
                    .child(
                        div()
                            .text_color(color::DIM)
                            .child(line("pack-first", "지금 상태는 먼저 백업합니다.")),
                    )
                    .children(shown.waits().map(|why| warning("pack-waits", why)))
            })
            .live_action(label, BtnStyle::Primary, move |_, cx| {
                model.update(cx, |model, cx| {
                    let change = PackChange::Undo(undo.clone());
                    let leave = Leave {
                        may_stop: shown.leave(),
                        gives_up: gives_up.clone(),
                    };
                    model.change_pack(&server, change, leave, cx);
                });
                true
            })
            .open(window, cx);
        true
    }

    /// Lists the versions of the pack, to take another one.
    fn choose_pack_version(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(server) = self.server.clone() else {
            return;
        };
        let Some(about) = self
            .model
            .read(cx)
            .server_pack(&server)
            .and_then(|pack| pack.about.clone())
        else {
            return;
        };
        let (Some(project), Some(current)) = (about.project, about.version) else {
            return;
        };
        if self.busy.contains_key(&server) {
            return;
        }
        self.busy.insert(server.clone(), Vec::new());
        let listed = self.model.read(cx).backend().modpack_versions(&project);
        let name = about.name;
        cx.spawn_in(window, async move |page, cx| {
            let listed = listed.await;
            let _ = page.update_in(cx, |page, window, cx| {
                page.busy.remove(&server);
                cx.notify();
                // Only over the page it was asked from.
                if page.server.as_ref() != Some(&server) || !page.shown || page.finding.is_some() {
                    return;
                }
                let versions = match listed {
                    Ok(versions) => versions,
                    Err(error) => {
                        tracing::warn!(
                            kind = kind_of(&error),
                            "cannot list the versions of a pack"
                        );
                        let notice = explain(&error);
                        page.model.update(cx, |model, cx| {
                            model.fail("버전을 볼 수 없습니다", vec![notice], cx);
                        });
                        return;
                    }
                };
                let names = numbers(&versions);
                let list = cx.new(|cx| VersionList::new(versions, current, cx).named(names));
                let (shown, asked) = (list.clone(), list.clone());
                let page = cx.entity().downgrade();
                dialog(format!("{name} 버전"))
                    .body(move |_, _| shown.clone())
                    .live_action(
                        move |cx| ("바꾸기".into(), asked.read(cx).other().is_some()),
                        BtnStyle::Primary,
                        move |window, cx| {
                            let Some(to) = list.read(cx).other().cloned() else {
                                return false;
                            };
                            let (page, server) = (page.clone(), server.clone());
                            // Once this window has gone.
                            window.defer(cx, move |window, cx| {
                                let _ = page.update(cx, |page, cx| {
                                    if page.server.as_ref() == Some(&server) {
                                        page.ask_update(to, window, cx);
                                    }
                                });
                            });
                            true
                        },
                    )
                    .open(window, cx);
            });
        })
        .detach();
        cx.notify();
    }

    /// The window of what updates set aside of the user's own: of the last one,
    /// or with `all` everything that is kept.
    fn show_kept(&mut self, all: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(server) = self.server.clone() else {
            return;
        };
        let Some(pack) = self.model.read(cx).server_pack(&server) else {
            return;
        };
        let kept = kept_window(pack, all);
        let has_kept = !pack.kept.is_empty();
        let title = match all {
            true => "보관한 내 파일",
            false => "새것으로 바뀐 설정 파일",
        };
        let (model, of) = (self.model.clone(), server.clone());
        let see = move |_: &mut Window, cx: &mut App| {
            // The card of the last update is done with once it was looked at.
            if !all {
                model.update(cx, |model, cx| model.seen_pack_changes(&of, cx));
            }
        };
        let packs = Rc::new(kept.packs);
        let others = Rc::new(kept.others);
        let mods = Rc::new(kept.mods);
        let body_model = self.model.clone();
        let of = server.clone();
        let (scroll, focus) = (ScrollHandle::new(), cx.focus_handle());
        let mut asked = dialog(title)
            .body(move |window, _| {
                let files = packs.iter().flat_map(|(_, files)| files).enumerate();
                let mut rows = files.map(|(ix, (place, name))| {
                    let (model, of, name) = (body_model.clone(), of.clone(), name.clone());
                    let open = button(
                        SharedString::from(format!("pack-mine-{ix}")),
                        "내 파일 보기",
                        BtnStyle::Secondary,
                    )
                    .name(format!("{place} 내 파일 보기"))
                    .compact()
                    .on_click(move |_, window, cx| {
                        window.close_dialog(cx);
                        model.update(cx, |model, cx| model.open_kept(&of, name.clone(), cx));
                    });
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap(size::CONTENT_GAP)
                        .min_h(size::PACK_KEPT_ROW)
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text(style::CONSOLE)
                                .child(line(("pack-place", ix), place.clone())),
                        )
                        .child(open)
                });
                let list = div()
                    .id("pack-kept-list")
                    .test_support()
                    .max_h(size::PACK_KEPT_LIST)
                    .overflow_y_scroll()
                    .track_scroll(&scroll)
                    .flex()
                    .flex_col()
                    .children(packs.iter().enumerate().flat_map(|(ix, (left, files))| {
                        // The pack that was left, once above its files. A
                        // file that lies there without one has none.
                        let above = (!left.is_empty()).then(|| {
                            div()
                                .flex_none()
                                .pt(size::PACK_PAD_Y)
                                .text_color(color::DIM)
                                .child(line(("pack-left", ix), left.clone()))
                        });
                        let rows: Vec<_> = rows.by_ref().take(files.len()).collect();
                        above.into_iter().chain(rows)
                    }))
                    .children((!mods.is_empty()).then(|| {
                        div()
                            .flex_none()
                            .pt(size::PACK_PAD_Y)
                            .text_color(color::DIM)
                            .child(line("pack-mine", "모드팩에도 있어 치운 내 파일"))
                    }))
                    .children(mods.iter().enumerate().map(|(ix, said)| {
                        // Not cut off: two of them differ at the end.
                        div()
                            .flex()
                            .flex_none()
                            .items_center()
                            .min_h(size::PACK_KEPT_ROW)
                            .text(style::CONSOLE)
                            .child(line(("pack-mod", ix), said.clone()))
                    }))
                    .children(others.iter().map(|(id, said)| {
                        div()
                            .flex_none()
                            .py(size::PACK_PAD_Y)
                            .text_color(color::DIM)
                            .child(line(*id, said.clone()))
                    }));
                // The bar stands in the margin of the window: the lines end
                // where the buttons below them do.
                let list = keyboard_scroll(
                    list.pr(size::BAR_ROOM),
                    "보관한 파일 목록",
                    radius::CONTROL,
                    &scroll,
                    &focus,
                    window,
                );
                with_scrollbar(list, "pack-kept-bar", &scroll, Pixels::ZERO).mr(-size::BAR_ROOM)
            })
            .cancel_label("확인")
            .cancel_style(BtnStyle::Primary)
            .on_cancel(see);
        if has_kept {
            let page = cx.entity().downgrade();
            asked = asked.aside(
                "휴지통으로 보내기",
                BtnStyle::Secondary,
                move |window, cx| {
                    let (page, server) = (page.clone(), server.clone());
                    // Once this window has gone.
                    window.defer(cx, move |window, cx| {
                        let _ = page.update(cx, |page, cx| {
                            page.ask_forget(server, !all, window, cx);
                        });
                    });
                    true
                },
            );
        }
        asked.open(window, cx);
    }

    /// Asks before every kept file goes to the Recycle Bin, and says how many.
    /// `from_last` is asked from the files of the last update alone: that older
    /// ones go too is then said, with the way to see them all.
    fn ask_forget(
        &mut self,
        server: String,
        from_last: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(pack) = self.model.read(cx).server_pack(&server) else {
            return;
        };
        // What is asked about is what goes: others are asked about anew.
        let asked = pack.kept.clone();
        let older = from_last && asked.iter().any(|name| !pack.kept_last.contains(name));
        let count = asked.len();
        if count == 0 {
            return;
        }
        let (model, of) = (self.model.clone(), server.clone());
        let label = move |cx: &App| {
            // Not while the pack is changed: what it sets aside was not asked
            // about.
            let busy = model
                .read(cx)
                .server_pack(&of)
                .is_some_and(|pack| pack.busy);
            ("휴지통으로 보내기".into(), !busy)
        };
        let model = self.model.clone();
        let mut question = dialog(format!("보관한 내 파일 {count}개를 휴지통으로 보낼까요?"));
        if older {
            let page = cx.entity().downgrade();
            question = question
                .body(|_, _| {
                    div().text_color(color::DIM).child(line(
                        "pack-older-kept",
                        "이전 업데이트에서 보관한 파일도 함께 보냅니다.",
                    ))
                })
                .aside(
                    "지울 파일 보기",
                    BtnStyle::Secondary,
                    move |window, cx| {
                        let page = page.clone();
                        // Once this window has gone.
                        window.defer(cx, move |window, cx| {
                            let _ = page.update(cx, |page, cx| page.show_kept(true, window, cx));
                        });
                        true
                    },
                );
        }
        question
            // To the Recycle Bin: no loss, so not in the colour of one.
            .live_action(label, BtnStyle::Primary, move |_, cx| {
                model.update(cx, |model, cx| {
                    model.forget_kept(&server, asked.clone(), cx)
                });
                true
            })
            .open(window, cx);
    }
}
