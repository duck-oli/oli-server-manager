//! One settings file as the page holds it: its entries with what they are
//! called, what the user changed, and what that comes to in the file.

use std::{
    collections::HashMap,
    mem::{Discriminant, discriminant},
};

use mcsm_core::config::{
    Change, ConfigFile, Document, Entry, Format, Value,
    schema::{self, Field, FieldKind, Invalid},
};

use crate::messages::Notice;

/// The control of an entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Widget {
    Switch,
    Choice(&'static Field),
    /// A slider of the chunks seen or acted in.
    Distance,
    Number,
    /// Text, or a list written with commas.
    Text,
    Secret,
    /// Only the raw view can change it.
    Complex,
    /// The server's own, only shown.
    Fixed,
}

const NOT_ON_OR_OFF: &str = "적은 값이 맞지 않습니다. 켜거나 꺼서 다시 고르세요";
const NOW_ANOTHER_KIND: &str = "값의 종류가 달라졌습니다. 다시 적어 주세요";

/// One entry of a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub key: Vec<String>,
    pub name: String,
    pub help: Option<String>,
    /// The heading it is under.
    pub group: Option<String>,
    pub known: Option<&'static Field>,
    pub value: Value,
    pub widget: Widget,
}

/// The farthest the sliders of a distance go, as the schema has it.
pub const DISTANCE: (u32, u32) = (3, 32);

/// What is in the field of a value the file holds.
pub fn shown(value: &Value) -> String {
    match value {
        Value::Bool(value) => value.to_string(),
        Value::Int(value) => value.to_string(),
        Value::Float(text) | Value::Text(text) => text.clone(),
        Value::List(items) => items.join(", "),
        Value::Complex => String::new(),
    }
}

/// Whether a switch with this in it is on.
pub fn on(text: &str) -> bool {
    text.eq_ignore_ascii_case("true")
}

fn yes_or_no(text: &str) -> Result<bool, String> {
    if on(text) {
        Ok(true)
    } else if text.eq_ignore_ascii_case("false") {
        Ok(false)
    } else {
        Err(NOT_ON_OR_OFF.into())
    }
}

/// A list the field can give back as it was: commas and spaces at the ends of
/// an item would be lost.
fn writable_list(items: &[String]) -> bool {
    items
        .iter()
        .all(|item| !item.is_empty() && !item.contains(',') && item.trim() == item)
}

fn items(typed: &str) -> Vec<String> {
    typed
        .split(',')
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .map(str::to_string)
        .collect()
}

/// Whether an entry of this name holds something that is to be hidden.
pub fn secret_name(key: &str) -> bool {
    let key = key.to_ascii_lowercase();
    ["password", "secret", "token"]
        .iter()
        .any(|word| key.contains(word))
}

fn property_widget(key: &str, known: Option<&'static Field>, value: &str) -> Widget {
    let kind = known.map_or_else(|| schema::guess_kind(value), |field| field.kind);
    match kind {
        _ if known.is_none() && secret_name(key) => Widget::Secret,
        FieldKind::Bool => Widget::Switch,
        FieldKind::Choice(_) => known.map_or(Widget::Text, Widget::Choice),
        FieldKind::Int { .. } => {
            let seen = matches!(key, "view-distance" | "simulation-distance")
                && value
                    .parse()
                    .is_ok_and(|chunks: u32| (DISTANCE.0..=DISTANCE.1).contains(&chunks));
            if seen {
                Widget::Distance
            } else {
                Widget::Number
            }
        }
        FieldKind::Text => Widget::Text,
        FieldKind::Secret => Widget::Secret,
    }
}

/// Whether the entry says which version of the file this is, as Paper, Spigot
/// and Purpur write it: the server goes by it when it updates the file.
fn file_version(key: &[String]) -> bool {
    matches!(key, [only] if only == "_version" || only == "config-version")
}

fn tree_widget(key: &[String], value: &Value) -> Widget {
    if file_version(key) {
        return Widget::Fixed;
    }
    let secret = key.last().is_some_and(|last| secret_name(last));
    match value {
        Value::Bool(_) => Widget::Switch,
        Value::Int(_) | Value::Float(_) if secret => Widget::Secret,
        Value::Int(_) | Value::Float(_) => Widget::Number,
        Value::Text(_) if secret => Widget::Secret,
        Value::Text(_) => Widget::Text,
        Value::List(items) if writable_list(items) => Widget::Text,
        Value::List(_) | Value::Complex => Widget::Complex,
    }
}

/// The entries of `server.properties`: the ones used often first, in the
/// schema's order, then all others as the file has them.
fn property_rows(entries: Vec<Entry>) -> Vec<Row> {
    let total = entries.len();
    let mut rest: Vec<Option<Entry>> = entries.into_iter().map(Some).collect();
    let mut ordered = Vec::new();
    for field in schema::common_fields() {
        let at = rest.iter().position(|entry| {
            entry
                .as_ref()
                .is_some_and(|entry| entry.path.join(".") == field.key)
        });
        if let Some(entry) = at.and_then(|at| rest[at].take()) {
            ordered.push((entry, false));
        }
    }
    let common = !ordered.is_empty();
    ordered.extend(rest.into_iter().flatten().map(|entry| (entry, common)));
    ordered
        .into_iter()
        .map(|(entry, others)| {
            let key = entry.path.join(".");
            let known = schema::field(&key);
            let value = shown(&entry.value);
            Row {
                widget: property_widget(&key, known, &value),
                name: known.map_or_else(|| key.clone(), |field| field.label.to_string()),
                help: known.map(|field| field.help.to_string()).or(entry.help),
                group: others.then(|| format!("모든 항목 {total}개")),
                known,
                value: entry.value,
                key: entry.path,
            }
        })
        .collect()
}

/// The entries of a YAML or TOML file, under the first part of their keys.
fn tree_rows(entries: Vec<Entry>) -> Vec<Row> {
    let name = |key: &[String]| match key {
        [_, rest @ ..] if !rest.is_empty() => rest.join("."),
        _ => key.join("."),
    };
    let mut names: HashMap<String, usize> = HashMap::new();
    for entry in &entries {
        *names.entry(name(&entry.path)).or_default() += 1;
    }
    let mut rows: Vec<Row> = entries
        .into_iter()
        .map(|entry| {
            let group = (entry.path.len() > 1).then(|| entry.path[0].clone());
            let mut shown_name = name(&entry.path);
            if let Some(group) = group.as_ref().filter(|_| names[&shown_name] > 1) {
                shown_name = format!("{shown_name} ({group})");
            }
            Row {
                widget: tree_widget(&entry.path, &entry.value),
                name: shown_name,
                help: entry.help,
                group,
                known: None,
                value: entry.value,
                key: entry.path,
            }
        })
        .collect();
    // Those under no heading come first, so that none seems to be under one.
    rows.sort_by_key(|row| row.group.is_some());
    rows
}

pub fn rows(document: &Document, format: Format) -> Vec<Row> {
    match format {
        Format::Properties => property_rows(document.entries()),
        _ => tree_rows(document.entries()),
    }
}

/// The word for the kind of a value, as the notes say it.
fn kind_name(value: &Value) -> &'static str {
    match value {
        Value::Bool(_) => "켜기·끄기",
        Value::Int(_) | Value::Float(_) => "숫자",
        Value::List(_) => "목록",
        Value::Text(_) | Value::Complex => "글자",
    }
}

const NOW_WHOLE: &str = "이 항목이 정수로 바뀌었습니다. 정수를 적으세요";
const TOO_LARGE: &str = "이 항목에는 너무 큰 수입니다. 더 작은 수를 적으세요";

/// The digits of `text` before a point, if nothing but noughts follows one.
fn unpointed(text: &str) -> Option<&str> {
    match text.split_once('.') {
        None => Some(text),
        Some((number, rest)) => {
            (!rest.is_empty() && rest.bytes().all(|byte| byte == b'0')).then_some(number)
        }
    }
}

/// Whether `text` says a whole number that a 64-bit float, which a decimal of a
/// file is, would round.
fn rounds(text: &str) -> bool {
    let Some(number) = unpointed(text) else {
        return false;
    };
    let digits = number.strip_prefix(['+', '-']).unwrap_or(number);
    if !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return false;
    }
    let digits = digits.trim_start_matches('0');
    !digits.is_empty()
        && digits
            .parse::<f64>()
            .is_ok_and(|held| format!("{held:.0}") != digits)
}

/// A number or a yes-or-no, if `text` reads as one.
fn scalar(text: &str) -> Option<Value> {
    if text == "true" || text == "false" {
        Some(Value::Bool(text == "true"))
    } else if let Ok(number) = text.parse() {
        Some(Value::Int(number))
    } else {
        let number = text.parse::<f64>().is_ok_and(f64::is_finite);
        (number && text.bytes().any(|byte| byte.is_ascii_digit()))
            .then(|| Value::Float(text.to_string()))
    }
}

/// What a typed text becomes in the file, with a note when its kind changes,
/// or what would be right to type.
pub fn to_value(row: &Row, format: Format, typed: &str) -> Result<(Value, Option<String>), String> {
    if format == Format::Properties {
        check_property(row, typed)?;
        return Ok((Value::Text(typed.to_string()), None));
    }
    if matches!(row.value, Value::Float(_)) && rounds(typed.trim()) {
        return Err(TOO_LARGE.into());
    }
    let toml = format == Format::Toml;
    let value = match &row.value {
        Value::List(_) => Value::List(items(typed)),
        Value::Bool(_) => Value::Bool(yes_or_no(typed)?),
        Value::Complex => return Err("원문 보기에서 고칠 수 있습니다".into()),
        Value::Int(_) if toml => Value::Int(typed.trim().parse().map_err(|_| "정수를 적으세요")?),
        Value::Float(_) if toml => match scalar(typed.trim()) {
            Some(Value::Int(number)) => Value::Float(format!("{number}.0")),
            Some(number @ Value::Float(_)) => number,
            _ => return Err("숫자를 적으세요".into()),
        },
        Value::Int(_) | Value::Float(_) => {
            if typed.trim().is_empty() {
                return Err("값을 적으세요".into());
            }
            scalar(typed.trim()).unwrap_or_else(|| Value::Text(typed.to_string()))
        }
        // YAML puts words like `default` where numbers go. A text that reads
        // as a number was written in quotes, so it stays text.
        Value::Text(was)
            if !toml
                && !was.is_empty()
                && scalar(was).is_none()
                && row.widget != Widget::Secret =>
        {
            scalar(typed).unwrap_or_else(|| Value::Text(typed.to_string()))
        }
        _ => Value::Text(typed.to_string()),
    };
    let (before, after) = (kind_name(&row.value), kind_name(&value));
    let note = (before != after).then(|| format!("값의 종류가 {before}에서 {after}로 바뀝니다"));
    Ok((value, note))
}

/// Only what the user changed is checked: what was odd before stays.
fn check_property(row: &Row, typed: &str) -> Result<(), String> {
    let kind = match row.known {
        Some(field) => field.kind,
        // The shape of what was there says what belongs there.
        None => schema::guess_kind(&shown(&row.value)),
    };
    if kind == FieldKind::Bool {
        return yes_or_no(typed).map(|_| ());
    }
    // A choice keeps what the file had, if that is picked again.
    let FieldKind::Int { min, max } = kind else {
        return Ok(());
    };
    match schema::validate(&kind, typed) {
        Ok(()) => Ok(()),
        Err(Invalid::NotANumber) if min == i64::MIN && max == i64::MAX => {
            Err("정수를 적으세요".into())
        }
        Err(_) if max >= i64::from(i32::MAX) && min <= i64::from(i32::MIN) => {
            Err("정수를 적으세요".into())
        }
        Err(_) if max >= i64::from(i32::MAX) => Err(format!("{min} 이상의 정수를 적으세요")),
        Err(_) => Err(format!("{min}부터 {max} 사이로 적으세요")),
    }
}

/// Entries a change of the file on disk took from the user, or made worth a
/// second look, by name.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Lost {
    /// Changed by the user, and gone now.
    pub gone: Vec<String>,
    /// Changed by the user, and by someone else.
    pub changed: Vec<String>,
}

/// A tab of the page. A save takes a copy of it, with what the file was read
/// as and what was typed.
#[derive(Clone)]
pub struct FileTab {
    pub file: ConfigFile,
    pub label: String,
    /// As it was last read.
    pub document: Option<Document>,
    /// Why it cannot be shown as entries.
    pub unreadable: Option<Notice>,
    pub rows: Vec<Row>,
    /// What was typed, by key. Only what differs from the file, but for what
    /// is typed while the file is being saved.
    pub edits: HashMap<Vec<String>, String>,
    /// What the file held when each edit was typed, for its kind.
    typed_as: HashMap<Vec<String>, Value>,
    /// The entries that were typed for and are not in the file any more, as
    /// they were last read.
    pub missing: Vec<Row>,
    /// The file is being saved: what it will hold is not known, so no edit is
    /// dropped for being what was read.
    pub saving: bool,
    /// The file is not there any more. The tab stays for what was typed.
    pub gone: bool,
}

impl FileTab {
    pub fn new(file: ConfigFile, label: String) -> FileTab {
        FileTab {
            file,
            label,
            document: None,
            unreadable: None,
            rows: Vec::new(),
            edits: HashMap::new(),
            typed_as: HashMap::new(),
            missing: Vec::new(),
            saving: false,
            gone: false,
        }
    }

    /// Takes over what the file holds now. What the user changed stays, also
    /// for an entry that is not there any more.
    pub fn take(&mut self, document: Document) -> Lost {
        let fresh = rows(&document, self.file.format);
        let mut lost = Lost::default();
        let before = std::mem::replace(&mut self.rows, fresh);
        let missing = std::mem::take(&mut self.missing);
        let known = before.into_iter().map(|row| (row, true));
        for (old, was_there) in known.chain(missing.into_iter().map(|row| (row, false))) {
            let Some(typed) = self.edits.get(&old.key) else {
                continue;
            };
            match self.rows.iter().find(|row| row.key == old.key) {
                None => {
                    if was_there {
                        lost.gone.push(old.name.clone());
                    }
                    self.missing.push(old);
                }
                Some(new) if !self.saving && in_file(&self.typed_as, new, typed) => {
                    self.edits.remove(&old.key);
                }
                Some(new) if new.value != old.value => lost.changed.push(new.name.clone()),
                Some(_) => {}
            }
        }
        self.document = Some(document);
        self.unreadable = None;
        self.gone = false;
        lost
    }

    /// Takes back all that was typed.
    pub fn discard(&mut self) {
        self.edits.clear();
        self.missing.clear();
    }

    /// How many of the changes have no place to be saved to.
    pub fn unsavable(&self) -> usize {
        let stranded = self.rows.iter().filter(|row| self.stranded(row));
        self.lost() + if self.gone { 0 } else { stranded.count() }
    }

    /// Those of them whose file or entry is gone.
    pub fn lost(&self) -> usize {
        if self.gone {
            self.edits.len()
        } else {
            self.missing.len()
        }
    }

    /// Drops what was typed for an entry that is not there any more.
    pub fn drop_missing(&mut self, key: &[String]) {
        self.edits.remove(key);
        self.missing.retain(|row| row.key != key);
    }

    pub fn row(&self, key: &[String]) -> Option<&Row> {
        self.rows.iter().find(|row| row.key == key)
    }

    /// What is in the field of an entry.
    pub fn text(&self, row: &Row) -> String {
        self.edits
            .get(&row.key)
            .cloned()
            .unwrap_or_else(|| shown(&row.value))
    }

    /// The user's text for an entry. What the file holds is no change.
    pub fn typed(&mut self, key: &[String], text: String) {
        let Some(row) = self.rows.iter().find(|row| row.key == key) else {
            return;
        };
        if !self.saving && same(row, &text) {
            self.edits.remove(key);
            return;
        }
        self.typed_as.insert(key.to_vec(), row.value.clone());
        self.edits.insert(key.to_vec(), text);
    }

    /// What an entry comes to in the file, with a note when its kind changes,
    /// or why what was typed cannot be saved.
    pub fn converted(&self, row: &Row) -> Result<(Value, Option<String>), String> {
        if self.now_whole(row) {
            // "5" and "5.0" say the same whole number.
            let number = unpointed(self.text(row).trim()).and_then(|number| number.parse().ok());
            return Ok((Value::Int(number.ok_or(NOW_WHOLE)?), None));
        }
        let (value, note) = to_value(row, self.file.format, &self.text(row))?;
        if self.edits.contains_key(&row.key) && !same_kind(&self.typed_as, row) {
            return Err(NOW_ANOTHER_KIND.into());
        }
        Ok((value, note))
    }

    /// Whether the draft of this entry was typed for a decimal, and the TOML
    /// file holds a whole number there now.
    fn now_whole(&self, row: &Row) -> bool {
        self.file.format == Format::Toml
            && matches!(row.value, Value::Int(_))
            && self.edits.contains_key(&row.key)
            && matches!(self.typed_as.get(&row.key), Some(Value::Float(_)))
    }

    /// Such a draft that is no whole number: the file has no place for it.
    fn stranded(&self, row: &Row) -> bool {
        self.now_whole(row) && self.converted(row).is_err()
    }

    /// Whether something typed is wrong, and so holds a save back. What has no
    /// place to be saved to holds nothing back.
    pub fn wrong(&self) -> bool {
        self.rows.iter().any(|row| {
            self.edits.contains_key(&row.key) && !self.stranded(row) && self.converted(row).is_err()
        })
    }

    /// The name of the first entry whose text cannot be saved.
    pub fn unfit(&self) -> Option<&str> {
        self.rows
            .iter()
            .find(|row| self.edits.contains_key(&row.key) && self.converted(row).is_err())
            .map(|row| row.name.as_str())
    }

    /// The changes to save, in the order of the rows, and whether one cannot
    /// be saved.
    pub fn changes(&self) -> (Vec<Change>, bool) {
        let mut invalid = false;
        let changes = self
            .rows
            .iter()
            .filter(|row| self.edits.contains_key(&row.key))
            .filter_map(|row| match self.converted(row) {
                Ok((value, _)) => Some((row.key.clone(), value)),
                Err(_) => {
                    invalid = true;
                    None
                }
            })
            .collect();
        (changes, invalid)
    }

    /// Takes over what the file holds after `sent`, what was typed for each
    /// entry, was written to it. What was typed since stays.
    pub fn written(&mut self, document: Document, sent: &[(Vec<String>, String)]) -> Lost {
        let fresh = rows(&document, self.file.format);
        for (key, typed) in sent {
            if self.edits.get(key) == Some(typed) {
                self.edits.remove(key);
            }
            // What is new in this entry is our own doing.
            let old = self.rows.iter_mut().find(|row| row.key == *key);
            if let Some((old, new)) = old.zip(fresh.iter().find(|new| new.key == *key)) {
                old.value = new.value.clone();
            }
        }
        self.take(document)
    }

    /// The name of the first entry that was typed for and is not there.
    pub fn missing_name(&self) -> Option<&str> {
        self.missing.first().map(|row| row.name.as_str())
    }

    /// What was typed for one entry, as a line of the file.
    pub fn typed_line(&self, key: &[String]) -> Option<String> {
        let between = match self.file.format {
            Format::Properties => "=",
            Format::Toml => " = ",
            _ => ": ",
        };
        let typed = self.edits.get(key)?;
        Some(format!("{}{between}{typed}", key.join(".")))
    }

    /// What was typed, as lines of the file, to be taken elsewhere.
    pub fn typed_text(&self) -> String {
        let lines: Vec<String> = self
            .rows
            .iter()
            .chain(&self.missing)
            .filter_map(|row| self.typed_line(&row.key))
            .collect();
        lines.join("\n")
    }
}

/// Whether an edit says what the file holds: the same text, of the same kind.
/// Text "5" is not the number 5.
fn in_file(typed_as: &HashMap<Vec<String>, Value>, row: &Row, typed: &str) -> bool {
    same(row, typed) && same_kind(typed_as, row)
}

fn same_kind(typed_as: &HashMap<Vec<String>, Value>, row: &Row) -> bool {
    typed_as.get(&row.key).map(draft_kind) == Some(draft_kind(&row.value))
}

/// The kind of a value as a draft goes by it: a server that writes `1` again as
/// `1.0` has not changed what belongs there.
fn draft_kind(value: &Value) -> Discriminant<Value> {
    match value {
        Value::Float(_) => discriminant(&Value::Int(0)),
        value => discriminant(value),
    }
}

/// Whether `typed` is what the file holds for this row.
fn same(row: &Row, typed: &str) -> bool {
    let was = shown(&row.value);
    match (&row.value, row.widget) {
        // A word in the place of yes or no is not the same as either.
        (_, Widget::Switch) => yes_or_no(typed).is_ok_and(|typed| typed == on(&was)),
        (Value::List(was), _) => *was == items(typed),
        _ => was == typed,
    }
}

/// The name of a file's tab, in plain words.
pub fn tab_label(path: &str) -> String {
    let known = match path {
        "server.properties" => "게임",
        "config/paper-global.yml" => "Paper 전체",
        "config/paper-world-defaults.yml" => "Paper 월드",
        "paper.yml" => "Paper",
        "purpur.yml" => "Purpur",
        "bukkit.yml" => "Bukkit",
        "spigot.yml" => "Spigot",
        "commands.yml" => "명령어",
        "arclight.conf" => "Arclight",
        "config/fml.toml" => "FML",
        _ => "",
    };
    if !known.is_empty() {
        return known.to_string();
    }
    let name = path.rsplit('/').next().unwrap_or(path);
    let stem = name.strip_suffix(".toml").unwrap_or(name);
    if path.contains("serverconfig/") {
        format!("월드 {stem}")
    } else {
        stem.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tab(path: &str, format: Format, text: &str) -> FileTab {
        let file = ConfigFile {
            path: path.to_string(),
            label: path.to_string(),
            format,
        };
        let mut tab = FileTab::new(file, tab_label(path));
        tab.take(Document::parse(format, text).unwrap());
        tab
    }

    fn key(dotted: &str) -> Vec<String> {
        dotted.split('.').map(str::to_string).collect()
    }

    #[test]
    fn the_often_used_entries_come_first() {
        let tab = tab(
            "server.properties",
            Format::Properties,
            "hardcore=false\nserver-port=25565\nmotd=a\nview-distance=64\n",
        );
        let names: Vec<_> = tab.rows.iter().map(|row| row.name.as_str()).collect();
        assert_eq!(names, ["서버 소개 문구", "시야 거리", "포트", "하드코어"]);
        assert_eq!(tab.rows[3].group.as_deref(), Some("모든 항목 4개"));
        // One out of the slider's reach stays a number.
        assert_eq!(tab.rows[1].widget, Widget::Number);
    }

    #[test]
    fn a_text_that_reads_as_a_number_stays_text() {
        let tab = tab("paper.yml", Format::Yaml, "a: '5'\nb: default\nc: ''\n");
        for (name, expected) in [
            ("a", Value::Text("6".into())),
            ("b", Value::Int(6)),
            ("c", Value::Text("6".into())),
        ] {
            let row = tab.row(&key(name)).unwrap();
            assert_eq!(
                to_value(row, Format::Yaml, "6").unwrap().0,
                expected,
                "{name}"
            );
        }
    }

    #[test]
    fn toml_keeps_the_kind() {
        let tab = tab("config/a.toml", Format::Toml, "n = 1\nf = 1.5\n");
        let n = tab.row(&key("n")).unwrap();
        assert!(to_value(n, Format::Toml, "a").is_err());
        let f = tab.row(&key("f")).unwrap();
        assert_eq!(
            to_value(f, Format::Toml, "2").unwrap(),
            (Value::Float("2.0".into()), None)
        );
    }

    #[test]
    fn a_decimal_takes_no_whole_number_it_would_round() {
        let tab = tab("config/a.toml", Format::Toml, "f = 1.5\n");
        let f = tab.row(&key("f")).unwrap();
        for typed in [
            "9007199254740993",
            "-9007199254740993",
            "9007199254740993.0",
            "99999999999999999999",
        ] {
            assert_eq!(
                to_value(f, Format::Toml, typed),
                Err(TOO_LARGE.to_string()),
                "{typed}"
            );
        }
        for typed in [
            "0",
            "-0",
            "007",
            "9007199254740992",
            "-9007199254740994",
            "0.1",
            "1e300",
        ] {
            assert!(to_value(f, Format::Toml, typed).is_ok(), "{typed}");
        }
    }

    #[test]
    fn a_change_of_the_file_is_named() {
        let mut tab = tab("paper.yml", Format::Yaml, "a: 1\nb: 1\nc: 1\n");
        for name in ["a", "b", "c"] {
            tab.typed(&key(name), "2".into());
        }
        let lost = tab.take(Document::parse(Format::Yaml, "b: 3\nc: 2\n").unwrap());
        assert_eq!(lost.gone, ["a"]);
        assert_eq!(lost.changed, ["b"]);
        // What the file holds now is no change; what is gone stays.
        assert_eq!(tab.edits.len(), 2);
        assert_eq!(tab.missing_name(), Some("a"));
    }

    #[test]
    fn names_that_occur_twice_say_their_group() {
        let tab = tab(
            "paper.yml",
            Format::Yaml,
            "a:\n  on: true\nb:\n  on: true\n  list: ['x,y']\n",
        );
        let names: Vec<_> = tab.rows.iter().map(|row| row.name.as_str()).collect();
        assert_eq!(names, ["on (a)", "on (b)", "list"]);
        assert_eq!(tab.rows[2].widget, Widget::Complex);
    }

    #[test]
    fn labels_of_files() {
        assert_eq!(tab_label("config/neoforge-server.toml"), "neoforge-server");
        assert_eq!(
            tab_label("world/serverconfig/forge-server.toml"),
            "월드 forge-server"
        );
    }
}
