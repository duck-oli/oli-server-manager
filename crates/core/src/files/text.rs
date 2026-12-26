//! What counts as a text file, how it is encoded, and whether a settings
//! file's text can be understood.

use std::io::Read;
use std::path::Path;

use encoding_rs::EUC_KR;
use sha2::{Digest, Sha256};

use super::handles::open_plain;
use crate::config::{Document, Format, ParseError};

/// The largest file that is edited as text.
pub const MAX_TEXT_BYTES: u64 = 5 * 1024 * 1024;

/// How much of a file `list` reads to tell whether it is text.
pub(super) const HEAD: u64 = 8 * 1024;

pub(super) const BOM: &[u8] = b"\xEF\xBB\xBF";

/// Extensions of files that are never text.
pub(super) const BINARY: [&str; 26] = [
    "7z", "bin", "class", "dat", "dat_old", "db", "dll", "exe", "gif", "gz", "ico", "jar", "jpeg",
    "jpg", "mca", "mcr", "mp3", "nbt", "ogg", "png", "rar", "sqlite", "tar", "ttf", "webp", "zip",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextEncoding {
    Utf8,
    Utf8Bom,
    /// The Korean encoding of Windows, which holds all Hangul syllables.
    Cp949,
}

/// A text file as it was read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextFile {
    /// Without the byte order mark, and with `\n` alone if `crlf`.
    pub text: String,
    pub encoding: TextEncoding,
    /// Every line ends in `\r\n`. A file that mixes endings keeps them in `text`.
    pub crlf: bool,
    /// SHA-256 of the file's bytes.
    pub digest: [u8; 32],
}

/// The problem in a settings file's text, for yml, toml, json and properties.
pub fn check_syntax(name: &str, text: &str) -> Option<ParseError> {
    let text = text.strip_prefix('\u{FEFF}').unwrap_or(text);
    let (_, extension) = name.rsplit_once('.')?;
    let format = match extension.to_ascii_lowercase().as_str() {
        "yml" | "yaml" => Format::Yaml,
        "toml" => Format::Toml,
        "properties" => Format::Properties,
        "json" => {
            let error = serde_json::from_str::<serde::de::IgnoredAny>(text).err()?;
            return Some(ParseError {
                line: error.line().max(1),
                message: error.to_string(),
            });
        }
        _ => return None,
    };
    Document::parse(format, text).err()
}

/// Whether a file looks like text, going by its name and its first piece.
pub(super) fn starts_as_text(path: &Path, name: &str, size: u64) -> bool {
    let binary = name
        .rsplit_once('.')
        .is_some_and(|(_, extension)| BINARY.contains(&extension.to_ascii_lowercase().as_str()));
    if binary || size > MAX_TEXT_BYTES {
        return false;
    }
    let mut head = Vec::new();
    let read = open_plain(path).and_then(|file| file.take(HEAD).read_to_end(&mut head));
    if read.is_err() || head.contains(&0) {
        return false;
    }
    let whole = head.len() as u64 >= size;
    // A character may be cut off at the end of the piece.
    let utf8 = head.strip_prefix(BOM).unwrap_or(&head);
    match std::str::from_utf8(utf8) {
        Ok(_) => true,
        Err(error) if !whole && error.error_len().is_none() => true,
        Err(_) => {
            let mut decoder = EUC_KR.new_decoder_without_bom_handling();
            let mut text = String::with_capacity(head.len() * 3);
            let (result, _) = decoder.decode_to_string_without_replacement(&head, &mut text, whole);
            result == encoding_rs::DecoderResult::InputEmpty
        }
    }
}

/// The text of a whole file, or `None` if it is not one that can be edited.
pub(super) fn decode(bytes: &[u8]) -> Option<(String, TextEncoding)> {
    if bytes.len() as u64 > MAX_TEXT_BYTES || bytes.contains(&0) {
        return None;
    }
    if let Some(rest) = bytes.strip_prefix(BOM) {
        let text = std::str::from_utf8(rest).ok()?;
        return Some((text.to_string(), TextEncoding::Utf8Bom));
    }
    if let Ok(text) = std::str::from_utf8(bytes) {
        return Some((text.to_string(), TextEncoding::Utf8));
    }
    let text = EUC_KR.decode_without_bom_handling_and_without_replacement(bytes)?;
    // A file that would be written back differently is left alone.
    let (back, _, lost) = EUC_KR.encode(&text);
    (!lost && back == bytes).then(|| (text.into_owned(), TextEncoding::Cp949))
}

pub(super) fn digest(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}
