//! The worlds tab: a line for each world, with its size once that is counted,
//! the button that has the server open it, and its menu.

use std::{
    cell::RefCell,
    collections::HashMap,
    rc::Rc,
    time::{Duration, SystemTime},
};

use gpui_kit::{
    AnyElement, App, Bounds, Context, InteractiveElement as _, IntoElement, KeyDownEvent,
    MouseButton, MouseDownEvent, ParentElement as _, Pixels, Point, Role, ScrollStrategy,
    SharedString, StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, Window,
    base::ElementExt as _, div, point, prelude::FluentBuilder as _, px, uniform_list,
};
use mcsm_core::{
    backup::MayStop,
    content::worlds::World,
    files::RelPath,
    schedule::{Clock as _, Local, WindowsClock},
};
use mcsm_ui::{
    BtnStyle, Dot, IconName,
    bar::format_file_size,
    button, card, context_menu, dialog, focus_mark, icon_button, keyed_focus, menu_entry,
    status_dot, toast,
    tokens::StyledText as _,
    tokens::{color, radius, size, text as style},
    with_scrollbar,
};
use tokio_util::sync::CancellationToken;

use super::ContentPage;
use crate::{
    app::{AppModel, WAITS, Wanted, WorldUse},
    messages::{Notice, explain, explain_open_entry, kind_of},
    open::Place,
    pages::nothing_yet,
    shell::line,
    stops::{ask_again, of_run},
};

const BACKED_UP: &str = "지금 월드는 먼저 백업합니다.";
const MAY_NOT_OPEN: &str = "월드가 열리지 않을 수 있습니다.";

/// What the page has of the worlds of its server.
#[derive(Default)]
pub(super) struct Worlds {
    pub(super) list: Option<Vec<World>>,
    pub(super) unreadable: Option<Notice>,
    sizes: HashMap<String, u64>,
    /// Ends the counting of sizes that is under way.
    counting: CancellationToken,
    /// The world the keyboard stands at.
    cursor: Option<String>,
    /// A question about another world is on its way.
    asking: bool,
    /// Where the ⋯ of each line that was drawn is.
    dots: Rc<RefCell<HashMap<String, Bounds<Pixels>>>>,
}

impl Drop for Worlds {
    fn drop(&mut self) {
        self.counting.cancel();
    }
}

impl Worlds {
    /// The list that was read anew.
    pub(super) fn set(&mut self, list: Result<Vec<World>, mcsm_core::Error>) {
        self.dots.borrow_mut().clear();
        match list {
            Ok(list) => {
                // The neighbour of a world that is gone keeps the keyboard.
                let was_at = self.cursor_place();
                self.sizes
                    .retain(|name, _| list.iter().any(|world| world.name == *name));
                self.unreadable = None;
                self.list = Some(list);
                if self.cursor_place().is_none()
                    && let Some(was_at) = was_at
                {
                    let list = self.list.as_deref().unwrap_or_default();
                    let at = was_at.min(list.len().saturating_sub(1));
                    self.cursor = list.get(at).map(|world| world.name.clone());
                }
            }
            Err(error) => {
                tracing::warn!(kind = kind_of(&error), "cannot list the worlds");
                self.list = None;
                self.unreadable = Some(explain(&error));
            }
        }
    }

    /// Counts no longer: nobody looks at the sizes.
    pub(super) fn stop_counting(&mut self) {
        self.counting.cancel();
    }

    fn cursor_place(&self) -> Option<usize> {
        let cursor = self.cursor.as_ref()?;
        let list = self.list.as_deref()?;
        list.iter().position(|world| world.name == *cursor)
    }

    fn cursor_at(&self) -> usize {
        self.cursor_place().unwrap_or(0)
    }

    fn world(&self, name: &str) -> Option<&World> {
        self.list
            .as_deref()?
            .iter()
            .find(|world| world.name == name)
    }
}

/// "오늘", "어제", "12월 20일", and with the year if it is another.
fn day(at: SystemTime, now: SystemTime) -> String {
    let local = |at| WindowsClock.local(at);
    let same = |a: Local, b: Local| (a.year, a.month, a.day) == (b.year, b.month, b.day);
    let (then, today) = (local(at), local(now));
    let yesterday = local(now - Duration::from_secs(24 * 60 * 60));
    if same(then, today) {
        "오늘".to_string()
    } else if same(then, yesterday) {
        "어제".to_string()
    } else if then.year == today.year {
        format!("{}월 {}일", then.month, then.day)
    } else {
        format!("{}년 {}월 {}일", then.year, then.month, then.day)
    }
}

impl ContentPage {
    /// Counts the sizes of the worlds, one after another. What was counted
    /// before stays until it is counted anew.
    pub(super) fn count_world_sizes(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(server), Some(list)) = (self.server.clone(), self.worlds.list.clone()) else {
            return;
        };
        self.worlds.counting.cancel();
        let cancel = CancellationToken::new();
        self.worlds.counting = cancel.clone();
        let backend = self.model.read(cx).backend().clone();
        cx.spawn_in(window, async move |page, cx| {
            for world in list {
                if cancel.is_cancelled() {
                    return;
                }
                let name = world.name.clone();
                let size = backend.world_size(&server, world, cancel.clone()).await;
                let shown = page.update(cx, |page, cx| {
                    if cancel.is_cancelled() {
                        return;
                    }
                    match size {
                        Ok(size) => {
                            page.worlds.sizes.insert(name, size);
                            cx.notify();
                        }
                        Err(error) => {
                            tracing::info!(kind = kind_of(&error), "cannot count a world");
                        }
                    }
                });
                if shown.is_err() {
                    return;
                }
            }
        })
        .detach();
    }

    fn world_busy(&self, cx: &App) -> bool {
        let server = self.server.as_deref();
        server.is_some_and(|id| self.model.read(cx).switching_world(id))
    }

    /// Asks before the server opens another world.
    pub(super) fn ask_use_world(
        &mut self,
        name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(server) = self.server.clone() else {
            return;
        };
        // One question, however often the button is pressed before it is there.
        if std::mem::replace(&mut self.worlds.asking, true) {
            return;
        }
        let version = self
            .worlds
            .world(&name)
            .and_then(|world| world.version.clone());
        let model = self.model.read(cx);
        let game = model.current().map(|view| view.config.game.clone());
        let newer = match (version, game) {
            (Some(version), Some(game)) => Some(model.backend().newer_game(&version.name, &game)),
            _ => None,
        };
        cx.spawn_in(window, async move |page, cx| {
            let newer = match newer {
                Some(newer) => newer.await,
                None => false,
            };
            let _ = page.update_in(cx, |page, window, cx| {
                if page.server.as_ref() != Some(&server) {
                    return;
                }
                page.worlds.asking = false;
                if page.can_use_world(&server, &name, cx) {
                    page.open_use_world(server, name, newer, window, cx);
                }
            });
        })
        .detach();
    }

    /// Whether it can still be asked about: the world can be gone by now, or
    /// be the one in use, and another server or tab be in front.
    fn can_use_world(&self, server: &str, name: &str, cx: &Context<Self>) -> bool {
        let world = self.worlds.world(name);
        self.server.as_deref() == Some(server)
            && world.is_some_and(|world| !world.in_use)
            && self.on_worlds(cx)
    }

    fn open_use_world(
        &mut self,
        server: String,
        name: String,
        newer: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Without a world in use there is nothing to back up.
        let used = self.worlds.list.iter().flatten().any(|world| world.in_use);
        let title = format!("'{name}' 월드로 바꿀까요?");
        let page = cx.entity().downgrade();
        let anew = {
            let (page, server, name) = (page.clone(), server.clone(), name.clone());
            move |window: &mut Window, cx: &mut App| {
                let _ = page.update(cx, |page, cx| {
                    if page.can_use_world(&server, &name, cx) {
                        page.open_use_world(server.clone(), name.clone(), newer, window, cx);
                    }
                });
            }
        };
        let (question, shown) = of_run(dialog(title), &self.model, &server, anew, cx);
        question
            .body(move |_, _| {
                div()
                    .flex()
                    .flex_col()
                    .gap(size::DIALOG_GAP)
                    .when(used, |this| {
                        this.child(
                            div()
                                .text_color(color::DIM)
                                .child(line("world-backup", BACKED_UP)),
                        )
                    })
                    .when(newer, |this| {
                        this.child(
                            div()
                                .text_color(color::WAIT)
                                .child(line("world-newer", MAY_NOT_OPEN)),
                        )
                    })
                    .children(shown.waits().map(|why| {
                        div()
                            .text_color(color::WAIT)
                            .child(line("world-waits", why))
                    }))
            })
            .live_action(
                move |_| {
                    let label = shown.words("끄고 바꾸기", "바꾸기");
                    (label.into(), shown.waits().is_none())
                },
                BtnStyle::Primary,
                move |window, cx| {
                    let _ = page.update(cx, |page, cx| {
                        if page.server.as_ref() == Some(&server) {
                            page.use_world(name.clone(), newer, shown.leave(), window, cx);
                        }
                    });
                    true
                },
            )
            .open(window, cx);
    }

    fn use_world(
        &mut self,
        name: String,
        newer: bool,
        may_stop: MayStop,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(server) = self.server.clone() else {
            return;
        };
        let origin = self.model.read(cx).page_in_front();
        let used = self.model.update(cx, |model, cx| {
            model.use_world(&server, &name, may_stop, cx)
        });
        let model = self.model.clone();
        cx.spawn_in(window, async move |page, cx| {
            let used = used.await;
            if let WorldUse::Refused(error) = used {
                let (of, page) = (server.clone(), page.clone());
                let ask = move |window: &mut Window, cx: &mut App| {
                    let asked = page.update(cx, |page, cx| {
                        let can = page.can_use_world(&of, &name, cx);
                        if can {
                            page.open_use_world(of, name, newer, window, cx);
                        }
                        can
                    });
                    asked.unwrap_or(false)
                };
                let tell = |model: &mut AppModel, cx: &mut Context<AppModel>| {
                    model.tell_world_not_used(&server, &error, cx);
                };
                let _ = cx.update(|window, cx| {
                    ask_again(&model, &origin, window, cx, ask, tell);
                });
                return;
            }
            let _ = page.update_in(cx, |page, window, cx| {
                let in_front = page.server.as_ref() == Some(&server) && page.shown;
                if matches!(used, WorldUse::Used) && in_front {
                    toast(format!("'{name}' 월드로 바꿨습니다")).show(window, cx);
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn ask_trash_world(&mut self, name: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(server) = self.server.clone() else {
            return;
        };
        // As it is now: the yes is for these folders, whatever the list has by
        // the time it comes.
        let Some(world) = self.worlds.world(&name).cloned() else {
            return;
        };
        let page = cx.entity().downgrade();
        // It goes to the Recycle Bin: no loss, so not in the colour of one.
        dialog(format!("'{name}' 월드를 휴지통으로 보낼까요?"))
            .careful_action(
                "휴지통으로 보내기",
                BtnStyle::Primary,
                move |window, cx| {
                    let _ = page.update(cx, |page, cx| {
                        if page.server.as_ref() == Some(&server) {
                            page.trash_world(world.clone(), window, cx);
                        }
                    });
                    true
                },
            )
            .open(window, cx);
    }

    fn trash_world(&mut self, world: World, window: &mut Window, cx: &mut Context<Self>) {
        let Some(server) = self.server.clone() else {
            return;
        };
        let name = world.name.clone();
        let trashed = self
            .model
            .update(cx, |model, cx| model.trash_world(&server, world, cx));
        cx.spawn_in(window, async move |page, cx| {
            let trashed = trashed.await;
            let _ = page.update_in(cx, |page, window, cx| {
                if trashed && page.server.as_ref() == Some(&server) && page.shown {
                    let what = format!("'{name}' 월드를 휴지통으로 보냈습니다");
                    toast(what).show(window, cx);
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn open_world_folder(&mut self, name: &str, cx: &mut Context<Self>) {
        let Some(server) = self.server.clone() else {
            return;
        };
        let Ok(folder) = RelPath::parse(name) else {
            return;
        };
        let place = Place::Folder(folder);
        let opened = self.model.read(cx).backend().open(&server, place.clone());
        let model = self.model.downgrade();
        cx.spawn(async move |_, cx| {
            if let Err(error) = opened.await {
                let notice = explain_open_entry(error, &place);
                let _ = model.update(cx, |model, cx| {
                    model.fail("열지 못했습니다", vec![notice], cx);
                });
            }
        })
        .detach();
    }

    /// Opens the menu of a world at `place`, or below its ⋯.
    fn open_world_menu(
        &mut self,
        name: &str,
        place: Option<Point<Pixels>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let below = self.worlds.dots.borrow().get(name).map(|dots| {
            let left = dots.right() - size::CONTEXT_MENU;
            point(left, dots.bottom() + size::CONTENT_MENU_GAP)
        });
        let (Some(place), Some(world)) = (place.or(below), self.worlds.world(name)) else {
            return;
        };
        let in_use = world.in_use;
        let page = cx.entity().downgrade();
        let busy = self.world_busy(cx).then_some("바꾸는 중입니다");
        let open = {
            let (page, name) = (page.clone(), name.to_string());
            menu_entry(
                "world-open",
                "탐색기로 열기",
                IconName::FolderOpen,
                move |_, cx| {
                    let _ = page.update(cx, |page, cx| page.open_world_folder(&name, cx));
                },
            )
        };
        let mut menu = context_menu(name.to_string()).entry(open);
        // The world in use cannot be deleted.
        if !in_use {
            let name = name.to_string();
            menu = menu.split().entry(
                menu_entry(
                    "world-delete",
                    "삭제",
                    IconName::Trash,
                    move |window, cx| {
                        let _ = page.update(cx, |page, cx| {
                            page.ask_trash_world(name.clone(), window, cx);
                        });
                    },
                )
                .danger()
                .reason(busy),
            );
        }
        menu.open(place, window, cx);
    }

    fn move_to_world(&mut self, ix: usize, cx: &mut Context<Self>) {
        let list = self.worlds.list.as_deref().unwrap_or_default();
        if let Some(world) = list.get(ix) {
            self.worlds.cursor = Some(world.name.clone());
            self.scroll.scroll_to_item(ix, ScrollStrategy::Nearest);
            cx.notify();
        }
    }

    fn on_world_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        // A button of a line takes its own keys.
        if !self.focus.is_focused(window) {
            return;
        }
        let (key, held) = (event.keystroke.key.as_str(), event.keystroke.modifiers);
        let list = self.worlds.list.as_deref().unwrap_or_default();
        let Some(last) = list.len().checked_sub(1) else {
            return;
        };
        let at = self.worlds.cursor_at().min(last);
        let name = list[at].name.clone();
        let menu = key == "menu" || (key == "f10" && held.shift);
        if held.modified() && !menu {
            return;
        }
        match key {
            "up" => self.move_to_world(at.saturating_sub(1), cx),
            "down" => self.move_to_world((at + 1).min(last), cx),
            "home" => self.move_to_world(0, cx),
            "end" => self.move_to_world(last, cx),
            "enter" => self.open_world_menu(&name, None, window, cx),
            _ if menu => self.open_world_menu(&name, None, window, cx),
            _ => return,
        }
        cx.stop_propagation();
    }

    /// The line at `ix`, with the cursor at `cursor_at`.
    fn world_row(
        &self,
        ix: usize,
        cursor_at: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let list = self.worlds.list.as_deref()?;
        let count = list.len();
        let world = list.get(ix)?.clone();
        let cursor = cursor_at == ix;
        let name = world.name.clone();
        let page = cx.entity().downgrade();
        let tile = color::tile_of(&name);
        let letter: SharedString = name
            .chars()
            .next()
            .map_or_else(String::new, |first| first.to_uppercase().collect())
            .into();
        let played = match world.last_played {
            Some(at) if !world.in_use => {
                format!("마지막으로 쓴 날 {}", day(at, SystemTime::now()))
            }
            _ => String::new(),
        };
        let size = self.worlds.sizes.get(&name).copied().map(format_file_size);
        let said = [
            world.in_use.then(|| "쓰는 중".to_string()),
            (!played.is_empty()).then(|| played.clone()),
            size.clone(),
        ];
        let said = said.into_iter().flatten().collect::<Vec<_>>().join(", ");

        let use_it = match world.in_use {
            true => div()
                .flex()
                .items_center()
                .justify_end()
                .gap(size::CHIP_GAP)
                .child(status_dot(Dot::Run))
                .child(line(("world-used", ix), "쓰는 중"))
                .into_any_element(),
            false => {
                let (page, name) = (page.clone(), name.clone());
                let server = self.server.clone().unwrap_or_default();
                let asked = Wanted::World(server, name.clone());
                let waits = self.model.read(cx).asks_rights(&asked);
                button(
                    SharedString::from(format!("world-use-{name}")),
                    "이 월드로 바꾸기",
                    BtnStyle::Secondary,
                )
                .name(format!("{name} 월드로 바꾸기"))
                .compact()
                .disabled(self.world_busy(cx))
                .turns(waits, WAITS)
                .tab_stop(cursor)
                .on_click(move |_, window, cx| {
                    let _ = page.update(cx, |page, cx| {
                        page.ask_use_world(name.clone(), window, cx);
                    });
                })
                .into_any_element()
            }
        };
        let dots_id = SharedString::from(format!("world-menu-{name}"));
        let dots = {
            let (page, name) = (page.clone(), name.clone());
            let drawn = self.worlds.dots.clone();
            let of = name.clone();
            div()
                .on_prepaint(move |bounds, _, _| {
                    drawn.borrow_mut().insert(of.clone(), bounds);
                })
                .child(
                    icon_button(dots_id.clone(), IconName::Ellipsis, &format!("{name} 메뉴"))
                        .small()
                        .tab_stop(cursor)
                        .track_focus(&keyed_focus(&dots_id.into(), window, cx))
                        .on_click(move |_, window, cx| {
                            let _ = page.update(cx, |page, cx| {
                                page.open_world_menu(&name, None, window, cx);
                            });
                        }),
                )
        };
        let out = size::FOCUS_LINE + size::FOCUS_GAP;
        let mark = (cursor && self.focus.is_focused(window)).then(|| {
            div()
                .absolute()
                .top(out)
                .bottom(out)
                .left(out)
                .right(out)
                .children(focus_mark(&self.focus, radius::CONTROL, window))
        });
        let row = div()
            .id(("world-row", ix))
            .test_support()
            .role(Role::ListBoxOption)
            .aria_label(SharedString::from(name.clone()))
            .aria_description(SharedString::from(said))
            .aria_selected(cursor)
            .aria_position_in_set(ix + 1)
            .aria_size_of_set(count)
            .when(cursor, |this| this.aria_active_descendant())
            .relative()
            .h(size::CONTENT_ROW)
            .w_full()
            .flex()
            .items_center()
            .gap(size::CONTENT_ROW_GAP)
            .px(size::CONTENT_ROW_PAD_X)
            .rounded(radius::CONTROL)
            .hover(|row| row.bg(color::RAIL))
            .on_mouse_down(MouseButton::Left, {
                let (page, name) = (page.clone(), name.clone());
                move |_, _, cx| {
                    let _ = page.update(cx, |page, cx| {
                        page.worlds.cursor = Some(name.clone());
                        cx.notify();
                    });
                }
            })
            .on_mouse_down(MouseButton::Right, {
                let name = name.clone();
                move |event: &MouseDownEvent, window, cx| {
                    let place = event.position;
                    let _ = page.update(cx, |page, cx| {
                        page.worlds.cursor = Some(name.clone());
                        page.open_world_menu(&name, Some(place), window, cx);
                    });
                }
            })
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .size(size::CONTENT_TILE)
                    .rounded(radius::CONTROL)
                    .bg(tile)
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
                    .child(div().text(style::LABEL).truncate().child(name.clone()))
                    // Without it the name stands in the middle of the line.
                    .children((!played.is_empty()).then(|| {
                        div()
                            .text(style::CAPTION)
                            .text_color(color::DIM)
                            .truncate()
                            .child(played.clone())
                    })),
            )
            .child(
                div()
                    .flex_none()
                    .w(size::WORLD_SIZE)
                    .text_color(color::DIM)
                    .tabular()
                    .children(size.map(|size| line(("world-size", ix), size))),
            )
            // A column, so that the button is as wide as it.
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_none()
                    .w(size::WORLD_USE)
                    .child(use_it),
            )
            .child(dots)
            .children(mark);
        Some(row.into_any_element())
    }

    pub(super) fn world_list(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        if let Some(notice) = self.worlds.unreadable.clone() {
            return self.unreadable_card(notice, cx);
        }
        let Some(list) = self.worlds.list.as_deref() else {
            return div().into_any_element();
        };
        let count = list.len();
        if count == 0 {
            return nothing_yet("content-none", "월드가 없습니다", []).into_any_element();
        }
        let rows = uniform_list(
            "world-rows",
            count,
            cx.processor(|page, range: std::ops::Range<usize>, window, cx| {
                let cursor = page.worlds.cursor_at();
                range
                    .filter_map(|ix| page.world_row(ix, cursor, window, cx))
                    .collect::<Vec<_>>()
            }),
        )
        .size_full()
        .track_scroll(&self.scroll);
        let list = div()
            .id("world-list")
            .test_support()
            .role(Role::ListBox)
            .aria_label("월드 목록")
            .track_focus(&self.focus)
            .size_full()
            .min_h_0()
            .on_key_down(cx.listener(Self::on_world_key))
            .child(rows);
        let height = size::CONTENT_ROW * count as f32 + size::FILE_LIST_PAD * 2.;
        // The list shows the focus where no line can.
        let marked = {
            let handle = self.scroll.0.borrow().base_handle.clone();
            let room = handle.bounds().size.height;
            let top = size::CONTENT_ROW * self.worlds.cursor_at() as f32 + handle.offset().y;
            room > px(0.) && (top + size::CONTENT_ROW <= px(0.) || top >= room)
        };
        let area = card()
            .id("world-card")
            .test_support()
            .relative()
            .size_full()
            .min_h_0()
            .p(size::FILE_LIST_PAD)
            .pr(size::BAR_ROOM)
            .child(list)
            .when(marked, |this| {
                let mark = focus_mark(&self.focus, radius::CARD, window);
                this.children(mark.map(|mark| mark.id("list-mark").test_support()))
            });
        with_scrollbar(area, "world-bar", &self.scroll, size::FILE_LIST_PAD)
            .h(height)
            .flex_shrink(1.0)
            .into_any_element()
    }
}
