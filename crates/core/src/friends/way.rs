//! What of a server's settings the host is told about on the page of the
//! launcher.

use std::path::Path;

use crate::config::{self, Properties};
use crate::people::Gate;

/// Where Simple Voice Chat keeps its settings, as a mod and as a plugin.
const VOICE: [&str; 2] = [
    "config/voicechat/voicechat-server.properties",
    "plugins/voicechat/voicechat-server.properties",
];

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct InTheWay {
    /// The whitelist is off: whoever has the link may join.
    pub open_to_all: bool,
    /// `prevent-proxy-connections`: who comes through the manager is sent away.
    pub refuses_proxies: bool,
    /// Voice chat tells friends another address than the one they come by.
    pub voice_host: bool,
}

/// Reads the files of the server in `server_dir`, which runs the game `game`.
/// What cannot be read says nothing.
pub fn in_the_way(server_dir: &Path, game: &str) -> InTheWay {
    let properties = |name: &str| {
        let bytes = config::read_file(server_dir, name).ok().flatten();
        Properties::parse(&bytes.unwrap_or_default())
    };
    let refuses = properties("server.properties")
        .get("prevent-proxy-connections")
        .is_some_and(|value| value.eq_ignore_ascii_case("true"));
    InTheWay {
        open_to_all: Gate::read(server_dir, game).is_ok_and(|gate| gate.whitelist_off()),
        refuses_proxies: refuses,
        voice_host: VOICE.iter().any(|name| {
            let host = properties(name);
            host.get("voice_host")
                .is_some_and(|host| !host.trim().is_empty())
        }),
    }
}
