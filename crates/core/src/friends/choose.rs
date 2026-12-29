//! What is chosen for the game of a friend.

use mcsm_link::{LoaderKind, Place};

/// What Modrinth calls the loaders of a file of `place`, for a friend's game on
/// the game `game` with the loader `kind`.
pub fn loaders_for(place: Place, kind: LoaderKind, game: &str) -> Vec<&'static str> {
    match place {
        // Resource packs are of the game itself.
        Place::ResourcePack => vec!["minecraft"],
        Place::Shader => vec!["iris", "optifine", "canvas", "vanilla"],
        Place::Mod => match kind {
            LoaderKind::Fabric => vec!["fabric"],
            LoaderKind::Quilt => vec!["quilt", "fabric"],
            LoaderKind::Forge => vec!["forge"],
            // The first NeoForge ran the mods of Forge as they were.
            LoaderKind::NeoForge if game == "1.20.1" => vec!["neoforge", "forge"],
            LoaderKind::NeoForge => vec!["neoforge"],
        },
    }
}
