//! Which servers did not end in order when they ran last.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::{Mutex, PoisonError};

use super::process::warn;
use crate::store::{read_json, write_json};

/// `not-ended.json`, which names the servers whose world may be half written: their
/// last run did not end in order, or has not ended as far as is known.
pub(super) struct Ends {
    file: PathBuf,
    bad: Mutex<BTreeSet<String>>,
}

impl Ends {
    pub(super) fn open(file: PathBuf) -> Ends {
        let bad = read_json(&file).unwrap_or_else(|error| {
            warn(&error, "cannot read which servers did not end in order");
            None
        });
        Ends {
            file,
            bad: Mutex::new(bad.unwrap_or_default()),
        }
    }

    pub(super) fn is_bad(&self, id: &str) -> bool {
        let bad = self.bad.lock().unwrap_or_else(PoisonError::into_inner);
        bad.contains(id)
    }

    pub(super) fn set(&self, id: &str, is_bad: bool) {
        let mut bad = self.bad.lock().unwrap_or_else(PoisonError::into_inner);
        let is_new = match is_bad {
            true => bad.insert(id.to_string()),
            false => bad.remove(id),
        };
        if is_new && let Err(error) = write_json(&self.file, &*bad) {
            warn(&error, "cannot note how a server ended");
        }
    }
}
