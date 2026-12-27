//! The moments at which it matters what is on the disk if the program ends, so
//! that a test can end it there. Nothing else watches them.

use std::sync::OnceLock;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Moment {
    /// A part of a piece is in a file without its name.
    PieceHalfWritten,
    /// All of a piece is on the disk, still without its name.
    PieceUnnamed,
    /// All pieces are there, and nothing yet of the list that uses them.
    ListUnwritten,
    /// The list is on the disk, still without its name.
    ListUnnamed,
    /// A piece that no list uses is gone, and others are not yet.
    PieceDeleted,
}

static WATCHER: OnceLock<fn(Moment)> = OnceLock::new();

/// Has `watcher` told of every moment from now on.
pub fn watch(watcher: fn(Moment)) {
    let _ = WATCHER.set(watcher);
}

pub(super) fn reached(moment: Moment) {
    if let Some(watcher) = WATCHER.get() {
        watcher(moment);
    }
}
