//! The list at the left of the page: the entries of the game that are used
//! often, the start of the server, the sections of the game settings and the
//! other files; and which entries of the game are in which section.

use gpui_kit::{Context, IntoElement};
use mcsm_core::config::schema;
use mcsm_ui::{SideItem, SideMark, SideRow, side_list};

use super::{
    PROPERTIES, SettingsPage,
    file::{FileTab, Row},
    list::{self, Item},
    raw::Raw,
};

/// The id of the section the entries go to which the app does not know.
pub(super) const LAST: &str = "more";
pub(super) const RUN_TITLE: &str = "서버 실행";
const FILES_TITLE: &str = "서버 파일";

/// What the page has open.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Open {
    /// The start of the server.
    Run,
    /// The entries of the game that are used often.
    Common,
    /// A section of the game settings, by its id.
    Section(&'static str),
    /// A file of its own, by its path.
    File(String),
}

impl Open {
    /// Whether what is open is some of the entries of the game's file.
    pub(super) fn of_game(&self) -> bool {
        matches!(self, Open::Common | Open::Section(_))
    }

    /// The section an entry of the game is in.
    pub(super) fn section_of(key: &str) -> Open {
        let known = schema::sections().iter().find(|section| {
            let mut groups = section.groups.iter();
            groups.any(|group| group.keys.contains(&key))
        });
        Open::Section(known.map_or(LAST, |section| section.id))
    }

    /// What the lines are of, so that another list starts at its top.
    pub(super) fn view(&self) -> String {
        match self {
            Open::Run => String::new(),
            Open::Common => "#common".to_string(),
            Open::Section(id) => format!("#{id}"),
            Open::File(path) => path.clone(),
        }
    }
}

/// The entries of a section of the game, under the small headings it has. A
/// heading without an entry is left out.
pub(super) fn groups<'a>(
    tab: &'a FileTab,
    open: &Open,
) -> Vec<(Option<&'static str>, Vec<&'a Row>)> {
    let named = |key: &str| tab.rows.iter().find(|row| row.key.join(".") == key);
    let mut groups: Vec<(Option<&'static str>, Vec<&Row>)> = match open {
        Open::Common => {
            let often = schema::common_fields().iter();
            vec![(None, often.filter_map(|field| named(field.key)).collect())]
        }
        Open::Section(id) => {
            let section = schema::sections().iter().find(|section| section.id == *id);
            let mut groups: Vec<_> = section
                .into_iter()
                .flat_map(|section| section.groups)
                .map(|group| {
                    let rows = group.keys.iter().filter_map(|key| named(key));
                    (group.title, rows.collect())
                })
                .collect();
            if *id == LAST {
                let unknown = tab.rows.iter();
                let unknown = unknown.filter(|row| schema::field(&row.key.join(".")).is_none());
                groups.push((Some(schema::OTHERS_TITLE), unknown.collect()));
            }
            groups
        }
        Open::Run | Open::File(_) => Vec::new(),
    };
    groups.retain(|(_, rows)| !rows.is_empty());
    groups
}

/// The lines of what is open of a file: of a section of the game's, or of a
/// whole file. What is gone from the game's file is seen in every section.
pub(super) fn section_rows(tab: &FileTab, open: &Open) -> Vec<Item> {
    match open {
        Open::Run => Vec::new(),
        Open::File(_) => list::items(tab),
        Open::Common | Open::Section(_) => {
            let mut items = list::missing_items(tab);
            for (title, rows) in groups(tab, open) {
                items.extend(title.map(|title| Item::Group(title.to_string())));
                items.extend(rows.into_iter().map(|row| Item::Entry {
                    path: tab.file.path.clone(),
                    key: row.key.clone(),
                }));
            }
            items
        }
    }
}

impl SettingsPage {
    /// The sections of the game that hold an entry, the often used first.
    fn sections(&self) -> Vec<(Open, &'static str)> {
        let Some(tab) = self.tab(PROPERTIES).filter(|tab| !tab.gone) else {
            return Vec::new();
        };
        let often = (Open::Common, schema::COMMON_TITLE);
        let others = schema::sections()
            .iter()
            .map(|section| (Open::Section(section.id), section.title));
        std::iter::once(often)
            .chain(others)
            .filter(|(open, _)| !groups(tab, open).is_empty())
            .collect()
    }

    /// The files that are listed by themselves: all but the game's, and that
    /// one while no section holds anything of it, so that it is still reached.
    fn listed_files(&self) -> impl Iterator<Item = &FileTab> {
        let sectioned = !self.sections().is_empty();
        self.tabs
            .iter()
            .filter(move |tab| !sectioned || tab.file.path != PROPERTIES)
    }

    /// What is shown of the game's file: the section that is open, or else the
    /// first that there is.
    pub(super) fn open_of(&self, path: &str) -> Open {
        let first = self.sections().into_iter().next();
        match first.filter(|_| path == PROPERTIES) {
            Some((first, _)) if !self.open.of_game() => first,
            Some(_) => self.open.clone(),
            None => Open::File(path.to_string()),
        }
    }

    /// Whether the often used hold an entry.
    pub(super) fn has_common(&self) -> bool {
        let first = self.sections().into_iter().next();
        first.is_some_and(|(open, _)| open == Open::Common)
    }

    /// The sections that are marked for a draft whose entry is gone: its own,
    /// or the first there is where those went with it.
    fn marked_for(&self, key: &[String]) -> Vec<Open> {
        let key = key.join(".");
        let often = schema::common_fields().iter().any(|field| field.key == key);
        let own = [often.then_some(Open::Common), Some(Open::section_of(&key))];
        let sections = self.sections();
        let listed = |open: &Open| sections.iter().any(|(section, _)| section == open);
        let mut marked: Vec<Open> = own.into_iter().flatten().filter(listed).collect();
        if marked.is_empty() {
            marked.extend(sections.into_iter().next().map(|(open, _)| open));
        }
        marked
    }

    /// Whether this section of the game is the one that shows its text: the
    /// open one, or else the first.
    fn shows_text(&self, open: &Open) -> bool {
        if self.open.of_game() {
            return self.open == *open;
        }
        let first = self.sections().into_iter().next();
        first.is_some_and(|(first, _)| first == *open)
    }

    /// The path of the file that is seen, if one is.
    pub(super) fn open_path(&self) -> Option<&str> {
        match &self.open {
            Open::Run => None,
            Open::File(path) => Some(path),
            Open::Common | Open::Section(_) => Some(PROPERTIES),
        }
    }

    /// Leaves what is not there any more after the files were read: for the
    /// often used entries, or for the start.
    pub(super) fn settle(&mut self) {
        // What was typed for a file that is gone stays in sight.
        if self.open.of_game() && self.tab(PROPERTIES).is_some_and(|tab| tab.gone) {
            self.open = Open::File(PROPERTIES.to_string());
        }
        let sections = self.sections();
        let there = match &self.open {
            Open::Run => true,
            Open::File(path) => self.listed_files().any(|tab| tab.file.path == *path),
            open => sections.iter().any(|(section, _)| section == open),
        };
        if !there {
            let often = sections.iter().any(|(section, _)| *section == Open::Common);
            self.open = if often { Open::Common } else { Open::Run };
        }
    }

    /// Whether something there cannot be saved as it is, and is to be mended.
    fn wrong_in(&self, open: &Open, cx: &Context<Self>) -> bool {
        match open {
            Open::Run => self
                .config(cx)
                .is_some_and(|config| self.run.wrong(&config)),
            Open::Common | Open::Section(_) => self.tab(PROPERTIES).is_some_and(|tab| {
                let rows = groups(tab, open).into_iter().flat_map(|(_, rows)| rows);
                let mut typed = rows.filter(|row| tab.edits.contains_key(&row.key));
                let gone = |row: &Row| self.marked_for(&row.key).contains(open);
                let text = self.raws.get(PROPERTIES).is_some_and(Raw::wrong);
                typed.any(|row| tab.converted(row).is_err())
                    || tab.missing.iter().any(gone)
                    || text && self.shows_text(open)
            }),
            Open::File(path) => self.tab(path).is_some_and(|tab| {
                let text = self.raws.get(path);
                tab.wrong()
                    || tab.unsavable() > 0
                    || text.is_some_and(|raw| raw.wrong() || tab.gone && raw.dirty(cx))
            }),
        }
    }

    /// An item of the list, marked if something of it is to be mended.
    fn side_item(&self, title: String, open: &Open, cx: &Context<Self>) -> SideItem {
        SideItem::new(title).marked(self.wrong_in(open, cx).then_some(SideMark::Wrong))
    }

    /// The list at the left, with what each of its items opens.
    fn side_rows(&self, cx: &Context<Self>) -> (Vec<SideRow>, Vec<Open>) {
        let mut sections = self.sections();
        let often = sections
            .first()
            .is_some_and(|(open, _)| *open == Open::Common);
        sections.insert(usize::from(often), (Open::Run, RUN_TITLE));
        let (mut rows, mut opens): (Vec<_>, Vec<_>) = sections
            .into_iter()
            .map(|(open, title)| {
                let item = self.side_item(title.to_string(), &open, cx);
                (SideRow::Item(item), open)
            })
            .unzip();
        let above = rows.len();
        for tab in self.listed_files() {
            let path = &tab.file.path;
            let open = Open::File(path.clone());
            let item = self.side_item(tab.label.clone(), &open, cx);
            rows.push(SideRow::Item(item.tooltip(path.clone())));
            opens.push(open);
        }
        if rows.len() > above {
            rows.insert(above, SideRow::Heading(FILES_TITLE.into()));
        }
        (rows, opens)
    }

    pub(super) fn side(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let (rows, opens) = self.side_rows(cx);
        let chosen = opens.iter().position(|open| *open == self.open);
        let page = cx.entity().downgrade();
        // A search is over every file: nothing of the list is what is seen.
        side_list("settings-side", &rows, chosen.unwrap_or(0))
            .name("설정 분류")
            .none_chosen(chosen.is_none() || !self.query(cx).is_empty())
            .on_select(move |ix, window, cx| {
                let Some(open) = opens.get(ix).cloned() else {
                    return;
                };
                let _ = page.update(cx, |page, cx| page.open_at(open, window, cx));
            })
    }
}
