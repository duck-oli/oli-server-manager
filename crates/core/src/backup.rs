//! Backups of a server: what is said about one, and where they are kept.

use std::io::Write;
use std::time::SystemTime;

use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use crate::Result;
use crate::model::ServerKind;

pub mod auto;
pub mod full;
pub mod keep;
mod live;
mod look;
#[cfg(test)]
mod measure;
#[doc(hidden)]
pub mod moment;
mod past;
mod pieces;
pub mod place;
pub(crate) mod restore;
mod room;
pub mod service;
pub mod world;

pub use keep::Doomed;
pub use pieces::PieceId;
pub use restore::{MayStop, TakenBack, What, is_newer};
pub use service::{BackupJob, Backups, Overview, Stage, Tab, Work};

/// Why a backup was made.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Cause {
    /// By the interval of the automatic backups.
    Every {
        minutes: u32,
    },
    /// By a step of the schedule of this name.
    Schedule {
        name: String,
    },
    OnStop,
    BeforeRestore,
    /// Before the server got another core, of all of it.
    BeforeCoreChange,
    /// Before mods, plugins or data packs of the server were changed, of its
    /// worlds.
    BeforeContent,
    /// Before the server was given another world to open.
    BeforeWorld,
    /// Before the modpack of the server was updated, of all of it.
    BeforePack,
    /// Asked for by the user.
    Manual,
    /// One that a later version of the app has a name for, as that wrote it. Such
    /// a backup is listed and put back as any other. Nothing here makes one, and
    /// it is none of the causes above for whatever is decided by a cause.
    #[serde(untagged)]
    Unknown(serde_json::Value),
}

/// One backup, as it is listed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupInfo {
    pub id: String,
    pub at: SystemTime,
    pub cause: Cause,
    /// What the user wrote about it.
    pub note: String,
    pub kind: ServerKind,
    pub game: String,
    /// What it added to what the backups take on the disk.
    pub new_bytes: u64,
    /// The size of all that is in it.
    pub whole_bytes: u64,
    /// How many files of a running server it went without.
    pub left_out: usize,
    /// Not removed for its age or for the room it takes.
    pub kept: bool,
    /// What tells it from another one under its name: of a whole one the size of
    /// its file and when that was last written, of an automatic one the hash of
    /// its list. Empty if that is not known.
    pub stamp: String,
}

/// The backup that someone chose to put back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chosen {
    pub id: String,
    /// [`BackupInfo::stamp`] as it was shown: another one under that name is
    /// none then. `None` for whichever has the name.
    pub stamp: Option<String>,
}

impl From<&BackupInfo> for Chosen {
    fn from(info: &BackupInfo) -> Chosen {
        Chosen {
            id: info.id.clone(),
            stamp: Some(info.stamp.clone()).filter(|stamp| !stamp.is_empty()),
        }
    }
}

impl From<&str> for Chosen {
    fn from(id: &str) -> Chosen {
        Chosen {
            id: id.to_string(),
            stamp: None,
        }
    }
}

impl From<&String> for Chosen {
    fn from(id: &String) -> Chosen {
        id.as_str().into()
    }
}

/// What came of asking for an automatic backup.
#[derive(Debug, Clone, PartialEq, Eq)]
#[expect(clippy::large_enum_variant, reason = "one at a time, and never kept")]
pub enum Auto {
    Made(BackupInfo),
    /// Nobody was there since the last one, so there is nothing new.
    Nobody,
}

/// The backups of one kind that a server has.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Listing {
    /// The newest first.
    pub backups: Vec<BackupInfo>,
    /// What all of them take on the disk.
    pub bytes: u64,
    /// How many more there are that cannot be read.
    pub unreadable: usize,
}

/// How far something is, and how it is stopped.
pub struct Progress<'a> {
    /// Is told the bytes that are done and all there are, from any thread.
    pub on: &'a (dyn Fn(u64, u64) + Sync),
    pub cancel: &'a CancellationToken,
}

/// Something in a backup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// Its place in the server folder, with `/` between the names, each of which
    /// Windows keeps as it is.
    pub path: String,
    pub kind: EntryKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryKind {
    File { size: u64, modified: SystemTime },
    Dir,
}

/// What is in one backup, for whoever takes it out again.
pub trait Contents: Send {
    /// The places of the worlds in the server folder, with `/` between the names.
    fn worlds(&self) -> &[String];
    /// What `level-name` was then.
    fn level_name(&self) -> &str;
    /// The kind of server it was then, which tells where its worlds keep the
    /// Nether and the End. `None` if it does not say.
    fn kind(&self) -> Option<crate::model::ServerKind> {
        None
    }
    /// All that is in it, a folder before what is in it.
    fn entries(&self) -> &[Entry];
    /// What was there and could not be taken, with `/` between the names. When
    /// the backup is put back, what is at these places now is to stay.
    fn left_out(&self) -> &[String];
    /// What Windows gave as the number of the file `entry` when it was read, and as
    /// the time of its last change. 0 for what is not noted.
    fn noted(&self, _entry: usize) -> (u64, u64) {
        (0, 0)
    }
    /// Whether it says that the entry [`CARRIED`](crate::content::CARRIED) is
    /// what the app noted of the contents, and no file of the server.
    fn carries(&self) -> bool {
        false
    }
    /// [`BackupInfo::stamp`] of what was opened.
    fn stamp(&self) -> &str {
        ""
    }
    /// Writes out the file that is `entry` of `entries`; of a folder nothing is
    /// written. [`Error::BackupDamaged`](crate::Error::BackupDamaged) if it is not
    /// what was stored, and then a part of it may have been written.
    fn copy(&mut self, entry: usize, to: &mut dyn Write) -> Result<()>;
}
