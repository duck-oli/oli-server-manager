//! Making a server of a modpack. The server is made in a folder of its own, as
//! one that is installed, and gets its name only once all of the pack is in it:
//! whenever this ends, there is no server or a whole one.
//!
//! What `read` gives is held to the same here as there: a place is checked again
//! before anything is written to it, a file that is downloaded has to be of the
//! length and the SHA-512 the pack says, and is asked for only at the hosts a pack
//! may name. Nothing of a pack is run.

use std::collections::{BTreeMap, HashSet};
use std::fs::File;
use std::io::{self, Read as _, Seek as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use futures_util::StreamExt;
use sha2::Digest;
use tokio::sync::mpsc::UnboundedSender;
use tokio_util::sync::CancellationToken;

use super::archive::{Zip, check_place, hold, open_file};
use super::players::{curseforge_mods, players_note, room_for_copy};
use super::read::{allowed, is_refused, is_settings, read_zip, unpack_from, version};
use super::update::projects_of;
use super::{Pack, PackFile, PackNote, Read, Source};
use crate::config::{Properties, world_path};
use crate::content::{Contents, OnBytes, Record, Sha512, drop_notes};
use crate::cores::{CoreList, is_core};
use crate::files::handles::open_plain;
use crate::install::{
    CoreWant, Install, InstallRequest, Progress, Stage, Step, Tools, file_error, launch_files,
};
use crate::java::windows_name;
use crate::model::{ArclightLoader, JavaChoice, Server, ServerConfig, ServerKind};
use crate::run::FreeDisk;
use crate::{Error, Result};

/// How many files of a pack are downloaded at once.
pub(super) const AT_ONCE: usize = 4;
/// What is to stay free beside the server.
const SPARE: u64 = 256 << 20;
/// The room that is kept for the core, whose size is known only once it is there:
/// more than the largest of them takes.
pub(super) const CORE: u64 = 512 << 20;
const CHUNK: usize = 64 * 1024;
/// What an error calls the file of a pack that Modrinth has.
pub(super) const PACK_NAME: &str = "modpack";
/// From how many mods on a server begins with more memory, and with how much.
const MANY_MODS: usize = 100;
const MEMORY_FOR_MANY: u32 = 6144;

/// What the user chose for a server that is made of a modpack.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackRequest {
    pub source: Source,
    /// The kind of server and the version of the game that the user chose, for a
    /// pack that is [`Read::AskKind`]: the build is then the one a new server of
    /// them gets. A pack that says it itself is made as it says, whatever is here.
    pub kind: Option<(ServerKind, String)>,
    /// The mod loader, for an answer of Arclight, which is not made without.
    pub loader: Option<ArclightLoader>,
    pub name: String,
    pub memory_mb: u32,
    pub java: JavaChoice,
    /// Where the server's folder is made. `None` is the one of the app settings.
    pub parent_dir: Option<PathBuf>,
    /// Whether the user ticked the EULA themselves.
    pub eula_accepted: bool,
}

/// The memory a server with this many mods begins with, in MiB: `default_mb`, or
/// more where there are many.
pub fn memory_for(mods: usize, default_mb: u32) -> u32 {
    match mods > MANY_MODS {
        true => default_mb.max(MEMORY_FOR_MANY),
        false => default_mb,
    }
}

/// What making a server of a pack takes beside the tools of an install.
#[derive(Clone)]
pub(crate) struct PackTools {
    pub(crate) contents: Arc<Contents>,
    /// What a drive has left.
    pub(crate) free_disk: Arc<FreeDisk>,
}

/// Makes a server of a modpack and lists it. Failing or being cancelled leaves
/// nothing behind but what was downloaded, in the cache, as with a server that
/// is installed.
///
/// `tx` holds what was not received yet, so it has to be read while this runs.
pub(crate) async fn make_from(
    tools: &Tools,
    with: &PackTools,
    req: PackRequest,
    tx: UnboundedSender<Progress>,
    cancel: CancellationToken,
) -> Result<Server> {
    let making = Making {
        tools,
        with,
        req: &req,
        tx: &tx,
        cancel: &cancel,
    };
    making.run().await
}

struct Making<'a> {
    tools: &'a Tools,
    with: &'a PackTools,
    req: &'a PackRequest,
    tx: &'a UnboundedSender<Progress>,
    cancel: &'a CancellationToken,
}

/// What of a pack is in the stage.
struct Came {
    /// Every file but the settings, by its place.
    files: BTreeMap<String, Sha512>,
    /// Where the settings of the pack are, if it has some.
    settings: Option<String>,
    /// What the pack says in them.
    said: BTreeMap<String, String>,
    /// The places the core keeps.
    of_core: Vec<String>,
}

impl Making<'_> {
    async fn run(&self) -> Result<Server> {
        // Only the user's own yes is ever written.
        if !self.req.eula_accepted {
            return Err(Error::EulaNotAccepted);
        }
        let tools = self.tools;
        tools.paths.present()?;
        let parent = match &self.req.parent_dir {
            Some(parent) => parent.clone(),
            None => tools.store.settings().servers_dir,
        };
        // Shared with the threads that write into it, each of which is waited
        // for: the folder is there for as long. What is left of it goes whatever
        // its files are called, as a pack can bring a `server.json` below it.
        let stage = Arc::new(Stage::for_copy(&tools.paths, &tools.store, &parent)?);
        let mut noted = None;
        let made = self.work(&stage, &mut noted).await;
        if made.is_err() {
            // Written down for a server that did not come to be, unless another
            // listed the folder in the moment it had its name.
            if let Some(id) = &noted {
                let state = &tools.paths.state;
                tools.store.unless_has(id, || drop_notes(state, id));
            }
            if let Some(stage) = Arc::into_inner(stage) {
                stage.discard().await;
            }
        }
        made
    }

    /// `noted` becomes the id under which the contents were written down.
    async fn work(&self, stage: &Arc<Stage>, noted: &mut Option<String>) -> Result<Server> {
        self.step(Step::Pack);
        let zip = self.open().await?;
        let (pack, as_it_says, zip) = self.read(zip).await?;
        // Only Arclight has one, and it is the user's to say.
        let loader = self
            .req
            .loader
            .filter(|_| pack.kind == ServerKind::Arclight);
        if pack.kind == ServerKind::Arclight && loader.is_none() {
            return Err(Error::MissingLoader);
        }
        self.check_room(stage, &pack).await?;

        let req = InstallRequest {
            name: self.req.name.clone(),
            kind: pack.kind,
            loader,
            game: pack.game.clone(),
            build: pack.build.clone(),
            memory_mb: self.req.memory_mb,
            java: self.req.java.clone(),
            parent_dir: self.req.parent_dir.clone(),
            eula_accepted: true,
        };
        let want = CoreWant::of(&req);
        let install = Install::new(self.tools, &req, &want, self.tx, self.cancel);
        let provider = (self.tools.providers)(pack.kind, loader);
        // Whatever it holds is let go before the folder is removed, the
        // processes first of all.
        let begun = self
            .cancel
            .run_until_cancelled(install.begin(provider.as_ref(), stage))
            .await
            .unwrap_or(Err(Error::Cancelled));
        let begun = begun.map_err(|error| match error {
            // No other build is taken in the place of the one a pack names.
            Error::UnknownVersion(_) | Error::UnknownBuild { .. } | Error::NoBuild(_)
                if as_it_says =>
            {
                Error::BuildGone
            }
            other => other,
        })?;

        self.step(Step::Pack);
        let came = self.fill(stage, zip, &pack, &begun.core).await?;
        let note = |config: &ServerConfig| {
            *noted = Some(config.id.clone());
            self.note(stage.dir(), config, &pack, came)
        };
        let (server, core) = install.finish(stage, begun, note).await?;
        // Its folder has moved. Nothing is waited for from here on.
        install.settle(&server.config.id, &core);
        tracing::info!(
            server = server.config.id,
            kind = ?server.config.kind,
            game = server.config.game,
            "a server was made of a modpack"
        );
        Ok(server)
    }

    /// Opens the file of the pack: the user's, or Modrinth's in the cache. All
    /// that is read of the pack from here on is read of this one open file,
    /// which nobody can write to, replace or delete meanwhile.
    async fn open(&self) -> Result<Zip> {
        let version = match &self.req.source {
            Source::File(file) => {
                let file = file.clone();
                return self.blocking(move || open_file(hold(&file)?, &file)).await;
            }
            Source::Looked { file, sha512 } => {
                let (file, sha512, cancel) = (file.clone(), *sha512, self.cancel.clone());
                return self
                    .blocking(move || {
                        let mut held = hold(&file)?;
                        check_looked(&mut held, &file, sha512, &cancel)?;
                        open_file(held, &file)
                    })
                    .await;
            }
            Source::Modrinth { version, .. } => version,
        };
        let contents = &self.with.contents;
        let file = version.main_file().ok_or(Error::BadPack)?;
        // Only from where Modrinth has its files.
        if !contents.is_of_modrinth(&file.url) {
            return Err(Error::BadPack);
        }
        let cache = contents.cache_dir()?;
        self.blocking({
            let (free, size) = (self.with.free_disk.clone(), file.size);
            move || {
                std::fs::create_dir_all(&cache).map_err(|source| file_error(&cache, source))?;
                check_free(&*free, &cache, size)
            }
        })
        .await?;
        let count = Count::new(self.tx, file.size);
        let on = count.of_one(file.size);
        let kept = contents
            .cached(
                &file.url,
                PACK_NAME,
                file.sha512,
                file.size,
                &on,
                self.cancel,
            )
            .await?;
        count.over();
        // The cache is a folder that others can write to: what counts is the
        // hash of the file that is held.
        let (sha512, size, cancel) = (file.sha512, file.size, self.cancel.clone());
        self.blocking(move || {
            let mut held = hold(&kept)?;
            let unread = |source| file_error(&kept, source);
            let length = held.metadata().map_err(unread)?.len();
            if length != size || sha512_of(&mut held, &kept, &cancel)? != sha512 {
                return Err(Error::HashMismatch {
                    file: PACK_NAME.to_string(),
                });
            }
            open_file(held, &kept)
        })
        .await
    }

    /// What the pack is, with the server it is made for, and whether the pack
    /// says that itself.
    async fn read(&self, mut zip: Zip) -> Result<(Pack, bool, Zip)> {
        // What it is called, and whether it has to be an `.mrpack`: in the
        // cache it is named by its hash.
        let (name, mrpack) = match &self.req.source {
            Source::File(file) | Source::Looked { file, .. } => {
                let ending = file.extension();
                let mrpack = ending.is_some_and(|ending| ending.eq_ignore_ascii_case("mrpack"));
                (file.clone(), mrpack)
            }
            Source::Modrinth { version, .. } => {
                let name = version.main_file().map(|file| PathBuf::from(&file.name));
                (name.unwrap_or_default(), true)
            }
        };
        let (found, zip) = self
            .blocking(move || {
                let stem = name.file_stem().unwrap_or_default().to_string_lossy();
                let found = read_zip(&mut zip, &stem, mrpack)?;
                Ok((found, zip))
            })
            .await?;
        let (pack, as_it_says) = self.answered(found)?;
        Ok((pack, as_it_says, zip))
    }

    /// The pack with the server it is made for, and whether it says that itself.
    fn answered(&self, found: Read) -> Result<(Pack, bool)> {
        match (found, &self.req.kind) {
            (Read::Pack(pack), _) => Ok((pack, true)),
            (Read::AskKind(pack), Some((kind, game))) => {
                // It goes into addresses and names of files.
                let game = version(game).ok_or_else(|| Error::UnknownVersion(game.clone()))?;
                let asked = Pack {
                    kind: *kind,
                    game,
                    build: None,
                    ..pack
                };
                Ok((asked, false))
            }
            (Read::AskKind(_), None) => Err(Error::PackKindUnknown),
            (Read::NoMods, _) => Err(Error::PackWithoutMods),
        }
    }

    /// Whether there is the room for the core, for what is downloaded into the
    /// cache, for all of the pack in the server, and for what is kept of it for
    /// friends. Nothing is written.
    async fn check_room(&self, stage: &Arc<Stage>, pack: &Pack) -> Result<()> {
        let cache = self.with.contents.cache_dir()?;
        let free = self.with.free_disk.clone();
        let (stage, downloads) = (stage.clone(), pack.downloads.clone());
        let into_stage = pack.bytes.saturating_add(CORE);
        let state = self.tools.paths.state.clone();
        let (pack, source) = (pack.clone(), self.req.source.clone());
        self.blocking(move || {
            std::fs::create_dir_all(&cache).map_err(|source| file_error(&cache, source))?;
            // What the cache has already is only copied.
            let lacking = downloads.iter().filter(|one| {
                let kept = std::fs::symlink_metadata(cache.join(one.sha512.hex()));
                !kept.is_ok_and(|kept| kept.is_file() && kept.len() == one.size)
            });
            let into_cache = lacking.fold(0u64, |sum, one| sum.saturating_add(one.size));
            let mut needs = vec![(stage.dir().to_path_buf(), into_stage), (cache, into_cache)];
            let for_friends = room_for_copy(&pack, &source);
            if for_friends > 0 {
                needs.push((state, for_friends));
            }
            check_drives(&*free, needs)
        })
        .await
    }

    /// Puts the files of the pack into the stage, beside the core that is there:
    /// what is downloaded, then what the pack holds, then its settings over
    /// those the server listed.
    async fn fill(
        &self,
        stage: &Arc<Stage>,
        mut zip: Zip,
        pack: &Pack,
        core: &CoreList,
    ) -> Result<Came> {
        let started = launch_files(&core.launch).iter();
        let listed = core.files.iter().map(|file| &file.path).chain(started);
        let places = CorePlaces::of(pack.kind, listed.map(String::as_str));
        let is_cores = |at: &str| places.has(at);
        let places = pack.downloads.iter().map(|one| &one.at);
        let places = places.chain(pack.inside.iter().map(|one| &one.at));
        let of_core: Vec<String> = places.filter(|at| is_cores(at)).cloned().collect();
        let downloads: Vec<PackFile> = pack
            .downloads
            .iter()
            .filter(|one| !is_cores(&one.at))
            .cloned()
            .collect();
        let inside = Pack {
            inside: pack
                .inside
                .iter()
                .filter(|one| !is_cores(&one.at))
                .cloned()
                .collect(),
            ..pack.clone()
        };
        let sizes = downloads.iter().map(|one| one.size);
        let sizes = sizes.chain(inside.inside.iter().map(|one| one.size));
        let count = Count::new(self.tx, sizes.fold(0, u64::saturating_add));

        // Every one of them is waited for, also after one has failed: none
        // writes into a folder that is being removed.
        let stop = self.cancel.child_token();
        let mut failed = None;
        let mut files = BTreeMap::new();
        {
            let coming = downloads.into_iter().map(|one| {
                files.insert(one.at.clone(), one.sha512);
                self.bring(stage, one, &count, &stop)
            });
            let mut coming = futures_util::stream::iter(coming).buffer_unordered(AT_ONCE);
            while let Some(came) = coming.next().await {
                if let Err(error) = came
                    && failed.is_none()
                {
                    failed = Some(error);
                    stop.cancel();
                }
            }
        }
        if let Some(error) = failed {
            return Err(error);
        }

        let settings = inside.inside.iter().find(|one| is_settings(&one.at));
        let settings = settings.map(|one| one.at.clone());
        let unpacked = self.blocking({
            let (stage, cancel) = (stage.clone(), self.cancel.clone());
            let (on, settings) = (count.of_all(), settings.clone());
            move || {
                let settings = settings.as_deref();
                unpack_into(stage.dir(), &mut zip, &inside, settings, on, &cancel)
            }
        });
        let (hashes, said) = unpacked.await?;
        files.extend(hashes);
        count.over();
        Ok(Came {
            files,
            settings,
            said,
            of_core,
        })
    }

    /// Has one file of the pack in the cache and copies it to its place in the
    /// stage.
    async fn bring(
        &self,
        stage: &Arc<Stage>,
        one: PackFile,
        count: &Arc<Count>,
        stop: &CancellationToken,
    ) -> Result<()> {
        if stop.is_cancelled() {
            return Err(Error::Cancelled);
        }
        // The pack need not be as it was read.
        check_place(&one.at)?;
        if is_refused(&one.at) || is_settings(&one.at) {
            return Err(Error::BadPack);
        }
        let url = self.address(&one.url)?;
        let name = one.at.rsplit('/').next().unwrap_or_default().to_string();
        let on = count.of_one(one.size);
        let contents = &self.with.contents;
        let kept = contents
            .cached(&url, &name, one.sha512, one.size, &on, stop)
            .await?;
        // What the cache had was not counted.
        on(one.size, None);
        let (stage, stop) = (stage.clone(), stop.clone());
        let copying = move || {
            let to = stage.dir().join(&one.at);
            copy_in(&kept, &to, &name, &one.sha512, one.size, &stop)
        };
        self.blocking(copying).await
    }

    /// The address a file of a pack is asked for at: one of the hosts a pack may
    /// name, by `https`. In a test, the server that stands in for them.
    fn address(&self, url: &str) -> Result<String> {
        let url = allowed(url).ok_or(Error::BadPack)?;
        Ok(match self.with.contents.test_host() {
            Some(host) => format!("{host}{}", url.trim_start_matches("https://")),
            None => url,
        })
    }

    /// Writes down what came with the pack, under the id the server will have.
    fn note(&self, dir: &Path, config: &ServerConfig, pack: &Pack, came: Came) -> Result<()> {
        let mut files = came.files;
        if let Some(at) = came.settings {
            // As the app wrote them, with the port: what the user changes of
            // them later is told by this.
            let written = dir.join(&at);
            let sha512 = open_plain(&written)
                .map_err(|source| file_error(&written, source))
                .and_then(|mut file| sha512_of(&mut file, &written, self.cancel))?;
            files.insert(at, sha512);
        }
        let (project, version, number) = match &self.req.source {
            Source::Modrinth { project, version } => (
                Some(project.clone()),
                Some(version.id.clone()),
                Some(version.number.clone()),
            ),
            Source::File(_) | Source::Looked { .. } => (None, None, pack.version.clone()),
        };
        let source = &self.req.source;
        let curseforge = curseforge_mods(pack, source, &files, Default::default());
        let players = players_note(pack, source, &self.tools.paths.state, &config.id, &files);
        let note = PackNote {
            project,
            slug: None,
            name: pack.name.clone(),
            version,
            number,
            files,
            of_core: came.of_core,
            settings: Some(came.said),
            projects: projects_of(pack),
            players,
            sided: true,
            curseforge,
        };
        let record = Record::of_pack(dir, &note);
        self.with.contents.note_new(&config.id, &record)
    }

    /// Runs what reads or writes files, and waits until it is over: also when
    /// this is cancelled meanwhile, which `work` sees for itself.
    async fn blocking<T: Send + 'static>(
        &self,
        work: impl FnOnce() -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let done = tokio::task::spawn_blocking(work).await;
        done.unwrap_or_else(|_| Err(broke_off()))
    }

    fn step(&self, step: Step) {
        // No one may be listening any more.
        let _ = self.tx.send(Progress::Step(step));
    }
}

/// Tells the watchers how many bytes of a pack are there. What is told never
/// goes back, whatever a download that starts over tells.
struct Count {
    tx: UnboundedSender<Progress>,
    total: u64,
    done: Mutex<u64>,
}

impl Count {
    fn new(tx: &UnboundedSender<Progress>, total: u64) -> Arc<Count> {
        let count = Arc::new(Count {
            tx: tx.clone(),
            total,
            done: Mutex::new(0),
        });
        count.add(0);
        count
    }

    fn add(&self, bytes: u64) {
        // Held over the sending, so that what is told arrives in order.
        let mut done = self.done.lock().unwrap_or_else(PoisonError::into_inner);
        *done = done.saturating_add(bytes).min(self.total);
        let _ = self.tx.send(Progress::Bytes {
            done: *done,
            total: Some(self.total),
        });
    }

    /// Takes how far one file of `size` bytes is.
    fn of_one(self: &Arc<Self>, size: u64) -> impl Fn(u64, Option<u64>) + Send + Sync + use<> {
        let (count, seen) = (self.clone(), AtomicU64::new(0));
        move |done, _| {
            let done = done.min(size);
            let before = seen.fetch_max(done, Ordering::Relaxed);
            count.add(done.saturating_sub(before));
        }
    }

    /// Takes how far the files that are unpacked are together.
    fn of_all(self: &Arc<Self>) -> OnBytes {
        Arc::new(self.of_one(u64::MAX))
    }

    /// Nothing after this can tell how much is left.
    fn over(&self) {
        let done = *self.done.lock().unwrap_or_else(PoisonError::into_inner);
        let _ = self.tx.send(Progress::Bytes { done, total: None });
    }
}

/// Unpacks what the pack holds into the stage `dir`, lays its settings over those
/// that are there, and tells the hash of every file but the settings, and what
/// the pack says in those.
fn unpack_into(
    dir: &Path,
    zip: &mut Zip,
    pack: &Pack,
    settings: Option<&str>,
    on: OnBytes,
    cancel: &CancellationToken,
) -> Result<(BTreeMap<String, Sha512>, BTreeMap<String, String>)> {
    let listed = dir.join("server.properties");
    // What the server listed, before the pack's are written in their place.
    let before = match std::fs::read(&listed) {
        Ok(bytes) => Some(bytes),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(source) => return Err(file_error(&listed, source)),
    };
    unpack_from(zip, pack, dir, on, cancel)?;
    let said = match settings {
        Some(at) => lay_settings(&dir.join(at), before.as_deref(), pack.kind, cancel)?,
        None => BTreeMap::new(),
    };
    let mut hashes = BTreeMap::new();
    for one in pack.inside.iter().filter(|one| Some(&*one.at) != settings) {
        let written = dir.join(&one.at);
        let mut file = open_plain(&written).map_err(|source| file_error(&written, source))?;
        hashes.insert(one.at.clone(), sha512_of(&mut file, &written, cancel)?);
    }
    Ok((hashes, said))
}

/// Makes the settings at `file`, which are what a pack may say of them, those
/// the server listed with the pack's over them. Without a list of the server
/// they are the pack's alone: the server adds the rest when it first runs.
/// Each of the two is gone through once, however many keys they have, and a
/// cancel stops it.
/// Tells what the pack says.
fn lay_settings(
    file: &Path,
    listed: Option<&[u8]>,
    kind: ServerKind,
    cancel: &CancellationToken,
) -> Result<BTreeMap<String, String>> {
    let unusable = |source| file_error(file, source);
    let theirs = Properties::parse(&std::fs::read(file).map_err(unusable)?);
    let mut merged = Properties::parse(listed.unwrap_or_default());
    // A world in a place of the core would go with the core when that is
    // changed.
    let takes = |key: &str, value: &str| {
        let in_core = key == "level-name"
            && world_path(value).is_some_and(|at| is_core(kind, &format!("{at}/level.dat")));
        !in_core
    };
    if !merged.lay_over(&theirs, takes, || !cancel.is_cancelled()) {
        return Err(Error::Cancelled);
    }
    std::fs::write(file, merged.to_bytes()).map_err(unusable)?;
    Ok(said_in(&theirs))
}

/// What settings say, key by key.
pub(super) fn said_in(settings: &Properties) -> BTreeMap<String, String> {
    settings.said()
}

/// The places of a server's folder that are the core's, whatever it has there:
/// changing the core later takes all of them. A pack puts nothing there.
struct CorePlaces {
    kind: ServerKind,
    /// The files of the core, as Windows compares names.
    files: HashSet<PathBuf>,
    /// The folders those are in.
    folders: HashSet<PathBuf>,
}

impl CorePlaces {
    /// With the files the core has, and what it is started from.
    fn of<'a>(kind: ServerKind, files: impl Iterator<Item = &'a str>) -> CorePlaces {
        let files: HashSet<PathBuf> = files
            .map(|path| windows_name(Path::new(&path.replace('\\', "/"))))
            .collect();
        let above = |file: &PathBuf| {
            let path = file.to_string_lossy().into_owned();
            let ends: Vec<usize> = path.match_indices('/').map(|(end, _)| end).collect();
            ends.into_iter().map(move |end| PathBuf::from(&path[..end]))
        };
        let folders = files.iter().flat_map(above).collect();
        CorePlaces {
            kind,
            files,
            folders,
        }
    }

    /// Whether the place `at` is one of the core: a file or a folder of it, in a
    /// folder of it, or below what is a file of it.
    fn has(&self, at: &str) -> bool {
        let name = windows_name(Path::new(at));
        let spelled = name.to_string_lossy();
        let mut above = spelled.match_indices('/').map(|(end, _)| &spelled[..end]);
        is_core(self.kind, at)
            // A file where the core has a folder.
            || is_core(self.kind, &format!("{at}/-"))
            || self.folders.contains(&name)
            || self.files.contains(&name)
            // A folder where the core has a file.
            || above.any(|folder| self.files.contains(Path::new(folder)))
    }
}

/// Copies the file `from` of the cache to `to`, over what is there, if it is
/// `size` bytes of this hash: the cache is a folder that others can write to.
/// `name` is what an error calls it.
pub(super) fn copy_in(
    from: &Path,
    to: &Path,
    name: &str,
    sha512: &Sha512,
    size: u64,
    stop: &CancellationToken,
) -> Result<()> {
    let unread = |source| file_error(from, source);
    let unwritten = |source| file_error(to, source);
    let other = || Error::HashMismatch {
        file: name.to_string(),
    };
    let mut source = open_plain(from).map_err(unread)?;
    if let Some(above) = to.parent() {
        std::fs::create_dir_all(above).map_err(unwritten)?;
    }
    let mut copy = File::create(to).map_err(unwritten)?;
    let mut digest = sha2::Sha512::new();
    let mut buffer = vec![0; CHUNK];
    let mut left = size;
    loop {
        if stop.is_cancelled() {
            return Err(Error::Cancelled);
        }
        let read = match source.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(unread(error)),
        };
        left = left.checked_sub(read as u64).ok_or_else(other)?;
        digest.update(&buffer[..read]);
        copy.write_all(&buffer[..read]).map_err(unwritten)?;
    }
    if left > 0 || Sha512(digest.finalize().into()) != *sha512 {
        return Err(other());
    }
    Ok(())
}

/// The SHA-512 of all that the open file `source` holds, which is at `path`.
/// A cancel stops it.
pub(super) fn sha512_of(
    source: &mut File,
    path: &Path,
    cancel: &CancellationToken,
) -> Result<Sha512> {
    let unread = |error| file_error(path, error);
    source.rewind().map_err(unread)?;
    let mut digest = sha2::Sha512::new();
    let mut buffer = vec![0; CHUNK];
    loop {
        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        match source.read(&mut buffer) {
            Ok(0) => return Ok(Sha512(digest.finalize().into())),
            Ok(read) => digest.update(&buffer[..read]),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(unread(error)),
        }
    }
}

/// Fails unless the drive of `dir` has room for `bytes` and some to spare, as far
/// as Windows tells.
pub(super) fn check_free(free: &FreeDisk, dir: &Path, bytes: u64) -> Result<()> {
    let need = bytes.saturating_add(SPARE);
    match free(dir) {
        Some(free) if free < need => Err(Error::DiskFull { need: Some(need) }),
        _ => Ok(()),
    }
}

/// [`check_free`] of each folder with what comes into it. By the drive, as far as
/// the paths tell: what is on one is added.
pub(super) fn check_drives(free: &FreeDisk, needs: Vec<(PathBuf, u64)>) -> Result<()> {
    let mut drives: Vec<(Option<PathBuf>, PathBuf, u64)> = Vec::new();
    for (folder, bytes) in needs {
        let drive = drive_of(&folder);
        match drives
            .iter_mut()
            .find(|(known, _, _)| drive.is_some() && *known == drive)
        {
            Some((_, _, need)) => *need = need.saturating_add(bytes),
            None => drives.push((drive, folder, bytes)),
        }
    }
    drives
        .iter()
        .try_for_each(|(_, folder, need)| check_free(free, folder, *need))
}

/// The drive or share a folder is on, as far as its path tells.
fn drive_of(dir: &Path) -> Option<PathBuf> {
    let full = std::path::absolute(dir).ok()?;
    let prefix = match full.components().next()? {
        std::path::Component::Prefix(prefix) => prefix,
        _ => return None,
    };
    Some(windows_name(Path::new(prefix.as_os_str())))
}

fn broke_off() -> Error {
    Error::Io {
        path: PathBuf::new(),
        source: io::Error::other("making a server of a modpack broke off"),
    }
}

/// Fails if the pack file that is held is not the one of this hash: the one
/// that the user was shown, and said yes to.
pub(super) fn check_looked(
    held: &mut File,
    file: &Path,
    sha512: Sha512,
    cancel: &CancellationToken,
) -> Result<()> {
    if sha512_of(held, file, cancel)? != sha512 {
        let name = file.file_name().unwrap_or_default();
        return Err(Error::Changed {
            name: name.to_string_lossy().into_owned(),
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::InitLimits;
    use crate::content::modrinth::{Channel, Modrinth, Version, VersionFile};
    use crate::cores::Cores;
    use crate::http::Http;
    use crate::java::JavaStore;
    use crate::paths::Paths;
    use crate::plans::PlanStore;
    use crate::store::Store;

    #[test]
    fn the_settings_of_a_pack_lie_over_those_the_server_listed() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("server.properties");
        let listed = b"# listed\nmotd=A Minecraft Server\nlevel-name=world\npvp=true\n";
        let kind = ServerKind::Fabric;

        std::fs::write(&file, "motd=Theirs\nlevel-name=Sky\n").unwrap();
        lay_settings(&file, Some(listed), kind, &CancellationToken::new()).unwrap();
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            "# listed\nmotd=Theirs\nlevel-name=Sky\npvp=true\n"
        );

        // A world is not made where the core has its files.
        for world in ["cache", "Cache/world", "bundler", ".arclight/a"] {
            std::fs::write(&file, format!("motd=Theirs\nlevel-name={world}\n")).unwrap();
            lay_settings(&file, Some(listed), kind, &CancellationToken::new()).unwrap();
            let written = std::fs::read_to_string(&file).unwrap();
            assert!(written.contains("level-name=world\n"), "{world}: {written}");
            assert!(written.contains("motd=Theirs\n"), "{world}: {written}");
        }

        // Without a list of the server only what the pack may say is there.
        std::fs::write(&file, "motd=Theirs\nlevel-name=cache\n").unwrap();
        lay_settings(&file, None, kind, &CancellationToken::new()).unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "motd=Theirs\r\n");
    }

    /// As many settings as a pack may bring, each key another.
    fn many_settings(value: &str) -> Vec<u8> {
        let mut bytes = Vec::new();
        for number in 0.. {
            let line = format!("key-{number}={value}\n");
            if bytes.len() + line.len() > 1 << 20 {
                break;
            }
            bytes.extend_from_slice(line.as_bytes());
        }
        bytes
    }

    #[test]
    fn many_settings_are_laid_in_one_go_and_a_cancel_stops_it() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("server.properties");
        let listed = many_settings("listed");
        std::fs::write(&file, many_settings("theirs")).unwrap();
        let started = std::time::Instant::now();

        lay_settings(
            &file,
            Some(&listed),
            ServerKind::Fabric,
            &CancellationToken::new(),
        )
        .unwrap();

        assert!(started.elapsed() < std::time::Duration::from_secs(20));
        assert_eq!(std::fs::read(&file).unwrap(), many_settings("theirs"));

        let cancel = CancellationToken::new();
        cancel.cancel();
        let laid = lay_settings(&file, Some(&listed), ServerKind::Fabric, &cancel);
        assert!(matches!(laid, Err(Error::Cancelled)), "{laid:?}");
    }

    #[test]
    fn of_a_key_that_is_there_twice_the_last_counts() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("server.properties");
        let listed = b"motd=first\npvp=true\nmotd=second\n";
        std::fs::write(
            &file,
            "motd=Theirs\npvp=maybe\nmotd=Theirs too\npvp=false\n",
        )
        .unwrap();

        lay_settings(
            &file,
            Some(listed),
            ServerKind::Fabric,
            &CancellationToken::new(),
        )
        .unwrap();

        // As the server reads it, and as setting one value after another does.
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            "motd=first\npvp=false\nmotd=Theirs too\n"
        );
    }

    #[test]
    fn a_place_of_the_core_is_one_also_where_file_and_folder_differ() {
        let files = ["server.jar", "run/args.txt", "Deep/er/win_args.txt"];
        let places = CorePlaces::of(ServerKind::Fabric, files.iter().copied());
        for at in [
            "server.jar",
            "SERVER.JAR",
            "run/args.txt",
            // A file where the core has a folder.
            "run",
            "deep/er",
            "cache",
            "Libraries",
            // A folder where the core has a file.
            "run/args.txt/below.txt",
            "server.jar/a/b",
            // And what is in a folder of the core.
            "cache/a.txt",
        ] {
            assert!(places.has(at), "{at}");
        }
        for at in [
            "run/other.txt",
            "runs",
            "config/a.toml",
            "mods/a.jar",
            "deep/a",
        ] {
            assert!(!places.has(at), "{at}");
        }
    }

    #[test]
    fn a_file_of_the_cache_that_is_another_by_now_is_not_taken() {
        let dir = tempfile::tempdir().unwrap();
        let (from, to) = (dir.path().join("kept"), dir.path().join("mods/a.jar"));
        let sha512 = Sha512(sha2::Sha512::digest(b"a mod").into());
        let stop = CancellationToken::new();
        let copy = |bytes: &[u8]| {
            std::fs::write(&from, bytes).unwrap();
            copy_in(&from, &to, "a.jar", &sha512, 5, &stop)
        };

        copy(b"a mod").unwrap();
        assert_eq!(std::fs::read(&to).unwrap(), b"a mod");

        for other in [&b"b mod"[..], b"a mod and more", b"a m", b""] {
            let copied = copy(other);
            assert!(
                matches!(&copied, Err(Error::HashMismatch { file }) if file == "a.jar"),
                "{copied:?}"
            );
        }
        stop.cancel();
        let copied = copy(b"a mod");
        assert!(matches!(copied, Err(Error::Cancelled)), "{copied:?}");
    }

    #[test]
    fn what_is_told_of_a_pack_never_goes_back() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let count = Count::new(&tx, 10);
        let (one, other) = (count.of_one(4), count.of_one(6));
        one(3, None);
        // A download that starts over, and one that tells more than it is.
        one(1, None);
        other(9, None);
        one(4, None);
        count.over();
        let told: Vec<(u64, Option<u64>)> = std::iter::from_fn(|| rx.try_recv().ok())
            .map(|progress| match progress {
                Progress::Bytes { done, total } => (done, total),
                other => panic!("{other:?}"),
            })
            .collect();
        let all = Some(10);
        assert_eq!(
            told,
            [
                (0, all),
                (3, all),
                (3, all),
                (9, all),
                (10, all),
                (10, None)
            ]
        );
    }

    #[tokio::test]
    async fn a_server_of_a_modpack_says_that_rights_are_needed_before_anything_is_fetched() {
        let dir = tempfile::tempdir().unwrap();
        let server = wiremock::MockServer::start().await;
        let mut paths = Paths::with_roots(&dir.path().join("home"), &dir.path().join("local"));
        let drive = crate::rights::testing::stand_in(dir.path(), &mut paths);
        let http = Arc::new(Http::new(&paths).unwrap());
        let store = Arc::new(Store::open(&paths).unwrap());
        let modrinth = Modrinth::at(http.clone(), server.uri());
        let with = PackTools {
            contents: Contents::new(&paths, store.clone(), http.clone(), modrinth),
            free_disk: Arc::new(crate::metrics::drive_free),
        };
        let tools = Tools {
            providers: Arc::new(crate::provider::provider),
            init_limits: InitLimits::default(),
            http,
            store,
            java: Arc::new(JavaStore::new(&paths)),
            plans: Arc::new(PlanStore::open(&paths)),
            cores: Cores::open(&paths),
            paths,
        };
        let version = Version {
            id: "v".to_string(),
            project: "p".to_string(),
            number: "1".to_string(),
            channel: Channel::Release,
            published: std::time::SystemTime::UNIX_EPOCH,
            games: Vec::new(),
            loaders: Vec::new(),
            environment: None,
            needs: Vec::new(),
            files: vec![VersionFile {
                name: "a.mrpack".to_string(),
                url: format!("{}/a.mrpack", server.uri()),
                sha512: Sha512([0; 64]),
                size: 1,
            }],
        };
        let parent = drive.join("servers");
        let req = PackRequest {
            source: Source::Modrinth {
                project: "p".to_string(),
                version,
            },
            kind: None,
            loader: None,
            name: "a".to_string(),
            memory_mb: 1024,
            java: JavaChoice::Auto,
            parent_dir: Some(parent.clone()),
            eula_accepted: true,
        };
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let _locked = crate::rights::testing::Locked::new(&drive);

        let told = make_from(&tools, &with, req, tx, CancellationToken::new()).await;

        assert!(
            matches!(&told, Err(Error::NeedsRights { folder, .. }) if *folder == parent),
            "{told:?}"
        );
        assert!(server.received_requests().await.unwrap().is_empty());
    }
}
