//! Backups of a server: what is said about one, and where they are kept.

use std::time::SystemTime;

use serde::{Deserialize, Serialize};

use crate::model::ServerKind;

pub mod place;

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
    /// Asked for by the user.
    Manual,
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
    /// Not removed for its age or for the room it takes.
    pub kept: bool,
}

/// What came of asking for an automatic backup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Auto {
    Made(BackupInfo),
    /// Nobody was there since the last one, so there is nothing new.
    Nobody,
}
