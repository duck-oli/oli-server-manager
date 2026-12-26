//! The Recycle Bin, and why the shell may refuse it.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::store::folder_key;

/// Where trashed things go. Tests replace it.
pub(super) trait RecycleBin: Send + Sync {
    fn recycle(&self, path: &Path) -> std::result::Result<Recycled, Refused>;
    fn restore(&self, item: &Recycled) -> std::result::Result<(), String>;
}

/// What it takes to find a trashed thing again.
#[derive(Debug, Clone)]
pub(super) struct Recycled {
    pub(super) was: PathBuf,
    /// Seconds since 1970 just before and just after it was moved.
    pub(super) since: i64,
    pub(super) until: i64,
}

#[derive(Debug, Clone)]
pub(super) enum Refused {
    NoBin,
    InUse,
    Other(String),
}

pub(super) struct WindowsBin;

impl RecycleBin for WindowsBin {
    fn recycle(&self, path: &Path) -> std::result::Result<Recycled, Refused> {
        let since = now();
        // The crate only ever recycles: what cannot go to the bin stays.
        trash::delete(path).map_err(|error| match error {
            trash::Error::Os { code, description } => refusal(code, description),
            other => Refused::Other(other.to_string()),
        })?;
        Ok(Recycled {
            was: path.to_path_buf(),
            since,
            until: now(),
        })
    }

    fn restore(&self, item: &Recycled) -> std::result::Result<(), String> {
        let wanted = folder_key(&item.was);
        // The shell may round the time it notes.
        let when = item.since - 2..=item.until + 2;
        let found = trash::os_limited::list()
            .map_err(|error| error.to_string())?
            .into_iter()
            .filter(|found| when.contains(&found.time_deleted))
            .filter(|found| folder_key(&found.original_path()) == wanted)
            .max_by_key(|found| found.time_deleted)
            .ok_or("it is not in the Recycle Bin any more")?;
        trash::os_limited::restore_all([found]).map_err(|error| error.to_string())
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
