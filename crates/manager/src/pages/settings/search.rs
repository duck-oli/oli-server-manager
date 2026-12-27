//! "설정 찾기": the entries of all files that hold what is looked for, under
//! the name of their tab.

use std::collections::HashMap;

use gpui_kit::App;

use super::{
    file::{FileTab, Row},
    list::Item,
    raw::Raw,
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
        let mut found = tab.rows.iter().filter(|row| holds(row, query)).peekable();
        if found.peek().is_some() {
            items.push(Item::Group(tab.label.clone()));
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
