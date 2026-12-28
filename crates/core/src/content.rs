pub mod facts;

/// What a file in the server folder is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Mod,
    Plugin,
    DataPack,
}
