//! The Recycle Bin, and why the shell may refuse it.

use std::collections::HashSet;
use std::ffi::OsString;
use std::path::Path;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use trash::TrashItem;

use super::Recycle;
use crate::store::folder_key;

/// Where trashed things go. Tests replace it.
pub(super) trait RecycleBin: Send + Sync {
    fn recycle(&self, path: &Path) -> std::result::Result<(), Refused>;
    /// Everything that is in the bin.
    fn items(&self) -> std::result::Result<Vec<TrashItem>, String>;
    /// Puts an item back where it was.
    fn restore(&self, item: &TrashItem) -> std::result::Result<(), String>;
}

#[derive(Debug, Clone)]
pub(super) enum Refused {
    NoBin,
    InUse,
    Other(String),
}

/// A function in the place of the bin, from which nothing comes back.
pub(super) struct Instead(pub(super) Arc<Recycle>);

impl RecycleBin for Instead {
    fn recycle(&self, path: &Path) -> std::result::Result<(), Refused> {
        (self.0)(path).map_err(|error| Refused::Other(error.to_string()))
    }

    fn items(&self) -> std::result::Result<Vec<TrashItem>, String> {
        Ok(Vec::new())
    }

    fn restore(&self, _: &TrashItem) -> std::result::Result<(), String> {
        Err("it is not in the Recycle Bin".to_string())
    }
}

pub(super) struct WindowsBin;

impl RecycleBin for WindowsBin {
    fn recycle(&self, path: &Path) -> std::result::Result<(), Refused> {
        // The crate only ever recycles: what cannot go to the bin stays.
        trash::delete(path).map_err(|error| match error {
            trash::Error::Os { code, description } => refusal(code, description),
            other => Refused::Other(other.to_string()),
        })
    }

    fn items(&self) -> std::result::Result<Vec<TrashItem>, String> {
        trash::os_limited::list().map_err(|error| error.to_string())
    }

    fn restore(&self, item: &TrashItem) -> std::result::Result<(), String> {
        trash::os_limited::restore_all([item.clone()]).map_err(|error| error.to_string())
    }
}

/// The item of `listed` that was moved from `was` between `since` and `until`,
/// if it can be told for certain: exactly one that is not `known` from before.
///
/// It could still be an older one: when the same path was trashed twice within a
/// second, and the newer item was removed from the bin in between. What an undo
/// brings back then is still the user's own file from that place.
pub(super) fn moved_item(
    listed: &[TrashItem],
    known: &HashSet<OsString>,
    was: &Path,
    since: i64,
    until: i64,
) -> Option<TrashItem> {
    let wanted = folder_key(was);
    // The shell notes whole seconds, by a clock that may lag ours by a tick.
    let when = since - 1..=until + 1;
    let mut found = listed.iter().filter(|item| {
        !known.contains(&item.id)
            && when.contains(&item.time_deleted)
            && folder_key(&item.original_path()) == wanted
    });
    match (found.next(), found.next()) {
        (Some(one), None) => Some(one.clone()),
        _ => None,
    }
}

/// Why the shell did not recycle something.
pub(super) fn refusal(code: i32, description: String) -> Refused {
    match code as u32 {
        // COPYENGINE_E_RECYCLE_*: no bin on the drive, too large, too deep, bin
        // not found. Not the unknown error: this answer allows deleting for good.
        0x8027_0036..=0x8027_0038 | 0x8027_003A => Refused::NoBin,
        // COPYENGINE_E_SHARING_VIOLATION_SRC, ERROR_SHARING_VIOLATION.
        0x8027_0027 | 0x8007_0020 => Refused::InUse,
        _ => Refused::Other(description),
    }
}

pub(super) fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs() as i64)
}
