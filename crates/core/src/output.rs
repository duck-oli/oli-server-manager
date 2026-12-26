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
            on(decode(&self.line, self.line.len() == self.limit));
            self.line.clear();
        }
    }
}

/// UTF-8, or else the code page of this Windows, which older Java prints in.
/// `cut` says that the line may end inside a character.
fn decode(raw: &[u8], cut: bool) -> String {
    match std::str::from_utf8(raw) {
        Ok(text) => text.to_string(),
        // Cut inside the last character.
        Err(error) if error.error_len().is_none() && cut => {
            String::from_utf8_lossy(&raw[..error.valid_up_to()]).into_owned()
        }
        Err(_) => from_code_page(CP_ACP, raw),
    }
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
