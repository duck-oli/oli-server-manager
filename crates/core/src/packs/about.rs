//! What the screens ask about modpacks beside making and updating them: what
//! a server was made of, what versions a pack has, what a pack is before a
//! server is made of it, and the files of the user's own that an update kept.

use std::path::PathBuf;
use std::sync::Arc;

use tokio_util::sync::CancellationToken;

use super::archive::hold;
use super::make::sha512_of;
use super::read::read_as;
use super::{Pack, PackNote, Read, Source, kept_dir, kept_settings, read};
use crate::content::modrinth::Version;
use crate::content::{Contents, Sha512};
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

/// Reads a file that `kept_settings` names. Nothing else is read by this.
pub fn read_kept(ctx: &CoreCtx, id: &str, name: &str) -> Result<TextFile> {
    if !kept_settings(ctx, id).iter().any(|kept| kept == name) {
        return Err(Error::BadName(name.to_string()));
    }
    let mine = kept_dir(ctx, id).ok_or_else(|| Error::BadName(id.to_string()))?;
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
            Source::File(file) | Source::Looked { file, .. } => {
                let (file, cancel) = (file.clone(), cancel.clone());
                return blocking(move || {
                    // Held while it is read, so that the hash is of what is
                    // shown: by it the file is known again later.
                    let mut held = hold(&file)?;
                    let seen = sha512_of(&mut held, &file, &cancel)?;
                    Ok(seen_as(read(&file)?, seen))
                })
                .await;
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

/// What was read, with the hash of the file it was read from.
fn seen_as(read: Read, seen: Sha512) -> Read {
    let with = |pack| Pack {
        seen: Some(seen),
        ..pack
    };
    match read {
        Read::Pack(pack) => Read::Pack(with(pack)),
        Read::AskKind(pack) => Read::AskKind(with(pack)),
        Read::NoMods => Read::NoMods,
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
