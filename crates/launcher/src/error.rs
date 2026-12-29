//! What can go wrong. The wording shown to the user lives with the screens.

use crate::start::Ready;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// A file could not be read or written.
    #[error(transparent)]
    Core(#[from] mcsm_core::Error),
    /// The launcher is closing, and takes no more work.
    #[error("the launcher is closing")]
    Closed,
    /// The game cannot be started now, and nothing was changed.
    #[error("the game cannot be started now: {0:?}")]
    NotReady(Ready),
    /// The official launcher has no list of installations yet: it was never
    /// opened.
    #[error("the official launcher was never opened")]
    NeverOpened,
    /// A list of installations is not as the official launcher writes it, so it
    /// is left alone.
    #[error("{0} is not a list of installations that can be changed")]
    StrangeProfiles(&'static str),
    /// A list of installations, or something on the way to our version or to the files
    /// of a loader, is a link: what is written there would go elsewhere, or take its
    /// place.
    #[error("{0} is a link")]
    Linked(&'static str),
    /// Neither a version of the game nor a loader that was made ready, or the file
    /// of the loader is not what it should be.
    #[error("there is no such version to start")]
    NoVersion,
    /// The folder of the game has a name that cannot be written down.
    #[error("the folder of the game cannot be written down")]
    BadFolder,
    /// All is ready, but Windows did not open the official launcher.
    #[error("the official launcher could not be opened")]
    NotOpened,
    /// This build of Forge can only be set up by hand, in a window of its own.
    #[error("this build of the loader cannot be set up")]
    LoaderTooOld,
    /// A file of a loader is in the folder of the official launcher and cannot be
    /// used, and it is not for the app to take away: it differs and nothing shows
    /// which is right, it is a version file the app did not lay, no name is left to
    /// put it aside under, or it is no file at all. It names that one alone.
    #[error("{0} is there and cannot be used")]
    LoaderDiffers(String),
    /// The launcher knows as many managers as it keeps.
    #[error("too many managers are kept")]
    TooMany,
    /// What was to be written cannot be put into words.
    #[error("the list cannot be written")]
    NotWritten,
    /// What the publisher of a loader gave is not what such a thing is.
    #[error("the loader is not what it should be: {0}")]
    BadLoader(&'static str),
    /// A file the game may not be without is to be downloaded from a page by the
    /// friend first. All else is fetched, and the folder of the game is as it was.
    #[error("a file is to be downloaded by hand first")]
    ByHand,
}

pub type Result<T, E = Error> = std::result::Result<T, E>;
