//! Our one entry in a list of installations of the official launcher. The rest of
//! the file is the user's: the entry is cut into the text and out of it, so every
//! other byte stays, whatever it means.

use serde::de::{Deserializer, MapAccess, Visitor};
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;

/// What our entry is called in the list, and what its version is.
pub const ID: &str = "oli-launcher";

/// The fields of the entry that are ours. What else the user has set there stays.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Entry {
    pub name: &'static str,
    #[serde(rename = "type")]
    pub kind: &'static str,
    pub game_dir: String,
    pub java_args: String,
    pub last_version_id: &'static str,
    pub last_used: String,
}

/// The members of an object in the order of its text, with each value as it is
/// written.
struct Members<'a>(Vec<(String, &'a RawValue)>);

impl<'de> Deserialize<'de> for Members<'de> {
    fn deserialize<D: Deserializer<'de>>(from: D) -> Result<Self, D::Error> {
        struct InOrder;
        impl<'de> Visitor<'de> for InOrder {
            type Value = Members<'de>;

            fn expecting(&self, to: &mut std::fmt::Formatter) -> std::fmt::Result {
                to.write_str("an object")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut members = Vec::new();
                while let Some(member) = map.next_entry()? {
                    members.push(member);
                }
                Ok(Members(members))
            }
        }
        from.deserialize_map(InOrder)
    }
}

/// Where things stand in the text of a list.
struct Places<'a> {
    text: &'a str,
    /// Right behind the brace that opens the installations.
    open: usize,
    /// Where each installation ends.
    ends: Vec<usize>,
    /// Which of them is ours, and its value.
    ours: Option<(usize, &'a RawValue)>,
}

impl<'a> Places<'a> {
    /// `None` for a text that is not such a list, or that names something twice of
    /// which only one can count.
    fn of(text: &'a [u8]) -> Option<Places<'a>> {
        let text = std::str::from_utf8(text).ok()?;
        let start = |value: &RawValue| value.get().as_ptr() as usize - text.as_ptr() as usize;
        let Members(root) = serde_json::from_str(text).ok()?;
        let (_, profiles) = only(&root, "profiles")??;
        let Members(profiles_in) = serde_json::from_str(profiles.get()).ok()?;
        if !profiles_in.iter().all(|(_, it)| it.get().starts_with('{')) {
            return None;
        }
        Some(Places {
            text,
            open: start(profiles) + 1,
            ends: profiles_in
                .iter()
                .map(|(_, value)| start(value) + value.get().len())
                .collect(),
            ours: only(&profiles_in, ID)?,
        })
    }

    /// The text with `new` in the place of what stands from `from` to `to`.
    fn with(&self, from: usize, to: usize, new: &str) -> Vec<u8> {
        [&self.text[..from], new, &self.text[to..]]
            .concat()
            .into_bytes()
    }
}

/// The member of this name with its place among them. `None` if there are two.
fn only<'a>(
    members: &[(String, &'a RawValue)],
    name: &str,
) -> Option<Option<(usize, &'a RawValue)>> {
    let mut found = (0..).zip(members).filter(|(_, (key, _))| key == name);
    let first = found.next().map(|(at, (_, value))| (at, *value));
    found.next().is_none().then_some(first)
}

/// The list with our entry in it. `None` if it is not one we know.
pub fn with_entry(text: &[u8], entry: &Entry) -> Option<Vec<u8>> {
    let places = Places::of(text)?;
    let Some((at, value)) = places.ours else {
        let end = if places.ends.is_empty() { "" } else { "," };
        let new = format!("\n    \"{ID}\": {}{end}", render(entry, Vec::new())?);
        return Some(places.with(places.open, places.open, &new));
    };
    let end = places.ends[at];
    let Members(before) = serde_json::from_str(value.get()).ok()?;
    Some(places.with(end - value.get().len(), end, &render(entry, before)?))
}

/// The list without our entry, which may be as it was. `None` if it is not one we
/// know.
pub fn without_entry(text: &[u8]) -> Option<Vec<u8>> {
    let places = Places::of(text)?;
    let Some((at, _)) = places.ours else {
        return Some(text.to_vec());
    };
    let end = places.ends[at];
    // One comma goes with it: the one before, or that behind the first. The spaces
    // around the value before it stay.
    let (from, to) = match at.checked_sub(1) {
        Some(before) => {
            let before = places.ends[before];
            (before + places.text[before..].find(',')?, end)
        }
        None if places.ends.len() > 1 => (places.open, end + places.text[end..].find(',')? + 1),
        None => (places.open, end),
    };
    Some(places.with(from, to, ""))
}

/// The folder our entry has the game in. `None` also if there is no entry.
pub fn game_dir(text: &[u8]) -> Option<String> {
    let (_, value) = Places::of(text)?.ours?;
    let Members(fields) = serde_json::from_str(value.get()).ok()?;
    let (_, folder) = only(&fields, "gameDir")??;
    serde_json::from_str(folder.get()).ok()
}

/// Our entry as it is written, with what else was in it `before`.
fn render(entry: &Entry, before: Vec<(String, &RawValue)>) -> Option<String> {
    let own = serde_json::to_string(entry).ok()?;
    let Members(own) = serde_json::from_str(&own).ok()?;
    let kept = before
        .into_iter()
        .filter(|(key, _)| own.iter().all(|(ours, _)| ours != key));
    let members: Option<Vec<String>> = own
        .iter()
        .cloned()
        .chain(kept)
        .map(|(key, value)| Some(format!("{}: {value}", serde_json::to_string(&key).ok()?)))
        .collect();
    Some(format!("{{\n      {}\n    }}", members?.join(",\n      ")))
}
