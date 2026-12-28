//! The link that brings a friend to a manager, and the secret in it.

use std::fmt;
use std::hint::black_box;

/// The page that opens the launcher: its server, whose name is read in any case,
/// and its path, which is not.
const ORIGIN: &str = "https://duck-oli.github.io";
const PATH: &str = "/oli-server-manager/join#";
/// What the launcher is registered for, which the page opens.
const SCHEME: &str = "oli-launcher:";
/// The number of the shape of what follows, its first byte.
const SHAPE: u8 = 1;
/// The bytes after `PAGE` or `SCHEME`: the shape, the host and the secret.
const BYTES: usize = 1 + 32 + 32;
/// And their letters of base32, five bits each.
const LETTERS: usize = BYTES * 8 / 5;
const ALPHABET: &[u8; 32] = b"abcdefghijklmnopqrstuvwxyz234567";

/// What the manager is asked to show before it says anything.
#[derive(Clone, Copy)]
pub struct Secret([u8; 32]);

impl Secret {
    pub fn new(bytes: [u8; 32]) -> Secret {
        Secret(bytes)
    }

    pub fn bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

/// Without ending early, so that the time taken tells nothing of where two differ.
impl PartialEq for Secret {
    fn eq(&self, other: &Secret) -> bool {
        let mut differ = 0;
        for (one, two) in self.0.iter().zip(&other.0) {
            differ |= black_box(one ^ two);
        }
        black_box(differ) == 0
    }
}

impl Eq for Secret {}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("Secret(..)")
    }
}

/// What a friend is given: the manager's number on the connection, and its secret.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Invite {
    pub host: [u8; 32],
    pub secret: Secret,
}

impl Invite {
    /// The address of the page that opens the launcher. What follows the `#` is
    /// not sent to the web server by a browser.
    pub fn link(&self) -> String {
        let mut bytes = [SHAPE; BYTES];
        bytes[1..33].copy_from_slice(&self.host);
        bytes[33..].copy_from_slice(self.secret.bytes());
        format!("{ORIGIN}{PATH}{}", base32(&bytes))
    }

    /// Reads a link as it was copied, from the page or from what the page opens.
    pub fn read(text: &str) -> Option<Invite> {
        let text = text.trim();
        let page = after(text, ORIGIN).and_then(|rest| rest.strip_prefix(PATH));
        let letters = page.or_else(|| after(text, SCHEME))?;
        let bytes = from_base32(letters)?;
        if bytes[0] != SHAPE {
            return None;
        }
        Some(Invite {
            host: bytes[1..33].try_into().ok()?,
            secret: Secret(bytes[33..].try_into().ok()?),
        })
    }
}

/// What follows `start`, which is matched without regard to case.
fn after<'a>(text: &'a str, start: &str) -> Option<&'a str> {
    let head = text.get(..start.len())?;
    head.eq_ignore_ascii_case(start)
        .then(|| &text[start.len()..])
}

/// `LETTERS` of them hold `BYTES` with no bit to spare.
fn base32(bytes: &[u8; BYTES]) -> String {
    let mut text = String::with_capacity(LETTERS);
    let (mut held, mut bits) = (0u32, 0);
    for &byte in bytes {
        held = held << 8 | u32::from(byte);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            text.push(char::from(ALPHABET[(held >> bits) as usize & 31]));
        }
    }
    text
}

fn from_base32(text: &str) -> Option<[u8; BYTES]> {
    if text.len() != LETTERS {
        return None;
    }
    let mut bytes = [0; BYTES];
    let mut filled = 0;
    let (mut held, mut bits) = (0u32, 0);
    for letter in text.bytes() {
        let letter = letter.to_ascii_lowercase();
        let value = ALPHABET.iter().position(|&one| one == letter)?;
        held = held << 5 | value as u32;
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            bytes[filled] = (held >> bits) as u8;
            filled += 1;
        }
    }
    Some(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: &str = "https://duck-oli.github.io/oli-server-manager/join#";

    fn invite() -> Invite {
        Invite {
            host: std::array::from_fn(|at| at as u8),
            secret: Secret::new(std::array::from_fn(|at| 255 - at as u8)),
        }
    }

    fn content(invite: &Invite) -> String {
        invite
            .link()
            .strip_prefix(PAGE)
            .expect("the page")
            .to_string()
    }

    #[test]
    fn a_link_is_read_as_it_was_written() {
        let link = invite().link();
        let content = content(&invite());
        assert_eq!(content.len(), 104);
        assert!(
            content
                .bytes()
                .all(|b| matches!(b, b'a'..=b'z' | b'2'..=b'7')),
            "{content}"
        );
        for text in [
            link.clone(),
            format!("  {link}\r\n"),
            format!("oli-launcher:{content}"),
            format!("\tOLI-LAUNCHER:{} ", content.to_ascii_uppercase()),
            format!("{PAGE}{}", content.to_ascii_uppercase()),
        ] {
            assert_eq!(Invite::read(&text), Some(invite()), "{text:?}");
        }
    }

    #[test]
    fn a_link_keeps_its_shape_from_one_build_to_the_next() {
        let invite = Invite {
            host: [0; 32],
            secret: Secret::new([0; 32]),
        };
        // The shape's number first, 1, then only zeros.
        assert_eq!(content(&invite), format!("ae{}", "a".repeat(102)));
    }

    #[test]
    fn what_is_no_link_is_none() {
        let link = invite().link();
        let content = content(&invite());
        let shorter = &content[..content.len() - 1];
        let longer = format!("{content}a");
        // The first letters hold the number of the shape.
        let another_shape = format!("ai{}", &content[2..]);
        let not_base32 = format!("{}1", shorter);
        for text in [
            String::new(),
            " ".to_string(),
            content.clone(),
            PAGE.to_string(),
            "oli-launcher:".to_string(),
            link[..link.len() - 1].to_string(),
            format!("{link}a"),
            format!("{link} and more"),
            format!("see {link}"),
            format!("{PAGE}{longer}"),
            format!("{PAGE}{another_shape}"),
            format!("{PAGE}{not_base32}"),
            format!("{PAGE}{}한", &content[..101]),
            format!("https://example.com/oli-server-manager/join#{content}"),
            format!("http://duck-oli.github.io/oli-server-manager/join#{content}"),
            format!("https://duck-oli.github.io/other/join#{content}"),
            format!("oli-launcher://{content}"),
            "한".repeat(1000),
            "a".repeat(1 << 20),
        ] {
            assert_eq!(Invite::read(&text), None, "{text:.120?}");
        }
    }

    #[test]
    fn a_secret_is_in_no_debug_text() {
        let text = format!("{:?}", invite());
        assert!(text.contains("Secret(..)"), "{text}");
        assert!(!text.contains("255, 254"), "{text}");
    }

    #[test]
    fn a_secret_is_the_same_only_as_itself() {
        let one = Secret::new([7; 32]);
        assert_eq!(one, Secret::new([7; 32]));
        for at in [0, 15, 31] {
            let mut other = [7; 32];
            other[at] ^= 1;
            assert_ne!(one, Secret::new(other), "{at}");
        }
    }

    #[test]
    fn only_the_scheme_the_host_and_the_letters_are_read_in_any_case() {
        let content = content(&invite());
        let page = "HTTPS://Duck-Oli.GitHub.IO/oli-server-manager/join#";
        assert_eq!(Invite::read(&format!("{page}{content}")), Some(invite()));
        for path in [
            "/OLI-server-manager/join#",
            "/oli-server-manager/JOIN#",
            "/Oli-Server-Manager/Join#",
        ] {
            let link = format!("https://duck-oli.github.io{path}{content}");
            assert_eq!(Invite::read(&link), None, "{link}");
        }
    }
}
