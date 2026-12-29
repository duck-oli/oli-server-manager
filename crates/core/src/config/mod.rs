//! The settings files of a server.
//!
//! A value is changed by replacing the bytes it is written in, so that
//! comments, order, line endings and the rest of the file stay as they are.

mod init;
pub mod properties;
pub mod schema;
mod toml;
mod yaml;

use std::cell::Cell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::File;
use std::io::{self, ErrorKind, Read};
use std::mem::discriminant;
use std::ops::Range;
use std::path::Path;
use std::sync::{Mutex, PoisonError};

use crate::files::{handles::is_link, open_plain, reach};
use crate::model::ServerKind;
use crate::paths::is_file_name;
use crate::store::{Expected, persist, persist_unchanged, stage};
use crate::{Error, Result};

use properties::basic_of;

pub(crate) use init::{ENOUGH, INSTALLER, Lister, Scratch, remove_scratches};
pub use init::{InitLimits, SettingsSource, init_settings};
pub use properties::{Properties, basic_entries, load, save_changes};

/// The largest settings file that is read.
pub(crate) const MAX_BYTES: usize = 5 * 1024 * 1024;
/// How deep maps and lists may be inside one another.
const MAX_DEPTH: usize = 64;
/// The longest key.
const MAX_KEY: usize = 1024;
/// The room all entries' paths may take together. Long keys over many entries
/// would otherwise take far more memory than the file.
const MAX_PATHS: usize = 16 * 1024 * 1024;
/// The longest explanation taken from a file's comments.
const MAX_HELP: usize = 4096;
/// How often a save starts over because the file changed under it.
const ATTEMPTS: usize = 5;
/// Saves take turns, so that none writes over what another has just saved.
static SAVING: Mutex<()> = Mutex::new(());
const BOM: char = '\u{FEFF}';
const SERVER_PROPERTIES: &str = "server.properties";

/// How a settings file is written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Properties,
    Yaml,
    Toml,
    /// Only edited as text.
    Raw,
}

/// A settings file of a server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigFile {
    /// Relative to the server folder, with `/`.
    pub path: String,
    pub label: String,
    pub format: Format,
}

/// What an entry holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Value {
    Bool(bool),
    Int(i64),
    /// The number as it is written.
    Float(String),
    Text(String),
    /// A list of single values, each as text.
    List(Vec<String>),
    /// Something a form cannot hold. It is edited as text.
    Complex,
}

/// One setting of a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// The keys that lead to it, outermost first.
    pub path: Vec<String>,
    pub value: Value,
    /// The comment above it.
    pub help: Option<String>,
}

/// Why a file cannot be understood.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("line {line}: {message}")]
pub struct ParseError {
    /// Counted from 1.
    pub line: usize,
    pub message: String,
}

/// A new value for the entry at a path.
pub type Change = (Vec<String>, Value);

/// The contents of a settings file.
#[derive(Debug, Clone)]
pub struct Document {
    format: Format,
    text: String,
    nodes: Vec<Node>,
}

/// An entry and where the file writes it.
#[derive(Debug, Clone)]
struct Node {
    path: Vec<String>,
    value: Value,
    help: Option<String>,
    /// Where the key is, which the help is above.
    key_at: usize,
    /// The bytes of the value.
    span: Range<usize>,
    shape: Shape,
}

/// How a value is written.
#[derive(Debug, Clone)]
enum Shape {
    /// Not to be changed.
    Fixed,
    Scalar {
        quote: Quote,
        /// Inside brackets or braces, where more text needs quotes.
        flow: bool,
    },
    /// A list in brackets, which the node's span covers.
    Bracket(Vec<Item>),
    /// A YAML list with a dash before each item. `colon` ends its key.
    Dashes { items: Vec<Item>, colon: usize },
}

#[derive(Debug, Clone)]
struct Item {
    span: Range<usize>,
    text: String,
    kind: Kind,
    quote: Quote,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Bool,
    Int,
    Float,
    Text,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Quote {
    Plain,
    Single,
    Double,
}

/// Bytes to put in the place of others.
type Edit = (Range<usize>, String);

impl Document {
    pub fn parse(format: Format, text: &str) -> Result<Document, ParseError> {
        if text.len() > MAX_BYTES {
            return Err(too_large());
        }
        let nodes = match format {
            Format::Yaml => yaml::parse(text)?,
            Format::Toml => toml::parse(text)?,
            Format::Properties => property_nodes(text),
            Format::Raw => Vec::new(),
        };
        Ok(Document {
            format,
            text: text.to_string(),
            nodes,
        })
    }

    pub fn entries(&self) -> Vec<Entry> {
        self.nodes
            .iter()
            .map(|node| Entry {
                path: node.path.clone(),
                value: node.value.clone(),
                help: node.help.clone(),
            })
            .collect()
    }

    /// Changes one value. A single value in YAML may become another kind of
    /// single value; a TOML value keeps its kind. Only `server.properties`
    /// takes a new key.
    pub fn set(&mut self, path: &[String], v: Value) -> Result<()> {
        let refuse = |reason| Error::BadValue {
            key: path.join("."),
            reason,
        };
        if self.format == Format::Properties {
            return self.set_property(path, v).map_err(refuse);
        }
        let index = self
            .nodes
            .iter()
            .position(|node| node.path == path)
            .ok_or_else(|| refuse("there is no such entry"))?;
        let (expected, edits) =
            change(self.format, &self.text, &self.nodes[index], v).map_err(refuse)?;
        if edits.is_empty() {
            return Ok(());
        }
        let after = apply(&self.text, edits)
            .and_then(|text| Document::parse(self.format, &text).ok())
            .filter(|after| self.only_differs(after, index, &expected))
            .ok_or_else(|| refuse("the file cannot be changed here without changing more"))?;
        *self = after;
        Ok(())
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    fn set_property(&mut self, path: &[String], v: Value) -> Result<(), &'static str> {
        let [key] = path else {
            return Err("there is no such entry");
        };
        let value = property_value(v)?;
        let mut properties = Properties::parse(self.text.as_bytes());
        properties.set(key, &value);
        // The text is UTF-8 and what is added to it is ASCII.
        let text =
            String::from_utf8(properties.to_bytes()).map_err(|_| "the file is not UTF-8 text")?;
        *self = Document::parse(self.format, &text).map_err(|_| "the file would be too large")?;
        Ok(())
    }

    /// Whether `after` has the expected value at `index` and is otherwise the
    /// same file.
    fn only_differs(&self, after: &Document, index: usize, expected: &Value) -> bool {
        let written = |document: &Document, node: &Node| {
            let text = document.text.get(node.span.clone());
            text.map(|text| text.trim_end().to_string())
        };
        self.nodes.len() == after.nodes.len()
            && self
                .nodes
                .iter()
                .zip(&after.nodes)
                .enumerate()
                .all(|(at, (old, new))| {
                    old.path == new.path
                        && if at == index {
                            new.value == *expected
                        } else {
                            new.value == old.value && written(after, new) == written(self, old)
                        }
                })
    }
}

/// The value as it will be read back, and the edits that write it.
fn change(
    format: Format,
    text: &str,
    node: &Node,
    new: Value,
) -> Result<(Value, Vec<Edit>), &'static str> {
    const OTHER_KIND: &str = "a value of this kind cannot go here";
    const INEXACT: &str = "a decimal cannot hold this whole number exactly";
    if matches!(node.shape, Shape::Fixed) {
        return Err("this value can only be changed as text");
    }
    if new == node.value {
        return Ok((new, Vec::new()));
    }
    let new = match (&node.value, new) {
        (Value::List(_), new @ Value::List(_)) => new,
        (Value::List(_), _) | (_, Value::List(_) | Value::Complex) => return Err(OTHER_KIND),
        (Value::Float(_), Value::Int(whole)) if rounds(&whole.to_string()) => return Err(INEXACT),
        (Value::Float(_), Value::Float(written)) if rounds(&written) => return Err(INEXACT),
        (Value::Float(_), Value::Int(whole)) => Value::Float(format!("{whole}.0")),
        // Paper has words where it also takes numbers and switches, so a YAML
        // value may change its kind.
        (old, new) if format == Format::Toml && discriminant(old) != discriminant(&new) => {
            return Err(OTHER_KIND);
        }
        (_, Value::Float(written)) => {
            Value::Float(float(format, &written).ok_or("this is not a number")?)
        }
        (_, new) => new,
    };
    if new == node.value {
        return Ok((new, Vec::new()));
    }
    match (&node.shape, new) {
        (Shape::Scalar { quote, flow }, new) => {
            let old = text.get(node.span.clone()).ok_or(OTHER_KIND)?;
            let token = match format {
                Format::Toml => toml::scalar(&new, *quote),
                _ => yaml::scalar(&new, *quote, *flow, old),
            };
            Ok((new, vec![(node.span.clone(), token)]))
        }
        (Shape::Bracket(items), Value::List(new)) => {
            let (values, tokens) = list_tokens(format, text, items, &new, true)?;
            let written = bracket(text, &node.span, items, &tokens).ok_or(OTHER_KIND)?;
            Ok((Value::List(values), vec![(node.span.clone(), written)]))
        }
        (Shape::Dashes { items, colon }, Value::List(new)) => {
            let (values, tokens) = list_tokens(format, text, items, &new, false)?;
            let edits = dashes(text, items, *colon, &values, &tokens).ok_or(OTHER_KIND)?;
            Ok((Value::List(values), edits))
        }
        _ => Err(OTHER_KIND),
    }
}

/// The digits of `text` before a point, if nothing but noughts follows one.
pub fn unpointed(text: &str) -> Option<&str> {
    match text.split_once('.') {
        None => Some(text),
        Some((number, rest)) => {
            (!rest.is_empty() && rest.bytes().all(|byte| byte == b'0')).then_some(number)
        }
    }
}

/// Whether `text` says a whole number that a 64-bit float, which a decimal of a
/// file is, would round.
/// A trailing point is equivalent to a zero fractional part for this check.
/// With an exponent it is a decimal by the writer's own choice, and not looked at.
pub fn rounds(text: &str) -> bool {
    let Some(number) = unpointed(text).or_else(|| text.strip_suffix('.')) else {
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

/// A number with a fraction, written so that it is read as one.
fn float(format: Format, written: &str) -> Option<String> {
    match format {
        Format::Toml => toml::float(written),
        _ => yaml::float(written),
    }
}

/// Each new item as it will be read back and as it is to be written. An item
/// that stays keeps the bytes it has.
fn list_tokens(
    format: Format,
    text: &str,
    old: &[Item],
    new: &[String],
    flow: bool,
) -> Result<(Vec<String>, Vec<String>), &'static str> {
    let kind = match old.first() {
        Some(first) if old.iter().all(|item| item.kind == first.kind) => first.kind,
        _ => Kind::Text,
    };
    let kept: HashMap<&str, &str> = old
        .iter()
        .filter_map(|item| Some((item.text.as_str(), text.get(item.span.clone())?)))
        .collect();
    let mut values = Vec::with_capacity(new.len());
    let mut tokens = Vec::with_capacity(new.len());
    for (at, item) in new.iter().enumerate() {
        if let Some(written) = kept.get(item.as_str()) {
            values.push(item.clone());
            tokens.push(written.to_string());
            continue;
        }
        let value = match kind {
            Kind::Text => Value::Text(item.clone()),
            Kind::Bool => match item.as_str() {
                "true" => Value::Bool(true),
                "false" => Value::Bool(false),
                _ => return Err("this list holds true and false"),
            },
            Kind::Int => Value::Int(item.parse().map_err(|_| "this list holds whole numbers")?),
            Kind::Float => Value::Float(float(format, item).ok_or("this list holds numbers")?),
        };
        // Quoted as the item in this place was, or else as the first one.
        let like = old.get(at).or(old.first());
        let quote = like.map_or(Quote::Plain, |item| item.quote);
        let token = match format {
            Format::Toml => toml::scalar(&value, quote),
            _ => yaml::scalar(&value, quote, flow, ""),
        };
        values.push(match value {
            Value::Text(text) | Value::Float(text) => text,
            Value::Int(whole) => whole.to_string(),
            _ => item.clone(),
        });
        tokens.push(token);
    }
    Ok((values, tokens))
}

/// A list in brackets with new items, laid out as the old one was.
fn bracket(text: &str, span: &Range<usize>, old: &[Item], tokens: &[String]) -> Option<String> {
    let before = text.get(span.clone())?;
    Some(match old.last() {
        _ if tokens.is_empty() => "[]".to_string(),
        Some(last) if before.contains('\n') => {
            let newline = newline_of(before);
            let indent = indent_of(text, last.span.start);
            let closing = indent_of(text, span.end - 1);
            let comma = if text.get(last.span.end..span.end)?.contains(',') {
                ","
            } else {
                ""
            };
            let lines: Vec<String> = tokens
                .iter()
                .map(|token| format!("{indent}{token}"))
                .collect();
            let lines = lines.join(&format!(",{newline}"));
            format!("[{newline}{lines}{comma}{newline}{closing}]")
        }
        _ => format!("[{}]", tokens.join(", ")),
    })
}

/// The edits that turn a list of dashes into one with `values`. Items that stay
/// keep their lines, so that their comments and those between them stay.
fn dashes(
    text: &str,
    old: &[Item],
    colon: usize,
    values: &[String],
    tokens: &[String],
) -> Option<Vec<Edit>> {
    let newline = newline_of(text);
    // Where each item's line starts, ends, and the next one starts.
    let lines: Vec<(usize, usize, usize)> = old
        .iter()
        .map(|item| {
            let start = text[..item.span.start].rfind('\n').map_or(0, |at| at + 1);
            let next = text[item.span.end..]
                .find('\n')
                .map_or(text.len(), |at| item.span.end + at + 1);
            let end = start + text[start..next].trim_end_matches(['\r', '\n']).len();
            (start, end, next)
        })
        .collect();
    if values.is_empty() {
        let mut edits = vec![(colon + 1..colon + 1, " []".to_string())];
        edits.extend(
            lines
                .iter()
                .map(|&(start, _, next)| (start..next, String::new())),
        );
        return Some(edits);
    }
    let stays = common(
        &old.iter()
            .map(|item| item.text.as_str())
            .collect::<Vec<_>>(),
        values,
    );
    let mut matched_old = vec![false; old.len()];
    let mut matched_new = vec![false; values.len()];
    for &(i, j) in &stays {
        matched_old[i] = true;
        matched_new[j] = true;
    }
    // Items that only move take their lines along.
    let mut spare: HashMap<&str, Vec<usize>> = HashMap::new();
    for i in (0..old.len()).rev().filter(|&i| !matched_old[i]) {
        spare.entry(old[i].text.as_str()).or_default().push(i);
    }
    let mut moved = vec![None; values.len()];
    let mut taken = vec![false; old.len()];
    for j in (0..values.len()).filter(|&j| !matched_new[j]) {
        if let Some(i) = spare.get_mut(values[j].as_str()).and_then(Vec::pop) {
            moved[j] = Some(i);
            taken[i] = true;
        }
    }
    let line = |i: usize| text.get(lines[i].0..lines[i].1);
    let written = |j: usize, slot: Option<usize>| -> Option<String> {
        if let Some(i) = moved[j] {
            return line(i).map(str::to_string);
        }
        let token = &tokens[j];
        match slot {
            Some(i) if !taken[i] => {
                let item = &old[i].span;
                Some(format!(
                    "{}{token}{}",
                    text.get(lines[i].0..item.start)?,
                    text.get(item.end..lines[i].1)?
                ))
            }
            _ => {
                let first = text.get(lines[0].0..old[0].span.start)?;
                Some(format!("{first}{token}"))
            }
        }
    };
    let mut edits = Vec::new();
    let (mut i, mut j) = (0, 0);
    // The line that new items follow.
    let mut previous = None;
    for &(next_i, next_j) in stays.iter().chain([&(old.len(), values.len())]) {
        while i < next_i && j < next_j {
            edits.push((lines[i].0..lines[i].1, written(j, Some(i))?));
            previous = Some(i);
            i += 1;
            j += 1;
        }
        while i < next_i {
            edits.push((lines[i].0..lines[i].2, String::new()));
            i += 1;
        }
        while j < next_j {
            let new = written(j, None)?;
            match previous {
                Some(at) => {
                    let end = lines[at].1;
                    edits.push((end..end, format!("{newline}{new}")));
                }
                None => {
                    let start = lines[0].0;
                    edits.push((start..start, format!("{new}{newline}")));
                }
            }
            j += 1;
        }
        previous = (next_i < old.len()).then_some(next_i);
        i = next_i + 1;
        j = next_j + 1;
    }
    Some(edits)
}

/// The longest run of items both lists have in the same order, as pairs of
/// places.
fn common(old: &[&str], new: &[String]) -> Vec<(usize, usize)> {
    let head = old.iter().zip(new).take_while(|(a, b)| *a == b).count();
    let tail = old[head..]
        .iter()
        .rev()
        .zip(new[head..].iter().rev())
        .take_while(|(a, b)| *a == b)
        .count();
    let mut pairs: Vec<(usize, usize)> = (0..head).map(|at| (at, at)).collect();
    let a = &old[head..old.len() - tail];
    let b = &new[head..new.len() - tail];
    // Comparing every pair of a very long list would take too long. Its middle
    // is then written anew.
    if a.len().saturating_mul(b.len()) <= 1_000_000 {
        let width = b.len() + 1;
        let mut best = vec![0u32; (a.len() + 1) * width];
        for i in (0..a.len()).rev() {
            for j in (0..b.len()).rev() {
                best[i * width + j] = if a[i] == b[j] {
                    best[(i + 1) * width + j + 1] + 1
                } else {
                    best[(i + 1) * width + j].max(best[i * width + j + 1])
                };
            }
        }
        let (mut i, mut j) = (0, 0);
        while i < a.len() && j < b.len() {
            if a[i] == b[j] {
                pairs.push((head + i, head + j));
                i += 1;
                j += 1;
            } else if best[(i + 1) * width + j] >= best[i * width + j + 1] {
                i += 1;
            } else {
                j += 1;
            }
        }
    }
    pairs.extend((0..tail).map(|at| (old.len() - tail + at, new.len() - tail + at)));
    pairs
}

/// Applies edits that do not overlap. Insertions at one place keep their order.
fn apply(text: &str, mut edits: Vec<Edit>) -> Option<String> {
    edits.sort_by_key(|(range, _)| (range.start, range.end));
    let mut result = String::with_capacity(text.len());
    let mut done = 0;
    for (range, new) in edits {
        result.push_str(text.get(done..range.start)?);
        result.push_str(&new);
        text.get(range.clone())?;
        done = range.end;
    }
    result.push_str(text.get(done..)?);
    Some(result)
}

fn newline_of(text: &str) -> &'static str {
    if text.contains("\r\n") { "\r\n" } else { "\n" }
}

/// The blanks that begin the line `at` is in.
fn indent_of(text: &str, at: usize) -> &str {
    let start = text[..at].rfind('\n').map_or(0, |found| found + 1);
    let line = &text[start..];
    &line[..line.len() - line.trim_start_matches([' ', '\t']).len()]
}

/// The line, counted from 1, that byte `at` is in.
fn line_of(bytes: &[u8], at: usize) -> usize {
    let before = &bytes[..at.min(bytes.len())];
    1 + before.iter().filter(|&&byte| byte == b'\n').count()
}

/// Gives each entry the comment lines directly above its key. `content` holds
/// the lines, counted from 0, that belong to a value and are no comments. Of
/// several entries on one line the first has the comment.
fn add_help(text: &str, nodes: &mut [Node], content: &HashSet<usize>) {
    let lines: Vec<&str> = text.split('\n').collect();
    let starts: Vec<usize> = std::iter::once(0)
        .chain(text.match_indices('\n').map(|(at, _)| at + 1))
        .collect();
    let mut helped = None;
    for node in nodes {
        let line = starts.partition_point(|&start| start <= node.key_at) - 1;
        if helped == Some(line) {
            continue;
        }
        helped = Some(line);
        let mut comments = Vec::new();
        for above in (0..line).rev() {
            let comment = lines[above].trim_start_matches(BOM).trim();
            if content.contains(&above) || !comment.starts_with('#') {
                break;
            }
            comments.push(comment);
        }
        comments.reverse();
        node.help = join_comments(&comments);
    }
}

/// Comment lines as one explanation.
fn join_comments(lines: &[&str]) -> Option<String> {
    let mut help = String::new();
    for line in lines {
        let words = line.trim_start_matches(['#', '!']).trim();
        if words.is_empty() {
            continue;
        }
        if !help.is_empty() {
            help.push(' ');
        }
        help.push_str(words);
        if help.len() > MAX_HELP {
            let mut end = MAX_HELP;
            while !help.is_char_boundary(end) {
                end -= 1;
            }
            help.truncate(end);
            break;
        }
    }
    (!help.is_empty()).then_some(help)
}

fn property_nodes(text: &str) -> Vec<Node> {
    Properties::parse(text.as_bytes())
        .documented()
        .into_iter()
        .map(|(key, value, comments)| Node {
            path: vec![key.to_string()],
            value: Value::Text(value.to_string()),
            help: join_comments(&comments.iter().map(|c| c.trim()).collect::<Vec<_>>()),
            key_at: 0,
            span: 0..0,
            shape: Shape::Fixed,
        })
        .collect()
}

/// What `server.properties` stores for a value.
fn property_value(value: Value) -> Result<String, &'static str> {
    match value {
        Value::Bool(value) => Ok(value.to_string()),
        Value::Int(value) => Ok(value.to_string()),
        Value::Float(text) | Value::Text(text) => Ok(text),
        Value::List(_) | Value::Complex => Err("a value of this kind cannot go here"),
    }
}

fn too_large() -> ParseError {
    ParseError {
        line: 1,
        message: "the file is larger than 5 MB".to_string(),
    }
}

/// The settings files the server has, in the order they are shown. Those behind a
/// link are not among them: `has_links`.
pub fn discover(server_dir: &Path, kind: ServerKind) -> Vec<ConfigFile> {
    let (found, _) = look_for(server_dir, kind);
    let name_of = |path: &str| path.rsplit('/').next().unwrap_or(path).to_string();
    let mut named: HashMap<String, usize> = HashMap::new();
    for (path, _) in &found {
        *named.entry(name_of(path).to_lowercase()).or_default() += 1;
    }
    found
        .into_iter()
        .map(|(path, format)| {
            let name = name_of(&path);
            let label = if named[&name.to_lowercase()] > 1 {
                path.clone()
            } else {
                name
            };
            ConfigFile {
                path,
                label,
                format,
            }
        })
        .collect()
}

/// Whether some settings files of the server are behind a link, and so neither
/// listed nor read or written: what a link leads to can belong to another server.
pub fn has_links(server_dir: &Path, kind: ServerKind) -> bool {
    look_for(server_dir, kind).1
}

/// The paths of the settings files, and whether there are more behind a link.
fn look_for(server_dir: &Path, kind: ServerKind) -> (Vec<(String, Format)>, bool) {
    use ServerKind::{Arclight, Forge, NeoForge, Paper, Purpur, Spigot};

    let linked = Cell::new(false);
    let mut found: Vec<(String, Format)> = Vec::new();
    let mut add = |path: String, format| {
        if found.iter().any(|(other, _)| *other == path) {
            return;
        }
        match reach(server_dir, &path) {
            Ok(reached) if reached.is_file() => found.push((path, format)),
            // One that leads nowhere is nothing to tell of.
            Err(Error::Link { .. }) if server_dir.join(&path).is_file() => linked.set(true),
            _ => {}
        }
    };
    let toml_files = |folder: &str| match reach(server_dir, folder) {
        Ok(reached) if reached.is_dir() => toml_files(&server_dir.join(folder)),
        Err(Error::Link { .. }) if !toml_files(&server_dir.join(folder)).is_empty() => {
            linked.set(true);
            Vec::new()
        }
        _ => Vec::new(),
    };
    add(SERVER_PROPERTIES.to_string(), Format::Properties);
    let mut yaml = |path: &str| add(path.to_string(), Format::Yaml);
    if matches!(kind, Spigot | Paper | Purpur | Arclight) {
        for path in ["bukkit.yml", "spigot.yml", "commands.yml"] {
            yaml(path);
        }
    }
    if matches!(kind, Paper | Purpur | Arclight) {
        for path in ["config/paper-global.yml", "config/paper-world-defaults.yml"] {
            yaml(path);
        }
    }
    if matches!(kind, Paper | Purpur) {
        yaml("paper.yml");
    }
    if kind == Purpur {
        yaml("purpur.yml");
    }
    if kind == Arclight {
        add("arclight.conf".to_string(), Format::Raw);
    }
    // Arclight has them where Forge or NeoForge is its loader.
    if matches!(kind, Forge | NeoForge | Arclight) {
        add("config/fml.toml".to_string(), Format::Toml);
        for name in toml_files("config") {
            if name.to_lowercase().contains("forge") {
                add(format!("config/{name}"), Format::Toml);
            }
        }
        if let Some(world) = world(server_dir) {
            let folder = format!("{world}/serverconfig");
            for name in toml_files(&folder) {
                add(format!("{folder}/{name}"), Format::Toml);
            }
        }
    }
    (found, linked.get())
}

/// The `.toml` files in a folder, sorted without regard to case.
fn toml_files(folder: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(folder) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
        .filter(|name| name.to_ascii_lowercase().ends_with(".toml"))
        .collect();
    names.sort_by_cached_key(|name| (name.to_lowercase(), name.clone()));
    names
}

/// The world folder `server.properties` names, if it is inside the server's.
pub(crate) fn world(server_dir: &Path) -> Option<String> {
    let properties = load(server_dir).ok();
    world_path(properties.as_ref().map_or("world", level_name))
}

/// The name of the world in `server.properties`, or the one the game takes.
pub(crate) fn level_name(properties: &Properties) -> &str {
    let name = properties.get("level-name");
    name.filter(|name| !name.is_empty()).unwrap_or("world")
}

/// `name` as a place below the server folder, or `None` if it would leave it.
pub(crate) fn world_path(name: &str) -> Option<String> {
    if name.starts_with(['/', '\\']) {
        return None;
    }
    let parts: Vec<&str> = name
        .split(['/', '\\'])
        .filter(|part| !matches!(*part, "" | "."))
        .collect();
    let inside = !parts.is_empty() && parts.iter().all(|part| is_file_name(part));
    inside.then(|| parts.join("/"))
}

/// Reads a settings file. A missing `server.properties` has the basic entries.
pub fn read(server_dir: &Path, f: &ConfigFile) -> Result<Document> {
    let path = server_dir.join(&f.path);
    let bytes = read_own(server_dir, &f.path)?;
    if is_server_properties(f) {
        let bytes = bytes.unwrap_or_else(|| basic_of(server_dir));
        let properties = Properties::parse(&bytes);
        return property_document(f, &properties);
    }
    let bytes = bytes.ok_or_else(|| missing(&path))?;
    Document::parse(f.format, decode(f, &bytes)?).map_err(|error| parse_failed(f, error))
}

/// Puts the changes into the file as it is now, so that what the server wrote
/// in the meantime stays. The file as it was is kept as a backup.
pub fn save(server_dir: &Path, f: &ConfigFile, changes: &[Change]) -> Result<Document> {
    if is_server_properties(f) {
        let mut values = BTreeMap::new();
        for (path, value) in changes {
            let refuse = |reason| Error::BadValue {
                key: path.join("."),
                reason,
            };
            let [key] = &path[..] else {
                return Err(refuse("there is no such entry"));
            };
            values.insert(key.clone(), property_value(value.clone()).map_err(refuse)?);
        }
        return property_document(f, &save_changes(server_dir, &values)?);
    }
    let path = server_dir.join(&f.path);
    rewrite(
        server_dir,
        &f.path,
        |before| {
            let bytes = before.ok_or_else(|| missing(&path))?;
            let mut document = Document::parse(f.format, decode(f, bytes)?)
                .map_err(|error| parse_failed(f, error))?;
            for (key, value) in changes {
                document.set(key, value.clone())?;
            }
            let after = document.text.clone().into_bytes();
            Ok((document, after))
        },
        || {},
    )
}

/// Replaces the text of a file, unless it is no longer the `original` that was
/// edited.
pub fn save_raw(
    server_dir: &Path,
    f: &ConfigFile,
    original: &str,
    edited: &str,
) -> Result<Document> {
    let document = Document::parse(f.format, edited).map_err(|error| parse_failed(f, error))?;
    let path = server_dir.join(&f.path);
    rewrite(
        server_dir,
        &f.path,
        |before| {
            let unchanged = match before {
                Some(bytes) if f.format == Format::Properties => property_text(bytes) == original,
                Some(bytes) => bytes == original.as_bytes(),
                // What was edited is what stands in for a missing file.
                None => {
                    is_server_properties(f)
                        && property_text(&load(server_dir)?.to_bytes()) == original
                }
            };
            if !unchanged {
                return Err(Error::ChangedOnDisk(path.clone()));
            }
            Ok((document.clone(), edited.as_bytes().to_vec()))
        },
        || {},
    )
}

/// What `server.properties` says of who may come in and of what an operator may
/// do.
const ACCESS: [&str; 4] = [
    "white-list",
    "enforce-whitelist",
    "online-mode",
    "op-permission-level",
];

/// Whether [`save`] with these would change what says who may come in.
pub(crate) fn changes_access(f: &ConfigFile, changes: &[Change]) -> bool {
    let is_of = |(path, _): &Change| matches!(&path[..], [key] if ACCESS.contains(&key.as_str()));
    is_server_properties(f) && changes.iter().any(is_of)
}

/// The same of [`save_raw`].
pub(crate) fn text_changes_access(f: &ConfigFile, original: &str, edited: &str) -> bool {
    if !is_server_properties(f) {
        return false;
    }
    let [before, after] = [original, edited].map(|text| Properties::parse(text.as_bytes()));
    ACCESS.iter().any(|key| before.get(key) != after.get(key))
}

fn is_server_properties(f: &ConfigFile) -> bool {
    f.format == Format::Properties && f.path == SERVER_PROPERTIES
}

/// The bytes of a `server.properties` as text: UTF-8 or else Latin-1, as the
/// server reads them.
fn property_text(bytes: &[u8]) -> String {
    match std::str::from_utf8(bytes) {
        Ok(text) => text.to_string(),
        Err(_) => bytes.iter().map(|&byte| char::from(byte)).collect(),
    }
}

fn property_document(f: &ConfigFile, properties: &Properties) -> Result<Document> {
    Document::parse(f.format, &property_text(&properties.to_bytes()))
        .map_err(|error| parse_failed(f, error))
}

/// The text of a file, which must be UTF-8.
fn decode<'a>(f: &ConfigFile, bytes: &'a [u8]) -> Result<&'a str> {
    std::str::from_utf8(bytes).map_err(|error| {
        let line = line_of(bytes, error.valid_up_to());
        parse_failed(
            f,
            ParseError {
                line,
                message: "the file is not UTF-8 text".to_string(),
            },
        )
    })
}

fn parse_failed(f: &ConfigFile, source: ParseError) -> Error {
    Error::Parse {
        file: f.path.clone(),
        source,
    }
}

fn missing(path: &Path) -> Error {
    Error::Io {
        path: path.to_path_buf(),
        source: ErrorKind::NotFound.into(),
    }
}

/// `read_file` for a file that is shown or edited: one that is a link, or behind
/// one, is refused.
pub(crate) fn read_own(dir: &Path, name: &str) -> Result<Option<Vec<u8>>> {
    match reach(dir, name) {
        Ok(_kept) => read_with(dir, name, open_plain),
        // The folder it would be in is not there either.
        Err(Error::Io { source, .. }) if source.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// `None` when the file does not exist. No more than the limit is read, so that
/// a damaged file cannot fill the memory. `name` is the file's place in `dir`. As the
/// server does, this follows links.
pub(crate) fn read_file(dir: &Path, name: &str) -> Result<Option<Vec<u8>>> {
    read_with(dir, name, |path| File::open(path))
}

fn read_with(
    dir: &Path,
    name: &str,
    open: impl FnOnce(&Path) -> io::Result<File>,
) -> Result<Option<Vec<u8>>> {
    let path = &dir.join(name);
    let failed = |source| Error::Io {
        path: path.to_path_buf(),
        source,
    };
    let file = match open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(failed(error)),
    };
    // Opened as it is, a link would read as an empty file.
    if is_link(&file.metadata().map_err(failed)?) {
        return Err(Error::Link {
            name: name.rsplit('/').next().unwrap_or(name).to_string(),
        });
    }
    let mut bytes = Vec::new();
    file.take(MAX_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(failed)?;
    if bytes.len() > MAX_BYTES {
        return Err(Error::Parse {
            file: name.to_string(),
            source: too_large(),
        });
    }
    Ok(Some(bytes))
}

/// Replaces a file with what `make` gives for its bytes as they are now, and
/// keeps what it was beside it as `<name>.bak`. Starts over when the file
/// changes meanwhile, and fails with [`Error::ChangedOnDisk`] if it does not
/// stop. Neither is written through a link: that is [`Error::Link`], and nothing is
/// written then. `before_replace` runs between reading and replacing, so that a test can
/// write to the file there.
fn rewrite<T>(
    dir: &Path,
    relative: &str,
    mut make: impl FnMut(Option<&[u8]>) -> Result<(T, Vec<u8>)>,
    before_replace: impl FnMut(),
) -> Result<T> {
    let make = |before: Option<&[u8]>| make(before).map(|(made, after)| (made, Some(after)));
    rewrite_or_leave(dir, relative, make, before_replace)
}

/// [`rewrite`] where `make` may find nothing to write: then the file is left as
/// it is, also one that is not there.
pub(crate) fn rewrite_or_leave<T>(
    dir: &Path,
    relative: &str,
    mut make: impl FnMut(Option<&[u8]>) -> Result<(T, Option<Vec<u8>>)>,
    mut before_replace: impl FnMut(),
) -> Result<T> {
    // Nothing is left half done when a holder panics, so poison is ignored.
    let _turn = SAVING.lock().unwrap_or_else(PoisonError::into_inner);
    let file = &dir.join(relative);
    let mut name = file.file_name().unwrap_or_default().to_os_string();
    name.push(".bak");
    let backup = file.with_file_name(&name);
    // Kept, so that what was checked stays the way to both.
    let _reached = match reach(dir, relative) {
        Ok(reached) => Some(reached),
        // The folder is not there, which is told as for a missing file.
        Err(Error::Io { source, .. }) if source.kind() == ErrorKind::NotFound => None,
        Err(error) => return Err(error),
    };
    if let Err(error @ Error::Link { .. }) = reach(dir, &format!("{relative}.bak")) {
        return Err(error);
    }
    for _ in 0..ATTEMPTS {
        let before = read_own(dir, relative)?;
        let (made, after) = make(before.as_deref())?;
        let Some(after) = after else {
            return Ok(made);
        };
        if before.as_ref() == Some(&after) {
            return Ok(made);
        }
        let replacement = stage(file, &after)?;
        let previous = before.as_ref().map(|bytes| stage(&backup, bytes));
        before_replace();
        // Read again before every try, also while the save waits for a program
        // that has the file open.
        let unchanged = || {
            if read_own(dir, relative)? == before {
                Ok(())
            } else {
                Err(Error::ChangedOnDisk(file.to_path_buf()))
            }
        };
        let saved = persist_unchanged(replacement, file, Expected::of(&before), unchanged)
            .map_err(|source| Error::Io {
                path: file.to_path_buf(),
                source,
            })?;
        match saved {
            Ok(()) => {}
            Err(Error::ChangedOnDisk(_)) => continue,
            Err(error) => return Err(error),
        }
        // The changes are saved by now. If the backup cannot be written, the
        // older one stays.
        let failed = match previous {
            Some(Ok(previous)) => persist(previous, &backup).err().map(|error| error.kind()),
            Some(Err(Error::Io { source, .. })) => Some(source.kind()),
            Some(Err(_)) => Some(ErrorKind::Other),
            None => None,
        };
        if let Some(kind) = failed {
            // The whole path holds the user's name, so only the file is named.
            let name = name.to_string_lossy();
            tracing::warn!(file = %name, ?kind, "cannot keep the previous file");
        }
        return Ok(made);
    }
    Err(Error::ChangedOnDisk(file.to_path_buf()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rounds_whole_numbers_with_a_trailing_point() {
        assert!(rounds("9007199254740993."));
        assert!(rounds("-9007199254740993."));
        assert!(!rounds("9007199254740992."));
        assert!(!rounds("5."));
        assert!(!rounds("9007199254740993.e0"));
    }

    #[test]
    fn file_that_keeps_changing_is_not_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("spigot.yml");
        std::fs::write(&file, "a: 1\n").unwrap();
        let mut writes = 0;
        let result = rewrite(
            dir.path(),
            "spigot.yml",
            |_| Ok(((), b"a: 2\n".to_vec())),
            || {
                writes += 1;
                std::fs::write(&file, format!("a: {writes}0\n")).unwrap();
            },
        );
        assert!(matches!(result, Err(Error::ChangedOnDisk(path)) if path == file));
        assert_eq!(writes, ATTEMPTS);
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            format!("a: {ATTEMPTS}0\n")
        );
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    /// A program has the file open, so that it cannot be replaced, and writes to
    /// it before it lets go.
    #[test]
    fn a_save_that_waits_does_not_overwrite_what_is_newer() {
        use std::os::windows::fs::OpenOptionsExt;

        use crate::store::at_save::{At, once};

        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("spigot.yml");
        std::fs::write(&file, "a: 1\n").unwrap();
        let held = std::fs::OpenOptions::new()
            .read(true)
            // Read and write, but no delete.
            .share_mode(3)
            .open(&file)
            .unwrap();
        let theirs = file.clone();
        let (_doing, done) = once(At::Blocked, &file, move || {
            std::fs::write(&theirs, "theirs: 1\n").unwrap();
            drop(held);
        });

        rewrite(
            dir.path(),
            "spigot.yml",
            |before| Ok(((), [before.unwrap_or_default(), b"mine: 1\n"].concat())),
            || {},
        )
        .unwrap();

        assert!(done.get());
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            "theirs: 1\nmine: 1\n"
        );
        let backup = std::fs::read_to_string(dir.path().join("spigot.yml.bak"));
        assert_eq!(backup.unwrap(), "theirs: 1\n");
    }

    #[test]
    fn nobody_writes_between_the_last_look_at_the_settings_and_their_replacing() {
        use crate::store::at_save::{At, once};

        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("spigot.yml");
        std::fs::write(&file, "a: 1\n").unwrap();
        let theirs = file.clone();
        let (_doing, done) = once(At::Compared, &file, move || {
            let written = std::fs::write(&theirs, "theirs: 1\n");
            assert!(written.is_err(), "it was written and is lost");
        });

        let make = |_: Option<&[u8]>| Ok(((), b"mine: 1\n".to_vec()));
        rewrite(dir.path(), "spigot.yml", make, || {}).unwrap();

        assert!(done.get());
        assert_eq!(std::fs::read(&file).unwrap(), b"mine: 1\n");
    }
}
