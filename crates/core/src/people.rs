//! The people of a server: who they are and what they may do on it.

pub mod lists;

use uuid::Uuid;

use crate::{Error, Result};

/// The longest reason of a ban, in characters.
const MAX_REASON: usize = 200;

/// A player, by the name and the number the server knows them by.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Account {
    pub name: String,
    pub uuid: Uuid,
}

/// Whether this can be the name of a player: one the game gives out, or one of
/// Geyser's players, which begins with a dot.
pub fn is_player_name(name: &str) -> bool {
    let name = name.strip_prefix('.').unwrap_or(name);
    (1..=16).contains(&name.len())
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

/// The reason of a ban as it was typed: `None` if nothing was.
pub fn reason_of(text: &str) -> Result<Option<String>> {
    let refuse = |reason| Error::BadValue {
        key: "reason".to_string(),
        reason,
    };
    // Looked for before anything is trimmed, which would take a line break.
    if has_control(text) {
        return Err(refuse("it holds a line break or a control character"));
    }
    let text = text.trim();
    if text.chars().count() > MAX_REASON {
        return Err(refuse("it is longer than 200 characters"));
    }
    Ok((!text.is_empty()).then(|| text.to_string()))
}

/// Whether some of it could end a command that is typed to a server, and begin
/// another one.
fn has_control(text: &str) -> bool {
    text.chars()
        .any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'))
}
