//! `server.properties`, edited without disturbing what was not changed.
//!
//! The file is read the way Java's `Properties` reads it, which is what the
//! server does. Each entry keeps its original bytes until its value changes.

use std::collections::{BTreeMap, HashSet};
use std::io::ErrorKind;
use std::path::Path;

use crate::store::write_atomic;
use crate::{Error, Result};

const FILE: &str = "server.properties";
const BACKUP: &str = "server.properties.bak";
const BOM: &[u8] = b"\xEF\xBB\xBF";
/// What a server without the file is shown, and starts from.
const DEFAULTS: &[u8] = b"server-port=25565\r\n\
motd=A Minecraft Server\r\n\
max-players=20\r\n\
difficulty=easy\r\n\
gamemode=survival\r\n\
view-distance=10\r\n\
white-list=false\r\n\
online-mode=true\r\n";

/// A `server.properties` file.
#[derive(Debug, Clone)]
pub struct Properties {
    lines: Vec<Line>,
}

/// One entry, comment or blank line. An entry continued with a backslash
/// spans several lines of the file.
#[derive(Debug, Clone)]
struct Line {
    /// The bytes as they are in the file, line endings included.
    raw: Vec<u8>,
    /// `None` for comments and blank lines.
    entry: Option<Entry>,
}

#[derive(Debug, Clone)]
struct Entry {
    key: String,
    value: String,
    /// Where the value begins in the line's bytes.
    value_start: usize,
    /// The key stands alone, so a value needs a `=` before it.
    bare: bool,
}

impl Properties {
    pub fn parse(bytes: &[u8]) -> Properties {
        // The server reads the whole file as UTF-8, or else as Latin-1.
        let utf8 = std::str::from_utf8(bytes).is_ok();
        let mut lines = Vec::new();
        let mut start = 0;
        while start < bytes.len() {
            let line = read_line(&bytes[start..], start == 0, utf8);
            start += line.raw.len();
            lines.push(line);
        }
        Properties { lines }
    }

    /// The value the server would use: the last one for this key.
    pub fn get(&self, key: &str) -> Option<&str> {
        self.entries()
            .rfind(|entry| entry.key == key)
            .map(|entry| entry.value.as_str())
    }

    /// Every key once, in the order of the file.
    pub fn keys(&self) -> impl Iterator<Item = &str> {
        let mut seen = HashSet::new();
        self.entries()
            .map(|entry| entry.key.as_str())
            .filter(move |key| seen.insert(*key))
    }

    /// Changes one value. A new key is added at the end.
    pub fn set(&mut self, key: &str, value: &str) {
        if self.get(key) == Some(value) {
            return;
        }
        let found = self
            .lines
            .iter()
            .rposition(|line| line.entry.as_ref().is_some_and(|entry| entry.key == key));
        match found {
            Some(index) => self.lines[index].replace_value(value),
            None => self.append(key, value),
        }
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        self.lines
            .iter()
            .flat_map(|line| line.raw.iter().copied())
            .collect()
    }

    fn entries(&self) -> impl DoubleEndedIterator<Item = &Entry> {
        self.lines.iter().filter_map(|line| line.entry.as_ref())
    }

    fn append(&mut self, key: &str, value: &str) {
        let ending = self
            .lines
            .iter()
            .map(|line| ending_of(&line.raw))
            .find(|ending| !ending.is_empty())
            .unwrap_or(b"\r\n")
            .to_vec();
        if let Some(last) = self.lines.last_mut() {
            if ending_of(&last.raw).is_empty() {
                last.raw.extend_from_slice(&ending);
            }
            // A blank line stops a trailing backslash from taking in the new one.
            let text = &last.raw[..last.raw.len() - ending_of(&last.raw).len()];
            if last.entry.is_some() && continues(text) {
                self.lines.push(Line {
                    raw: ending.clone(),
                    entry: None,
                });
            }
        }
        let mut raw = escape(key, true).into_bytes();
        raw.push(b'=');
        let value_start = raw.len();
        raw.extend_from_slice(escape(value, false).as_bytes());
        raw.extend_from_slice(&ending);
        self.lines.push(Line {
            raw,
            entry: Some(Entry {
                key: key.to_string(),
                value: value.to_string(),
                value_start,
                bare: false,
            }),
        });
    }
}

impl Line {
    /// Writes the line again, keeping what comes before the value.
    fn replace_value(&mut self, value: &str) {
        let Some(entry) = &mut self.entry else {
            return;
        };
        // The server would take a byte order mark as part of the key.
        let skip = if self.raw.starts_with(BOM) {
            BOM.len()
        } else {
            0
        };
        let mut raw = self.raw[skip..entry.value_start].to_vec();
        if entry.bare {
            raw.push(b'=');
        }
        entry.value_start = raw.len();
        entry.value = value.to_string();
        entry.bare = false;
        raw.extend_from_slice(escape(value, false).as_bytes());
        raw.extend_from_slice(ending_of(&self.raw));
        self.raw = raw;
    }
}

/// Reads the comment, blank line or entry at the start of `bytes`.
fn read_line(bytes: &[u8], first: bool, utf8: bool) -> Line {
    let mut at = if first && bytes.starts_with(BOM) {
        BOM.len()
    } else {
        0
    };
    // The entry with its continuations joined, and where each byte came from.
    let mut logical = Vec::new();
    let mut offsets = Vec::new();
    let mut continued = false;
    let end = loop {
        let rest = &bytes[at..];
        let length = rest
            .iter()
            .position(|&byte| byte == b'\n' || byte == b'\r')
            .unwrap_or(rest.len());
        let text = &rest[..length];
        let next = at
            + length
            + match &rest[length..] {
                [b'\r', b'\n', ..] => 2,
                [] => 0,
                _ => 1,
            };
        let indent = text.iter().take_while(|&&byte| is_blank(byte)).count();
        // Comments never continue, and a continuation is never a comment.
        if !continued && matches!(text.get(indent), None | Some(b'#' | b'!')) {
            break next;
        }
        continued = continues(text);
        let kept = length - usize::from(continued);
        logical.extend_from_slice(&text[indent.min(kept)..kept]);
        offsets.extend(at + indent.min(kept)..at + kept);
        at = next;
        if !continued || at == bytes.len() {
            break at;
        }
    };
    Line {
        raw: bytes[..end].to_vec(),
        entry: read_entry(&logical, &offsets, utf8),
    }
}

/// Splits a joined line into key and value.
fn read_entry(logical: &[u8], offsets: &[usize], utf8: bool) -> Option<Entry> {
    let last = *offsets.last()?;
    let mut escaped = false;
    let key_end = logical.iter().position(|&byte| {
        let ends = !escaped && (byte == b'=' || byte == b':' || is_blank(byte));
        escaped = !escaped && byte == b'\\';
        ends
    });
    let bare = key_end.is_none();
    let key_end = key_end.unwrap_or(logical.len());
    let skip_blanks = |from: usize| {
        from + logical[from..]
            .iter()
            .take_while(|&&byte| is_blank(byte))
            .count()
    };
    let mut value_at = skip_blanks(key_end);
    if matches!(logical.get(value_at), Some(b'=' | b':')) {
        value_at = skip_blanks(value_at + 1);
    }
    Some(Entry {
        key: unescape(&logical[..key_end], utf8),
        value: unescape(&logical[value_at..], utf8),
        value_start: offsets.get(value_at).copied().unwrap_or(last + 1),
        bare,
    })
}

fn is_blank(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\x0c')
}

/// Whether a line ends in a backslash that is not itself escaped.
fn continues(text: &[u8]) -> bool {
    text.iter().rev().take_while(|&&byte| byte == b'\\').count() % 2 == 1
}

fn ending_of(raw: &[u8]) -> &[u8] {
    let length = match raw {
        [.., b'\r', b'\n'] => 2,
        [.., b'\r' | b'\n'] => 1,
        _ => 0,
    };
    &raw[raw.len() - length..]
}

fn unescape(bytes: &[u8], utf8: bool) -> String {
    let text: String = if utf8 {
        String::from_utf8_lossy(bytes).into_owned()
    } else {
        bytes.iter().map(|&byte| char::from(byte)).collect()
    };
    // `\uXXXX` is a UTF-16 unit, so characters are collected as units.
    let mut units = Vec::new();
    let mut chars = text.chars();
    while let Some(mut c) = chars.next() {
        if c == '\\' {
            let Some(escaped) = chars.next() else { break };
            c = match escaped {
                't' => '\t',
                'n' => '\n',
                'r' => '\r',
                'f' => '\x0c',
                'u' => {
                    let hex = chars.as_str().get(..4);
                    if let Some(unit) = hex.and_then(|hex| u16::from_str_radix(hex, 16).ok()) {
                        units.push(unit);
                        chars.nth(3);
                        continue;
                    }
                    'u'
                }
                other => other,
            };
        }
        units.extend_from_slice(c.encode_utf16(&mut [0; 2]));
    }
    String::from_utf16_lossy(&units)
}

/// Escapes as Java's `Properties.store` does, leaving only ASCII, which every
/// version of the server reads the same way.
fn escape(text: &str, is_key: bool) -> String {
    let mut escaped = String::new();
    for (index, unit) in text.encode_utf16().enumerate() {
        match u8::try_from(unit).map(char::from) {
            Ok(c @ ('\\' | '=' | ':' | '#' | '!')) => escaped.extend(['\\', c]),
            Ok('\t') => escaped.push_str("\\t"),
            Ok('\n') => escaped.push_str("\\n"),
            Ok('\r') => escaped.push_str("\\r"),
            Ok('\x0c') => escaped.push_str("\\f"),
            Ok(' ') if is_key || index == 0 => escaped.push_str("\\ "),
            Ok(c @ ' '..='~') => escaped.push(c),
            _ => escaped.push_str(&format!("\\u{unit:04X}")),
        }
    }
    escaped
}

/// `None` when the file does not exist.
fn read(path: &Path) -> Result<Option<Vec<u8>>> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(source) => Err(Error::Io {
            path: path.to_path_buf(),
            source,
        }),
    }
}

/// Reads a server's settings. Without a file this is the basic entries.
pub fn load(server_dir: &Path) -> Result<Properties> {
    let bytes = read(&server_dir.join(FILE))?;
    Ok(Properties::parse(bytes.as_deref().unwrap_or(DEFAULTS)))
}

/// Puts the user's changes into the file as it is now, so that what the server
/// wrote in the meantime stays. The file as it was is kept as a backup.
pub fn save_changes(server_dir: &Path, changes: &BTreeMap<String, String>) -> Result<Properties> {
    let file = server_dir.join(FILE);
    let before = read(&file)?;
    let mut properties = Properties::parse(before.as_deref().unwrap_or(DEFAULTS));
    for (key, value) in changes {
        properties.set(key, value);
    }
    let after = properties.to_bytes();
    if before.as_ref() != Some(&after) {
        if let Some(before) = &before {
            write_atomic(&server_dir.join(BACKUP), before)?;
        }
        write_atomic(&file, &after)?;
    }
    Ok(properties)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn changes(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(key, value)| (key.to_string(), value.to_string()))
            .collect()
    }

    #[test]
    fn untouched_file_is_byte_identical() {
        let src = b"#Minecraft server properties\r\n#Fri Dec 26 2026\r\nmotd=A\\u0020b\r\n  custom.key : x=y\r\n\r\nlast=1";
        assert_eq!(Properties::parse(src).to_bytes(), src);
    }

    #[test]
    fn korean_is_written_as_escapes_and_read_back() {
        let mut p = Properties::parse(b"motd=old\nx=1\n");
        p.set("motd", "안녕 §a마을");
        assert_eq!(
            p.to_bytes(),
            b"motd=\\uC548\\uB155 \\u00A7a\\uB9C8\\uC744\nx=1\n"
        );
        assert_eq!(
            Properties::parse(&p.to_bytes()).get("motd"),
            Some("안녕 §a마을")
        );
    }

    #[test]
    fn reads_separators_escapes_and_comments() {
        let p = Properties::parse(
            b"  # motd=no\n! x=no\n\ta : 1\nb 2\nc\nd\\=e\\ f=g\\th\\\\\nurl=https\\://x\ne=\\uD83D\\uDE00\n",
        );
        assert_eq!(p.get("a"), Some("1"));
        assert_eq!(p.get("b"), Some("2"));
        assert_eq!(p.get("c"), Some(""));
        assert_eq!(p.get("d=e f"), Some("g\th\\"));
        assert_eq!(p.get("url"), Some("https://x"));
        assert_eq!(p.get("e"), Some("😀"));
        assert_eq!(p.get("motd"), None);
        assert_eq!(p.get("x"), None);
        assert_eq!(
            p.keys().collect::<Vec<_>>(),
            ["a", "b", "c", "d=e f", "url", "e"]
        );
    }

    #[test]
    fn continued_lines_are_one_entry() {
        let src = b"# c\\\nmotd=one \\\r\n    two\nx=1\n";
        let mut p = Properties::parse(src);
        assert_eq!(p.to_bytes(), src);
        assert_eq!(p.get("motd"), Some("one two"));
        assert_eq!(p.keys().collect::<Vec<_>>(), ["motd", "x"]);
        p.set("motd", "three");
        assert_eq!(p.to_bytes(), b"# c\\\nmotd=three\nx=1\n");
    }

    #[test]
    fn changed_line_keeps_its_key_and_separator() {
        let mut p = Properties::parse(b"  custom.key : x\r\nb 2\r\nc\r\nd=\r\n");
        p.set("custom.key", "new");
        p.set("b", "=3");
        p.set("c", "4");
        p.set("d", " 5");
        assert_eq!(
            p.to_bytes(),
            b"  custom.key : new\r\nb \\=3\r\nc=4\r\nd=\\ 5\r\n"
        );
    }

    #[test]
    fn setting_the_same_value_keeps_the_bytes() {
        let src = b"level-type=minecraft\\:normal\nmotd=A\\u0020b\n";
        let mut p = Properties::parse(src);
        p.set("level-type", "minecraft:normal");
        p.set("motd", "A b");
        assert_eq!(p.to_bytes(), src);
    }

    #[test]
    fn awkward_values_are_read_back_as_written() {
        for value in [
            "",
            " lead",
            "  ",
            "trail ",
            "a\\",
            "a=b:c#d!e",
            "#x",
            "=",
            "line\nbreak\r\n\ttab\u{c}",
            "😀 한글",
        ] {
            let mut p = Properties::parse(b"k=old\nnext=1\n");
            p.set("k", value);
            p.set("added key=:", value);
            let again = Properties::parse(&p.to_bytes());
            assert_eq!(again.get("k"), Some(value), "{value:?}");
            assert_eq!(again.get("added key=:"), Some(value), "{value:?}");
            assert_eq!(again.get("next"), Some("1"), "{value:?}");
            assert!(p.to_bytes().is_ascii());
        }
    }

    #[test]
    fn new_key_goes_on_its_own_line() {
        for (src, expected) in [
            (&b""[..], &b"k=v\r\n"[..]),
            (b"a=1", b"a=1\r\nk=v\r\n"),
            (b"a=1\n", b"a=1\nk=v\n"),
            (b"#c\\", b"#c\\\r\nk=v\r\n"),
            // A backslash at the end would swallow the new line.
            (b"a=1\\", b"a=1\\\r\n\r\nk=v\r\n"),
            (b"a=1\\\n", b"a=1\\\n\nk=v\n"),
        ] {
            let mut p = Properties::parse(src);
            p.set("k", "v");
            assert_eq!(p.to_bytes(), expected, "{src:?}");
            assert_eq!(Properties::parse(&p.to_bytes()).get("k"), Some("v"));
        }
    }

    #[test]
    fn last_of_a_repeated_key_counts() {
        let mut p = Properties::parse(b"a=1\nb=0\na=2\n");
        assert_eq!(p.get("a"), Some("2"));
        assert_eq!(p.keys().collect::<Vec<_>>(), ["a", "b"]);
        p.set("a", "3");
        assert_eq!(p.to_bytes(), b"a=1\nb=0\na=3\n");
    }

    #[test]
    fn byte_order_mark_is_not_part_of_the_first_key() {
        let src = b"\xEF\xBB\xBFmotd=a\nx=1\n";
        let mut p = Properties::parse(src);
        assert_eq!(p.get("motd"), Some("a"));
        assert_eq!(p.to_bytes(), src);
        // The server would not read a line that starts with the mark.
        p.set("motd", "b");
        assert_eq!(p.to_bytes(), b"motd=b\nx=1\n");
    }

    #[test]
    fn reads_utf8_and_latin1() {
        let utf8 = Properties::parse("motd=안녕\n".as_bytes());
        assert_eq!(utf8.get("motd"), Some("안녕"));
        let latin1 = Properties::parse(b"motd=\xA7a\n");
        assert_eq!(latin1.get("motd"), Some("§a"));
    }

    #[test]
    fn missing_file_gets_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let p = load(dir.path()).unwrap();
        let mut got: Vec<(&str, &str)> = p.keys().map(|k| (k, p.get(k).unwrap())).collect();
        got.sort();
        assert_eq!(
            got,
            [
                ("difficulty", "easy"),
                ("gamemode", "survival"),
                ("max-players", "20"),
                ("motd", "A Minecraft Server"),
                ("online-mode", "true"),
                ("server-port", "25565"),
                ("view-distance", "10"),
                ("white-list", "false"),
            ]
        );
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn unreadable_file_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("server.properties")).unwrap();
        assert!(matches!(load(dir.path()), Err(crate::Error::Io { .. })));
    }

    #[test]
    fn save_merges_with_server_edits() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("server.properties");
        std::fs::write(&file, b"motd=old\nview-distance=10\n").unwrap();
        load(dir.path()).unwrap();
        std::fs::write(&file, b"#by the server\nmotd=old\nview-distance=12\n").unwrap();
        let saved = save_changes(dir.path(), &changes(&[("motd", "new")])).unwrap();
        assert_eq!(saved.get("view-distance"), Some("12"));
        assert_eq!(saved.get("motd"), Some("new"));
        assert_eq!(
            std::fs::read(&file).unwrap(),
            b"#by the server\nmotd=new\nview-distance=12\n"
        );
    }

    #[test]
    fn save_keeps_one_backup() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("server.properties");
        let backup = dir.path().join("server.properties.bak");
        std::fs::write(&file, b"motd=first\n").unwrap();
        save_changes(dir.path(), &changes(&[("motd", "second")])).unwrap();
        assert_eq!(std::fs::read(&backup).unwrap(), b"motd=first\n");
        save_changes(dir.path(), &changes(&[("motd", "third")])).unwrap();
        assert_eq!(std::fs::read(&backup).unwrap(), b"motd=second\n");
        // A save that changes nothing keeps the last real backup.
        save_changes(dir.path(), &changes(&[("motd", "third")])).unwrap();
        assert_eq!(std::fs::read(&backup).unwrap(), b"motd=second\n");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 2);
    }

    #[test]
    fn save_creates_a_missing_file() {
        let dir = tempfile::tempdir().unwrap();
        save_changes(dir.path(), &changes(&[("server-port", "25570")])).unwrap();
        let p = load(dir.path()).unwrap();
        assert_eq!(p.get("server-port"), Some("25570"));
        assert_eq!(p.get("motd"), Some("A Minecraft Server"));
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }
}
