//! The lines a program prints, out of the bytes that come from it.

use windows_sys::Win32::Globalization::{CP_ACP, MultiByteToWideChar};

/// Cuts what one stream brings into lines. Empty ones are left out.
pub(crate) struct Lines {
    line: Vec<u8>,
    /// Longest line that is kept, in bytes. The rest of it is dropped.
    limit: usize,
}

impl Lines {
    pub(crate) fn new(limit: usize) -> Lines {
        Lines {
            line: Vec::new(),
            limit,
        }
    }

    /// Takes the next bytes and gives `on` the lines that end in them.
    pub(crate) fn feed(&mut self, bytes: &[u8], mut on: impl FnMut(String)) {
        for &byte in bytes {
            if matches!(byte, b'\n' | b'\r') {
                self.finish(&mut on);
            } else if self.line.len() < self.limit {
                self.line.push(byte);
            }
        }
    }

    /// Gives `on` the line that has not ended.
    pub(crate) fn finish(&mut self, mut on: impl FnMut(String)) {
        if !self.line.is_empty() {
            let line = decode(&self.line, self.line.len() == self.limit);
            self.line.clear();
            if !line.is_empty() {
                on(line);
            }
        }
    }
}

/// UTF-8, or else the code page of this Windows, which older Java prints in.
/// `cut` says that the line may end inside a character. What only tells a terminal
/// how to show it is left out.
pub(crate) fn decode(raw: &[u8], cut: bool) -> String {
    let text = match std::str::from_utf8(raw) {
        Ok(text) => text.to_string(),
        // Cut inside the last character.
        Err(error) if error.error_len().is_none() && cut => {
            String::from_utf8_lossy(&raw[..error.valid_up_to()]).into_owned()
        }
        Err(_) => from_code_page(CP_ACP, raw),
    };
    without_codes(text)
}

/// Leaves out ANSI codes, such as the ones for colors.
fn without_codes(text: String) -> String {
    const ESCAPE: char = '\x1b';
    if !text.contains(ESCAPE) {
        return text;
    }
    let mut left = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c != ESCAPE {
            left.push(c);
            continue;
        }
        match chars.next() {
            // Numbers, and then a letter that says what they are for.
            Some('[') => while chars.next().is_some_and(|c| !('@'..='~').contains(&c)) {},
            // A text, such as a title or a link, that ends in a bell or `ESC \`.
            Some(']') => {
                while let Some(c) = chars.next() {
                    if c == '\x07' || (c == ESCAPE && chars.next().is_some()) {
                        break;
                    }
                }
            }
            // The others have one letter, and at the end of a cut line none.
            _ => {}
        }
    }
    left
}

fn from_code_page(page: u32, raw: &[u8]) -> String {
    // At most as many units as there are bytes, and `raw` is one line.
    let mut wide = vec![0u16; raw.len()];
    let size = raw.len() as i32;
    // SAFETY: both buffers are as large as is said.
    let written =
        unsafe { MultiByteToWideChar(page, 0, raw.as_ptr(), size, wide.as_mut_ptr(), size) };
    match usize::try_from(written) {
        Ok(written @ 1..) => String::from_utf16_lossy(&wide[..written]),
        _ => String::from_utf8_lossy(raw).into_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_is_utf8_or_the_code_page() {
        assert_eq!(decode("가나".as_bytes(), false), "가나");
        assert_eq!(from_code_page(949, b"\xb0\xa1\xb3\xaa"), "가나");
    }

    #[test]
    fn codes_for_a_terminal_are_left_out() {
        for (raw, text) in [
            ("\x1b[33;1m가\x1b[m나", "가나"),
            ("\x1b[?25l\x1b[2Kx", "x"),
            ("\x1b]0;title\x07x\x1b]8;;url\x1b\\y", "xy"),
            ("\x1b7x\x1b", "x"),
            ("x\x1b[12", "x"),
            ("[33mx", "[33mx"),
        ] {
            assert_eq!(decode(raw.as_bytes(), false), text, "{raw:?}");
        }
        let mut seen = Vec::new();
        Lines::new(99).feed(b"\x1b[m\nx\n", |line| seen.push(line));
        assert_eq!(seen, ["x"]);
    }

    #[test]
    fn a_line_cut_inside_a_character_loses_only_that_one() {
        let mut lines = Lines::new(4096);
        let mut seen = Vec::new();
        let mut bytes = "가".repeat(4096).into_bytes();
        bytes.extend(b"\r\n\r\nnext");
        // However the bytes arrive.
        for part in bytes.chunks(1000) {
            lines.feed(part, |line| seen.push(line));
        }
        lines.finish(|line| seen.push(line));
        assert_eq!(seen, ["가".repeat(4096 / 3), "next".to_string()]);
    }
}
