//! The way from a server of a manager to a running game: its loader, the files of the
//! game, Java, and the start. What the server wants in the folder of the game is there
//! already when this begins.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use mcsm_core::http::Http;
use mcsm_core::install::Progress;
use mcsm_core::java::JavaStore;
use mcsm_link::{Pack, ServerCard};
use tokio::sync::mpsc::UnboundedSender;
use tokio_util::sync::CancellationToken;

use crate::account::Session;
use crate::game::{self, Home, Launch, Options, Ready};
use crate::loaders::{self, Job, LoaderVersion, Outside, Seen, Web};
use crate::paths::Paths;
use crate::start::{Direct, Running, Start};
use crate::{Error, Result};

/// A server that is to be played on.
pub struct Wish<'a> {
    pub server: &'a ServerCard,
    pub pack: &'a Pack,
    /// The folder of its game, which holds what the pack asks for.
    pub game_dir: &'a Path,
    /// Where the game reaches the server: its own address, or the door on this PC that
    /// leads to it.
    pub address: SocketAddr,
    /// What the friend has set in place of what the manager recommends.
    pub memory_mb: Option<u32>,
    pub jvm: Option<&'a [String]>,
}

/// Makes games ready and starts them, in the folders of the launcher.
pub struct Play {
    minecraft: PathBuf,
    tmp: PathBuf,
    notes: PathBuf,
    home: Home,
    outside: Arc<dyn Outside>,
    seen: Arc<Seen>,
    start: Arc<dyn Start>,
}

impl Play {
    /// With the real publishers, and with what the user's `.minecraft` has already.
    pub fn new(paths: &Paths, http: Arc<Http>) -> Result<Play> {
        let web = Web::new(http, Arc::new(JavaStore::new(&paths.core())));
        let theirs = std::env::var_os("APPDATA")
            .map(|folder| PathBuf::from(folder).join(".minecraft"))
            .filter(|folder| folder.is_absolute() && folder.is_dir());
        Ok(Play::with(paths, Arc::new(web), Home { theirs }))
    }

    /// With publishers that are given, for tests.
    pub fn with(paths: &Paths, outside: Arc<dyn Outside>, home: Home) -> Play {
        Play {
            minecraft: paths.minecraft.clone(),
            tmp: paths.tmp.clone(),
            notes: paths.state.join("loaders"),
            home,
            outside,
            seen: Arc::default(),
            start: Arc::new(Direct::new(&paths.state)),
        }
    }

    /// Makes everything ready and starts the game. `tx` has to be read meanwhile, see
    /// [`Job::tx`]. The first time takes minutes, and a session may not last that long:
    /// then rather [`Play::ready`], a new session, and [`Play::go`].
    pub async fn start(
        &self,
        wish: &Wish<'_>,
        session: &Session,
        tx: UnboundedSender<Progress>,
        cancel: &CancellationToken,
    ) -> Result<Running> {
        let ready = self.ready(wish, tx, cancel).await?;
        self.go(&ready, session).await
    }

    /// The first half of [`Play::start`]. Refused while a game runs, whose files it
    /// could change.
    pub async fn ready(
        &self,
        wish: &Wish<'_>,
        tx: UnboundedSender<Progress>,
        cancel: &CancellationToken,
    ) -> Result<Ready> {
        let loader = self.loader(wish.server, tx.clone(), cancel).await?;
        self.game(wish, loader, tx, cancel).await
    }

    /// The loader of a server alone, if it has one: the beginning of [`Play::ready`].
    pub async fn loader(
        &self,
        server: &ServerCard,
        tx: UnboundedSender<Progress>,
        cancel: &CancellationToken,
    ) -> Result<Option<LoaderVersion>> {
        self.none_runs()?;
        let job = self.job(tx, cancel);
        Ok(match &server.loader {
            Some(loader) => Some(loaders::ready(&server.game, loader, &job).await?),
            None => None,
        })
    }

    /// The game with its loader, which is ready: the rest of [`Play::ready`].
    pub async fn game(
        &self,
        wish: &Wish<'_>,
        loader: Option<LoaderVersion>,
        tx: UnboundedSender<Progress>,
        cancel: &CancellationToken,
    ) -> Result<Ready> {
        self.none_runs()?;
        let job = self.job(tx, cancel);
        game::ready(&launch(wish, loader), &self.home, &job).await
    }

    /// How much [`Play::ready`] would download, by its parts. That of the loader is
    /// only about right.
    pub async fn need(&self, wish: &Wish<'_>, cancel: &CancellationToken) -> Result<Sizes> {
        let (tx, _unheard) = tokio::sync::mpsc::unbounded_channel();
        let loader = match &wish.server.loader {
            Some(loader) => loaders::about(&wish.server.game, loader, &self.minecraft).await,
            None => 0,
        };
        let need = game::need(&launch(wish, None), &self.home, &self.job(tx, cancel)).await?;
        Ok(Sizes {
            loader,
            game: need.bytes,
            java: need.java,
        })
    }

    /// The files are not changed under a game that runs.
    fn none_runs(&self) -> Result<()> {
        match self.running() {
            Some(_) => Err(Error::GameOpen),
            None => Ok(()),
        }
    }

    fn job(&self, tx: UnboundedSender<Progress>, cancel: &CancellationToken) -> Job {
        Job {
            minecraft: self.minecraft.clone(),
            tmp: self.tmp.clone(),
            notes: self.notes.clone(),
            outside: self.outside.clone(),
            tx,
            cancel: cancel.clone(),
            seen: self.seen.clone(),
        }
    }

    /// The second half of [`Play::start`].
    pub async fn go(&self, ready: &Ready, session: &Session) -> Result<Running> {
        self.start.start(ready, session).await
    }

    /// The game that runs, also one that was started before the launcher was.
    pub fn running(&self) -> Option<Running> {
        self.start.running()
    }
}

/// What is to be downloaded for a game, beside the files of its server.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Sizes {
    pub loader: u64,
    pub game: u64,
    pub java: u64,
}

impl Sizes {
    pub fn all(self) -> u64 {
        self.loader + self.game + self.java
    }
}

/// The steps the memory of a game goes in, the least it gets, and what is left to Windows
/// at the most.
pub const STEP: u32 = 512;
pub const LEAST: u32 = 1024;
const FOR_WINDOWS: u32 = 2048;
/// Taken where Windows does not say how much memory there is.
const ASSUMED: u32 = 8192;

/// How much a game may have of the memory of a PC.
pub fn most(pc_mb: u32) -> u32 {
    let pc_mb = if pc_mb == 0 { ASSUMED } else { pc_mb };
    (pc_mb.saturating_sub(FOR_WINDOWS) / STEP * STEP).max(LEAST)
}

/// How much memory a game gets: what the friend chose, or else what its manager
/// recommends, as far as this PC has it to give.
pub fn memory(chosen: Option<u32>, recommended: u32, pc_mb: u32) -> u32 {
    chosen.unwrap_or(recommended.min(most(pc_mb)))
}

fn launch(wish: &Wish<'_>, loader: Option<LoaderVersion>) -> Launch {
    Launch {
        game: wish.server.game.clone(),
        loader,
        game_dir: wish.game_dir.to_path_buf(),
        address: Some(wish.address),
        memory_mb: memory(wish.memory_mb, wish.pack.memory_mb, crate::win::memory_mb()),
        jvm: match wish.jvm {
            Some(own) => Options::OfFriend(own.to_vec()),
            None => Options::OfManager(wish.pack.jvm.clone()),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_keeps_its_memory_unless_the_friend_chose_otherwise() {
        assert_eq!(memory(None, 4096, 16_384), 4096);
        assert_eq!(memory(None, 4096, 4096), 2048);
        assert_eq!(memory(None, 8192, 8192), 6144);
        assert_eq!(memory(None, 4096, 2048), 1024);
        // Nobody knows how much there is.
        assert_eq!(memory(None, 8192, 0), 6144);
        assert_eq!(memory(Some(4096), 2048, 4096), 4096);
        assert_eq!(most(16_384), 14_336);
    }
}
