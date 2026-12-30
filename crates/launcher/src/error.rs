//! What can go wrong. The wording shown to the user lives with the screens.

use std::path::PathBuf;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// A file could not be read or written.
    #[error(transparent)]
    Core(#[from] mcsm_core::Error),
    /// The launcher is closing, and takes no more work.
    #[error("the launcher is closing")]
    Closed,
    /// A game that the launcher has started still runs, and there is one at a time.
    #[error("a game is open")]
    GameOpen,
    /// The server is no more what the game was made ready for, so that was not let run.
    #[error("the server has changed")]
    NoOffer,
    /// Something on the way to the files of a loader is a link: what is written there
    /// would go elsewhere, or take its place.
    #[error("{0} is a link")]
    Linked(&'static str),
    /// The loader was not made ready, or is not one of this version of the game.
    #[error("there is no such version to start")]
    NoVersion,
    /// What the publisher of the game or of a loader says of a version cannot be used:
    /// it is none, or names an address or a file that is not theirs to name.
    #[error("the version of the game is not what it should be: {0}")]
    BadVersion(&'static str),
    /// The folder of the game has a name that Java cannot be told: it is not whole, or
    /// has letters the code page of Windows lacks.
    #[error("the folder of the game cannot be told to Java")]
    BadFolder,
    /// The same of the folder of the launcher, which has the name of the Windows user in
    /// it. Java and the files of the game lie there, so another one for the game does not
    /// help.
    #[error("the folder of the launcher cannot be told to Java")]
    BadHome,
    #[error("the folder of the game is in that of another")]
    FolderTaken,
    #[error("the folder of the game is not the one that was shown")]
    OtherFolder,
    /// So many bytes are lacking on the drive, for all that is to come.
    #[error("there is no room for what is to come")]
    NoRoom(u64),
    /// This build of Forge can only be set up by hand, in a window of its own.
    #[error("this build of the loader cannot be set up")]
    LoaderTooOld,
    /// A file of a loader is in the folder of the game files and cannot be
    /// used, and the launcher cannot put it aside: no name is left to put it under, or
    /// it is no file at all. It names that one alone.
    #[error("a file of the loader is there and cannot be used")]
    LoaderDiffers(PathBuf),
    /// The launcher knows as many managers as it keeps.
    #[error("too many managers are kept")]
    TooMany,
    /// What was to be written cannot be put into words.
    #[error("the list cannot be written")]
    NotWritten,
    /// The command of the game is longer than Windows takes: its Java is too old to read
    /// it from a file, and there are too many libraries or their folder is too deep.
    #[error("the command of the game is too long for Windows")]
    TooLong,
    /// What the publisher of a loader gave is not what such a thing is.
    #[error("the loader is not what it should be: {0}")]
    BadLoader(&'static str),
    /// Modrinth has the file of this name no more. Trying it again does not help.
    #[error("a file is gone from where it was")]
    Gone(String),
    /// A file the game may not be without is to be downloaded from a page by the
    /// friend first. All else is fetched, and the folder of the game is as it was.
    #[error("a file is to be downloaded by hand first")]
    ByHand,
}

pub type Result<T, E = Error> = std::result::Result<T, E>;
