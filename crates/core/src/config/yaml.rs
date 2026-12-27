//! YAML, read for the places of its values. The servers read YAML 1.1
//! (SnakeYAML), so values are typed and quoted by its rules.

use std::collections::HashSet;
use std::ops::Range;

use saphyr_parser::{Event, Parser, ScalarStyle, StrInput};

use super::{
    BOM, Item, Kind, MAX_DEPTH, MAX_KEY, MAX_PATHS, Node, ParseError, Quote, Shape, Value,
    add_help, line_of,
};

pub(super) fn parse(text: &str) -> Result<Vec<Node>, ParseError> {
    let body = text.strip_prefix(BOM).unwrap_or(text);
    let skipped = text.len() - body.len();
    let mut reader = Reader {
        text,
        offsets: body.char_indices().map(|(at, _)| skipped + at).collect(),
        events: Parser::new_from_str(body),
        peeked: None,
        depth: 0,
        path: Vec::new(),
        path_bytes: 0,
        nodes: Vec::new(),
        content: HashSet::new(),
        line: (skipped, 0),
    };
    reader.stream()?;
    add_help(text, &mut reader.nodes, &reader.content);
    Ok(reader.nodes)
}

type Read<'a> = (Event<'a>, Range<usize>);

struct Reader<'a> {
    text: &'a str,
    /// The byte each of the parser's characters starts at. The parser does
    /// not see a byte order mark.
    offsets: Vec<usize>,
    events: Parser<'a, StrInput<'a>>,
    peeked: Option<Read<'a>>,
    depth: usize,
    path: Vec<String>,
    path_bytes: usize,
    nodes: Vec<Node>,
    /// Lines that are part of a value over several lines.
    content: HashSet<usize>,
    /// A byte and the line it is in, to count on from there.
    line: (usize, usize),
}

/// What an entry's value is, and where.
struct Leaf {
    value: Value,
    span: Range<usize>,
    shape: Shape,
}

impl<'a> Reader<'a> {
    fn next(&mut self) -> Result<Read<'a>, ParseError> {
        if let Some(read) = self.peeked.take() {
            return Ok(read);
        }
        let (event, span) = match self.events.next() {
            Some(Ok(read)) => read,
            Some(Err(error)) => {
                return Err(ParseError {
                    line: error.marker().line(),
                    message: error.info().to_string(),
                });
            }
            None => return Err(self.error(self.text.len(), "the text ends too early")),
        };
        let end = self.text.len();
        let at = |index: usize| self.offsets.get(index).copied().unwrap_or(end);
        let span = at(span.start.index())..at(span.end.index());
        match event {
            Event::MappingStart(..) | Event::SequenceStart(..) => {
                self.depth += 1;
                if self.depth > MAX_DEPTH {
                    return Err(
                        self.error(span.start, "too many maps and lists inside one another")
                    );
                }
            }
            Event::MappingEnd | Event::SequenceEnd => self.depth -= 1,
            Event::Scalar(..) => self.note_lines(&span),
            _ => {}
        }
        Ok((event, span))
    }

    fn peek(&mut self) -> Result<&Read<'a>, ParseError> {
        let read = self.next()?;
        Ok(self.peeked.insert(read))
    }

    fn error(&self, at: usize, message: &str) -> ParseError {
        ParseError {
            line: line_of(self.text.as_bytes(), at),
            message: message.to_string(),
        }
    }

    /// Marks the lines a scalar over several lines goes on to.
    fn note_lines(&mut self, span: &Range<usize>) {
        let Some(written) = self.text.get(span.clone()) else {
            return;
        };
        let more = written.trim_end().matches('\n').count();
        if more == 0 {
            return;
        }
        // Values come in the order of the text, so lines are counted once.
        let (from, line) = self.line;
        let start = span.start.max(from);
        let line = line + self.text[from..start].matches('\n').count();
        self.line = (start, line);
        self.content.extend(line + 1..=line + more);
    }

    fn stream(&mut self) -> Result<(), ParseError> {
        self.next()?; // StreamStart
        if matches!(self.next()?.0, Event::StreamEnd) {
            return Ok(());
        }
        let (event, span) = self.next()?;
        match event {
            Event::MappingStart(0, None) => self.mapping(flow(self.text, &span), true)?,
            event => {
                let start = span.start;
                let leaf = self.leaf(event, span)?;
                // An empty document has no entry, and another root than a map
                // has no keys to edit by.
                if !matches!(&leaf.value, Value::Complex if leaf.span.is_empty()) {
                    self.nodes.push(Node {
                        path: Vec::new(),
                        value: Value::Complex,
                        help: None,
                        key_at: start,
                        span: leaf.span,
                        shape: Shape::Fixed,
                    });
                }
            }
        }
        self.next()?; // DocumentEnd
        match self.next()? {
            (Event::StreamEnd, _) => Ok(()),
            (_, span) => Err(self.error(span.start, "there is more than one document")),
        }
    }

    /// The entries of a map whose start has been read. When not `listing`, only
    /// its keys are checked.
    fn mapping(&mut self, in_flow: bool, listing: bool) -> Result<(), ParseError> {
        let mut seen = HashSet::new();
        loop {
            let (event, span) = self.next()?;
            let key_at = span.start;
            // The name, where the key ends, and whether it is a plain key.
            let (name, key_end, simple) = match event {
                Event::MappingEnd => return Ok(()),
                Event::Scalar(name, style, anchor, tag) => {
                    let end = match style {
                        ScalarStyle::SingleQuoted | ScalarStyle::DoubleQuoted => {
                            quoted_end(self.text, span.start)
                        }
                        _ => Some(span.start + self.written(&span).trim_end().len()),
                    };
                    let merge = style == ScalarStyle::Plain && name == "<<";
                    let simple = anchor == 0 && tag.is_none() && !merge;
                    (name.into_owned(), end, simple)
                }
                // A key that is a list, a map or an alias is shown as written.
                event => {
                    let whole = self.skip(event, span)?;
                    (self.written(&whole).trim_end().to_string(), None, false)
                }
            };
            if name.len() > MAX_KEY {
                return Err(self.error(key_at, "a key is too long"));
            }
            if !seen.insert(name.clone()) {
                return Err(self.error(key_at, "a key is there twice"));
            }
            self.path.push(name);
            let (event, span) = self.next()?;
            if !listing {
                self.skip(event, span)?;
            } else {
                let leaf = match event {
                    _ if !simple => Leaf {
                        value: Value::Complex,
                        span: self.skip(event, span)?,
                        shape: Shape::Fixed,
                    },
                    Event::MappingStart(0, None)
                        if !matches!(self.peek()?.0, Event::MappingEnd) =>
                    {
                        self.mapping(in_flow || flow(self.text, &span), true)?;
                        self.path.pop();
                        continue;
                    }
                    event => {
                        let mut leaf = self.leaf(event, span)?;
                        match &mut leaf.shape {
                            Shape::Scalar { flow, .. } => *flow = in_flow,
                            Shape::Dashes { colon, .. } => {
                                match key_end.and_then(|end| colon_after(self.text, end)) {
                                    Some(found) => *colon = found,
                                    None => leaf.shape = Shape::Fixed,
                                }
                            }
                            _ => {}
                        }
                        if matches!(leaf.shape, Shape::Fixed) {
                            leaf.value = Value::Complex;
                        }
                        leaf
                    }
                };
                self.push(key_at, leaf)?;
            }
            self.path.pop();
        }
    }

    fn push(&mut self, key_at: usize, leaf: Leaf) -> Result<(), ParseError> {
        self.path_bytes += self.path.iter().map(String::len).sum::<usize>();
        if self.path_bytes > MAX_PATHS {
            return Err(self.error(key_at, "there are too many entries"));
        }
        self.nodes.push(Node {
            path: self.path.clone(),
            value: leaf.value,
            help: None,
            key_at,
            span: leaf.span,
            shape: leaf.shape,
        });
        Ok(())
    }

    fn written(&self, span: &Range<usize>) -> &'a str {
        self.text.get(span.clone()).unwrap_or_default()
    }

    /// Reads past the value that `event` starts, and returns where it is.
    fn skip(&mut self, event: Event<'a>, span: Range<usize>) -> Result<Range<usize>, ParseError> {
        match event {
            Event::MappingStart(..) => self.mapping(false, false)?,
            Event::SequenceStart(..) => loop {
                let (event, item) = self.next()?;
                if matches!(event, Event::SequenceEnd) {
                    return Ok(span.start..item.end);
                }
                self.skip(event, item)?;
            },
            _ => return Ok(span),
        }
        // A map was read to its end, which the parser has just passed.
        let end = self.peek()?.1.start.max(span.end);
        Ok(span.start..end)
    }

    fn leaf(&mut self, event: Event<'a>, span: Range<usize>) -> Result<Leaf, ParseError> {
        let fixed = |span| Leaf {
            value: Value::Complex,
            span,
            shape: Shape::Fixed,
        };
        Ok(match event {
            Event::Scalar(value, style, 0, None) => match self.scalar(&value, style, &span) {
                Some((value, kept, quote)) => Leaf {
                    value,
                    span: kept,
                    shape: Shape::Scalar { quote, flow: false },
                },
                None => fixed(span),
            },
            Event::SequenceStart(0, None) => self.sequence(span)?,
            event => fixed(self.skip(event, span)?),
        })
    }

    /// A scalar on one line, with the bytes that write it. `None` for one that
    /// a form cannot hold.
    fn scalar(
        &self,
        value: &str,
        style: ScalarStyle,
        span: &Range<usize>,
    ) -> Option<(Value, Range<usize>, Quote)> {
        let (value, end, quote) = match style {
            ScalarStyle::Plain => {
                let written = self.written(span).trim_end();
                if written != value {
                    return None;
                }
                (resolve(value), span.start + written.len(), Quote::Plain)
            }
            ScalarStyle::SingleQuoted | ScalarStyle::DoubleQuoted => {
                let quote = if style == ScalarStyle::SingleQuoted {
                    Quote::Single
                } else {
                    Quote::Double
                };
                let end = quoted_end(self.text, span.start)?;
                (Value::Text(value.to_string()), end, quote)
            }
            _ => return None,
        };
        let written = self.text.get(span.start..end)?;
        let one_line = !written.contains(['\n', '\r']);
        (one_line && value != Value::Complex).then_some((value, span.start..end, quote))
    }

    /// A list whose start has been read. Its colon is filled in by the caller.
    fn sequence(&mut self, start: Range<usize>) -> Result<Leaf, ParseError> {
        let brackets = self.written(&start).starts_with('[');
        let mut items = Vec::new();
        let mut plain = true;
        let end = loop {
            let (event, span) = self.next()?;
            match event {
                Event::SequenceEnd => break span.start,
                Event::Scalar(value, style, 0, None) => match self.scalar(&value, style, &span) {
                    Some((resolved, span, quote)) => {
                        let kind = match resolved {
                            Value::Bool(_) => Kind::Bool,
                            Value::Int(_) => Kind::Int,
                            Value::Float(_) => Kind::Float,
                            _ => Kind::Text,
                        };
                        items.push(Item {
                            span,
                            text: value.into_owned(),
                            kind,
                            quote,
                        });
                    }
                    None => plain = false,
                },
                event => {
                    plain = false;
                    self.skip(event, span)?;
                }
            }
        };
        let (span, shape) = if brackets {
            // The end is at the closing bracket.
            let span = start.start..end + 1;
            let shape = if plain && !has_comment(self.text, &span, &items) {
                Shape::Bracket(items.clone())
            } else {
                Shape::Fixed
            };
            (span, shape)
        } else if plain && items.iter().all(|item| on_its_own_line(self.text, item)) {
            let first = items.first().map_or(start.start, |item| item.span.start);
            let last = items.last().map_or(end, |item| item.span.end);
            let shape = Shape::Dashes {
                items: items.clone(),
                colon: 0,
            };
            (first..last, shape)
        } else {
            (start.start..end.max(start.end), Shape::Fixed)
        };
        let value = Value::List(items.into_iter().map(|item| item.text).collect());
        Ok(Leaf { value, span, shape })
    }
}

/// Whether the collection that starts here is written in braces or brackets.
fn flow(text: &str, start: &Range<usize>) -> bool {
    text.get(start.clone())
        .is_some_and(|written| written.starts_with(['{', '[']))
}

/// The byte after the quote that closes the one at `start`.
fn quoted_end(text: &str, start: usize) -> Option<usize> {
    let mut chars = text.get(start..)?.char_indices();
    let (_, quote) = chars.next()?;
    if !matches!(quote, '\'' | '"') {
        return None;
    }
    while let Some((at, c)) = chars.next() {
        if quote == '"' && c == '\\' {
            chars.next();
        } else if c == quote {
            // Two single quotes are one in the text.
            if quote == '\'' && text[start + at + 1..].starts_with('\'') {
                chars.next();
            } else {
                return Some(start + at + 1);
            }
        }
    }
    None
}

/// The place of the colon that follows a key ending at `end`.
fn colon_after(text: &str, end: usize) -> Option<usize> {
    let rest = text.get(end..)?;
    let blanks = rest.len() - rest.trim_start_matches([' ', '\t']).len();
    rest[blanks..].starts_with(':').then_some(end + blanks)
}

/// Whether there is a comment between a list's brackets and items.
fn has_comment(text: &str, span: &Range<usize>, items: &[Item]) -> bool {
    let mut at = span.start;
    let starts = items.iter().map(|item| (item.span.start, item.span.end));
    for (start, end) in starts.chain([(span.end, span.end)]) {
        if text.get(at..start).is_none_or(|gap| gap.contains('#')) {
            return true;
        }
        at = end;
    }
    false
}

/// Whether the item is alone on a line with its dash.
fn on_its_own_line(text: &str, item: &Item) -> bool {
    let (Some(before), Some(after)) = (text.get(..item.span.start), text.get(item.span.end..))
    else {
        return false;
    };
    let before = &before[before.rfind('\n').map_or(0, |at| at + 1)..];
    let dash = before.trim_start_matches([' ', '\t']);
    let after = after.split('\n').next().unwrap_or_default().trim();
    dash.len() > 1
        && dash.starts_with('-')
        && dash[1..].trim_matches([' ', '\t']).is_empty()
        && (after.is_empty() || after.starts_with('#'))
}

/// What a value without quotes means. `Complex` for what a form cannot hold.
fn resolve(text: &str) -> Value {
    match text {
        "" | "~" | "null" | "Null" | "NULL" | "<<" | "=" => Value::Complex,
        "true" | "True" | "TRUE" | "yes" | "Yes" | "YES" | "on" | "On" | "ON" => Value::Bool(true),
        "false" | "False" | "FALSE" | "no" | "No" | "NO" | "off" | "Off" | "OFF" => {
            Value::Bool(false)
        }
        _ if is_whole(text) => text.parse().map_or(Value::Complex, Value::Int),
        _ if is_fraction(text) => Value::Float(text.to_string()),
        _ if is_other_number(text) || is_date(text) => Value::Complex,
        _ => Value::Text(text.to_string()),
    }
}

fn unsigned(text: &str) -> &str {
    text.strip_prefix(['+', '-']).unwrap_or(text)
}

fn digits(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit())
}

/// A whole number in the usual writing.
fn is_whole(text: &str) -> bool {
    let text = unsigned(text);
    digits(text) && (text.len() == 1 || !text.starts_with('0'))
}

/// A number with a point, an exponent, or neither finite.
fn is_fraction(text: &str) -> bool {
    if matches!(text, ".nan" | ".NaN" | ".NAN") {
        return true;
    }
    let text = unsigned(text);
    if matches!(text, ".inf" | ".Inf" | ".INF") {
        return true;
    }
    let (number, exponent) = match text.split_once(['e', 'E']) {
        Some((number, exponent)) => (number, Some(exponent)),
        None => (text, None),
    };
    if !exponent.is_none_or(|exponent| digits(unsigned(exponent))) {
        return false;
    }
    match number.split_once('.') {
        Some((whole, part)) => {
            (digits(whole) || whole.is_empty())
                && (digits(part) || part.is_empty())
                && !(whole.is_empty() && part.is_empty())
        }
        None => exponent.is_some() && digits(number),
    }
}

/// The other ways YAML 1.1 writes numbers: in other bases, with underscores,
/// with a leading zero, and in sixties.
fn is_other_number(text: &str) -> bool {
    let text = unsigned(text);
    for (prefix, base) in [("0x", 16), ("0X", 16), ("0o", 8), ("0b", 2)] {
        if let Some(rest) = text.strip_prefix(prefix) {
            return !rest.is_empty() && rest.chars().all(|c| c == '_' || c.is_digit(base));
        }
    }
    if !text.starts_with(|c: char| c == '.' || c.is_ascii_digit()) {
        return false;
    }
    let plain = text.replace('_', "");
    if digits(&plain) || is_fraction(&plain) {
        return true;
    }
    let mut parts = plain.split(':');
    let first = parts.next().is_some_and(digits);
    let rest: Vec<&str> = parts.collect();
    let Some((last, middle)) = rest.split_last() else {
        return false;
    };
    let sixties = |part: &str| digits(part) && part.len() <= 2;
    let (last, part) = last.split_once('.').unwrap_or((last, ""));
    first
        && middle.iter().all(|part| sixties(part))
        && sixties(last)
        && (part.is_empty() || digits(part))
}

/// A date, with or without a time.
fn is_date(text: &str) -> bool {
    let mut parts = text.splitn(3, '-');
    let (Some(year), Some(month), Some(rest)) = (parts.next(), parts.next(), parts.next()) else {
        return false;
    };
    let day = rest.split(['T', 't', ' ', '\t']).next().unwrap_or_default();
    year.len() == 4
        && digits(year)
        && month.len() <= 2
        && digits(month)
        && day.len() <= 2
        && digits(day)
}

/// The number as it is written where a fraction is wanted.
pub(super) fn float(written: &str) -> Option<String> {
    if is_whole(written) {
        return Some(format!("{written}.0"));
    }
    if !is_fraction(written) {
        return None;
    }
    let Some(at) = written.find(['e', 'E']) else {
        return Some(written.to_string());
    };
    // Every reader of YAML 1.1 takes an exponent with a point and a sign.
    let (number, exponent) = written.split_at(at);
    let point = if number.contains('.') { "" } else { ".0" };
    let (e, power) = exponent.split_at(1);
    let sign = if power.starts_with(['+', '-']) {
        ""
    } else {
        "+"
    };
    Some(format!("{number}{point}{e}{sign}{power}"))
}

/// A value as written in place of `old`.
pub(super) fn scalar(value: &Value, like: Quote, flow: bool, old: &str) -> String {
    match value {
        Value::Bool(value) => switch(*value, old),
        Value::Int(value) => value.to_string(),
        Value::Float(written) => written.clone(),
        Value::Text(text) => string(text, like, flow),
        // Neither is written as a single value.
        Value::List(_) | Value::Complex => String::new(),
    }
}

/// `true` or `false` in the words and capitals of the switch it replaces.
fn switch(value: bool, old: &str) -> String {
    let pairs = [("true", "false"), ("yes", "no"), ("on", "off")];
    let found = pairs
        .into_iter()
        .find(|(on, off)| old.eq_ignore_ascii_case(on) || old.eq_ignore_ascii_case(off));
    // Another value's capitals are no guide.
    let Some((on, off)) = found else {
        return value.to_string();
    };
    let word = if value { on } else { off };
    let mut letters = old.chars();
    match (letters.next(), letters.next()) {
        (Some(first), Some(second)) if first.is_uppercase() && second.is_uppercase() => {
            word.to_uppercase()
        }
        (Some(first), _) if first.is_uppercase() => {
            format!("{}{}", word[..1].to_uppercase(), &word[1..])
        }
        _ => word.to_string(),
    }
}

/// Text in the quoting it had, where that can hold it.
fn string(text: &str, like: Quote, flow: bool) -> String {
    let one_line = !text.chars().any(needs_escape);
    match like {
        Quote::Plain if one_line && reads_plain(text, flow) => text.to_string(),
        Quote::Plain | Quote::Single if one_line => format!("'{}'", text.replace('\'', "''")),
        _ => double_quoted(text),
    }
}

/// Characters that only an escape writes on one line, or that YAML does not
/// allow in a file.
fn needs_escape(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{2028}' | '\u{2029}' | '\u{FEFF}' | '\u{FFFE}' | '\u{FFFF}'
        )
}

/// Whether text without quotes is read back as the same text.
fn reads_plain(text: &str, flow: bool) -> bool {
    let indicator = text.starts_with([
        '?', ':', ',', '[', ']', '{', '}', '#', '&', '*', '!', '|', '>', '\'', '"', '%', '@', '`',
    ]);
    !text.starts_with(char::is_whitespace)
        && !text.ends_with(char::is_whitespace)
        && !indicator
        && text != "-"
        && !text.starts_with("- ")
        && !text.starts_with("---")
        && !text.starts_with("...")
        && !text.contains(": ")
        && !text.ends_with(':')
        && !text.contains(" #")
        && !(flow && text.contains([',', '[', ']', '{', '}', ':']))
        // YAML 1.1 reads these as true and false too.
        && !matches!(text, "y" | "Y" | "n" | "N")
        && matches!(resolve(text), Value::Text(_))
}

fn double_quoted(text: &str) -> String {
    let mut quoted = String::from('"');
    for c in text.chars() {
        match c {
            '\\' => quoted.push_str("\\\\"),
            '"' => quoted.push_str("\\\""),
            '\n' => quoted.push_str("\\n"),
            '\r' => quoted.push_str("\\r"),
            '\t' => quoted.push_str("\\t"),
            c if needs_escape(c) => quoted.push_str(&format!("\\u{:04X}", u32::from(c))),
            c => quoted.push(c),
        }
    }
    quoted.push('"');
    quoted
}
