//! What the server manager and the launcher say to each other, and the link that
//! brings a friend to a manager. Each side takes what the other sends as sent by
//! a stranger.

mod invite;
mod jvm;
mod names;
mod words;

pub use invite::{Invite, Secret};
pub use jvm::jvm_allowed;
pub use names::{
    MAX_FILE_NAME, MODRINTH_FILES, is_device, is_file_name, is_stored_name, is_url_segment,
};
pub use words::{
    Ask, Error, File, Kind, Loader, LoaderKind, MAX_FILES, MAX_FRAME, MAX_NAME, MAX_OPTIONS,
    MAX_PORTS, MAX_SERVERS, MAX_SIZE, Modpack, Pack, Place, Port, Proto, Result, ServerCard,
    Source, State, Told, VERSION, Who, body_length,
};
