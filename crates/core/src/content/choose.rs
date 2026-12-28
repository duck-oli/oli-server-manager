//! Which versions are put into a server, and what they need.

use super::modrinth::Version;
use super::{ItemId, Kind};

/// What was chosen, to be looked at and put in with one change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choice {
    pub puts: Vec<Put>,
    /// The titles of what comes along because something of `puts` needs it.
    pub along: Vec<String>,
    pub clashes: Vec<Clash>,
    /// What is needed and has nothing that fits the server.
    pub missing: Vec<String>,
}

/// One version of Modrinth's that is put in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Put {
    pub kind: Kind,
    pub version: Version,
    pub title: String,
    pub slug: String,
    pub icon: Option<String>,
    /// What it takes the place of.
    pub over: Option<ItemId>,
}

/// Two that do not go together, by their titles.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Clash {
    pub new: String,
    pub has: String,
}
