//! The files of the game, made ready without a window: what a version names is put into
//! the launcher's own folder, in the order the official launcher has them there, and
//! told to [`crate::start`]. A file is used only if it has the size and the SHA-1 that
//! were told of it, and is put in its place whole. So after a break only what is missing
//! is fetched. What the friend has in `.minecraft` already is copied from there; nothing
//! is ever written into that folder.

use std::collections::HashMap;
use std::fs::File;
use std::io::ErrorKind;
use std::net::SocketAddr;
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};

use mcsm_core::http::{Artifact, Hash};
use mcsm_core::install::{Progress, Step};
use mcsm_core::store::{read_up_to, write_atomic};
use tokio::sync::mpsc::UnboundedSender;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
};

use self::args::Pc;
use self::files::{Assets, Version, VersionFile, Wanted};
use crate::count::{Does, count};
use crate::loaders::{Job, LoaderVersion, MAX_VERSION, Right, blocking, failed, is_plain, sha1_of};
use crate::paths::APP_ID;
use crate::start::memory_mb;
use crate::{Error, Result};

mod args;
#[cfg(test)]
mod counted;
mod files;
#[cfg(test)]
mod trial;

pub(crate) use args::{fill, in_code_page};

const MANIFEST: &str = "https://piston-meta.mojang.com/mc/game/version_manifest_v2.json";
/// Where Java keeps what is temporary, among the files of the game, if the user's own
/// Temp is of no use to it: see `args::away_from_temp`.
const TMP: &str = "tmp";
/// The first Java that reads its arguments from a file.
const TAKES_FILES: u32 = 9;
/// How many files are fetched, and how many looked through, at the same time.
const FETCHED_AT_ONCE: usize = 12;
const READ_AT_ONCE: usize = 4;

/// One at a time, as they write into one folder.
static TURN: LazyLock<Arc<tokio::sync::Mutex<()>>> = LazyLock::new(Arc::default);

/// The turn of one who works there. What writes holds it too, as it can go on after the
/// one who asked for it has been given up.
type Turn = Arc<tokio::sync::OwnedMutexGuard<()>>;

async fn my_turn(job: &Job) -> Result<Turn> {
    let turn = async { Ok(TURN.clone().lock_owned().await) };
    Ok(Arc::new(job.stoppable(turn).await?))
}

/// Does `work` on a thread of its own, which has its turn until it is through.
async fn in_turn<T: Send + 'static>(turn: &Turn, work: impl FnOnce() -> T + Send + 'static) -> T {
    let turn = turn.clone();
    blocking(move || {
        let _turn = turn;
        work()
    })
    .await
}

/// A game to be started.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Launch {
    /// The version of the game, such as `1.20.1`.
    pub game: String,
    /// The loader, which [`crate::loaders::ready`] has made ready in the same folder.
    pub loader: Option<LoaderVersion>,
    pub game_dir: PathBuf,
    /// The server that is joined right away, if one is.
    pub address: Option<SocketAddr>,
    pub memory_mb: u32,
    pub jvm: Options,
}

/// Options for Java, by who wants them. What is not given to it is told in
/// [`Ready::left_out`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Options {
    /// What the manager recommends: only what [`mcsm_link::jvm_allowed`] lets through.
    OfManager(Vec<String>),
    /// What the friend has typed: all but what could run a program.
    OfFriend(Vec<String>),
}

/// What is there on this PC besides the folders of a [`Job`].
#[derive(Debug, Clone, Default)]
pub struct Home {
    /// The folder of the official launcher, `.minecraft`, which is only read. `None` if
    /// there is none.
    pub theirs: Option<PathBuf>,
}

/// What is still to be fetched.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Need {
    /// Without the few files of Fabric and Quilt whose size nobody tells, and without
    /// Java.
    pub bytes: u64,
    /// What its Java takes, if it is not there.
    pub java: u64,
    pub files: usize,
}

/// A game that can be started, by [`crate::start::Start`].
#[derive(Clone)]
pub struct Ready {
    /// Options for Java that are not given to it.
    pub left_out: Vec<String>,
    pub(crate) java: PathBuf,
    pub(crate) game_dir: PathBuf,
    pub(crate) jvm: Jvm,
    pub(crate) main_class: String,
    /// The arguments of the game, with `${…}` still in them: who plays is only told at
    /// the start.
    pub(crate) game: Vec<String>,
    /// What stands for these, but for who plays.
    pub(crate) values: HashMap<&'static str, String>,
    /// Asked right before the game is let run.
    pub(crate) offer: Option<Offer>,
}

/// Tells whether a game is still to be started. Neither the disk nor the net is waited
/// for in it.
pub type Offer = Arc<dyn Fn() -> bool + Send + Sync>;

/// What stands for the address in the arguments of a version that has none of its own.
const SERVER: &str = "oli_server";
const PORT: &str = "oli_port";

/// All that stands for the address of a server.
fn joining(address: Option<SocketAddr>) -> [(&'static str, String); 3] {
    let told = |tell: fn(SocketAddr) -> String| address.map(tell).unwrap_or_default();
    [
        ("quickPlayMultiplayer", told(|it| it.to_string())),
        (SERVER, told(|it| it.ip().to_string())),
        (PORT, told(|it| it.port().to_string())),
    ]
}

impl Ready {
    /// Has a game that was made ready with an address go to this one: where a server is
    /// reached is known for certain only right before the start.
    pub fn join(&mut self, address: SocketAddr) {
        self.values.extend(joining(Some(address)));
    }

    /// Has the game run only if this says so at the very last: to write down what is
    /// started takes its time. See [`Error::NoOffer`].
    pub fn only_if(&mut self, offer: Offer) {
        self.offer = Some(offer);
    }
}

/// How Java is told its own arguments.
#[derive(Clone)]
pub(crate) enum Jvm {
    /// In its command, for a Java that knows no other way.
    Words(Vec<String>),
    /// In a file with these contents: the class path can be longer than a command.
    File(Vec<u8>),
}

/// What is to be fetched before the game can be made ready, as far as the files that are
/// there tell by their sizes: [`ready`] reads them. It fetches the lists that tell of it,
/// which stay.
pub async fn need(launch: &Launch, home: &Home, job: &Job) -> Result<Need> {
    let _turn = my_turn(job).await?;
    let plan = Plan::new(launch, home, job, Look::Sizes).await?;
    let major = plan.version.java;
    let java = async { Ok(job.outside.java_size(major, &job.cancel).await?) };
    // Java goes first, as its publisher takes longer than the disk.
    let (java, missing) = tokio::join!(
        biased;
        job.stoppable(java),
        look(&plan, home, job, Look::Sizes),
    );
    let (missing, java) = (missing?, java?);
    let fetched = || missing.iter().filter(|(_, place)| *place == Place::Nowhere);
    Ok(Need {
        java,
        bytes: fetched().filter_map(|(file, _)| file.size).sum(),
        files: fetched().count(),
    })
}

/// Makes a game ready to be started: its files, its Java and its arguments.
pub async fn ready(launch: &Launch, home: &Home, job: &Job) -> Result<Ready> {
    if !launch.game_dir.is_absolute() {
        return Err(Error::BadFolder);
    }
    can_be_told(&job.minecraft)?;
    let turn = my_turn(job).await?;
    job.tell(Progress::Step(Step::Download));
    let plan = Plan::new(launch, home, job, Look::Whole).await?;
    // Told before anything large is fetched for a folder that is of no use.
    let words = plan.words(launch, job)?;
    let major = plan.version.java;
    let java = async {
        job.outside.look_at_java(major, &job.cancel).await;
        Ok(())
    };
    let (_, missing) = tokio::join!(
        biased;
        job.stoppable(java),
        look(&plan, home, job, Look::Whole),
    );
    let missing = copy_theirs(missing?, home, job, &turn).await?;
    fetch(missing, job, &turn).await?;

    going_on(&job.cancel)?;
    job.tell(Progress::Step(Step::Java));
    let on = |done: u64, total: Option<u64>| job.tell(Progress::Bytes { done, total });
    let java = job
        .stoppable(async { Ok(job.outside.java(major, &on, &job.cancel).await?) })
        .await?;
    if !java.is_absolute() {
        return Err(Error::BadHome);
    }

    going_on(&job.cancel)?;
    job.tell(Progress::Step(Step::Finish));
    let (minecraft, game_dir) = (job.minecraft.clone(), launch.game_dir.clone());
    let cancel = job.cancel.clone();
    let main_class = plan.version.main_class.clone();
    in_turn(&turn, move || plan.lay_out(&minecraft, &game_dir, &cancel)).await?;
    going_on(&job.cancel)?;
    Ok(Ready {
        left_out: words.left_out,
        java,
        game_dir: launch.game_dir.clone(),
        jvm: words.jvm,
        main_class,
        game: words.game,
        values: words.values,
        offer: None,
    })
}

/// A version with all that is known of it.
struct Plan {
    /// Its name, which is that of the loader if there is one.
    id: String,
    version: Version,
    assets: Assets,
    /// The files that were read already and are right.
    right: Right,
}

/// How the files that are there are looked at.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Look {
    Sizes,
    /// Each is read, unless that was done for this very start.
    Whole,
}

struct WordsOf {
    jvm: Jvm,
    game: Vec<String>,
    values: HashMap<&'static str, String>,
    left_out: Vec<String>,
}

impl Plan {
    async fn new(launch: &Launch, home: &Home, job: &Job, how: Look) -> Result<Plan> {
        let game = &launch.game;
        if !is_plain(game) {
            return Err(mcsm_core::Error::UnknownVersion(game.clone()).into());
        }
        let loader = match &launch.loader {
            Some(loader) => Some(loader_file(&job.minecraft, &loader.id, game)?),
            None => None,
        };
        // Asked for the sizes, it is not asked for again right after for the files.
        let known = job.seen.take_versions().filter(|_| how == Look::Whole);
        let manifest = match known {
            Some(manifest) => Ok(manifest),
            None => job.stoppable(get(job, MANIFEST)).await,
        };
        let way = Path::new("versions")
            .join(game)
            .join(format!("{game}.json"));
        let text = match manifest {
            Ok(manifest) => {
                let (url, sha1) = files::listed_in(&manifest, game)?;
                if how == Look::Sizes {
                    job.seen.keep_versions(manifest);
                }
                let file = Wanted {
                    way,
                    url: Some(url),
                    sha1: Some(sha1),
                    size: None,
                };
                list(&file, home, job).await?
            }
            Err(error) => {
                going_on(&job.cancel)?;
                // A game that is there needs no net. Its hash was looked at when it was
                // laid, and the files it names are looked at as always.
                laid(&job.minecraft.join(way), game).ok_or(error)?
            }
        };
        let file: VersionFile = serde_json::from_slice(&text)
            .map_err(|_| Error::BadVersion("its file cannot be read"))?;
        if file.id != *game {
            return Err(Error::BadVersion("its file is of another version"));
        }
        let mut version = Version::new(file, loader, launch.address.is_some())?;
        let mut right = match how {
            Look::Whole => job.seen.take_right(),
            Look::Sizes => Right::new(),
        };
        for file in &mut version.files {
            ask_for_sha1(file, job, &mut right).await?;
        }
        let assets = Assets::read(&list(&version.index, home, job).await?)?;
        Ok(Plan {
            id: match &launch.loader {
                Some(loader) => loader.id.clone(),
                None => game.clone(),
            },
            version,
            assets,
            right,
        })
    }

    fn all_files(&self) -> Vec<Wanted> {
        let mut files = self.version.files.clone();
        files.push(self.version.game_jar.clone());
        files.extend(self.assets.files());
        files
    }

    /// What Java and the game are told.
    fn words(&self, launch: &Launch, job: &Job) -> Result<WordsOf> {
        let version = &self.version;
        let at = |way: &Path| text(&job.minecraft.join(way));
        // Under the name of the version, by which a loader knows it among the libraries.
        let jar = at(&files::jar(&self.id))?;
        let mut classpath = Vec::new();
        for way in &version.classpath {
            classpath.push(at(way)?);
        }
        classpath.push(jar.clone());
        let game_dir = text(&launch.game_dir)?;
        let named_assets = if self.assets.map_to_resources {
            text(&resources(&launch.game_dir))?
        } else if self.assets.is_virtual {
            at(&named_way(&version.index_id))?
        } else {
            at(Path::new("assets"))?
        };
        let mut values = HashMap::from([
            ("version_name", self.id.clone()),
            ("version_type", version.kind.clone()),
            ("game_directory", game_dir),
            ("assets_root", at(Path::new("assets"))?),
            ("game_assets", named_assets),
            ("assets_index_name", version.index_id.clone()),
            ("user_type", "msa".to_owned()),
            // The game reads it as a list.
            ("user_properties", "{}".to_owned()),
            ("natives_directory", at(&natives_way(&self.id))?),
            ("library_directory", at(Path::new("libraries"))?),
            ("launcher_name", APP_ID.to_owned()),
            ("launcher_version", env!("CARGO_PKG_VERSION").to_owned()),
            ("classpath", classpath.join(";")),
            ("classpath_separator", ";".to_owned()),
            ("primary_jar", jar),
        ]);
        values.extend(joining(launch.address));

        let mut jvm = version.jvm.clone();
        for word in &mut jvm {
            *word = fill(word, |name| values.get(name).map(String::as_str));
        }
        if let Some((argument, way)) = &version.log {
            let path = at(way)?;
            jvm.push(fill(argument, |name| {
                (name == "path").then_some(path.as_str())
            }));
        }
        // Before what is chosen here, which counts where both say the same.
        let (natives, tmp) = (at(&natives_way(&self.id))?, at(Path::new(TMP))?);
        let away = args::away_from_temp(&std::env::temp_dir(), &jvm, &natives, &tmp);
        jvm.extend(away);
        let (wanted, may_come): (_, fn(&str) -> bool) = match &launch.jvm {
            Options::OfManager(wanted) => (wanted, mcsm_link::jvm_allowed),
            Options::OfFriend(wanted) => (wanted, |_| true),
        };
        let (given, left_out): (Vec<String>, Vec<String>) = wanted
            .iter()
            .cloned()
            .partition(|option| may_come(option) && args::may_be_given(option));
        // Of two the last counts: ours comes behind that of the version, and what is
        // chosen here behind all.
        if let Some(list) = &version.of_mojang {
            let pc = Pc {
                windows: args::this_windows(),
                memory_mb: crate::win::memory_mb(),
            };
            let others = [jvm.as_slice(), &given].concat();
            jvm.extend(args::of_mojang(list, pc, launch.memory_mb, &others));
        }
        jvm.push(args::memory(launch.memory_mb, memory_mb()));
        jvm.extend(given);

        let mut game = version.game.clone();
        // From 1.20 on the file says how a server is joined.
        if launch.address.is_some() && !game.iter().any(|word| word == "--quickPlayMultiplayer") {
            game.extend([
                "--server".to_owned(),
                format!("${{{SERVER}}}"),
                "--port".to_owned(),
                format!("${{{PORT}}}"),
            ]);
        }

        if args::in_code_page(&values["game_directory"]).is_none() {
            return Err(Error::BadFolder);
        }
        // The folder of the launcher can be told, so it is the version that names it.
        let odd = || Error::BadVersion("Java cannot be told a word of it");
        let told = jvm.iter().chain(values.values());
        if told.into_iter().any(|it| args::in_code_page(it).is_none()) {
            return Err(odd());
        }
        let jvm = if version.java >= TAKES_FILES {
            Jvm::File(args::file_of(&jvm).ok_or_else(odd)?)
        } else {
            Jvm::Words(jvm)
        };
        Ok(WordsOf {
            jvm,
            game,
            values,
            left_out,
        })
    }

    /// Puts what the game looks for under other names where it does, once all files are
    /// there.
    fn lay_out(self, minecraft: &Path, game_dir: &Path, cancel: &CancellationToken) -> Result<()> {
        going_on(cancel)?;
        std::fs::create_dir_all(game_dir).map_err(failed(game_dir))?;
        let natives = minecraft.join(natives_way(&self.id));
        std::fs::create_dir_all(&natives).map_err(failed(&natives))?;
        // Java makes no folder for what is temporary.
        if args::is_lacking(&std::env::temp_dir()) {
            let tmp = minecraft.join(TMP);
            std::fs::create_dir_all(&tmp).map_err(failed(&tmp))?;
        }
        for library in &self.version.natives {
            going_on(cancel)?;
            library.unpack(minecraft, &natives)?;
        }
        going_on(cancel)?;

        let game = &self.version.game_jar;
        let (from, to) = (
            minecraft.join(&game.way),
            minecraft.join(files::jar(&self.id)),
        );
        if from != to && !is_one(&from, &to) && !fits(&to, game).map_err(failed(&to))? {
            match std::fs::remove_file(&to) {
                Err(error) if error.kind() != ErrorKind::NotFound => {
                    return Err(failed(&to)(error).into());
                }
                _ => {}
            }
            // It takes no room of its own, where the disk can do that.
            if std::fs::hard_link(&from, &to).is_err() {
                copy(&from, &to, game)?;
            }
        }

        let mut folders = Vec::new();
        if self.assets.is_virtual {
            folders.push(minecraft.join(named_way(&self.version.index_id)));
        }
        if self.assets.map_to_resources {
            folders.push(resources(game_dir));
        }
        for folder in folders {
            for (name, file) in self.assets.named()? {
                going_on(cancel)?;
                let to = folder.join(name);
                if !fits(&to, &file).map_err(failed(&to))? {
                    copy(&minecraft.join(&file.way), &to, &file)?;
                }
            }
        }
        Ok(())
    }
}

/// Where the code of the old libraries is unpacked, and new ones unpack theirs.
fn natives_way(id: &str) -> PathBuf {
    Path::new("natives").join(id)
}

/// Where the assets have their names, for the versions that look for these.
fn named_way(index: &str) -> PathBuf {
    Path::new("assets").join("virtual").join(index)
}

/// The same for the oldest ones, in the folder of the game.
fn resources(game_dir: &Path) -> PathBuf {
    game_dir.join("resources")
}

/// Fails if Java cannot be told the folder of the launcher. A short name for it is no way
/// out: Java makes the long one of it again where it loads its own libraries and those of
/// the game.
pub(crate) fn can_be_told(launcher: &Path) -> Result<()> {
    let told = launcher.to_str().and_then(args::in_code_page);
    told.map(drop).ok_or(Error::BadHome)
}

/// A path as it is told to Java.
fn text(path: &Path) -> Result<String> {
    let text = path.to_str().ok_or(Error::BadFolder)?;
    Ok(text.replace('/', r"\"))
}

/// The version file that a loader's installer or maker gave.
fn loader_file(minecraft: &Path, id: &str, game: &str) -> Result<VersionFile> {
    if !is_plain(id) {
        return Err(Error::NoVersion);
    }
    let path = minecraft
        .join("versions")
        .join(id)
        .join(format!("{id}.json"));
    let text = match read_up_to(&path, MAX_VERSION) {
        Err(error) if error.kind() == ErrorKind::NotFound => return Err(Error::NoVersion),
        text => text.map_err(failed(&path))?,
    };
    let file: VersionFile = serde_json::from_slice(&text).map_err(|_| Error::NoVersion)?;
    if file.id != id || file.inherits_from.as_deref() != Some(game) {
        return Err(Error::NoVersion);
    }
    Ok(file)
}

/// The version file of the game at `path`, if one that names this very version is there.
fn laid(path: &Path, game: &str) -> Option<Vec<u8>> {
    let text = read_up_to(path, MAX_VERSION).ok()?;
    let file: VersionFile = serde_json::from_slice(&text).ok()?;
    (file.id == game).then_some(text)
}

async fn get(job: &Job, url: &str) -> Result<Vec<u8>> {
    Ok(job.outside.get(url).await?)
}

/// The text of a list with a known hash, which is put in its place if it is not there.
async fn list(file: &Wanted, home: &Home, job: &Job) -> Result<Vec<u8>> {
    let ours = job.minecraft.join(&file.way);
    let right = |text: &Vec<u8>| {
        let sha1 = file.sha1.as_deref().unwrap_or_default();
        sha1_of(text).eq_ignore_ascii_case(sha1)
            && file.size.is_none_or(|size| size == text.len() as u64)
    };
    let read = |path: &Path| read_up_to(path, MAX_VERSION).ok().filter(right);
    if let Some(text) = read(&ours) {
        return Ok(text);
    }
    let theirs = home.theirs.as_ref().map(|it| it.join(&file.way));
    let text = match theirs.and_then(|path| read(&path)) {
        Some(text) => text,
        None => {
            let url = file.url.as_deref().unwrap_or_default();
            job.stoppable(get(job, url)).await?
        }
    };
    if !right(&text) {
        return Err(mismatch(&ours));
    }
    put(&ours, &text)?;
    Ok(text)
}

/// Finds out the hash of a library that its version file tells none of, which lies
/// beside it at its maker's. It is kept beside ours too, and asked for again only when
/// that is not the file it speaks of.
async fn ask_for_sha1(file: &mut Wanted, job: &Job, right: &mut Right) -> Result<()> {
    let (Some(url), None) = (&file.url, &file.sha1) else {
        return Ok(());
    };
    let ours = job.minecraft.join(&file.way);
    let mut name = ours.clone().into_os_string();
    name.push(".sha1");
    let kept = PathBuf::from(name);
    if let Some(sha1) = read_up_to(&kept, 1024).ok().and_then(|it| sha1_in(&it)) {
        file.sha1 = Some(sha1.clone());
        if fits(&ours, file).map_err(failed(&ours))? {
            right.insert(file.way.clone(), sha1);
            return Ok(());
        }
    }
    let told = job.stoppable(get(job, &format!("{url}.sha1"))).await?;
    let sha1 = sha1_in(&told).ok_or(Error::BadVersion("a hash is none"))?;
    put(&kept, sha1.as_bytes())?;
    file.sha1 = Some(sha1);
    Ok(())
}

/// The hash that such a file begins with.
fn sha1_in(text: &[u8]) -> Option<String> {
    let word = std::str::from_utf8(text).ok()?.split_whitespace().next()?;
    let is_one = word.len() == 40 && word.bytes().all(|it| it.is_ascii_hexdigit());
    is_one.then(|| word.to_owned())
}

fn put(path: &Path, bytes: &[u8]) -> Result<()> {
    make_above(path)?;
    Ok(write_atomic(path, bytes)?)
}

fn make_above(path: &Path) -> Result<()> {
    let folder = path.parent().expect("it is in a folder");
    Ok(std::fs::create_dir_all(folder).map_err(failed(folder))?)
}

fn going_on(cancel: &CancellationToken) -> Result<()> {
    match cancel.is_cancelled() {
        true => Err(mcsm_core::Error::Cancelled.into()),
        false => Ok(()),
    }
}

fn mismatch(path: &Path) -> Error {
    let file = path.file_name().unwrap_or_default();
    let file = file.to_string_lossy().into_owned();
    mcsm_core::Error::HashMismatch { file }.into()
}

/// Whether the file at `path` is the one that is wanted. One that is there and cannot be
/// read is an error.
fn fits(path: &Path, wanted: &Wanted) -> std::io::Result<bool> {
    if !is_as_large(path, wanted)? {
        return Ok(false);
    }
    match &wanted.sha1 {
        Some(sha1) => {
            count(Does::Reads, path);
            Hash::Sha1(sha1.clone()).matches(File::open(path)?)
        }
        None => Ok(true),
    }
}

/// Whether a file of the size that is wanted is at `path`.
fn is_as_large(path: &Path, wanted: &Wanted) -> std::io::Result<bool> {
    match path.metadata() {
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        found => {
            let found = found?;
            Ok(found.is_file() && wanted.size.is_none_or(|size| size == found.len()))
        }
    }
}

/// Whether the two are names of one file on the disk.
fn is_one(one: &Path, other: &Path) -> bool {
    let which = |path: &Path| {
        let file = File::open(path).ok()?;
        // SAFETY: a structure of numbers, for which zeroes are values.
        let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: the handle stays open for the call, which fills `info`.
        let told = unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) };
        let number = (info.nFileIndexHigh, info.nFileIndexLow);
        (told != 0).then_some((info.dwVolumeSerialNumber, number))
    };
    which(one).is_some_and(|it| which(other) == Some(it))
}

/// Copies a file into its place, whole; whether it could be read and the copy is what is
/// wanted, else there is none.
fn copy_if_right(from: &Path, to: &Path, wanted: &Wanted) -> Result<bool> {
    make_above(to)?;
    let Ok(mut source) = File::open(from) else {
        return Ok(false);
    };
    // In its long form, so that a long way is no hindrance.
    let folder = to.parent().expect("it is in a folder");
    let folder = std::fs::canonicalize(folder).map_err(failed(folder))?;
    let to = &folder.join(to.file_name().unwrap_or_default());
    let mut part = tempfile::NamedTempFile::new_in(&folder).map_err(failed(&folder))?;
    std::io::copy(&mut source, &mut part).map_err(failed(to))?;
    // The copy is looked at, as the other may be written to meanwhile.
    if !fits(part.path(), wanted).map_err(failed(to))? {
        return Ok(false);
    }
    part.persist(to).map_err(|error| failed(to)(error.error))?;
    Ok(true)
}

fn copy(from: &Path, to: &Path, wanted: &Wanted) -> Result<()> {
    match copy_if_right(from, to, wanted)? {
        true => Ok(()),
        false => Err(mismatch(to)),
    }
}

/// Where a file that is not in the folder of the launcher can be had.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Place {
    /// In `.minecraft`.
    Theirs,
    Nowhere,
}

/// Which of the files are not there as they should be, as far as `how` tells.
async fn look(plan: &Plan, home: &Home, job: &Job, how: Look) -> Result<Vec<(Wanted, Place)>> {
    let (files, right) = (plan.all_files(), plan.right.clone());
    let (ours, theirs) = (job.minecraft.clone(), home.theirs.clone());
    let cancel = job.cancel.clone();
    let root = ours.clone();
    let look = move |file: &Wanted| -> Result<Option<(Wanted, Place)>> {
        going_on(&cancel)?;
        let fits = match how {
            Look::Sizes => is_as_large,
            Look::Whole => fits,
        };
        let is_read = file.sha1.is_some() && right.get(&file.way) == file.sha1.as_ref();
        let at = ours.join(&file.way);
        let is_there = match is_read {
            true => is_as_large(&at, file),
            false => fits(&at, file),
        };
        if is_there.map_err(failed(&at))? {
            return Ok(None);
        }
        let has = |theirs: &PathBuf| fits(&theirs.join(&file.way), file).unwrap_or(false);
        let place = match file.sha1.is_some() && theirs.as_ref().is_some_and(has) {
            true => Place::Theirs,
            false => Place::Nowhere,
        };
        if place == Place::Nowhere && file.url.is_none() {
            return Err(Error::BadVersion("a file of its installer is not there"));
        }
        Ok(Some((file.clone(), place)))
    };
    blocking(move || {
        count(Does::Looks, &root);
        let next = AtomicU64::new(0);
        std::thread::scope(|scope| {
            let work = || -> Result<Vec<(Wanted, Place)>> {
                let mut missing = Vec::new();
                while let Some(file) = files.get(next.fetch_add(1, Ordering::Relaxed) as usize) {
                    missing.extend(look(file)?);
                }
                Ok(missing)
            };
            let threads: Vec<_> = (0..READ_AT_ONCE).map(|_| scope.spawn(work)).collect();
            let mut missing = Vec::new();
            for thread in threads {
                let found = thread.join();
                missing.extend(found.unwrap_or_else(|it| std::panic::resume_unwind(it))?);
            }
            Ok(missing)
        })
    })
    .await
}

/// Copies what is in `.minecraft`; what is still missing then.
async fn copy_theirs(
    missing: Vec<(Wanted, Place)>,
    home: &Home,
    job: &Job,
    turn: &Turn,
) -> Result<Vec<Wanted>> {
    let ours = job.minecraft.clone();
    let theirs = home.theirs.clone().unwrap_or_default();
    let cancel = job.cancel.clone();
    in_turn(turn, move || {
        let mut left = Vec::new();
        for (file, place) in missing {
            going_on(&cancel)?;
            let copied = place == Place::Theirs
                && copy_if_right(&theirs.join(&file.way), &ours.join(&file.way), &file)?;
            if !copied {
                left.push(file);
            }
        }
        Ok(left)
    })
    .await
}

/// How far all the downloads are together.
struct Count {
    done: Mutex<u64>,
    total: u64,
    tx: UnboundedSender<Progress>,
}

impl Count {
    fn add(&self, more: u64) {
        let mut done = self.done.lock().unwrap_or_else(PoisonError::into_inner);
        *done += more;
        // Told while it is held, so that it never goes back. No one may be listening.
        let _ = self.tx.send(Progress::Bytes {
            done: *done,
            total: Some(self.total),
        });
    }
}

/// Fetches files, some at a time. Each is in its place once it is whole, so those that
/// came before an error or a stop stay.
async fn fetch(files: Vec<Wanted>, job: &Job, turn: &Turn) -> Result<()> {
    let count = Arc::new(Count {
        done: Mutex::new(0),
        total: files.iter().filter_map(|file| file.size).sum(),
        tx: job.tx.clone(),
    });
    let mut running = JoinSet::new();
    let mut files = files.into_iter();
    let fetched = loop {
        while running.len() < FETCHED_AT_ONCE
            && let Some(file) = files.next()
        {
            running.spawn(fetch_one(
                file,
                job.minecraft.clone(),
                job.outside.clone(),
                job.cancel.clone(),
                count.clone(),
                turn.clone(),
            ));
        }
        match running.join_next().await {
            None => break Ok(()),
            Some(Ok(Ok(()))) => {}
            Some(Ok(Err(error))) => break Err(error),
            Some(Err(failed)) => std::panic::resume_unwind(failed.into_panic()),
        }
    };
    // What others have begun is taken away before this ends.
    running.shutdown().await;
    fetched
}

async fn fetch_one(
    file: Wanted,
    minecraft: PathBuf,
    outside: Arc<dyn crate::loaders::Outside>,
    cancel: CancellationToken,
    count: Arc<Count>,
    // Until what it has begun is taken away.
    _turn: Turn,
) -> Result<()> {
    let to = minecraft.join(&file.way);
    make_above(&to)?;
    let name = to.file_name().unwrap_or_default();
    let artifact = Artifact {
        url: file.url.unwrap_or_default(),
        file_name: name.to_string_lossy().into_owned(),
        hash: file.sha1.map(Hash::Sha1),
        size: file.size,
    };
    // A download that breaks begins anew.
    let most = AtomicU64::new(0);
    let on = |done: u64, _: Option<u64>| {
        let before = most.fetch_max(done, Ordering::Relaxed);
        // Those of an unknown size are not in the total.
        if done > before && file.size.is_some() {
            count.add(done - before);
        }
    };
    Ok(outside.download(&artifact, &to, &on, &cancel).await?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn work_that_nobody_waits_for_any_more_keeps_its_turn() {
        let lock = Arc::new(tokio::sync::Mutex::new(()));
        let turn: Turn = Arc::new(lock.clone().lock_owned().await);
        let (begun, has_begun) = tokio::sync::oneshot::channel();
        let (go, goes) = std::sync::mpsc::channel::<()>();
        let asker = tokio::spawn(async move {
            in_turn(&turn, move || {
                begun.send(()).unwrap();
                goes.recv().unwrap();
            })
            .await;
        });
        has_begun.await.unwrap();
        asker.abort();
        assert!(asker.await.is_err());
        assert!(lock.try_lock().is_err(), "it is still at work");
        go.send(()).unwrap();
        let _next = tokio::time::timeout(std::time::Duration::from_secs(20), lock.lock())
            .await
            .unwrap();
    }
}
