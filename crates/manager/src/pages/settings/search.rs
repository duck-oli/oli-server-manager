//! "설정 찾기": the entries of all files that hold what is looked for, under
//! the name of their section or file.

use std::collections::HashMap;

use gpui_kit::App;
use mcsm_core::config::schema;

use super::{
    PROPERTIES,
    file::{FileTab, Row},
    list::Item,
    raw::Raw,
    side::{self, Open},
};

/// Whether a name, key, explanation or group holds `query`, which is in small
/// letters. Never a value: a password is not to be found by trying.
fn holds(row: &Row, query: &str) -> bool {
    [
        Some(row.name.as_str()),
        Some(row.key.join(".").as_str()),
        row.help.as_deref(),
    ]
    .into_iter()
    .flatten()
    .any(|text| text.to_lowercase().contains(query))
}

/// The entries of a file under the names they are found under: those of the
/// game by section, as the list at the left has them, the others by file.
fn by_name(tab: &FileTab) -> Vec<(String, Vec<&Row>)> {
    if tab.file.path != PROPERTIES {
        return vec![(tab.label.clone(), tab.rows.iter().collect())];
    }
    let sections = schema::sections().iter().map(|section| {
        let groups = side::groups(tab, &Open::Section(section.id));
        let rows = groups.into_iter().flat_map(|(_, rows)| rows);
        (section.title.to_string(), rows.collect())
    });
    sections.collect()
}

/// The lines of a search, over every file. An entry of a file whose text has
/// changes is only named: it is changed there.
pub(super) fn items(
    tabs: &[FileTab],
    raws: &HashMap<String, Raw>,
    query: &str,
    cx: &App,
) -> Vec<Item> {
    let mut items = Vec::new();
    for tab in tabs.iter().filter(|tab| !tab.gone) {
        let elsewhere = raws.get(&tab.file.path).is_some_and(|raw| raw.dirty(cx));
        for (name, rows) in by_name(tab) {
            let mut found = rows.into_iter().filter(|row| holds(row, query)).peekable();
            if found.peek().is_none() {
                continue;
            }
            items.push(Item::Group(name));
            items.extend(found.map(|row| {
                let (path, key) = (tab.file.path.clone(), row.key.clone());
                if elsewhere {
                    Item::Elsewhere { path, key }
                } else {
                    Item::Entry { path, key }
                }
            }));
        }
    }
    if items.is_empty() {
        items.push(Item::Said("찾는 설정이 없습니다".to_string()));
    }
    items
}
