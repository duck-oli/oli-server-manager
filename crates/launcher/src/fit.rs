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

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::time::{Duration, SystemTime};

use async_trait::async_trait;
use mcsm_core::Error as CoreError;
use mcsm_core::content::Sha512;
use mcsm_core::http::{Artifact, Http};
use mcsm_link::{File, Friend, LoaderKind, Pack, Place, Source, is_file_name};
use tokio::io::AsyncRead;
use tokio::sync::{OwnedMutexGuard, Semaphore};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

use self::check::Wanted;
pub(crate) use self::check::must;
use crate::Result;
use crate::paths::Paths;
use crate::shown::Base;

mod check;
#[cfg(test)]
mod counted;
mod lay;
mod lines;
mod look;
mod options;
mod packs;
mod record;
mod share;
mod store;
mod tidy;

/// The most that the files of one list are together.
pub const MAX_BYTES: u64 = 20 << 30;
/// How the name of a mod ends that is off, as in the server manager.
const OFF: &str = ".disabled";
/// How long it is tried again to move what something holds.
const HELD: Duration = Duration::from_secs(2);
/// The folder of the store among what was fetched.
const STORE: &str = "files";

/// How many files come at a time in the whole launcher, from Modrinth and the
/// managers together. A manager sends no more of its own at a time, so none
/// that has its place here waits for one there.
const AT_A_TIME: usize = 4;
static PLACES: LazyLock<Semaphore> = LazyLock::new(|| Semaphore::new(AT_A_TIME));
/// How long the manager may send nothing of a file before that counts as gone,
/// from when the file has its place among those that come.
const IDLE: Duration = Duration::from_secs(30);

pub(crate) use check::folder_of;
pub(crate) use look::{Entry, listing};
pub(crate) use record::{is_link, written};
pub(crate) use store::copy_new;

/// The turns of the game folders, by their paths as Windows compares them.
static TURNS: LazyLock<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>> =
    LazyLock::new(Default::default);

/// The turn of one game folder: while it is kept, nobody else plans or fits
/// there, and whoever starts a game from the folder takes it first and keeps it
/// until the game runs. So a game never starts in the middle of a fit, and no
/// fit begins under a game that is about to start.
pub struct Turn(#[expect(dead_code, reason = "kept, not read")] OwnedMutexGuard<()>);

/// Waits for the turn of the game folder.
pub async fn turn(folder: &Path) -> Turn {
    Turn(turn_of(folder).lock_owned().await)
}

/// The turn of the game folder if nobody has it now.
pub(crate) fn turn_now(folder: &Path) -> Option<Turn> {
    turn_of(folder).try_lock_owned().ok().map(Turn)
}

fn turn_of(folder: &Path) -> Arc<tokio::sync::Mutex<()>> {
    let mut turns = TURNS.lock().unwrap_or_else(PoisonError::into_inner);
    let name = key(&folder.to_string_lossy());
    turns.entry(name).or_default().clone()
}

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
    /// The connection to the manager, if there is one now.
    pub friend: Arc<dyn Fn() -> Option<Arc<Friend>> + Send + Sync>,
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
        let friend = (self.friend)().ok_or(CoreError::Offline)?;
        let coming = friend.bytes(sha512, from).await;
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
    /// The number of the manager, all of it, and the id of its server: a folder
    /// is one game's only.
    pub manager: [u8; 32],
    pub server: String,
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
    /// The language of Windows, for who has none in those options.
    pub language: Option<String>,
    /// The version of the server's game and its loader, as far as they are known: what of
    /// those options such a game reads.
    pub base: Option<Base>,
    /// The folders of the games of all other servers.
    pub others: Vec<PathBuf>,
}

impl Game {
    /// The game of the server `id` of a manager, in the folders of the launcher.
    /// Nothing is turned off, and neither a `.minecraft` nor its version is known.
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
            manager: *manager,
            server: id.to_string(),
            state: paths.state.clone(),
            store: paths.cache.join(STORE),
            outside,
            off: Vec::new(),
            minecraft: None,
            language: None,
            base: None,
            others: Vec::new(),
        })
    }
}

/// What a fit works with.
#[derive(Clone)]
pub struct Job {
    /// The bytes that were fetched, and all that are to be. Told from several
    /// files at a time.
    pub on: Arc<dyn Fn(u64, u64) + Send + Sync>,
    pub cancel: CancellationToken,
}

/// What is to do before the game has what the server has.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    /// The files of the list that are fetched.
    pub fetch: Vec<File>,
    /// How much is fetched, with the modpack's own file and without what came
    /// already.
    pub bytes: u64,
    /// More than that comes: what the file of the modpack names for a player beside is
    /// only known once it is there, and is counted from then on.
    pub more: bool,
    /// The names of the files of the server that go.
    pub gone: Vec<String>,
    /// What the friend has to download from a page, and is not there yet. While
    /// one of them is one the game may not be without, [`fit`] fetches the rest
    /// and leaves the folder as it is.
    pub by_hand: Vec<Web>,
    pub ask: Ask,
    /// The hashes of the files of the manager's own, and of its modpack, that
    /// would be laid and that the friend has not agreed to yet, also those the
    /// store has already. [`fit`] lays no other.
    pub from_host: Vec<[u8; 64]>,
    pub lacking: Lacks,
    /// The game has all of it, and [`fit`] would do nothing.
    pub settled: bool,
}

/// Whether something the game may not be without is not on the list, or cannot be
/// read, so that the game may not get onto the server. It may be tried: the friend
/// can have it among their own mods.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lacks {
    Nothing,
    /// The list names something this launcher does not know. A newer one would.
    Newer,
    /// So many, as far as their number is known. Only the owner can mend it.
    Owner(Option<usize>),
}

/// What the friend is asked before [`fit`]: calling it with the plan says that
/// they agreed, to the very bytes that [`Plan::from_host`] names.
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

/// Refused where the folder of the game ends in one that is not its own, wherever a link
/// leads. Looked at by who has the turn too: a link can come while that is waited for.
pub(crate) fn is_its_own(game: &Game) -> Result<()> {
    let mut not = game.others.iter().chain(&game.minecraft);
    match not.any(|other| crate::hands::is_in(&game.folder, other)) {
        true => Err(crate::Error::FolderTaken),
        false => Ok(()),
    }
}

/// Looks at what the folder of the game has and tells what is to do. A fit that
/// was broken off is brought to its end or taken back first, unless a game runs
/// from the folder. Nothing else is written, and nothing is asked of anyone. It
/// waits for the turn of the folder, and for no other folder's: `cancel` stops it while
/// it does, and nothing after.
pub async fn plan(game: &Game, pack: &Pack, cancel: &CancellationToken) -> Result<Plan> {
    let wanted = check::wanted(game, pack)?;
    let (game, pack) = (game.clone(), pack.clone());
    // Waited for by who asks: one that is gone or stopped by then does nothing there.
    let waited = cancel.run_until_cancelled(turn(&game.folder)).await;
    let Some(turn) = waited else {
        return Err(CoreError::Cancelled.into());
    };
    to_its_end(async move {
        let _turn = turn;
        blocking(move || {
            is_its_own(&game)?;
            // Nothing is moved under a game that runs.
            let runs = game.outside.runs(&game.folder);
            if !runs {
                record::settle(&game)?;
            }
            let looked = look::look(&game, &wanted)?;
            // What stands in the way of a fit is told by that.
            let settled = !runs && lay::is_settled(&game, &wanted, &looked).unwrap_or(false);
            let own = lay::known(&game, &wanted, &looked);
            Ok(looked.plan(&game.store, &pack, own.as_ref(), settled))
        })
        .await
    })
    .await
}

/// What came of a [`fit`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Fitted {
    /// The file of the modpack is none that is read: nothing of it is there.
    pub pack_unread: bool,
    /// Something is other than it was.
    pub changed: bool,
    /// What the game may be without, and is, as Modrinth has it no more.
    pub gone: Vec<Lost>,
}

/// A file that Modrinth has no more.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lost {
    pub name: String,
    pub sha512: [u8; 64],
    pub size: u64,
}

/// Fetches what is lacking and then changes the folder of the game at once. While
/// a game runs from the folder nothing is done ([`CoreError::AlreadyRunning`]).
///
/// `plan` says what the friend agreed to: a file of the manager's own whose
/// hash it does not name is not taken, and nothing is fetched then
/// ([`CoreError::Changed`]). [`crate::Error::NoRoom`] names how much room is
/// lacking, before anything is fetched. While a file the game may not be without
/// is still for the friend to download, all else is fetched and the folder
/// stays as it is ([`crate::Error::ByHand`]). A file that Modrinth has no more is left out
/// if the game may be without it, and else is [`crate::Error::Gone`]. After any error the folder is as
/// it was, and what was fetched stays for the next time.
///
/// It has the turn of the folder from its first look to its end, and goes on to
/// that end also when nobody waits for it any more: only `job.cancel` stops it.
pub async fn fit(game: &Game, pack: &Pack, plan: Plan, job: &Job) -> Result<Fitted> {
    let wanted = check::wanted(game, pack)?;
    let (game, job) = (game.clone(), job.clone());
    to_its_end(async move {
        let waited = job.cancel.run_until_cancelled(turn(&game.folder)).await;
        let Some(_turn) = waited else {
            return Err(CoreError::Cancelled.into());
        };
        let _using = tidy::in_use(&game.store).await;
        fitted(&game, wanted, plan, &job).await
    })
    .await
}

/// What of the folder of a game is the app's. All else in it is the friend's.
#[derive(Default)]
pub(crate) struct Laid {
    /// The places of the files of the server, as Windows compares names.
    pub(crate) ours: HashSet<String>,
    /// What the mods of the server call themselves.
    pub(crate) ids: HashSet<String>,
    /// The mods of the friend's that the app turned off, as the server has them: what
    /// each was called, by the place it has now.
    pub(crate) turned_off: HashMap<String, String>,
}

/// Reads what the app noted of the folder. Refused where that is of another game.
pub(crate) fn laid(game: &Game) -> Result<Laid> {
    let Some(record) = record::read(game)? else {
        return Ok(Laid::default());
    };
    let mut laid = Laid::default();
    // While an exchange is under way, or was broken off, both count: nothing of the
    // server's is taken for the friend's.
    let coming = record.coming.map(|coming| coming.state);
    for state in [record.now].into_iter().chain(coming) {
        for ours in state.ours {
            laid.ours.insert(key(&ours.at));
            laid.ids.extend(ours.mod_id);
        }
        let turned = state.turned_off.into_iter();
        laid.turned_off
            .extend(turned.map(|one| (key(&one.now), one.was)));
    }
    Ok(laid)
}

/// Whether something was fitted for this game once. Reads the disk.
pub fn was_fitted(game: &Game) -> bool {
    record::read(game).is_ok_and(|record| record.is_some())
}

/// Sets the settings of a game that is about to be started, for whoever has the
/// turn of its folder: what the servers share goes into its `options.txt`, and
/// the resource packs of this one are switched on there. What stands there then
/// is noted, for [`after_games`]. Nothing is written while a game runs from the
/// folder, and nothing of this ever stops a game from starting.
pub async fn before_start(
    game: &Game,
    _turn: &Turn,
    pack: &Pack,
    version: &str,
    loader: Option<LoaderKind>,
) {
    let (game, pack, version) = (game.clone(), pack.clone(), version.to_string());
    let using = tidy::in_use(&game.store).await;
    let set = move || {
        let _using = using;
        share::before_start(&game, &pack, &version, loader);
        Ok(())
    };
    // It only fails where the launcher ends.
    let _ = blocking(set).await;
}

/// Takes what the friend changed in the games that have ended since they were
/// started, to be shared with the others.
pub async fn after_games(state: &Path, runs: impl Fn(&Path) -> bool + Send + 'static) {
    let state = state.to_path_buf();
    let take = move || {
        share::after_games(&state, &runs);
        Ok(())
    };
    let _ = blocking(take).await;
}

/// The servers that the launcher has, by the number of the manager and the id.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Had {
    /// Those of the list: what their lists name is kept, folder or not.
    pub kept: Vec<([u8; 32], String)>,
    /// The folders the friend chose for games.
    pub folders: Vec<([u8; 32], String, PathBuf)>,
}

/// Takes from the store what no game folder and no list of a server uses, a
/// month after it was last used, and after a week what broke off. Nothing goes
/// while files are fitted, a game is started, or `busy` says so. It is silent:
/// what cannot be removed is tried the next time.
pub async fn tidy(
    paths: &Paths,
    had: Had,
    busy: impl Fn() -> bool + Send + 'static,
    now: SystemTime,
) {
    let paths = paths.clone();
    let look = move || {
        tidy::tidy(&paths, &had, &busy, now);
        Ok(())
    };
    let _ = blocking(look).await;
}

/// Has `to_bin` take the folder of a game away, and forgets what was laid there: what
/// comes there next is asked for as the first time. In the turn of the folder all the
/// while, and before anything moves is looked whether it is this game's and none runs
/// from it. Goes on to its end also when nobody waits for it any more.
pub async fn take_away(
    game: &Game,
    to_bin: impl FnOnce(&Path) -> Result<()> + Send + 'static,
) -> Result<()> {
    let game = game.clone();
    to_its_end(async move {
        let _turn = turn(&game.folder).await;
        blocking(move || {
            if game.outside.runs(&game.folder) {
                return Err(CoreError::AlreadyRunning(game.name.clone()).into());
            }
            record::read(&game)?;
            is_its_own(&game)?;
            // What was changed there is taken before it goes.
            share::after_games(&game.state, &|folder| game.outside.runs(folder));
            to_bin(&game.folder)?;
            share::forget(&game);
            crate::own::forget(&game);
            record::forget(&game)
        })
        .await
    })
    .await
}

/// The work of [`fit`], for whoever has the turn of the folder.
async fn fitted(game: &Game, wanted: Wanted, plan: Plan, job: &Job) -> Result<Fitted> {
    let looked = {
        let (game, wanted) = (game.clone(), wanted.clone());
        blocking(move || {
            if game.outside.runs(&game.folder) {
                return Err(CoreError::AlreadyRunning(game.name.clone()).into());
            }
            is_its_own(&game)?;
            record::settle(&game)?;
            let looked = look::look(&game, &wanted)?;
            let fetches = looked.fetches(&game.store);
            let waits = looked.waits_by_hand(&game.store);
            Ok((looked, fetches, waits))
        })
    };
    let (looked, fetches, waits_by_hand) = looked.await?;
    looked.agreed(&plan)?;

    let told = Arc::new(Told::default());
    let mut gone = fetch_all(game, job, &told, fetches).await?;
    // What the modpack has for a player, now that its file is there.
    let own = match looked.pack.clone() {
        Some(modpack) => {
            let (game, wanted, cancel) = (game.clone(), wanted.clone(), job.cancel.clone());
            let new = looked.pack_is_new;
            blocking(move || lay::own(&game, &wanted, &modpack, new, &cancel)).await?
        }
        None => None,
    };
    if let Some(own) = &own {
        for one in fetch_all(game, job, &told, own.fetches(&game.store)).await? {
            // The list can name it, too.
            if gone.iter().all(|other| other.sha512 != one.sha512) {
                gone.push(one);
            }
        }
    }
    let total = told.total.load(Ordering::SeqCst);
    if total > 0 {
        (job.on)(total, total);
    }
    // The game is not left with a part of what it may not be without.
    if waits_by_hand {
        return Err(crate::Error::ByHand);
    }
    let (game, cancel) = (game.clone(), job.cancel.clone());
    let agreed = plan.from_host;
    let pack_unread = own.as_ref().is_some_and(|own| !own.read);
    let work = move || {
        // The pack can name an address for what the list has at another.
        gone.retain(|one| !store::has(&game.store, &Sha512(one.sha512), one.size));
        let changed = lay::lay(&game, &wanted, own, &agreed, &gone, &cancel)?;
        Ok(Fitted {
            pack_unread,
            changed,
            gone,
        })
    };
    blocking(work).await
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
    let using = tidy::in_use(&store).await;
    blocking(move || {
        let _using = using;
        store::take(&store, &from, &wanted)
    })
    .await
}

/// `work` as a task of its own, which goes on to its end with all it holds
/// also when whoever asked for it is gone.
async fn to_its_end<T: Send + 'static>(
    work: impl Future<Output = Result<T>> + Send + 'static,
) -> Result<T> {
    let done = tokio::spawn(work).await;
    done.unwrap_or_else(|_| Err(crate::Error::Closed))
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
    /// Where else it is, for when it is gone from there.
    also: Vec<Source>,
    /// Whether the game may not be without it.
    must: bool,
}

/// Each hash once, as it can be that of several files: with the addresses of all, and
/// needed if one of them is.
fn once_each(all: impl Iterator<Item = Fetch>) -> Vec<Fetch> {
    let mut each: Vec<Fetch> = Vec::new();
    let mut places: HashMap<Sha512, usize> = HashMap::new();
    for one in all {
        let place = *places.entry(one.sha512).or_insert(each.len());
        let Some(had) = each.get_mut(place) else {
            each.push(one);
            continue;
        };
        had.must |= one.must;
        if had.from != one.from && !had.also.contains(&one.from) {
            had.also.push(one.from);
        }
    }
    each
}

/// How far the fetching of a fit is.
#[derive(Default)]
struct Told {
    done: AtomicU64,
    total: AtomicU64,
}

/// Fetches these into the store, a few at a time. After the first that fails
/// no other is begun, and those that are on their way come to their end: what
/// came stays. Tells what is gone from Modrinth and may be: that is no failure.
async fn fetch_all(
    game: &Game,
    job: &Job,
    told: &Arc<Told>,
    files: Vec<Fetch>,
) -> Result<Vec<Lost>> {
    if files.is_empty() {
        return Ok(Vec::new());
    }
    let need: u64 = files.iter().map(|file| file.size - file.part).sum();
    told.total.fetch_add(need, Ordering::SeqCst);
    let store = game.store.clone();
    blocking(move || store::make(&store)).await?;
    has_room(game, &game.store, need)?;
    let stopped = Arc::new(AtomicBool::new(false));
    let mut tasks = JoinSet::new();
    for file in files {
        let (game, job, told) = (game.clone(), job.clone(), told.clone());
        let stopped = stopped.clone();
        tasks.spawn(async move {
            let place = job.cancel.run_until_cancelled(PLACES.acquire()).await;
            let Some(Ok(_place)) = place else {
                return Err(CoreError::Cancelled.into());
            };
            // Another one failed.
            if stopped.load(Ordering::SeqCst) {
                return Ok(None);
            }
            let lacking = file.size - file.part;
            let before = AtomicU64::new(0);
            let on = |so_far: u64| {
                // A download that is begun anew counts from nothing again.
                let so_far = so_far.min(lacking);
                let before = before.swap(so_far, Ordering::SeqCst);
                let done = match so_far >= before {
                    true => {
                        told.done.fetch_add(so_far - before, Ordering::SeqCst) + so_far - before
                    }
                    false => {
                        told.done.fetch_sub(before - so_far, Ordering::SeqCst) + so_far - before
                    }
                };
                (job.on)(done, told.total.load(Ordering::SeqCst));
            };
            let lost = match store::fetch(&game, &file, &on, &job.cancel).await {
                Err(crate::Error::Gone(name)) if !file.must => Some(Lost {
                    name,
                    sha512: file.sha512.0,
                    size: file.size,
                }),
                done => {
                    done?;
                    None
                }
            };
            // Of one that is gone nothing more is to come either.
            on(lacking);
            Ok(lost)
        });
    }
    let (mut failed, mut gone) = (None, Vec::new());
    while let Some(done) = tasks.join_next().await {
        match done.unwrap_or(Err(crate::Error::Closed)) {
            Ok(lost) => gone.extend(lost),
            Err(error) => {
                stopped.store(true, Ordering::SeqCst);
                failed.get_or_insert(error);
            }
        }
    }
    // They end in any order.
    gone.sort_by(|a, b| a.name.cmp(&b.name));
    failed.map_or(Ok(gone), Err)
}

/// Refuses where the drive of `folder` has less room than `need`, and tells how much is
/// lacking.
fn has_room(game: &Game, folder: &Path, need: u64) -> Result<()> {
    match game.outside.free(folder) {
        Some(free) if free < need => Err(crate::Error::NoRoom(need - free)),
        _ => Ok(()),
    }
}

/// A place in the folder of the game, as Windows compares names.
pub(crate) fn key(at: &str) -> String {
    mcsm_link::folded_name(at)
}

/// Where the place `at` of a folder is on the disk.
fn path_of(folder: &Path, at: &str) -> PathBuf {
    at.split('/')
        .fold(folder.to_path_buf(), |path, name| path.join(name))
}

/// The error for something of the disk that could not be read or written.
pub(crate) fn failed(path: &Path) -> impl FnOnce(std::io::Error) -> CoreError + use<> {
    let path = path.to_path_buf();
    |source| match source.kind() {
        std::io::ErrorKind::StorageFull => CoreError::DiskFull { need: None },
        _ => CoreError::Io { path, source },
    }
}
