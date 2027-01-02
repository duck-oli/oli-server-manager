//! The lines of a folder: which are chosen, and how each looks.

use std::{collections::HashSet, time::SystemTime};

use gpui_kit::{
    AnyElement, ClickEvent, Context, InteractiveElement as _, IntoElement, Modifiers,
    ParentElement as _, Role, SharedString, StatefulInteractiveElement as _, Styled as _,
    TestSupportExt as _, Window, div, prelude::FluentBuilder as _,
};
use mcsm_core::files::{EntryKind, FileEntry, Guard, LockReason, RelPath};
use mcsm_ui::{
    IconName, Surface,
    bar::format_file_size,
    icon, icon_button, text_input, tip,
    tokens::{StyledText as _, color, radius, size, text},
};

use super::FilesPage;
use crate::{shell::line, win};

/// The chosen lines and the one the keyboard is at, by their names; those of a
/// search by their paths.
#[derive(Debug, Default)]
pub(super) struct Selection {
    cursor: Option<String>,
    /// Where a range begins.
    anchor: Option<String>,
    picked: HashSet<String>,
}

impl Selection {
    pub(super) fn cursor(&self) -> Option<&str> {
        self.cursor.as_deref()
    }

    pub(super) fn contains(&self, key: &str) -> bool {
        self.picked.contains(key)
    }

    pub(super) fn only(&mut self, key: &str) {
        self.picked = HashSet::from([key.to_string()]);
        self.anchor = Some(key.to_string());
        self.move_to(key);
    }

    pub(super) fn move_to(&mut self, key: &str) {
        self.cursor = Some(key.to_string());
    }

    pub(super) fn toggle(&mut self, key: &str) {
        if !self.picked.remove(key) {
            self.picked.insert(key.to_string());
        }
        self.anchor = Some(key.to_string());
        self.move_to(key);
    }

    /// Chooses all from where the range began to `key`.
    pub(super) fn range_to(&mut self, keys: &[&str], key: &str) {
        let at = |wanted: &str| keys.iter().position(|key| *key == wanted);
        let from = self.anchor.as_deref().and_then(at);
        let (Some(from), Some(to)) = (from, at(key)) else {
            self.only(key);
            return;
        };
        let range = from.min(to)..=from.max(to);
        self.picked = keys[range].iter().map(|key| key.to_string()).collect();
        self.move_to(key);
    }

    pub(super) fn all(&mut self, keys: &[&str]) {
        self.picked = keys.iter().map(|key| key.to_string()).collect();
    }

    pub(super) fn clear(&mut self) {
        self.picked.clear();
    }

    /// Lets go of what is not there any more.
    pub(super) fn retain(&mut self, keys: &[&str]) {
        let there: HashSet<&str> = keys.iter().copied().collect();
        self.picked.retain(|key| there.contains(key.as_str()));
        let gone = |key: &Option<String>| key.as_deref().is_some_and(|key| !there.contains(key));
        if gone(&self.cursor) {
            self.cursor = None;
        }
        if gone(&self.anchor) {
            self.anchor = None;
        }
    }
}

/// When a file was last written, as "오늘 19:12" or "12월 24일".
pub(super) fn when(at: SystemTime, now: SystemTime) -> String {
    let (at, now) = (win::local_time(at), win::local_time(now));
    if (at.wYear, at.wMonth, at.wDay) == (now.wYear, now.wMonth, now.wDay) {
        format!("오늘 {:02}:{:02}", at.wHour, at.wMinute)
    } else if at.wYear == now.wYear {
        format!("{}월 {}일", at.wMonth, at.wDay)
    } else {
        format!("{}년 {}월 {}일", at.wYear, at.wMonth, at.wDay)
    }
}

/// Why something is locked, to stand next to its name.
pub(super) fn reason(lock: LockReason) -> &'static str {
    match lock {
        LockReason::WorldInUse => "켜져 있을 때는 지울 수 없습니다",
        LockReason::NeededToStart => "서버를 켜는 데 쓰는 파일입니다",
        LockReason::RunsElsewhere => "다른 곳에서 켜져 있습니다",
        LockReason::ManagerFile => "매니저가 쓰는 파일입니다",
    }
}

fn kind_word(kind: EntryKind) -> &'static str {
    match kind {
        EntryKind::Dir => "폴더",
        EntryKind::Text | EntryKind::Other => "파일",
        EntryKind::Link => "바로가기",
    }
}

impl FilesPage {
    /// What the lines are chosen by, from the top.
    pub(super) fn keys(&self) -> Vec<String> {
        match &self.search {
            Some(search) => search
                .results
                .iter()
                .map(|(at, _)| at.as_str().to_string())
                .collect(),
            None => self
                .entries
                .iter()
                .map(|entry| entry.name.clone())
                .collect(),
        }
    }

    /// A click on a line: it is chosen with Ctrl or Shift, and opened without.
    fn click_row(
        &mut self,
        key: &str,
        modifiers: Modifiers,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self
            .rename
            .as_ref()
            .is_some_and(|rename| rename.name == key)
        {
            return;
        }
        self.rename = None;
        if modifiers.shift {
            let keys = self.keys();
            let keys: Vec<&str> = keys.iter().map(String::as_str).collect();
            self.selection.range_to(&keys, key);
        } else if modifiers.control {
            self.selection.toggle(key);
        } else {
            self.selection.only(key);
            self.activate(key, window, cx);
        }
        cx.notify();
    }

    /// The line `ix`, if there is still one.
    pub(super) fn row(
        &mut self,
        ix: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let searching = self.search.is_some();
        let (at, entry): (Option<RelPath>, FileEntry) = match &self.search {
            Some(search) => {
                let (at, entry) = search.results.get(ix)?;
                (Some(at.clone()), entry.clone())
            }
            None => (None, self.entries.get(ix)?.clone()),
        };
        let count = self
            .search
            .as_ref()
            .map_or(self.entries.len(), |search| search.results.len());
        let name = entry.name.clone();
        let key = at
            .as_ref()
            .map_or_else(|| name.clone(), |at| at.as_str().to_string());
        let folder = at
            .as_ref()
            .and_then(RelPath::parent)
            .filter(|folder| *folder != RelPath::root())
            .map(|folder| folder.as_str().to_string());

        let picked = self.selection.contains(&key);
        let at_cursor = self.selection.cursor() == Some(&key);
        let keyboard =
            at_cursor && self.focus.is_focused(window) && window.last_input_was_keyboard();
        let lock = match entry.guard {
            Guard::Locked(lock) => Some(lock),
            Guard::Free | Guard::Confirm => None,
        };
        // What stands next to the name.
        let note = match (entry.kind, lock) {
            (EntryKind::Link, _) => Some("바로가기".to_string()),
            (_, Some(lock)) => Some(reason(lock).to_string()),
            _ => folder.clone(),
        };
        let mut described = vec![kind_word(entry.kind).to_string()];
        described.extend(lock.map(|lock| reason(lock).to_string()));
        // Where a hit of a search is, to tell same names apart.
        described.extend(folder.as_ref().map(|folder| format!("{folder} 폴더")));
        let described = described.join(", ");

        let kind_icon = match entry.kind {
            EntryKind::Dir => IconName::Folder,
            EntryKind::Text => IconName::FileText,
            EntryKind::Other => IconName::File,
            EntryKind::Link => IconName::Link,
        };
        let renaming = self
            .rename
            .as_ref()
            .filter(|rename| !searching && rename.name == name);
        let named = match renaming {
            Some(rename) => div()
                .flex_1()
                .min_w_0()
                .child(text_input(&rename.input, "새 이름", Surface::Card))
                .into_any_element(),
            None => div()
                .flex_1()
                .min_w_0()
                .flex()
                .items_center()
                .gap(size::FILE_NAME_GAP)
                .child(
                    // The name gives way last, after what stands next to it.
                    div()
                        .flex_none()
                        .max_w_full()
                        .truncate()
                        .text(text::LABEL)
                        .child(name.clone()),
                )
                .when_some(note, |this, note| {
                    let said = SharedString::from(note);
                    let shown = said.clone();
                    this.child(
                        div()
                            .id(SharedString::from(format!("why:{key}")))
                            .min_w_0()
                            .truncate()
                            .text(text::CAPTION)
                            .text_color(color::DIM)
                            // A narrow window cuts it off.
                            .tooltip(move |window, cx| tip(shown.clone(), window, cx))
                            .child(line(SharedString::from(format!("note:{key}")), said)),
                    )
                })
                .into_any_element(),
        };

        let group = SharedString::from(format!("row:{key}"));
        let size_said = entry.size.map(format_file_size).unwrap_or_default();
        let time = when(entry.modified, SystemTime::now());
        let cell = |width, value: String| {
            div()
                .w(width)
                .flex_none()
                .truncate()
                .text_color(color::DIM)
                .tabular()
                .child(value)
        };
        // Seen under the pointer, and with the focus in the list at this row.
        let in_reach = at_cursor && self.focus.contains_focused(window, cx);
        let off = lock.is_some() || self.server.as_deref().is_some_and(|id| self.busy(id));
        let actions = (!searching).then(|| {
            let (rename_of, remove_of) = (name.clone(), name.clone());
            div()
                .id(SharedString::from(format!("actions:{name}")))
                .test_support()
                .w(size::FILE_ACTIONS)
                .flex_none()
                .flex()
                .justify_end()
                .gap(size::FILE_ACTIONS_GAP)
                .when(!in_reach, |this| {
                    this.opacity(0.)
                        .group_hover(group.clone(), |style| style.opacity(1.))
                })
                .child(
                    icon_button(
                        SharedString::from(format!("rename:{name}")),
                        IconName::Pencil,
                        &format!("이름 바꾸기, {name}"),
                    )
                    .small()
                    .tab_stop(at_cursor)
                    .disabled(off)
                    .on_click(cx.listener(move |page, _, window, cx| {
                        cx.stop_propagation();
                        page.start_rename(&rename_of, window, cx);
                    })),
                )
                .child(
                    icon_button(
                        SharedString::from(format!("trash:{name}")),
                        IconName::Trash,
                        &format!("휴지통으로 보내기, {name}"),
                    )
                    .small()
                    .tab_stop(at_cursor)
                    .disabled(off)
                    .on_click(cx.listener(move |page, _, window, cx| {
                        cx.stop_propagation();
                        page.remove_chosen(Some(&remove_of), window, cx);
                    })),
                )
        });

        let row = div()
            .id(group.clone())
            .test_support()
            .role(Role::ListBoxOption)
            .aria_label(name)
            .aria_description(described)
            .aria_selected(picked)
            .aria_position_in_set(ix + 1)
            .aria_size_of_set(count)
            // The list has the focus; this is what is read.
            .when(at_cursor, |this| this.aria_active_descendant())
            .group(group)
            .w_full()
            .h(size::FILE_ROW)
            .flex()
            .items_center()
            .gap(size::FILE_GAP)
            .px(size::FILE_PAD_X - size::FOCUS_LINE)
            .border(size::FOCUS_LINE)
            .border_color(if keyboard { color::BAR } else { color::CLEAR })
            .rounded(radius::CONTROL)
            .cursor_pointer()
            .map(|this| {
                if picked {
                    this.bg(color::RAISED)
                } else {
                    this.hover(|style| style.bg(color::RAIL))
                }
            })
            .child(div().w(size::FILE_ICON).flex_none().child(icon(
                kind_icon,
                size::ICON,
                color::DIM,
            )))
            .child(named)
            .child(cell(size::FILE_SIZE, size_said))
            .child(cell(size::FILE_TIME, time))
            .children(actions)
            .on_click(cx.listener(move |page, event: &ClickEvent, window, cx| {
                page.click_row(&key, event.modifiers(), window, cx);
            }));
        Some(row.into_any_element())
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn the_time_of_a_file_is_said_as_far_back_as_it_is() {
        let now = SystemTime::now();
        let today = when(now, now);
        assert!(today.starts_with("오늘 "), "{today}");
        assert_eq!(today.len(), "오늘 ".len() + "00:00".len(), "{today}");
        // Far enough back to be another year wherever the PC is.
        let old = when(now - Duration::from_secs(800 * 24 * 60 * 60), now);
        assert!(old.contains("년 ") && old.ends_with('일'), "{old}");
        // Two days are never today, and in the year of `now` unless that just
        // began.
        let before = when(now - Duration::from_secs(48 * 60 * 60), now);
        assert!(!before.starts_with("오늘"), "{before}");
    }

    #[test]
    fn a_range_goes_from_where_it_began() {
        let keys = ["a", "b", "c", "d"];
        let chosen = |selection: &Selection| {
            keys.iter()
                .copied()
                .filter(|key| selection.contains(key))
                .collect::<Vec<_>>()
        };
        let mut selection = Selection::default();
        selection.range_to(&keys, "c");
        assert_eq!(chosen(&selection), ["c"], "with nowhere to begin");
        selection.range_to(&keys, "a");
        assert_eq!(chosen(&selection), ["a", "b", "c"]);
        selection.range_to(&keys, "d");
        assert_eq!(chosen(&selection), ["c", "d"]);
        selection.toggle("a");
        assert_eq!(chosen(&selection), ["a", "c", "d"]);
        selection.retain(&["c", "d"]);
        assert_eq!(chosen(&selection), ["c", "d"]);
        assert_eq!(selection.cursor(), None);
    }
}
