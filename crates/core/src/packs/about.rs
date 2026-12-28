//! What the screens ask about modpacks beside making and updating them: what
//! a server was made of, what versions a pack has, what a pack is before a
//! server is made of it, and the files of the user's own that an update kept.

use std::path::PathBuf;
use std::sync::Arc;

use tokio_util::sync::CancellationToken;

use super::read::read_as;
use super::update::{MINE, side_dir};
use super::{PackNote, Read, Source, kept_settings, read};
use crate::content::Contents;
use crate::content::modrinth::Version;
use crate::files::{RelPath, ServerFiles, TextFile};
use crate::model::Server;
use crate::{CoreCtx, Error, Result};

/// The loaders a modpack of Modrinth's can be for.
const LOADERS: [&str; 4] = ["fabric", "forge", "neoforge", "quilt"];

/// The modpack that a server was made of.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackAbout {
    pub name: String,
    /// Modrinth's id of the version, for a pack that was taken from there.
    pub version: Option<String>,
    /// The version as people name it.
    pub number: Option<String>,
    /// Modrinth's project, for a pack that was taken from there.
    pub project: Option<String>,
}

/// The modpack that the server `id` was made of, if it was made of one. Reads
/// the disk.
pub fn pack_about(ctx: &CoreCtx, id: &str) -> Option<PackAbout> {
    let note = ctx.contents.record_now(id).pack?;
    let note: PackNote = serde_json::from_value(note).ok()?;
    Some(PackAbout {
        name: note.name,
        version: note.version,
        number: note.number,
        project: note.project,
    })
}

/// The newest of the kept files of `kept_settings` that holds what stood at
/// `place` before an update: one that was kept while another of that place was
/// there has a number before its ending.
pub fn kept_name(kept: &[String], place: &str) -> Option<String> {
    let name_from = place.rfind('/').map_or(0, |slash| slash + 1);
    let dot = place[name_from..].rfind('.').filter(|dot| *dot > 0);
    let (stem, ending) = place.split_at(dot.map_or(place.len(), |dot| name_from + dot));
    let number = |name: &str| {
        if name == place {
            return Some(1);
        }
        let between = name.strip_prefix(stem)?.strip_suffix(ending)?;
        let number = between.strip_prefix(" (")?.strip_suffix(')')?;
        number.parse::<u32>().ok()
    };
    let numbered = kept.iter().filter_map(|name| Some((number(name)?, name)));
    numbered
        .max_by_key(|(number, _)| *number)
        .map(|(_, name)| name.clone())
}

/// Reads a file that `kept_settings` names. Nothing else is read by this.
pub fn read_kept(ctx: &CoreCtx, id: &str, name: &str) -> Result<TextFile> {
    if !kept_settings(ctx, id).iter().any(|kept| kept == name) {
        return Err(Error::BadName(name.to_string()));
    }
    let mine =
        side_dir(&ctx.paths.state, id, MINE).ok_or_else(|| Error::BadName(id.to_string()))?;
    let kept = ctx.store.with_server(id, |server| {
        Ok(Server {
            dir: mine.clone(),
            config: server.config.clone(),
        })
    })?;
    // The folder of the kept files is read as that of a server is: nothing
    // that leads out of it, and no file that is not text.
    ServerFiles::open(&kept, false).read_text(&RelPath::parse(name)?)
}

impl Contents {
    /// The versions of a modpack of Modrinth's that a server can be made of,
    /// newest first: of any game and loader, and none that is for clients only.
    pub async fn modpack_versions(&self, project: &str) -> Result<Vec<Version>> {
        let mut all = self.pack_versions(project, LOADERS.to_vec()).await?;
        all.retain(|version| {
            version.environment.as_deref() != Some("client_only") && version.main_file().is_some()
        });
        Ok(all)
    }

    /// What the modpack of `source` is, for showing it before a server is made
    /// of it. Modrinth's file is downloaded into the cache first, where making
    /// the server finds it. Nothing is written for any server.
    pub async fn look_at_pack(
        self: &Arc<Self>,
        source: &Source,
        cancel: &CancellationToken,
    ) -> Result<Read> {
        let version = match source {
            Source::File(file) => {
                let file = file.clone();
                return blocking(move || read(&file)).await;
            }
            Source::Modrinth { version, .. } => version,
        };
        let file = version.main_file().ok_or(Error::BadPack)?;
        // Only from where Modrinth has its files.
        if !self.is_of_modrinth(&file.url) {
            return Err(Error::BadPack);
        }
        let kept: PathBuf = self
            .cached(
                &file.url,
                "modpack",
                file.sha512,
                file.size,
                &|_, _| {},
                cancel,
            )
            .await?;
        let name = PathBuf::from(&file.name);
        blocking(move || {
            let stem = name.file_stem().unwrap_or_default().to_string_lossy();
            read_as(&kept, &stem, true)
        })
        .await
    }
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    match tokio::task::spawn_blocking(work).await {
        Ok(done) => done,
        Err(broke) => std::panic::resume_unwind(broke.into_panic()),
    }
}

#[cfg(test)]
mod tests {
    use super::kept_name;

    #[test]
    fn the_newest_of_the_kept_files_of_a_place_is_taken() {
        let kept: Vec<String> = [
            "a.d/notes",
            "a.d/notes (2)",
            "c/.hidden",
            "c/.hidden (3)",
            "x (10).toml",
            "x (9).toml",
            "x.toml",
            "x (old).toml",
        ]
        .into_iter()
        .map(String::from)
        .collect();
        let newest = |place| kept_name(&kept, place);
        // A point of a folder or before a name is no ending.
        assert_eq!(newest("a.d/notes").as_deref(), Some("a.d/notes (2)"));
        assert_eq!(newest("c/.hidden").as_deref(), Some("c/.hidden (3)"));
        // By the number and not by the name.
        assert_eq!(newest("x.toml").as_deref(), Some("x (10).toml"));
        assert_eq!(newest("y.toml"), None);
    }
}
