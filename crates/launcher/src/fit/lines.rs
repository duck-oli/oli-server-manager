//! The `options.txt` of a game folder as lines of which one is changed and every
//! other stays to the byte, with its end.

use std::io::ErrorKind;
use std::path::Path;

use mcsm_core::store::{read_up_to, write_atomic};

use super::options;
use super::record::is_link;

struct Line {
    text: Vec<u8>,
    end: &'static str,
}

pub(super) struct Lines(Vec<Line>);

/// What came of reading a file of settings.
pub(super) enum Read {
    Is(Lines),
    /// There is none, or it is none that is changed: a link, too large, torn.
    Not,
    /// It cannot be read now.
    Held,
}

pub(super) fn read(path: &Path) -> Read {
    let found = std::fs::symlink_metadata(path).and_then(|found| {
        if !found.is_file() || is_link(&found) {
            return Err(ErrorKind::InvalidData.into());
        }
        read_up_to(path, options::MAX)
    });
    match found {
        // A file that a crash of the PC has torn is full of nothing.
        Ok(bytes) if !bytes.contains(&0) => Read::Is(Lines::of(&bytes)),
        Ok(_) => Read::Not,
        Err(error) => match error.kind() {
            ErrorKind::NotFound | ErrorKind::InvalidData | ErrorKind::FileTooLarge => Read::Not,
            _ => Read::Held,
        },
    }
}

/// Writes the file whole, or not at all: `false` then. One that the user has set
/// to be only read stays.
pub(super) fn write(path: &Path, lines: &Lines) -> bool {
    let only_read = std::fs::metadata(path).is_ok_and(|found| found.permissions().readonly());
    !only_read && write_atomic(path, &lines.bytes()).is_ok()
}

impl Lines {
    pub(super) fn of(bytes: &[u8]) -> Lines {
        let lines = bytes.split_inclusive(|byte| *byte == b'\n').map(|line| {
            let (text, end) = match line {
                [text @ .., b'\r', b'\n'] => (text, "\r\n"),
                [text @ .., b'\n'] => (text, "\n"),
                text => (text, ""),
            };
            Line {
                text: text.to_vec(),
                end,
            }
        });
        Lines(lines.collect())
    }

    pub(super) fn bytes(&self) -> Vec<u8> {
        let lines = self.0.iter();
        let lines = lines.flat_map(|line| line.text.iter().copied().chain(line.end.bytes()));
        lines.collect()
    }

    /// Every line that can be read, by its key.
    pub(super) fn all(&self) -> impl Iterator<Item = (&str, &str)> {
        let lines = self.0.iter();
        lines.filter_map(|line| std::str::from_utf8(&line.text).ok()?.split_once(':'))
    }

    /// The value the game takes, which is the last one.
    pub(super) fn get(&self, key: &str) -> Option<&str> {
        let found = self.all().filter(|(it, _)| *it == key).last();
        found.map(|(_, value)| value)
    }

    fn is_of(line: &Line, key: &str) -> bool {
        line.text
            .strip_prefix(key.as_bytes())
            .is_some_and(|rest| rest.first() == Some(&b':'))
    }

    /// The end the lines of this file have.
    fn end(&self) -> &'static str {
        self.0.first().map_or("\n", |line| match line.end {
            "" => "\n",
            end => end,
        })
    }

    pub(super) fn set(&mut self, key: &str, value: &str) {
        let text = format!("{key}:{value}").into_bytes();
        let mut had = false;
        for line in self.0.iter_mut().filter(|line| Lines::is_of(line, key)) {
            line.text.clone_from(&text);
            had = true;
        }
        if had {
            return;
        }
        let end = self.end();
        // The line that had no end gets one, and the new one has none then.
        let mut new_end = end;
        if let Some(last) = self.0.last_mut().filter(|last| last.end.is_empty()) {
            last.end = end;
            new_end = "";
        }
        self.0.push(Line { text, end: new_end });
    }

    pub(super) fn remove(&mut self, key: &str) {
        self.0.retain(|line| !Lines::is_of(line, key));
    }

    pub(super) fn set_first(&mut self, key: &str, value: &str) {
        let line = Line {
            text: format!("{key}:{value}").into_bytes(),
            end: self.end(),
        };
        self.0.insert(0, line);
    }
}
