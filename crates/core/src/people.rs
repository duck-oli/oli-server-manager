//! The people of a server: who they are and what they may do on it.

mod gate;
pub mod lists;
pub mod live;
mod who;

use std::time::SystemTime;

use uuid::Uuid;

pub use gate::{Gate, Standing};
pub use who::{Found, Names, offline_uuid, people};

use crate::{Error, Result};
use lists::{Ban, IpBan, List};

/// The longest reason of a ban, in characters.
const MAX_REASON: usize = 200;

/// A player, by the name and the number the server knows them by.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Account {
    pub name: String,
    pub uuid: Uuid,
}

/// Someone who is there, was there or is on a list of a server.
///
/// It holds names, as [`People`] does: neither goes into a log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Person {
    pub name: String,
    /// `None` for one who is there now and whose number nothing tells.
    pub uuid: Option<Uuid>,
    /// Whether `uuid` is of the kind the server now knows players by. Rights are
    /// only given to such a number: for another one, [`Names::find`] is asked. A
    /// list is taken off by `uuid` whatever this says.
    pub trusted: bool,
    pub online: bool,
    /// When they were last there.
    pub last: Option<SystemTime>,
    /// The level of an operator.
    pub op: Option<u8>,
    /// On the whitelist.
    pub allowed: bool,
    pub ban: Option<Ban>,
}

impl Person {
    /// One of whom nothing else is known yet.
    fn named(name: &str, uuid: Option<Uuid>) -> Person {
        Person {
            name: name.to_string(),
            uuid,
            trusted: false,
            online: false,
            last: None,
            op: None,
            allowed: false,
            ban: None,
        }
    }
}

/// The people of a server as a screen shows them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct People {
    /// Those who are there first, then the latest.
    pub persons: Vec<Person>,
    pub banned_ips: Vec<IpBan>,
    /// [`Lists::whitelist_on`](lists::Lists::whitelist_on).
    pub whitelist_on: Option<bool>,
    pub online_mode: bool,
    /// The lists whose files cannot be read: nobody of them is here.
    pub unread: Vec<List>,
}

/// Whether a server of this version of the game has the whitelist on where its
/// settings do not say: it does since 26.3.
pub fn whitelist_by_default(game: &str) -> bool {
    let mut parts = game.split(['.', '-']);
    let mut number = || parts.next().and_then(|part| part.parse::<u32>().ok());
    let version = number().zip(number());
    version.is_some_and(|version| version >= (26, 3))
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
