//! "설정 찾기": the entries of all files that hold what is looked for, under
//! the name of their tab.

use std::collections::HashMap;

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

/// The lines of a search. A file that is shown as text has its entries there
/// and not here.
pub(super) fn items(tabs: &[FileTab], raws: &HashMap<String, Raw>, query: &str) -> Vec<Item> {
    let mut items = Vec::new();
    for tab in tabs {
        if raws.contains_key(&tab.file.path) {
            continue;
        }
        let mut found = tab.rows.iter().filter(|row| holds(row, query)).peekable();
        if found.peek().is_some() {
            items.push(Item::Group(tab.label.clone()));
            items.extend(found.map(|row| Item::Entry {
                path: tab.file.path.clone(),
                key: row.key.clone(),
            }));
        }
    }
    if items.is_empty() {
        items.push(Item::Said("찾는 설정이 없습니다".to_string()));
    }
    items
}
