//! Which servers did not end in order when they ran last.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard, PoisonError};

use serde::{Deserialize, Serialize};

use super::process::warn;
use crate::store::{read_json, write_json};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum End {
    /// It was started, and no one has seen it end.
    Unseen,
    Bad,
}

/// `not-ended.json`, which names the servers whose world may be half written: their
/// last run did not end in order, or has not ended as far as is known.
pub(super) struct Ends {
    file: PathBuf,
    ends: Mutex<BTreeMap<String, End>>,
}

impl Ends {
    pub(super) fn open(file: PathBuf) -> Ends {
        let ends = read_json(&file).unwrap_or_else(|error| {
            warn(&error, "cannot read which servers did not end in order");
            None
        });
        Ends {
            file,
            ends: Mutex::new(ends.unwrap_or_default()),
        }
    }

    pub(super) fn is_bad(&self, id: &str) -> bool {
        self.lock().contains_key(id)
    }

    pub(super) fn unseen(&self) -> Vec<String> {
        let ends = self.lock();
        let unseen = ends.iter().filter(|(_, end)| **end == End::Unseen);
        unseen.map(|(id, _)| id.clone()).collect()
    }

    /// `None`: it ended in order.
    pub(super) fn set(&self, id: &str, end: Option<End>) {
        let mut ends = self.lock();
        let before = match end {
            Some(end) => ends.insert(id.to_string(), end),
            None => ends.remove(id),
        };
        if before != end
            && let Err(error) = write_json(&self.file, &*ends)
        {
            warn(&error, "cannot note how a server ended");
        }
    }

    fn lock(&self) -> MutexGuard<'_, BTreeMap<String, End>> {
        self.ends.lock().unwrap_or_else(PoisonError::into_inner)
    }
}
