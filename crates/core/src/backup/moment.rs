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
    /// `.mcsm-restore` is made for a backup that is put back, and nothing is in it.
    Begun,
    /// A small file of the app's is made in `.mcsm-restore`, and nothing is
    /// written to it yet.
    Noting,
    /// It says which restore it is of, and nothing is unpacked yet.
    Owned,
    /// A file of a backup that is put back is unpacked, and others are not yet.
    Unpacked,
    /// All is unpacked and what is there is backed up. Nothing says yet what is
    /// exchanged.
    Unrecorded,
    /// All that is to be exchanged is looked at, and it is asked for the last
    /// time whether it was stopped.
    LastLook,
    /// What is exchanged is written down, and nothing is moved yet.
    Recorded,
    /// Something is about to be moved aside or into its place.
    Moving,
    /// It is moved.
    Moved,
    /// All is in its place, which the record does not say yet.
    Unmarked,
    /// It is written down what came of an exchange for another core, which the
    /// record does not say yet.
    Concluded,
    /// A step of bringing the notes of a core up to what came of its change is
    /// done, and the next is not.
    Settling,
    /// The record says that the folder is whole. What was put aside is still there.
    Marked,
    /// A part of what was put aside or left of the unpacking is gone, and the rest
    /// is not.
    PartCleared,
    /// What waited for the contents is moved aside for an exchange, before the
    /// first thing of the server is.
    ListAside,
    /// Of one that was broken off, what waited for the contents is back, and the
    /// record does not say yet that all is.
    ListBack,
    /// What waited for the contents is gone with what it was asked of, and
    /// `.mcsm-restore` is still there.
    ListGone,
    /// Nothing is left of `.mcsm-restore`, and its record is still there.
    Cleared,
    /// Of one that was broken off, something is back where it was: in its
    /// place, or where it was put to come.
    MovedBack,
    /// Of one that was broken off, something that someone made or wrote since
    /// is kept beside, and what was there before is not back yet.
    KeptBeside,
    /// It was looked at which change of contents is to be taken back, and
    /// nobody is kept from exchanging the folder yet.
    ContentAsked,
    /// It is written down what is to become of contents of a server, and
    /// nothing of it is done yet.
    ContentWaits,
    /// It is written down which steps of a change of contents are to do now,
    /// and nothing is moved yet.
    ContentBegun,
    /// The files of a change of contents are exchanged, and what is taken out
    /// is not in the Recycle Bin yet.
    ContentSwapped,
    /// It is written down what was done of a change of contents, and the
    /// record does not say it yet.
    ContentDone,
    /// A change of contents is done and noted, and still written down as
    /// waiting.
    ContentNoted,
}

static WATCHER: OnceLock<fn(Moment)> = OnceLock::new();

/// Has `watcher` told of every moment from now on.
pub fn watch(watcher: fn(Moment)) {
    let _ = WATCHER.set(watcher);
}

pub(crate) fn reached(moment: Moment) {
    if let Some(watcher) = WATCHER.get() {
        watcher(moment);
    }
}
