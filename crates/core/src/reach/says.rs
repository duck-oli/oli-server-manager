//! What the settings of a server say about friends who want in.

use std::net::IpAddr;
use std::path::Path;

use crate::config::{self, Properties};

/// The settings file of the game.
const SETTINGS: &str = "server.properties";

/// What of `server.properties` matters to whether friends can come in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ServerSays {
    /// It listens to this PC alone.
    pub only_here: bool,
    /// It answers when asked of itself, which the check outside needs.
    pub answers: bool,
    /// Only real accounts are let in.
    pub online_mode: bool,
    /// `None` where the file says nothing: the game decides.
    pub whitelist_on: Option<bool>,
}

impl ServerSays {
    /// Those of a server that has no settings yet, and of one whose file cannot
    /// be read: as the game begins.
    pub fn of(server_dir: &Path) -> ServerSays {
        let bytes = config::read_file(server_dir, SETTINGS).ok().flatten();
        // An empty file says nothing, unlike the basic entries a file not there gets.
        let properties = Properties::parse(&bytes.unwrap_or_default());
        // The game takes all but `true` for no.
        let on = |key| {
            properties
                .get(key)
                .map(|value: &str| value.eq_ignore_ascii_case("true"))
        };
        let ip = properties.get("server-ip").unwrap_or_default();
        ServerSays {
            only_here: is_this_pc(ip),
            answers: on("enable-status").unwrap_or(true),
            online_mode: on("online-mode").unwrap_or(true),
            whitelist_on: on("white-list"),
        }
    }
}

/// Whether `server-ip` keeps a server to this PC.
fn is_this_pc(ip: &str) -> bool {
    ip.eq_ignore_ascii_case("localhost")
        || ip
            .parse::<IpAddr>()
            .is_ok_and(|ip| ip.to_canonical().is_loopback())
}
