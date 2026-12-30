//! The entries of a file, or of a search, as a list of which only the seen
//! lines are drawn.

use std::collections::HashMap;

use gpui_kit::{
    AnyElement, App, ClipboardItem, Context, FocusHandle, Focusable as _, Global,
    InteractiveElement as _, IntoElement, KeyBinding, ListAlignment, ListState, ParentElement as _,
    Role, SharedString, StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, Window,
    actions, div, list,
};
use mcsm_core::config::schema;
use mcsm_ui::{
    BtnStyle, button, card,
    tokens::{StyledText as _, color, size, text},
    with_scrollbar,
};

use super::{
    PROPERTIES, SettingsPage,
    controls::Control,
    file::{FileTab, Widget, shown},
    side::Open,
};
use crate::shell::line;

const KEYS: &str = "SettingsRows";

actions!(settings_rows, [NextField, PreviousField]);

struct Bound;

impl Global for Bound {}

/// Tab and Shift+Tab move on also to a line that is not drawn yet.
pub(super) fn bind_keys(cx: &mut App) {
    if cx.has_global::<Bound>() {
        return;
    }
    cx.set_global(Bound);
    cx.bind_keys([
        KeyBinding::new("tab", NextField, Some(KEYS)),
        KeyBinding::new("shift-tab", PreviousField, Some(KEYS)),
    ]);
}

/// A line of the list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Item {
    /// The name of a group, or of the file a search found the next lines in.
    Group(String),
    Entry {
        path: String,
        key: Vec<String>,
    },
    /// An entry that is being changed in the text of its file.
    Elsewhere {
        path: String,
        key: Vec<String>,
    },
    /// An entry that was typed for and is not in the file any more.
    Missing {
        path: String,
        key: Vec<String>,
    },
    /// The line of the core, which is of the server and not of a file.
    Core,
    Said(String),
}

impl Item {
    /// The entry of a line that has a control.
    fn entry(&self) -> Option<(&String, &Vec<String>)> {
        match self {
            Item::Entry { path, key }
            | Item::Elsewhere { path, key }
            | Item::Missing { path, key } => Some((path, key)),
            Item::Group(_) | Item::Core | Item::Said(_) => None,
        }
    }
}

/// The lines of the entries that were typed for and are not in the file.
pub(super) fn missing_items(tab: &FileTab) -> Vec<Item> {
    if tab.missing.is_empty() {
        return Vec::new();
    }
    let heading = Item::Group("파일에서 없어진 항목".to_string());
    let lines = tab.missing.iter().map(|row| Item::Missing {
        path: tab.file.path.clone(),
        key: row.key.clone(),
    });
    std::iter::once(heading).chain(lines).collect()
}

/// The lines of a whole file.
pub(super) fn items(tab: &FileTab) -> Vec<Item> {
    if let Some(why) = &tab.unreadable {
        return vec![
            Item::Said(why.what.clone()),
            Item::Said("파일 화면에서 열어 고치세요.".to_string()),
        ];
    }
    if tab.document.is_none() {
        return Vec::new();
    }
    // Those that are gone come first, where they are seen.
    let mut items = missing_items(tab);
    let mut group = None;
    for row in &tab.rows {
        if row.group != group {
            group = row.group.clone();
            items.extend(group.clone().map(Item::Group));
        }
        items.push(Item::Entry {
            path: tab.file.path.clone(),
            key: row.key.clone(),
        });
    }
    if items.is_empty() {
        items.push(Item::Said("설정이 없습니다".to_string()));
    }
    items
}

type Id = (String, Vec<String>);

pub(super) struct FileList {
    state: ListState,
    items: Vec<Item>,
    /// What the items are of, so that another tab starts at its top.
    view: String,
    pub(super) controls: HashMap<Id, Control>,
}

impl FileList {
    pub(super) fn new() -> FileList {
        FileList {
            state: ListState::new(0, ListAlignment::Top, size::SETTINGS_OVERDRAW),
            items: Vec::new(),
            view: String::new(),
            controls: HashMap::new(),
        }
    }

    pub(super) fn control(&mut self, path: &str, key: &[String], cx: &App) -> &mut Control {
        self.controls
            .entry((path.to_string(), key.to_vec()))
            .or_insert_with(|| Control {
                row: cx.focus_handle(),
                main: cx.focus_handle().tab_index(0).tab_stop(true),
                eye: cx.focus_handle().tab_index(0).tab_stop(true),
                typed: None,
                slide: None,
                revealed: false,
            })
    }

    /// A password that was shown is shown no longer.
    pub(super) fn hide_secrets(&mut self) {
        for control in self.controls.values_mut() {
            if std::mem::take(&mut control.revealed) {
                // The next field is made hidden again.
                control.typed = None;
            }
        }
    }

    /// Takes the lines there are to show now.
    fn show(&mut self, view: String, items: Vec<Item>, core: &FocusHandle, cx: &App) {
        if view == self.view && items == self.items {
            return;
        }
        let same = view == self.view;
        if !same {
            self.hide_secrets();
        }
        let top = self.state.logical_scroll_top();
        let handles: Vec<Option<FocusHandle>> = items
            .iter()
            .map(|item| {
                if *item == Item::Core {
                    return Some(core.clone());
                }
                let (path, key) = item.entry()?;
                Some(self.control(path, key, cx).row.clone())
            })
            .collect();
        self.state.splice_focusable(0..self.items.len(), handles);
        if same {
            self.state.scroll_to(top);
        } else {
            self.state.scroll_to(Default::default());
        }
        self.items = items;
        self.view = view;
    }
}

pub(super) fn row_id(path: &str, key: &[String]) -> SharedString {
    format!("entry {path} {}", key.join("\u{1}")).into()
}

pub(super) fn part(id: &SharedString, name: &str) -> SharedString {
    format!("{id} {name}").into()
}

impl SettingsPage {
    pub(super) fn list_view(
        &mut self,
        view: String,
        items: Vec<Item>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.list.show(view, items, self.run.core_row(), cx);
        let lines = list(
            self.list.state.clone(),
            cx.processor(|page, ix, window, cx| page.list_item(ix, window, cx)),
        )
        .size_full();
        let area = card()
            .id("settings-card")
            .test_support()
            .flex_1()
            .min_h_0()
            .px(size::FORM_PAD_X)
            .py(size::FORM_PAD_Y)
            .key_context(KEYS)
            .on_action(cx.listener(|page, _: &NextField, window, cx| {
                page.step_field(true, window, cx);
            }))
            .on_action(cx.listener(|page, _: &PreviousField, window, cx| {
                page.step_field(false, window, cx);
            }))
            .child(lines);
        // The list is what scrolls, inside the card's own room above and below.
        with_scrollbar(area, "settings-bar", &self.list.state, size::FORM_PAD_Y)
            .flex_1()
            .into_any_element()
    }

    fn list_item(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        match self.list.items.get(ix).cloned() {
            Some(Item::Group(said)) => div()
                .id(("settings-group", ix))
                .test_support()
                .role(Role::Heading)
                .aria_label(said.clone())
                .pt(size::SETTINGS_GROUP_ABOVE)
                .pb(size::SETTINGS_GROUP_BELOW)
                .text(text::BADGE)
                .text_color(color::DIM)
                .child(said)
                .into_any_element(),
            Some(Item::Said(said)) => div()
                .py(size::SETTINGS_ROW_PAD)
                .text_color(color::DIM)
                .child(line(("settings-said", ix), said))
                .into_any_element(),
            Some(Item::Core) => self.found_core(cx),
            Some(Item::Entry { path, key }) => self.entry(&path, &key, window, cx),
            Some(Item::Elsewhere { path, key }) => self.elsewhere(&path, &key, cx),
            Some(Item::Missing { path, key }) => self.missing(&path, &key, cx),
            None => div().into_any_element(),
        }
    }

    fn entry(
        &mut self,
        path: &str,
        key: &[String],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(tab) = self.tab(path) else {
            return div().into_any_element();
        };
        let Some(row) = tab.row(key).cloned() else {
            return div().into_any_element();
        };
        let typed = tab.text(&row);
        let format = tab.file.format;
        let edited = tab.edits.contains_key(key);
        let converted = edited.then(|| tab.converted(&row));
        let (note, wrong) = match converted {
            Some(Ok((_, note))) => (note, None),
            Some(Err(wrong)) => (None, Some(wrong)),
            None => (None, None),
        };
        let id = row_id(path, key);
        // A field says itself why its text is wrong; another control cannot.
        let field = matches!(row.widget, Widget::Number | Widget::Text | Widget::Secret);
        let below = wrong.clone().filter(|_| !field);
        let world = (path == PROPERTIES && key == ["level-name"] && wrong.is_none())
            .then(|| self.world_told(&typed))
            .flatten()
            .filter(|_| edited);
        // Text is long, and so can be what the file has in the place of a
        // choice: they get the whole width, under the name.
        let wide = match row.widget {
            Widget::Text | Widget::Secret => true,
            Widget::Choice(field) => {
                let was = shown(&row.value);
                !was.is_empty() && schema::choice_label(field, &was).is_none()
            }
            _ => false,
        };
        let control = self.control_of(path, &row, format, &typed, wrong, window, cx);
        let focus = self.list.control(path, key, cx).row.clone();
        let names = div()
            .min_w_0()
            // Its control is read by this name.
            .child(div().text(text::LABEL).child(row.name.clone()))
            .children(row.help.clone().map(|help| {
                div()
                    .text(text::CAPTION)
                    .text_color(color::DIM)
                    .child(line(part(&id, "help"), help))
            }));
        let said = |part_of: &'static str, said: String| {
            div()
                .text(text::CAPTION)
                .child(line(part(&id, part_of), said))
        };
        let control = div()
            .flex()
            .flex_col()
            .gap(size::FORM_GAP)
            .child(control)
            .children(note.map(|note| said("note", note).text_color(color::WAIT)))
            .children(world.map(|world| said("world", world).text_color(color::WAIT)))
            .children(below.map(|wrong| said("wrong", wrong).text_color(color::FAIL)));
        let line = div()
            .id(id.clone())
            .track_focus(&focus)
            .w_full()
            .min_h(size::SETTINGS_ROW)
            .flex();
        if wide {
            line.py(size::SETTINGS_WIDE_PAD)
                .flex_col()
                .justify_center()
                .gap(size::SETTINGS_WIDE_GAP)
                .child(names)
                .child(control.w_full())
        } else {
            line.py(size::SETTINGS_ROW_PAD)
                .items_center()
                .gap(size::SETTINGS_ROW_GAP)
                .child(names.flex_1())
                .child(control.w(size::SETTINGS_CONTROL).flex_none())
        }
        .into_any_element()
    }

    /// The line of an entry that is being changed in the text of its file: its
    /// name, and the way there. No value of it is shown.
    fn elsewhere(&mut self, path: &str, key: &[String], cx: &mut Context<Self>) -> AnyElement {
        let Some(name) = self.tab(path).and_then(|tab| tab.row(key)) else {
            return div().into_any_element();
        };
        let name = name.name.clone();
        let id = row_id(path, key);
        let control = self.list.control(path, key, cx);
        let (focus, main) = (control.row.clone(), control.main.clone());
        let (to, of) = (path.to_string(), key.join("."));
        div()
            .id(id.clone())
            .track_focus(&focus)
            .w_full()
            .min_h(size::SETTINGS_ROW)
            .py(size::SETTINGS_ROW_PAD)
            .flex()
            .items_center()
            .gap(size::SETTINGS_ROW_GAP)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(div().text(text::LABEL).child(name.clone()))
                    .child(div().text(text::CAPTION).text_color(color::DIM).child(line(
                        part(&id, "elsewhere"),
                        "원문 보기에서 고치는 중입니다",
                    ))),
            )
            .child(
                div().flex_none().child(
                    button(part(&id, "go"), "원문 보기", BtnStyle::Secondary)
                        .small()
                        .name(format!("{name} 원문 보기"))
                        .track_focus(&main)
                        .on_click(cx.listener(move |page, _, window, cx| {
                            let open = match to.as_str() {
                                PROPERTIES => Open::section_of(&of),
                                _ => Open::File(to.clone()),
                            };
                            page.open_at(open, window, cx);
                            if let Some(raw) = page.raws.get(&to) {
                                raw.editor.update(cx, |editor, cx| editor.focus(window, cx));
                            }
                        })),
                ),
            )
            .into_any_element()
    }

    /// The line of an entry that is gone from its file: what was typed for it
    /// is to be copied or dropped. Its value is not shown.
    fn missing(&mut self, path: &str, key: &[String], cx: &mut Context<Self>) -> AnyElement {
        let row = self
            .tab(path)
            .and_then(|tab| tab.missing.iter().find(|row| row.key == key));
        let Some(name) = row.map(|row| row.name.clone()) else {
            return div().into_any_element();
        };
        let id = row_id(path, key);
        let control = self.list.control(path, key, cx);
        let (focus, main, second) = (
            control.row.clone(),
            control.main.clone(),
            control.eye.clone(),
        );
        let (copied, dropped) = (
            (path.to_string(), key.to_vec()),
            (path.to_string(), key.to_vec()),
        );
        div()
            .id(id.clone())
            .track_focus(&focus)
            .w_full()
            .min_h(size::SETTINGS_ROW)
            .py(size::SETTINGS_ROW_PAD)
            .flex()
            .items_center()
            .gap(size::SETTINGS_ROW_GAP)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(div().text(text::LABEL).child(name.clone()))
                    .child(
                        div()
                            .text(text::CAPTION)
                            .text_color(color::WAIT)
                            .child(line(
                                part(&id, "missing"),
                                "파일에 없는 항목입니다. 바꾼 값은 여기에만 남아 있습니다",
                            )),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_none()
                    .gap(size::CONTROL_GAP)
                    .child(
                        button(part(&id, "copy"), "내 내용 복사", BtnStyle::Secondary)
                            .small()
                            .name(format!("{name} 내 내용 복사"))
                            .track_focus(&main)
                            .on_click(cx.listener(move |page, _, _, cx| {
                                let line = page
                                    .tab(&copied.0)
                                    .and_then(|tab| tab.typed_line(&copied.1));
                                if let Some(line) = line {
                                    cx.write_to_clipboard(ClipboardItem::new_string(line));
                                }
                            })),
                    )
                    .child(
                        button(part(&id, "drop"), "버리기", BtnStyle::Secondary)
                            .small()
                            .name(format!("{name} 버리기"))
                            .track_focus(&second)
                            .on_click(cx.listener(move |page, _, _, cx| {
                                if let Some(tab) = page.tab_mut(&dropped.0) {
                                    tab.drop_missing(&dropped.1);
                                }
                                page.changed(cx);
                            })),
                    ),
            )
            .into_any_element()
    }

    /// The places the Tab key stops at in a line, from the left.
    fn stops(
        &mut self,
        at: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<FocusHandle> {
        let (path, key) = match self.list.items.get(at).cloned() {
            Some(Item::Core) => return self.core_stops(cx),
            Some(Item::Entry { path, key }) => (path, key),
            Some(Item::Elsewhere { path, key }) => {
                return vec![self.list.control(&path, &key, cx).main.clone()];
            }
            Some(Item::Missing { path, key }) => {
                let control = self.list.control(&path, &key, cx);
                return vec![control.main.clone(), control.eye.clone()];
            }
            _ => return Vec::new(),
        };
        let Some((widget, text)) = self.tab(&path).and_then(|tab| {
            let row = tab.row(&key)?;
            Some((row.widget, tab.text(row)))
        }) else {
            return Vec::new();
        };
        match widget {
            Widget::Number | Widget::Text => {
                let input = self.input(&path, &key, &text, false, window, cx);
                vec![input.focus_handle(cx)]
            }
            Widget::Secret => {
                let input = self.input(&path, &key, &text, true, window, cx);
                let eye = self.list.control(&path, &key, cx).eye.clone();
                vec![input.focus_handle(cx), eye]
            }
            Widget::Switch | Widget::Choice(_) | Widget::Distance | Widget::Complex => {
                vec![self.list.control(&path, &key, cx).main.clone()]
            }
            Widget::Fixed => Vec::new(),
        }
    }

    /// Tab from the last control of a line, or Shift+Tab from the first: the
    /// next line is brought into view and takes the focus. Elsewhere the key
    /// does what it always does.
    fn step_field(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let at = (0..self.list.items.len()).find(|&at| {
            if self.list.items[at] == Item::Core {
                return self.run.core_row().contains_focused(window, cx);
            }
            self.list.items[at].entry().is_some_and(|(path, key)| {
                self.list
                    .controls
                    .get(&(path.clone(), key.clone()))
                    .is_some_and(|control| control.row.contains_focused(window, cx))
            })
        });
        let Some(at) = at else {
            cx.propagate();
            return;
        };
        let own = self.stops(at, window, cx);
        let focused = own.iter().position(|stop| stop.is_focused(window));
        let within = match focused {
            Some(stop) if forward => stop + 1 < own.len(),
            Some(stop) => stop > 0,
            None => false,
        };
        if within {
            cx.propagate();
            return;
        }
        let further: Vec<usize> = if forward {
            (at + 1..self.list.items.len()).collect()
        } else {
            (0..at).rev().collect()
        };
        // Headings and what cannot be changed have nothing to stop at.
        for next in further {
            let stops = self.stops(next, window, cx);
            let stop = if forward { stops.first() } else { stops.last() };
            if let Some(stop) = stop {
                self.list.state.scroll_to_reveal_item(next);
                window.focus(stop, cx);
                cx.notify();
                return;
            }
        }
        cx.propagate();
    }
}
