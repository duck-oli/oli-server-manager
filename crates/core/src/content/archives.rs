//! What an old modpack is for, by its own file. A server that an earlier version of
//! the app made of a pack is noted without the game and the mod loader the pack is
//! for, and where the pack's version names several, or none, only the file tells.
//!
//! What a file says is kept by its hash alone, and nothing of it by a server: what a
//! server waits for is told by what is noted of it at that moment. A download goes on
//! as long as somebody holds it, and all who hold it have the one result.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::FutureExt;
use futures_util::future::{BoxFuture, Shared, WeakShared};
use tokio::time::{Instant, timeout};
use tokio_util::sync::CancellationToken;

use super::list::UNUSABLE_FOR;
use super::modrinth::Version;
use super::{Contents, Sha512, kind_of, lock};
use crate::model::ServerKind;
use crate::packs::{self, Source};
use crate::{Error, Result};

/// The file of a modpack that nobody has read yet.
#[derive(Debug, Clone)]
pub struct Archive {
    pub(super) version: Version,
    pub(super) sha512: Sha512,
    /// Whether a friend's game may need what it brings, and it was not tried in vain:
    /// friends wait for such a one.
    pub awaited: bool,
}

/// A download that is held: once all that hold it are dropped, it ends.
pub type Fetching = Shared<BoxFuture<'static, ()>>;

#[derive(Default)]
pub(super) struct Archives(Mutex<HashMap<Sha512, Of>>);

#[derive(Default)]
struct Of {
    comes: Option<WeakShared<BoxFuture<'static, ()>>>,
    said: Option<Said>,
}

#[derive(Clone)]
enum Said {
    /// The game and the kind of server the pack is for, if its file tells.
    For(Option<(String, ServerKind)>),
    /// It could not be had, at that time.
    Failed(Instant),
}

impl Archives {
    /// What the file says the pack is for. `None` while it was not read.
    pub(super) fn read(&self, sha512: &Sha512) -> Option<Option<(String, ServerKind)>> {
        match lock(&self.0).get(sha512)?.said.clone()? {
            Said::For(told) => Some(told),
            Said::Failed(_) => None,
        }
    }

    /// Whether it was tried in vain.
    pub(super) fn has_failed(&self, sha512: &Sha512) -> bool {
        let all = lock(&self.0);
        let said = all.get(sha512).and_then(|of| of.said.as_ref());
        matches!(said, Some(Said::Failed(_)))
    }
}

impl Contents {
    /// The download of the file, begun now unless somebody has it already. It is over
    /// once the file was read or cannot be had, `within` this time of its beginning,
    /// and at once where it was tried a moment ago. [`Self::changed`] tells of it.
    ///
    /// It goes on while it is waited for, and ends with the last who holds it.
    pub fn fetch_archive(self: &Arc<Self>, archive: &Archive, within: Duration) -> Fetching {
        let mut all = lock(&self.archives.0);
        let of = all.entry(archive.sha512).or_default();
        if let Some(comes) = of.comes.as_ref().and_then(WeakShared::upgrade) {
            return comes;
        }
        let rests = match &of.said {
            Some(Said::For(_)) => true,
            Some(Said::Failed(at)) => at.elapsed() < UNUSABLE_FOR,
            None => false,
        };
        if rests {
            return async {}.boxed().shared();
        }
        let (contents, archive) = (self.clone(), archive.clone());
        let fetch = async move {
            let told = timeout(within, contents.archive_says(&archive)).await;
            let said = match told.unwrap_or(Err(Error::Offline)) {
                Ok(told) => Said::For(told),
                Err(error) => {
                    let why = kind_of(&error);
                    tracing::info!("the file of an old modpack cannot be had yet: {why}");
                    Said::Failed(Instant::now())
                }
            };
            if let Some(of) = lock(&contents.archives.0).get_mut(&archive.sha512) {
                of.said = Some(said);
                of.comes = None;
            }
            contents.tell();
        };
        let fetch = fetch.boxed().shared();
        of.comes = fetch.downgrade();
        fetch
    }

    async fn archive_says(
        self: &Arc<Self>,
        archive: &Archive,
    ) -> Result<Option<(String, ServerKind)>> {
        let source = Source::Modrinth {
            project: archive.version.project.clone(),
            version: archive.version.clone(),
        };
        match self.look_at_pack(&source, &CancellationToken::new()).await {
            Ok(packs::Read::Pack(pack)) => Ok(Some((pack.game, pack.kind))),
            Ok(_) | Err(Error::BadPack) => Ok(None),
            Err(error) => Err(error),
        }
    }
}
