//! What is being read: a drive that hangs has one question out for each thing that is asked
//! of it, however often the question comes.

use std::{collections::HashMap, hash::Hash};

/// The questions that are not answered yet, each with whether something has changed since,
/// so that its answer may be one of before.
#[derive(Default)]
pub(super) struct Out<K>(HashMap<K, bool>);

impl<K: Eq + Hash> Out<K> {
    /// Whether to ask now. Where that is under way, `changed` has it asked once more after it.
    pub fn begins(&mut self, key: K, changed: bool) -> bool {
        if let Some(again) = self.0.get_mut(&key) {
            *again |= changed;
            return false;
        }
        self.0.insert(key, false);
        true
    }

    /// It is answered. Whether to ask once more.
    pub fn is_over(&mut self, key: &K) -> bool {
        self.0.remove(key).unwrap_or_default()
    }

    pub fn has(&self, key: &K) -> bool {
        self.0.contains_key(key)
    }
}
