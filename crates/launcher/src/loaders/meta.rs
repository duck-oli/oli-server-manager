//! Fabric and Quilt, whose meta services hand out the version file of a loader for a
//! game. The official launcher fetches what it names.

use mcsm_core::http::Fetch;
use mcsm_link::LoaderKind;

use super::version::{MAX_VERSION, VersionFile, maven_path};
use crate::{Error, Result};

const FABRIC: &str = "https://meta.fabricmc.net/v2/versions/loader";
const QUILT: &str = "https://meta.quiltmc.org/v3/versions/loader";
const FABRIC_MAVEN: &str = "https://maven.fabricmc.net/";
const QUILT_MAVEN: &str = "https://maven.quiltmc.org/";

/// The version file `id` of the loader `version` for `game`, `None` if the service has
/// none: Quilt lists loaders it has no file for.
pub(super) async fn version_file(
    kind: LoaderKind,
    game: &str,
    version: &str,
    id: &str,
    outside: &dyn Fetch,
) -> Result<Option<Vec<u8>>> {
    let (meta, mavens): (&str, &[&str]) = match kind {
        LoaderKind::Quilt => (QUILT, &[QUILT_MAVEN, FABRIC_MAVEN]),
        _ => (FABRIC, &[FABRIC_MAVEN]),
    };
    let url = format!("{meta}/{game}/{version}/profile/json");
    let file = match outside.get(&url).await {
        Err(mcsm_core::Error::HttpStatus(404)) => return Ok(None),
        file => file?,
    };
    check(&file, id, game, mavens)?;
    Ok(Some(file))
}

/// The official launcher takes this file as it is, so it has to be that of the loader
/// and the game asked for, and name libraries of the loader's makers alone.
fn check(file: &[u8], id: &str, game: &str, mavens: &[&str]) -> Result<()> {
    let unreadable = || Error::BadLoader("its version file cannot be read");
    if file.len() as u64 > MAX_VERSION {
        return Err(unreadable());
    }
    let file: VersionFile = serde_json::from_slice(file).map_err(|_| unreadable())?;
    if file.id != id || file.inherits_from != game {
        return Err(Error::BadLoader("its version file is of another version"));
    }
    let of_the_makers = file.libraries.iter().all(|library| {
        library.downloads.is_none()
            && maven_path(&library.name).is_ok()
            && library
                .url
                .as_deref()
                .is_some_and(|url| mavens.iter().any(|maven| url.starts_with(maven)))
    });
    if !of_the_makers {
        return Err(Error::BadLoader("its version file leads elsewhere"));
    }
    Ok(())
}
