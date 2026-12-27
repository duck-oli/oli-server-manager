//! TOML, as the Forge family writes it. `toml_edit` says where each value is.

use std::collections::HashSet;
use std::ops::Range;

use toml_edit::{Document, Item as Field, TableLike};

use super::{
    BOM, Item, Kind, MAX_DEPTH, MAX_KEY, MAX_PATHS, Node, ParseError, Quote, Shape, Value,
    add_help, line_of,
};

pub(super) fn parse(text: &str) -> Result<Vec<Node>, ParseError> {
    let body = text.strip_prefix(BOM).unwrap_or(text);
    let document = Document::parse(body).map_err(|error| {
        let at = error.span().map_or(body.len(), |span| span.start);
        ParseError {
            line: line_of(body.as_bytes(), at),
            message: error.message().to_string(),
        }
    })?;
    let mut reader = Reader {
        body,
        skipped: text.len() - body.len(),
        path: Vec::new(),
        path_bytes: 0,
        nodes: Vec::new(),
        multiline: Vec::new(),
    };
    reader.table(document.as_table())?;
    let content = later_lines(text, &reader.multiline);
    let mut nodes = reader.nodes;
    // The tables of one name can be apart in the file.
    nodes.sort_by_key(|node| node.key_at);
    add_help(text, &mut nodes, &content);
    Ok(nodes)
}

struct Reader<'a> {
    body: &'a str,
    /// Bytes of the byte order mark, which the places below leave out.
    skipped: usize,
    path: Vec<String>,
    path_bytes: usize,
    nodes: Vec<Node>,
    /// Where the values over several lines are, counted as the nodes' places.
    multiline: Vec<Range<usize>>,
}

/// The lines, counted from 0, that the values go on to after their first one.
fn later_lines(text: &str, values: &[Range<usize>]) -> HashSet<usize> {
    let starts: Vec<usize> = text.match_indices('\n').map(|(at, _)| at + 1).collect();
    let line = |at: usize| starts.partition_point(|&start| start <= at);
    values
        .iter()
        .flat_map(|value| line(value.start) + 1..=line(value.end.saturating_sub(1)))
        .collect()
}

impl Reader<'_> {
    fn table(&mut self, table: &dyn TableLike) -> Result<(), ParseError> {
        for (name, field) in table.iter() {
            let key = table.key(name).and_then(|key| key.span());
            let span = field.span().or_else(|| key.clone()).unwrap_or_default();
            let key_at = key.map_or(span.start, |key| key.start);
            self.path.push(name.to_string());
            if name.len() > MAX_KEY {
                return Err(self.error(key_at, "a key is too long"));
            }
            if self.path.len() > MAX_DEPTH {
                return Err(self.error(key_at, "too many tables inside one another"));
            }
            match field {
                Field::Table(inner) if !inner.is_empty() => self.table(inner)?,
                Field::Value(toml_edit::Value::InlineTable(inner))
                    if !inner.is_empty()
                        && inner
                            .iter()
                            .all(|(_, value)| !value.is_array() && !value.is_inline_table()) =>
                {
                    self.table(inner)?
                }
                Field::Value(value) => {
                    // Its lines that start with `#` are no comments.
                    if self.written(&span).contains('\n') {
                        let place = span.start + self.skipped..span.end + self.skipped;
                        self.multiline.push(place);
                    }
                    let (value, shape) = self.leaf(value, &span);
                    self.push(key_at, span, value, shape)?;
                }
                Field::None => {}
                // An empty table, or a list of them.
                Field::Table(_) | Field::ArrayOfTables(_) => {
                    self.push(key_at, span, Value::Complex, Shape::Fixed)?;
                }
            }
            self.path.pop();
        }
        Ok(())
    }

    fn error(&self, at: usize, message: &str) -> ParseError {
        ParseError {
            line: line_of(self.body.as_bytes(), at),
            message: message.to_string(),
        }
    }

    fn push(
        &mut self,
        key_at: usize,
        span: Range<usize>,
        value: Value,
        shape: Shape,
    ) -> Result<(), ParseError> {
        self.path_bytes += self.path.iter().map(String::len).sum::<usize>();
        if self.path_bytes > MAX_PATHS {
            return Err(self.error(key_at, "there are too many entries"));
        }
        self.nodes.push(Node {
            path: self.path.clone(),
            value,
            help: None,
            key_at: key_at + self.skipped,
            span: span.start + self.skipped..span.end + self.skipped,
            shape,
        });
        Ok(())
    }

    /// A value at `span`. Places in the shape count from the start of the file.
    fn leaf(&self, value: &toml_edit::Value, span: &Range<usize>) -> (Value, Shape) {
        if let toml_edit::Value::Array(array) = value {
            let mut items = Vec::new();
            for element in array.iter() {
                let Some(span) = element.span() else { break };
                let Some((value, quote)) = self.single(element, &span) else {
                    break;
                };
                let (kind, text) = match value {
                    Value::Bool(value) => (Kind::Bool, value.to_string()),
                    // As written, so that an item that stays is found again.
                    Value::Int(_) => (Kind::Int, self.written(&span).to_string()),
                    Value::Float(written) => (Kind::Float, written),
                    Value::Text(text) => (Kind::Text, text),
                    _ => break,
                };
                items.push(Item {
                    span: span.start + self.skipped..span.end + self.skipped,
                    text,
                    kind,
                    quote,
                });
            }
            if items.len() != array.len() || self.has_comment(span, &items) {
                return (Value::Complex, Shape::Fixed);
            }
            let texts = items.iter().map(|item| item.text.clone()).collect();
            return (Value::List(texts), Shape::Bracket(items));
        }
        match self.single(value, span) {
            Some((value, quote)) => (value, Shape::Scalar { quote, flow: false }),
            None => (Value::Complex, Shape::Fixed),
        }
    }

    /// A value on one line that a form can hold.
    fn single(&self, value: &toml_edit::Value, span: &Range<usize>) -> Option<(Value, Quote)> {
        let written = self.written(span);
        let quote = if written.starts_with('\'') {
            Quote::Single
        } else {
            Quote::Double
        };
        let value = match value {
            toml_edit::Value::Boolean(value) => Value::Bool(*value.value()),
            toml_edit::Value::Integer(value) => Value::Int(*value.value()),
            toml_edit::Value::Float(_) => Value::Float(written.to_string()),
            toml_edit::Value::String(value) => Value::Text(value.value().clone()),
            _ => return None,
        };
        (!written.contains('\n')).then_some((value, quote))
    }

    fn written(&self, span: &Range<usize>) -> &str {
        self.body.get(span.clone()).unwrap_or_default()
    }

    /// Whether there is a comment between an array's brackets and items.
    fn has_comment(&self, array: &Range<usize>, items: &[Item]) -> bool {
        let mut at = array.start;
        let places = items
            .iter()
            .map(|item| (item.span.start - self.skipped, item.span.end - self.skipped));
        for (start, end) in places.chain([(array.end, array.end)]) {
            // A range that does not fit is taken to hold one.
            if self.body.get(at..start).is_none_or(|gap| gap.contains('#')) {
                return true;
            }
            at = end;
        }
        false
    }
}

/// The number as it is written where a fraction is wanted.
pub(super) fn float(written: &str) -> Option<String> {
    if !written.chars().all(|c| "0123456789.+-_eEinfa".contains(c)) {
        return None;
    }
    match written.parse().ok()? {
        toml_edit::Value::Float(_) => Some(written.to_string()),
        toml_edit::Value::Integer(_) => Some(format!("{written}.0")),
        _ => None,
    }
}

/// A value as TOML writes it.
pub(super) fn scalar(value: &Value, like: Quote) -> String {
    match value {
        Value::Bool(value) => value.to_string(),
        Value::Int(value) => value.to_string(),
        Value::Float(written) => written.clone(),
        Value::Text(text) => string(text, like),
        // Neither is written as a single value.
        Value::List(_) | Value::Complex => String::new(),
    }
}

/// Text in the quoting it had, where that can hold it.
fn string(text: &str, like: Quote) -> String {
    let literal = !text.contains('\'') && !text.chars().any(|c| c.is_control() && c != '\t');
    if like == Quote::Single && literal {
        return format!("'{text}'");
    }
    let mut quoted = String::from('"');
    for c in text.chars() {
        match c {
            '\\' => quoted.push_str("\\\\"),
            '"' => quoted.push_str("\\\""),
            '\n' => quoted.push_str("\\n"),
            '\r' => quoted.push_str("\\r"),
            '\t' => quoted.push_str("\\t"),
            c if c.is_control() => quoted.push_str(&format!("\\u{:04X}", u32::from(c))),
            c => quoted.push(c),
        }
    }
    quoted.push('"');
    quoted
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_range_that_does_not_fit_counts_as_a_comment() {
        let reader = Reader {
            body: "[1]",
            skipped: 0,
            path: Vec::new(),
            path_bytes: 0,
            nodes: Vec::new(),
            multiline: Vec::new(),
        };
        let item = |span| Item {
            span,
            text: "1".to_string(),
            kind: Kind::Int,
            quote: Quote::Double,
        };
        assert!(!reader.has_comment(&(0..3), &[item(1..2)]));
        // One that ends past the text, and one that ends before it starts.
        assert!(reader.has_comment(&(0..9), &[item(1..2)]));
        assert!(reader.has_comment(&(2..3), &[item(0..1)]));
    }
}
