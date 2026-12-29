//! Fitting the files of a server into the folder of its game: the mods, resource
//! packs and shaders the manager lists, and what the modpack of the server has
//! for a player.
//!
//! What the manager says is a stranger's word. Every name, size and address of a
//! list is looked at again before anything is asked for, a file is used only
//! once it has the SHA-512 the list names, and nothing is laid through a link or
//! out of the folder of the game.
//!
//! What is fetched is kept in a store by its hash, which the servers share: a
//! file that is there is not fetched again, and one the manager was sending when
//! it broke off goes on where it stopped. Only when all is there is the folder
//! changed, at once, as the server manager changes the contents of a server
//! ([`mcsm_core::exchange`]): whenever the launcher ends, the folder is as it was
//! or as it was to be, and the next [`plan`] or [`fit`] sees to that first.
//!
//! What the app laid it knows by a record of its own. All else in the folder is
//! the friend's, and is neither moved nor changed nor deleted, but for one thing:
//! a mod of theirs that the server has too is turned off, as the manager turns
//! mods off, and on again once the server has it no longer. The record says that
//! the app did it.

use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use async_trait::async_trait;
use mcsm_core::Error as CoreError;
use mcsm_core::content::Sha512;
use mcsm_core::http::{Artifact, Http};
use mcsm_link::{File, Friend, Pack, Place, Source, is_file_name};
use tokio::io::AsyncRead;
use tokio_util::sync::CancellationToken;

use self::check::Wanted;
use self::look::Looked;
use crate::Result;
use crate::paths::Paths;

mod check;
mod lay;
mod look;
mod options;
mod record;
mod store;

/// The most that the files of one list are together.
pub const MAX_BYTES: u64 = 20 << 30;
/// How the name of a mod ends that is off, as in the server manager.
const OFF: &str = ".disabled";
/// How long it is tried again to move what something holds.
const HELD: Duration = Duration::from_secs(2);
/// The folder of the store among what was fetched.
const STORE: &str = "files";

/// One at a time: they share the store, and a folder is exchanged by one.
static TURN: LazyLock<tokio::sync::Mutex<()>> = LazyLock::new(Default::default);

/// How far a download is: the bytes so far and all of them, if known.
pub type OnBytes<'a> = &'a (dyn Fn(u64, Option<u64>) + Send + Sync);

/// What is outside of the folders of the launcher, so that tests can fake it.
#[async_trait]
pub trait Outside: Send + Sync {
    /// The bytes of a listed file from this one on, as the manager sends them:
    /// who reads them checks their length and their hash.
    async fn sent_by_manager(
        &self,
        sha512: [u8; 64],
        from: u64,
    ) -> mcsm_core::Result<Box<dyn AsyncRead + Send + Unpin>>;

    /// Puts a file of Modrinth's at `dest`.
    async fn download(
        &self,
        file: &Artifact,
        dest: &Path,
        on: OnBytes<'_>,
        cancel: &CancellationToken,
    ) -> mcsm_core::Result<()>;

    /// Whether a game runs from this folder.
    fn runs(&self, folder: &Path) -> bool;

    /// What can still be written to the drive of this folder. `None` if Windows
    /// does not say.
    fn free(&self, folder: &Path) -> Option<u64>;
}

/// The manager of a link and Modrinth itself.
pub struct Real {
    pub friend: Arc<Friend>,
    pub http: Arc<Http>,
    /// Whether a game runs from a folder, as who starts the games knows.
    pub runs: Arc<dyn Fn(&Path) -> bool + Send + Sync>,
}

#[async_trait]
impl Outside for Real {
    async fn sent_by_manager(
        &self,
        sha512: [u8; 64],
        from: u64,
    ) -> mcsm_core::Result<Box<dyn AsyncRead + Send + Unpin>> {
        // Why it is not there is told by how the manager is reached.
        let coming = self.friend.bytes(sha512, from).await;
        Ok(Box::new(coming.map_err(|_| CoreError::Offline)?))
    }

    async fn download(
        &self,
        file: &Artifact,
        dest: &Path,
        on: OnBytes<'_>,
        cancel: &CancellationToken,
    ) -> mcsm_core::Result<()> {
        self.http.download(file, dest, on, cancel).await
    }

    fn runs(&self, folder: &Path) -> bool {
        (self.runs)(folder)
    }

    fn free(&self, folder: &Path) -> Option<u64> {
        mcsm_core::metrics::drive_free(folder)
    }
}

/// The game of one server on this PC.
#[derive(Clone)]
pub struct Game {
    /// Its folder: `games\<8 characters of the manager>-<id of the server>`.
    pub folder: PathBuf,
    /// The last name of that, by which the records of the app know it.
    pub name: String,
    /// Where the app keeps its records.
    pub state: PathBuf,
    /// Where what was fetched is kept by its hash, for all servers.
    pub store: PathBuf,
    pub outside: Arc<dyn Outside>,
    /// What the friend turned off of what the game may be without, by the names
    /// of the list.
    pub off: Vec<(Place, String)>,
    /// The `.minecraft` of the official launcher, of which only `options.txt`
    /// is read.
    pub minecraft: Option<PathBuf>,
}

impl Game {
    /// The game of the server `id` of a manager, in the folders of the launcher.
    /// Nothing is turned off, and no `.minecraft` is known.
    pub fn of(
        paths: &Paths,
        manager: &[u8; 32],
        id: &str,
        outside: Arc<dyn Outside>,
    ) -> Result<Game> {
        let start: String = manager[..4].iter().map(|b| format!("{b:02x}")).collect();
        let name = format!("{start}-{id}");
        // The id comes from the manager.
        if !is_file_name(id) || !is_file_name(&name) {
            return Err(CoreError::BadName(id.to_string()).into());
        }
        Ok(Game {
            folder: paths.games.join(&name),
            name,
            state: paths.state.clone(),
            store: paths.cache.join(STORE),
            outside,
            off: Vec::new(),
            minecraft: None,
        })
    }
}

/// What a fit works with.
pub struct Job {
    /// The bytes that were fetched, and all that are to be.
    pub on: Box<dyn Fn(u64, u64) + Send + Sync>,
    pub cancel: CancellationToken,
}

/// What is to do before the game has what the server has.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    /// The files of the list that are fetched.
    pub fetch: Vec<File>,
    /// How much is fetched, with the modpack's own file and without what came
    /// already. What that file names for a player beside is only known once it is
    /// there, and is not counted.
    pub bytes: u64,
    /// The names of the files of the server that go.
    pub gone: Vec<String>,
    /// What the friend has to download from a page, and is not there yet. The
    /// rest is fitted without it.
    pub by_hand: Vec<Web>,
    pub ask: Ask,
    /// Something the game may not be without is not on the list, so the game may
    /// not get onto the server.
    pub lacking: bool,
}

/// What the friend is asked before [`fit`]: calling it with the plan says that
/// they agreed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ask {
    Nothing,
    /// Nothing was fitted for this server yet.
    First,
    /// The manager sends files of its own that were not there before: their
    /// names, and the title of its modpack.
    NewFromHost(Vec<String>),
}

/// A file that is downloaded from a page of CurseForge's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Web {
    pub title: String,
    pub page: String,
    pub sha512: [u8; 64],
    pub size: u64,
    /// Whether the game may not be without it.
    pub must: bool,
}

/// Looks at what the folder of the game has and tells what is to do. A fit that
/// was broken off is brought to its end or taken back first, unless a game runs
/// from the folder. Nothing else is written, and nothing is asked of anyone.
pub async fn plan(game: &Game, pack: &Pack) -> Result<Plan> {
    let wanted = check::wanted(game, pack)?;
    let _turn = TURN.lock().await;
    let (looked, _) = looked(game, &wanted).await?;
    let (store, pack) = (game.store.clone(), pack.clone());
    blocking(move || Ok(looked.plan(&store, &pack))).await
}

/// Fetches what is lacking and then changes the folder of the game at once. While
/// a game runs from the folder nothing is done ([`CoreError::AlreadyRunning`]).
///
/// `plan` says what the friend agreed to: a file of the manager's own that it
/// does not name is not taken, and nothing is fetched then
/// ([`CoreError::Changed`]). [`CoreError::DiskFull`] names how much room is
/// lacking, before anything is fetched. After any error the folder is as it
/// was, and what was fetched stays for the next time.
pub async fn fit(game: &Game, pack: &Pack, plan: Plan, job: &Job) -> Result<()> {
    let wanted = check::wanted(game, pack)?;
    let _turn = TURN.lock().await;
    if game.outside.runs(&game.folder) {
        return Err(CoreError::AlreadyRunning(game.name.clone()).into());
    }
    let (looked, fetches) = looked(game, &wanted).await?;
    looked.agreed(&plan)?;

    let mut fetched = Fetched::new(game, job, fetches);
    fetched.all().await?;
    // What the modpack has for a player, now that its file is there.
    let own = match looked.pack.clone() {
        Some(modpack) => {
            let (game, wanted) = (game.clone(), wanted.clone());
            blocking(move || lay::own(&game, &wanted, &modpack)).await?
        }
        None => None,
    };
    if let Some(own) = &own {
        fetched.more(own.fetches(&game.store));
        fetched.all().await?;
    }
    fetched.end();

    let (game, cancel) = (game.clone(), job.cancel.clone());
    blocking(move || lay::lay(&game, &wanted, own, &cancel)).await
}

/// Takes a file the friend downloaded into the store, if it is one that the list
/// has them download from a page: `false` for any other. The file itself stays
/// where it is.
pub async fn take(game: &Game, pack: &Pack, from: &Path) -> Result<bool> {
    check::wanted(game, pack)?;
    let by_hand = |from: &Source| matches!(from, Source::Web { .. });
    let files = pack.files.iter().filter(|file| by_hand(&file.from));
    let pack_file = pack.modpack.iter().filter(|pack| by_hand(&pack.from));
    let mut wanted: Vec<(u64, Sha512)> =
        files.map(|file| (file.size, Sha512(file.sha512))).collect();
    wanted.extend(pack_file.map(|pack| (pack.size, Sha512(pack.sha512))));
    let (store, from) = (game.store.clone(), from.to_path_buf());
    let _turn = TURN.lock().await;
    blocking(move || store::take(&store, &from, &wanted)).await
}

/// What the folder has, once a fit that was broken off is settled, and what is
/// to be fetched for it.
async fn looked(game: &Game, wanted: &Wanted) -> Result<(Looked, Vec<Fetch>)> {
    let runs = game.outside.runs(&game.folder);
    let (game, wanted) = (game.clone(), wanted.clone());
    blocking(move || {
        // Nothing is moved under a game that runs.
        if !runs {
            record::settle(&game)?;
        }
        let looked = look::look(&game, &wanted)?;
        let fetches = looked.fetches(&game.store);
        Ok((looked, fetches))
    })
    .await
}

/// Work that reads and writes the disk.
async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    let done = tokio::task::spawn_blocking(work).await;
    done.unwrap_or_else(|_| Err(crate::Error::Closed))
}

/// One file that is fetched into the store.
#[derive(Debug, Clone)]
struct Fetch {
    /// For what is told of it.
    name: String,
    sha512: Sha512,
    size: u64,
    /// How much of it the manager sent already.
    part: u64,
    from: Source,
}

/// The fetching of a fit, and how far it is.
struct Fetched<'a> {
    game: &'a Game,
    job: &'a Job,
    left: Vec<Fetch>,
    done: u64,
    total: u64,
}

impl<'a> Fetched<'a> {
    fn new(game: &'a Game, job: &'a Job, left: Vec<Fetch>) -> Fetched<'a> {
        let mut fetched = Fetched {
            game,
            job,
            left: Vec::new(),
            done: 0,
            total: 0,
        };
        fetched.more(left);
        fetched
    }

    fn more(&mut self, files: Vec<Fetch>) {
        self.total += files.iter().map(|file| file.size - file.part).sum::<u64>();
        self.left.extend(files);
    }

    /// Fetches what is left, one after the other: the manager sends few at a
    /// time, and every one that is open has to be read.
    async fn all(&mut self) -> Result<()> {
        let need = self.total - self.done;
        if need == 0 {
            return Ok(());
        }
        let store = self.game.store.clone();
        blocking(move || store::make(&store)).await?;
        let free = self.game.outside.free(&self.game.store);
        if let Some(free) = free.filter(|free| *free < need) {
            let need = Some(need - free);
            return Err(CoreError::DiskFull { need }.into());
        }
        for file in std::mem::take(&mut self.left) {
            if self.job.cancel.is_cancelled() {
                return Err(CoreError::Cancelled.into());
            }
            let (before, total) = (self.done, self.total);
            let on = |so_far: u64| (self.job.on)(before + so_far.min(file.size - file.part), total);
            store::fetch(self.game, &file, &on, &self.job.cancel).await?;
            self.done += file.size - file.part;
        }
        Ok(())
    }

    fn end(&self) {
        if self.total > 0 {
            (self.job.on)(self.total, self.total);
        }
    }
}

/// A place in the folder of the game, as Windows compares names.
fn key(at: &str) -> String {
    mcsm_link::folded_name(at)
}

/// Where the place `at` of a folder is on the disk.
fn path_of(folder: &Path, at: &str) -> PathBuf {
    at.split('/')
        .fold(folder.to_path_buf(), |path, name| path.join(name))
}

/// The error for something of the disk that could not be read or written.
fn failed(path: &Path) -> impl FnOnce(std::io::Error) -> CoreError + use<> {
    let path = path.to_path_buf();
    |source| match source.kind() {
        std::io::ErrorKind::StorageFull => CoreError::DiskFull { need: None },
        _ => CoreError::Io { path, source },
    }
}
