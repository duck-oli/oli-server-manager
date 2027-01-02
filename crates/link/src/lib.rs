//! What the server manager and the launcher say to each other, and the link that
//! brings a friend to a manager. Each side takes what the other sends as sent by
//! a stranger. With the feature `net` also the connection it is said through, from
//! PC to PC, and the game and its mods with it.

mod invite;
mod jvm;
mod names;
mod words;

// The helpers of the tests beside `src` serve those within too.
#[cfg(test)]
extern crate self as mcsm_link;
#[cfg(test)]
#[path = "../tests/common/mod.rs"]
mod common;

#[cfg(test)]
mod counted;

#[cfg(feature = "net")]
mod carry;
#[cfg(feature = "net")]
mod friend;
#[cfg(feature = "net")]
mod games;
#[cfg(feature = "net")]
mod host;
#[cfg(feature = "net")]
mod net;
#[cfg(feature = "net")]
mod owner;
#[cfg(feature = "net")]
mod pace;
#[cfg(feature = "net")]
mod relayed;
#[cfg(feature = "net")]
mod sight;
#[cfg(feature = "net")]
mod udp;

pub use invite::{Invite, Secret};
pub use jvm::jvm_allowed;
pub use names::{
    MAX_FILE_NAME, MODRINTH_FILES, is_device, is_file_name, is_stored_name, is_url_segment,
};
pub use words::{
    Ask, Error, File, Kind, Loader, LoaderKind, MAX_FILES, MAX_FRAME, MAX_NAME, MAX_OPTIONS,
    MAX_PORTS, MAX_SERVERS, MAX_SIZE, Modpack, Pack, Place, Player, Port, Proto, Result,
    ServerCard, Source, State, Told, VERSION, Who, body_length, folded_name, is_version,
    shown_text,
};
#[cfg(feature = "net")]
pub use {
    carry::{Carried, Taken},
    friend::{Coming, Friend, Linked, Seeing, Way},
    games::Games,
    host::{Comers, Door, Host, ListWithin, MAX_FRIENDS, Reachable, Released, address_of},
    net::{Key, Net, NetError, NetResult, may_log},
};
