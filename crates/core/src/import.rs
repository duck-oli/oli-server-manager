//! Adding a server folder that is already there. It is used where it is: nothing
//! is moved, and of its files only those are written that the server cannot be
//! run without.

mod detect;

use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};

use tokio::sync::mpsc::UnboundedSender;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::config::{ENOUGH, Properties};
use crate::files::handles::{Identity, identity, is_link, move_new};
use crate::http::long_path;
use crate::install::{
    InstallWarning, Meter, Progress, Step, TILE_COLORS, Tools, may_have_log4j_hole, relative,
};
use crate::java::{JavaNeed, probe, resolve};
use crate::model::{ArclightLoader, JavaChoice, LaunchSpec, Server, ServerConfig, ServerKind};
use crate::paths::{BACKUPS_DIR, Paths, simplified};
use crate::rights::{self, Use};
use crate::run::can_start_in;
use crate::store::{
    MAX_CONFIG, Relation, SERVER_FILE, Store, check_not_ours, config_bytes, find_related,
    read_up_to, stage, write_atomic_if,
};
use crate::update::EXE;
use crate::{CoreCtx, Error, Result};

// A server pack is read with the same care, and by the same marks.
pub(crate) use detect::{claims_too_many, script_names, told};

const EULA_FILE: &str = "eula.txt";
const EULA: &str = "eula";
const PROPERTIES_FILE: &str = "server.properties";
/// What a broken `server.json` is kept as.
const BACKUP: &str = "server.json.bak";
/// The Java of a game that Mojang says nothing of.
const OLD_JAVA: u32 = 8;

/// What a folder that was chosen holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Folder {
    /// It holds a readable `server.json` of ours: `Store::relist` lists it.
    Saved(ServerConfig),
    Server(Found),
}

/// A folder as it was looked at: which folder it was, and what its `server.json`
/// said. What is written there on the strength of that is refused once either is
/// another one. It means something to the core only.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Seen {
    folder: Identity,
    config: Option<Vec<u8>>,
}

impl Seen {
    /// The folder at `dir` as it is now.
    pub fn of(dir: &Path) -> Result<Seen> {
        let dir = folder(dir)?;
        Ok(Seen {
            folder: identity(&dir)?,
            config: read_config(&dir).ok().flatten(),
        })
    }

    /// One that no folder is, for a stand-in that has none.
    pub fn stand_in(number: u64) -> Seen {
        Seen {
            folder: (u32::MAX, number, u64::MAX),
            config: None,
        }
    }

    /// Fails if another folder is at `dir`, a resolved path, by now.
    pub(crate) fn same_folder(&self, dir: &Path) -> Result<()> {
        if identity(dir)? == self.folder {
            return Ok(());
        }
        let name = dir.file_name().unwrap_or_default();
        Err(Error::Changed {
            name: name.to_string_lossy().into_owned(),
        })
    }

    /// Fails unless the folder is the same and its `server.json` holds `bytes`,
    /// which are what was seen or what was made of it since.
    pub(crate) fn same_with(&self, dir: &Path, bytes: &[u8]) -> Result<()> {
        self.same_folder(dir)?;
        if read_config(dir).ok().flatten().as_deref() == Some(bytes) {
            Ok(())
        } else {
            Err(Error::ChangedOnDisk(dir.join(SERVER_FILE)))
        }
    }

    /// Whether `bytes` are the `server.json` that was seen.
    pub(crate) fn showed(&self, bytes: &[u8]) -> bool {
        self.config.as_deref() == Some(bytes)
    }
}

/// Neither is for a log: the file can name folders of the user.
impl std::fmt::Debug for Seen {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Seen(..)")
    }
}

/// What could be told of a server from its files. What could not is for the user
/// to say.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub kind: Option<ServerKind>,
    pub loader: Option<ArclightLoader>,
    pub game: Option<String>,
    pub build: Option<String>,
    pub java_major: Option<u32>,
    /// What could be started, the most likely first. The fields above are about
    /// the first.
    pub launch: Vec<LaunchSpec>,
    pub eula_accepted: bool,
}

/// What the user chose for a folder that is added.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportRequest {
    pub dir: PathBuf,
    pub name: String,
    pub kind: ServerKind,
    pub loader: Option<ArclightLoader>,
    pub game: String,
    /// `None` when it is not known.
    pub build: Option<String>,
    pub memory_mb: u32,
    pub java: JavaChoice,
    pub launch: LaunchSpec,
    /// Whether the user ticked the EULA themselves. Only asked for when the
    /// folder's `eula.txt` does not say `true`.
    pub eula_accepted: bool,
    /// What `inspect` gave for the folder: the one that is written to has to be
    /// the one the user was asked about.
    pub seen: Seen,
}

/// Looks into a folder that could be added. Reads only, runs nothing, writes
/// nothing and asks no one.
pub fn inspect(paths: &Paths, store: &Store, dir: &Path) -> Result<(Seen, Folder)> {
    let dir = folder(dir)?;
    // Before anything of it is read: one that takes its place meanwhile is then
    // not taken for it.
    let mut seen = Seen {
        folder: identity(&dir)?,
        config: None,
    };
    check_suitable(paths, &store.settings().servers_dir, &dir)?;
    store.check_folder(&dir)?;
    // One that cannot be looked into is not one without a server.
    std::fs::read_dir(&dir).map_err(|source| failed(&dir, source))?;
    if let Saved::Ours(config, bytes) = saved(&dir)? {
        seen.config = Some(bytes);
        return Ok((seen, Folder::Saved(*config)));
    }
    let budget = detect::Budget::default();
    let found = detect::scan(&dir, &budget);
    if found.is_empty() && detect::plain_file(&dir, PROPERTIES_FILE).is_none() {
        return Err(Error::NotAServer(dir));
    }
    let first = found.first();
    let game = first.and_then(|first| first.game.clone());
    let found = Folder::Server(Found {
        kind: first.and_then(|first| first.kind),
        loader: first.and_then(|first| first.loader),
        java_major: detect::java_of(&dir, &found, first, game.as_deref(), &budget),
        build: first.and_then(|first| first.build.clone()),
        game,
        eula_accepted: detect::read_small(&dir, EULA_FILE, detect::MAX_SCRIPT)
            .is_some_and(|text| says_yes(&text)),
        launch: found
            .into_iter()
            .map(|candidate| candidate.launch)
            .collect(),
    });
    Ok((seen, found))
}

/// Adds the server in a folder to the list, where it is. Failing or being
/// cancelled leaves the folder as it was. Cancelling counts until the list is
/// saved: a cancel that comes while that is done is too late, and the server is
/// listed then.
///
/// `tx` holds what was not received yet, so it has to be read while this runs.
pub async fn import(
    ctx: &CoreCtx,
    req: ImportRequest,
    tx: UnboundedSender<Progress>,
    cancel: CancellationToken,
) -> Result<Server> {
    import_from(&Tools::from(ctx), req, tx, cancel).await
}

pub(crate) async fn import_from(
    tools: &Tools,
    req: ImportRequest,
    tx: UnboundedSender<Progress>,
    cancel: CancellationToken,
) -> Result<Server> {
    let import = Import {
        tools,
        req: &req,
        tx: &tx,
        cancel: &cancel,
    };
    import.run().await
}

struct Import<'a> {
    tools: &'a Tools,
    req: &'a ImportRequest,
    tx: &'a UnboundedSender<Progress>,
    cancel: &'a CancellationToken,
}

/// What there is once all that can be had before anything is written.
struct Ready {
    dir: PathBuf,
    java_major: u32,
}

impl Import<'_> {
    async fn run(&self) -> Result<Server> {
        self.wanted()?;
        let ready = self
            .cancel
            .run_until_cancelled(self.prepare())
            .await
            .unwrap_or(Err(Error::Cancelled))?;
        self.send(Progress::Step(Step::Finish));
        // Nothing is waited for from here on, so that a caller who lets go does
        // not leave the folder half written.
        self.write(ready)
    }

    /// Checks the folder and gets what has to be downloaded. Nothing of the
    /// folder is written.
    async fn prepare(&self) -> Result<Ready> {
        self.tools.paths.present()?;
        let dir = folder(&self.req.dir)?;
        // Nothing is prepared for another folder than the user was asked about.
        self.req.seen.same_folder(&dir)?;
        let (launch, _) = self.check(&dir)?;
        if !Eula::of(&dir)?.accepted() && !self.req.eula_accepted {
            return Err(Error::EulaNotAccepted);
        }
        // Before Java is downloaded for a folder nothing can be written into.
        rights::check(&self.tools.paths, &dir, Use::Import)?;
        if may_have_log4j_hole(self.req.kind, &self.req.game) {
            self.send(Progress::Warning(InstallWarning::OldLog4j));
        }

        self.send(Progress::Step(Step::Java));
        let java_major = self.java_major(&dir, &launch).await?;
        self.get_java(java_major).await?;
        Ok(Ready { dir, java_major })
    }

    /// Whether the server can be added at `dir`, as the folder is now. Returns
    /// what it is to be started with, and the bytes of a broken `server.json`.
    fn check(&self, dir: &Path) -> Result<(LaunchSpec, Option<Vec<u8>>)> {
        let Tools { paths, store, .. } = self.tools;
        check_suitable(paths, &store.settings().servers_dir, dir)?;
        store.check_folder(dir)?;
        // A server that still runs there, under whatever id.
        store.check_left(&Uuid::new_v4().to_string(), dir)?;
        let broken = match saved(dir)? {
            // That one is listed with `Store::relist`.
            Saved::Ours(..) => return Err(Error::ConfigExists(dir.to_path_buf())),
            Saved::Broken(bytes) => Some(bytes),
            Saved::None => None,
        };
        let launch = check_launch(dir, &self.req.launch)?;
        if !can_start_in(dir, &launch) {
            return Err(Error::PathTooLong(dir.to_path_buf()));
        }
        Ok((launch, broken))
    }

    fn wanted(&self) -> Result<()> {
        if self.cancel.is_cancelled() {
            Err(Error::Cancelled)
        } else {
            Ok(())
        }
    }

    /// From the jars in the folder, else what Mojang says of the game version.
    async fn java_major(&self, dir: &Path, launch: &LaunchSpec) -> Result<u32> {
        let (folder, launch) = (dir.to_path_buf(), launch.clone());
        let game = self.req.game.clone();
        let reading = tokio::task::spawn_blocking(move || {
            let budget = detect::Budget::default();
            // The jar that is started says it best, wherever it is.
            if let LaunchSpec::Jar { file } = &launch
                && let Some(java) = detect::jar_java(&folder, file, &budget)
            {
                return Some(java);
            }
            let found = detect::scan(&folder, &budget);
            let chosen = found.iter().find(|candidate| candidate.launch == launch);
            detect::java_of(&folder, &found, chosen, Some(&game), &budget)
        });
        let named = reading
            .await
            .map_err(|error| failed(dir, io::Error::other(error)))?;
        if let Some(java) = named {
            return Ok(java);
        }
        let game = &self.req.game;
        let provider = (self.tools.providers)(ServerKind::Vanilla, None);
        match provider.plan(self.tools.http.as_ref(), game, game).await {
            Ok(plan) => Ok(plan.java_major),
            Err(Error::UnknownVersion(_) | Error::UnknownBuild { .. } | Error::NoBuild(_)) => {
                Ok(OLD_JAVA)
            }
            Err(error) => Err(error),
        }
    }

    /// Downloads the Java the server is to run with, unless it is there.
    async fn get_java(&self, major: u32) -> Result<()> {
        let Tools {
            http, java, store, ..
        } = self.tools;
        let default = store.settings().java_vendor;
        let Some(vendor) = resolve(&self.req.java, default, major) else {
            if let JavaChoice::Custom { path } = &self.req.java {
                let has = probe(path).await?;
                if has < major {
                    return Err(Error::JavaTooOld { has, needs: major });
                }
            }
            return Ok(());
        };
        let prepared = java
            .prepare_to_run(http, vendor, major, JavaNeed::Run, self.cancel)
            .await?;
        let meter = Meter::new(self.tx, vec![Some(prepared.size())]);
        let on = |done, total| meter.report(0, done, total);
        let home = java.fetch(http, &prepared, &on, self.cancel).await?;
        meter.finish(0);
        meter.close();
        if home.vendor != vendor {
            self.send(Progress::Warning(InstallWarning::JavaFromOtherVendor(
                home.vendor,
            )));
        }
        Ok(())
    }

    /// Writes what the server needs and lists it, which is the last. Whatever
    /// goes wrong takes what was written back.
    fn write(&self, ready: Ready) -> Result<Server> {
        let Ready { dir, java_major } = ready;
        let store = &self.tools.store;
        // Until the server is listed, no other import and no `relist` writes.
        let _listing = store.listing();
        self.wanted()?;
        // Java and the network took a while: all is looked at again.
        self.req.seen.same_folder(&dir)?;
        let (launch, broken) = self.check(&dir)?;
        let eula = Eula::of(&dir)?;
        // Only the user's own yes is ever written.
        if !eula.accepted() && !self.req.eula_accepted {
            return Err(Error::EulaNotAccepted);
        }

        let settings = detect::read_small(&dir, PROPERTIES_FILE, detect::MAX_TEXT);
        let entries = settings.map_or(0, |list| Properties::parse(&list).keys().count());
        let config = ServerConfig {
            schema: 1,
            id: Uuid::new_v4().to_string(),
            name: self.req.name.clone(),
            kind: self.req.kind,
            loader: self
                .req
                .loader
                .filter(|_| self.req.kind == ServerKind::Arclight),
            game: self.req.game.clone(),
            build: self.req.build.clone().unwrap_or_default(),
            java: self.req.java.clone(),
            java_major,
            memory_mb: self.req.memory_mb,
            jvm_args: String::new(),
            launch,
            color: (store.servers().len() % TILE_COLORS) as u8,
            settings_ready: entries >= ENOUGH,
        };
        let writes = Writes {
            eula: eula.into_yes(),
            broken,
            config: config_bytes(&dir.join(SERVER_FILE), &config)?,
        };
        let changes = write_into(&dir, &self.req.seen, writes)?;
        let server = store.adopt_unless(&dir, || self.wanted())?;
        changes.keep();
        Ok(server)
    }

    fn send(&self, progress: Progress) {
        // No one may be listening any more.
        let _ = self.tx.send(progress);
    }
}

/// What an import writes into a folder, all of it made before the first is
/// written.
struct Writes {
    eula: Option<EulaWrite>,
    /// The bytes of a broken `server.json` to set aside.
    broken: Option<Vec<u8>>,
    config: Vec<u8>,
}

/// Writes into `dir`, unless it is no longer the folder that was seen. Nothing
/// in the folder is read between the identity check and the first write.
fn write_into(dir: &Path, seen: &Seen, writes: Writes) -> Result<Changes> {
    seen.same_folder(dir)?;
    let mut changes = Changes::default();
    if let Some(eula) = writes.eula {
        changes.eula(dir, eula)?;
    }
    if let Some(before) = writes.broken {
        changes.set_aside(dir, &before)?;
    }
    changes.create(dir.join(SERVER_FILE), writes.config)?;
    Ok(changes)
}

/// Makes the `eula.txt` in `dir` say yes, and keeps what else is in it. Only for
/// the user's own yes.
pub(crate) fn write_yes(dir: &Path) -> Result<()> {
    let mut changes = Changes::default();
    if let Some(eula) = Eula::of(dir)?.into_yes() {
        changes.eula(dir, eula)?;
    }
    changes.keep();
    Ok(())
}

/// The resolved path of a folder that was chosen.
fn folder(dir: &Path) -> Result<PathBuf> {
    let dir = simplified(std::fs::canonicalize(dir).map_err(|source| failed(dir, source))?);
    if dir.is_dir() {
        Ok(dir)
    } else {
        Err(Error::NotAServer(dir))
    }
}

/// Refuses a folder that must not be a server's, because trashing a server takes
/// all of its folder with it. `dir` is a resolved path.
pub(crate) fn check_suitable(paths: &Paths, servers_dir: &Path, dir: &Path) -> Result<()> {
    check_not_ours(paths, dir)?;
    let folders = paths
        .protected
        .folders
        .iter()
        .map(PathBuf::as_path)
        .chain([paths.servers.as_path(), servers_dir]);
    // The app's own folder for servers is one of its places also where it lies
    // among the programs, which are Windows' own.
    let own = is_in_apps_servers(paths, servers_dir, dir);
    let trees = paths.protected.trees.iter().map(PathBuf::as_path);
    let trees = trees.filter(|tree| !(own && dir.starts_with(tree)));
    let mut others: Vec<&Path> = folders.collect();
    let first_tree = others.len();
    others.extend(trees);
    // Only a tree is also refused for what lies in it.
    let refused = |at, relation| at >= first_tree || relation != Relation::Around;
    let backups = dir
        .file_name()
        .is_some_and(|name| name.eq_ignore_ascii_case(BACKUPS_DIR));
    // A drive or a share has nothing above it.
    if backups
        || dir.parent().is_none()
        || find_related(dir, &others, usize::MAX, refused).is_some()
    {
        return Err(Error::UnsuitableFolder(dir.to_path_buf()));
    }
    Ok(())
}

/// Whether `dir`, a resolved path, lies in the folder for new servers, and that
/// one right in the app's one folder among the programs.
fn is_in_apps_servers(paths: &Paths, servers_dir: &Path, dir: &Path) -> bool {
    let (Some(one), Some(name)) = (servers_dir.parent(), servers_dir.file_name()) else {
        return false;
    };
    // The one folder of the installer, and not the folder of its program.
    if !rights::is_right_among_programs(paths, one)
        || !one.join("app").join(EXE).is_file()
        || name.eq_ignore_ascii_case("app")
    {
        return false;
    }
    // By where it really is: a link in the folder for servers, or in its place,
    // leads to another program's.
    let Ok(one) = std::fs::canonicalize(one) else {
        return false;
    };
    let one = simplified(one);
    let Ok(below) = dir.strip_prefix(&one) else {
        return false;
    };
    let mut below = below.components();
    below
        .next()
        .is_some_and(|first| first.as_os_str().eq_ignore_ascii_case(name))
        && below.next().is_some()
}

/// The bytes of the `server.json` in `dir`, `None` without one. One that is a
/// link or a folder, too large or not to be read is an error: what it says is not
/// known, so it is neither ours nor broken.
pub(crate) fn read_config(dir: &Path) -> Result<Option<Vec<u8>>> {
    let file = dir.join(SERVER_FILE);
    let name = || SERVER_FILE.to_string();
    let read = match std::fs::symlink_metadata(&file) {
        Ok(found) if is_link(&found) => Err(Error::Link { name: name() }),
        Ok(found) if found.is_dir() => Err(Error::Exists { name: name() }),
        Ok(_) => detect::read_whole(&file, MAX_CONFIG)
            .map(Some)
            .map_err(|source| failed(&file, source)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(source) => Err(failed(&file, source)),
    };
    #[cfg(test)]
    ON_CONFIG_READ.with_borrow_mut(|act| {
        if let Some(act) = act {
            act();
        }
    });
    read
}

#[cfg(test)]
thread_local! {
    /// What a test does each time a `server.json` has been read on its thread.
    static ON_CONFIG_READ: std::cell::RefCell<Option<Box<dyn FnMut()>>> = Default::default();
}

/// What the `server.json` of a folder is.
enum Saved {
    None,
    Ours(Box<ServerConfig>, Vec<u8>),
    /// Read whole, and not one of ours.
    Broken(Vec<u8>),
}

fn saved(dir: &Path) -> Result<Saved> {
    Ok(match read_config(dir)? {
        None => Saved::None,
        Some(bytes) => match serde_json::from_slice(&bytes) {
            Ok(config) => Saved::Ours(Box::new(config), bytes),
            Err(_) => Saved::Broken(bytes),
        },
    })
}

/// The request's launch, if all of it is in the folder.
fn check_launch(dir: &Path, launch: &LaunchSpec) -> Result<LaunchSpec> {
    let file = |file: &String| {
        let unusable = || Error::BadName(file.clone());
        // Java reads a name that starts so as something else.
        if file.starts_with(['-', '@']) {
            return Err(unusable());
        }
        let file = relative(file, "the request").map_err(|_| unusable())?;
        let mut path = dir.to_path_buf();
        let mut is_file = false;
        for part in file.split('/') {
            path.push(part);
            let found = match std::fs::symlink_metadata(&path) {
                Ok(found) => found,
                Err(error) if error.kind() == ErrorKind::NotFound => {
                    return Err(Error::NothingToStart);
                }
                Err(source) => return Err(failed(&path, source)),
            };
            if is_link(&found) {
                return Err(Error::Link {
                    name: part.to_string(),
                });
            }
            is_file = found.is_file();
        }
        if is_file {
            Ok(file)
        } else {
            Err(Error::NothingToStart)
        }
    };
    match launch {
        LaunchSpec::Jar { file: jar } => Ok(LaunchSpec::Jar { file: file(jar)? }),
        LaunchSpec::ArgFiles { files } if files.is_empty() => Err(Error::NothingToStart),
        LaunchSpec::ArgFiles { files } => Ok(LaunchSpec::ArgFiles {
            files: files.iter().map(file).collect::<Result<_>>()?,
        }),
    }
}

/// Whether the text of an `eula.txt` accepts it, as is asked before a start.
fn says_yes(text: &[u8]) -> bool {
    Properties::parse(text)
        .get(EULA)
        .is_some_and(|value| value.eq_ignore_ascii_case("true"))
}

/// The `eula.txt` of a folder.
struct Eula {
    /// `None` without the file.
    text: Option<Vec<u8>>,
}

impl Eula {
    fn of(dir: &Path) -> Result<Eula> {
        let file = dir.join(EULA_FILE);
        match std::fs::symlink_metadata(&file) {
            Ok(found) if is_link(&found) => Err(Error::Link {
                name: EULA_FILE.to_string(),
            }),
            Ok(_) => detect::read_small(dir, EULA_FILE, detect::MAX_SCRIPT)
                .map(|text| Eula { text: Some(text) })
                .ok_or_else(|| failed(&file, ErrorKind::InvalidData.into())),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(Eula { text: None }),
            Err(source) => Err(failed(&file, source)),
        }
    }

    fn accepted(&self) -> bool {
        self.text.as_deref().is_some_and(says_yes)
    }

    /// What makes it say `eula=true` and keeps what else is in it, unless it
    /// says so already.
    fn into_yes(self) -> Option<EulaWrite> {
        if self.accepted() {
            return None;
        }
        Some(match self.text {
            None => EulaWrite::Create(b"eula=true\n".to_vec()),
            Some(before) => {
                let mut properties = Properties::parse(&before);
                properties.set(EULA, "true");
                EulaWrite::Replace {
                    after: properties.to_bytes(),
                    before,
                }
            }
        })
    }
}

/// How `eula.txt` is made to say yes.
enum EulaWrite {
    Create(Vec<u8>),
    Replace { before: Vec<u8>, after: Vec<u8> },
}

/// One thing that was done to the folder.
enum Change {
    Created {
        file: PathBuf,
        bytes: Vec<u8>,
    },
    Replaced {
        file: PathBuf,
        bytes: Vec<u8>,
        before: Vec<u8>,
    },
    Renamed {
        from: PathBuf,
        to: PathBuf,
    },
}

/// What was done to the folder, which dropping takes back, the last first. What
/// is no longer as it was written is left, and a take-back that fails is logged.
///
/// Another program can still write between the look at a file and what is done
/// with it. That instant is accepted everywhere in the app, and a file with the
/// same bytes is no loss. A file that is put back has a new time.
#[derive(Default)]
struct Changes(Vec<Change>);

impl Changes {
    fn eula(&mut self, dir: &Path, eula: EulaWrite) -> Result<()> {
        match eula {
            EulaWrite::Create(bytes) => self.create(dir.join(EULA_FILE), bytes),
            EulaWrite::Replace { before, after } => {
                self.replace(dir.join(EULA_FILE), before, after)
            }
        }
    }

    /// Makes a file where nothing is.
    fn create(&mut self, file: PathBuf, bytes: Vec<u8>) -> Result<()> {
        let temp = stage(&file, &bytes)?;
        let target = long_path(&file).map_err(|source| failed(&file, source))?;
        temp.persist_noclobber(target)
            .map_err(|error| failed(&file, error.error))?;
        self.0.push(Change::Created { file, bytes });
        Ok(())
    }

    /// Writes over a file that is still `before`.
    fn replace(&mut self, file: PathBuf, before: Vec<u8>, bytes: Vec<u8>) -> Result<()> {
        write_atomic_if(&file, &bytes, || still(&file, &before))?;
        self.0.push(Change::Replaced {
            file,
            bytes,
            before,
        });
        Ok(())
    }

    /// Gives a broken `server.json` a name that nothing has, then checks that
    /// it still held the bytes we read.
    fn set_aside(&mut self, dir: &Path, before: &[u8]) -> Result<()> {
        let from = dir.join(SERVER_FILE);
        let full = long_path(&from).map_err(|source| failed(&from, source))?;
        let names = std::iter::once(BACKUP.to_string())
            .chain((2..1000).map(|number| format!("{BACKUP}.{number}")));
        for name in names {
            let to = dir.join(&name);
            let target = long_path(&to).map_err(|source| failed(&to, source))?;
            match move_new(&full, &target) {
                Ok(()) => {
                    self.0.push(Change::Renamed { from, to });
                    let changed = || Error::ChangedOnDisk(dir.join(SERVER_FILE));
                    return match detect::read_whole(&target, before.len() as u64) {
                        Ok(bytes) if bytes == before => Ok(()),
                        Ok(_) => Err(changed()),
                        Err(source) => match source.kind() {
                            ErrorKind::FileTooLarge | ErrorKind::InvalidInput => Err(changed()),
                            _ => Err(failed(&dir.join(name), source)),
                        },
                    };
                }
                Err(Error::Exists { .. }) => {}
                Err(error) => return Err(error),
            }
        }
        Err(Error::Exists {
            name: BACKUP.to_string(),
        })
    }

    fn keep(mut self) {
        self.0.clear();
    }
}

impl Drop for Changes {
    fn drop(&mut self) {
        for change in self.0.drain(..).rev() {
            let (file, undone) = match &change {
                Change::Created { file, bytes } => {
                    let removed = still(file, bytes).and_then(|()| {
                        std::fs::remove_file(file).map_err(|source| failed(file, source))
                    });
                    (file, removed)
                }
                Change::Replaced {
                    file,
                    bytes,
                    before,
                } => (file, write_atomic_if(file, before, || still(file, bytes))),
                Change::Renamed { from, to } => {
                    let back = long_path(to)
                        .and_then(|to| Ok((to, long_path(from)?)))
                        .map_err(|source| failed(to, source))
                        .and_then(|(to, from)| move_new(&to, &from));
                    (from, back)
                }
            };
            if let Err(error) = undone {
                let kind = match error {
                    Error::Io { source, .. } => format!("{:?}", source.kind()),
                    _ => "changed meanwhile".to_string(),
                };
                let file = file.file_name().unwrap_or_default().to_string_lossy();
                tracing::warn!(%file, kind, "cannot take back what was written");
            }
        }
    }
}

/// Fails unless the file still holds `bytes`.
fn still(file: &Path, bytes: &[u8]) -> Result<()> {
    // No more of it is read than it may hold: it can have grown to any size.
    match read_up_to(file, bytes.len() as u64) {
        Ok(found) if found == bytes => Ok(()),
        Err(source) if source.kind() != ErrorKind::FileTooLarge => Err(failed(file, source)),
        _ => Err(Error::ChangedOnDisk(file.to_path_buf())),
    }
}

fn failed(path: &Path, source: io::Error) -> Error {
    match source.kind() {
        ErrorKind::StorageFull => Error::DiskFull { need: None },
        _ => Error::Io {
            path: path.to_path_buf(),
            source,
        },
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use super::*;
    use crate::config::InitLimits;
    use crate::http::Http;
    use crate::java::JavaStore;

    /// The tools of an app under `root`, which has a Java 8 of Adoptium's. No
    /// version is known to the provider.
    fn tools(root: &Path) -> Tools {
        tools_of(Paths::with_roots(&root.join("home"), &root.join("local")))
    }

    fn tools_of(paths: Paths) -> Tools {
        let java = paths.java.join("adoptium-8-jre").join("bin");
        std::fs::create_dir_all(&java).unwrap();
        // One that runs: another would be got anew from its publisher.
        static RUNS: std::sync::OnceLock<Vec<u8>> = std::sync::OnceLock::new();
        let runs = RUNS.get_or_init(|| {
            let folder = tempfile::tempdir().unwrap();
            std::fs::read(crate::install::tool::fake_tool(folder.path())).unwrap()
        });
        std::fs::write(java.join("java.exe"), runs).unwrap();
        Tools {
            providers: Arc::new(|_, _| Box::new(Unknown)),
            init_limits: InitLimits::default(),
            http: Arc::new(
                Http::new(&paths)
                    .unwrap()
                    .with_retry_delays([Duration::ZERO; 3]),
            ),
            store: Arc::new(Store::open(&paths).unwrap()),
            java: Arc::new(JavaStore::new(&paths)),
            plans: Arc::new(crate::plans::PlanStore::open(&paths)),
            cores: crate::cores::Cores::open(&paths),
            paths,
        }
    }

    /// Adds `dir`, a vanilla server of a version that Java 8 runs.
    fn request(dir: &Path, launch: &str) -> ImportRequest {
        ImportRequest {
            dir: dir.to_path_buf(),
            name: "a".to_string(),
            kind: ServerKind::Vanilla,
            loader: None,
            game: "1.12.2".to_string(),
            build: Some("1.12.2".to_string()),
            memory_mb: 1024,
            java: JavaChoice::Vendor(crate::model::JavaVendor::Adoptium),
            launch: LaunchSpec::Jar {
                file: launch.to_string(),
            },
            eula_accepted: true,
            seen: Seen::of(dir).unwrap_or_else(|_| Seen::stand_in(0)),
        }
    }

    /// Mojang has no such version.
    struct Unknown;

    #[async_trait::async_trait]
    impl crate::provider::Provider for Unknown {
        async fn versions(
            &self,
            _: &dyn crate::http::Fetch,
        ) -> Result<Vec<crate::provider::GameVersion>> {
            Err(Error::Offline)
        }

        async fn builds(
            &self,
            _: &dyn crate::http::Fetch,
            _: &str,
        ) -> Result<Vec<crate::provider::Build>> {
            Err(Error::Offline)
        }

        async fn plan(
            &self,
            _: &dyn crate::http::Fetch,
            game: &str,
            _: &str,
        ) -> Result<crate::provider::InstallPlan> {
            Err(Error::UnknownVersion(game.to_string()))
        }
    }

    /// Every file below `dir` with what is in it, links not followed.
    fn files(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
        let mut found = Vec::new();
        let mut folders = vec![dir.to_path_buf()];
        while let Some(folder) = folders.pop() {
            for entry in std::fs::read_dir(&folder).unwrap() {
                let entry = entry.unwrap();
                match entry.file_type().unwrap() {
                    kind if kind.is_dir() => folders.push(entry.path()),
                    kind if kind.is_file() => {
                        found.push((entry.path(), std::fs::read(entry.path()).unwrap()));
                    }
                    _ => found.push((entry.path(), Vec::new())),
                }
            }
        }
        found.sort();
        found
    }

    /// A server whose jar is in a folder below, its EULA not accepted yet.
    fn server_folder(dir: &Path) {
        std::fs::create_dir_all(dir.join("bin")).unwrap();
        std::fs::write(dir.join("bin").join("server.jar"), "").unwrap();
        std::fs::write(dir.join(EULA_FILE), "eula=false\n").unwrap();
    }

    fn saved_server() -> ServerConfig {
        ServerConfig {
            schema: 1,
            id: "saved".to_string(),
            name: "a".to_string(),
            kind: ServerKind::Vanilla,
            loader: None,
            game: "1.12.2".to_string(),
            build: "1.12.2".to_string(),
            java: JavaChoice::Auto,
            java_major: 8,
            memory_mb: 1024,
            jvm_args: String::new(),
            launch: LaunchSpec::Jar {
                file: "bin/server.jar".to_string(),
            },
            color: 0,
            settings_ready: false,
        }
    }

    /// The installer's one folder among the programs, which are Windows' own: what
    /// the app's folder for servers holds there is a server, and nothing else is.
    #[test]
    fn a_server_in_the_apps_own_folder_for_servers_is_one_also_among_the_programs() {
        let root = tempfile::tempdir().unwrap();
        let mut paths = Paths::with_roots(&root.path().join("home"), &root.path().join("local"));
        let drive = crate::rights::testing::stand_in(root.path(), &mut paths);
        let programs = drive.join("Program Files");
        paths.protected.trees.push(programs.clone());
        let one = programs.join("oli");
        let servers = one.join("servers");
        std::fs::create_dir_all(one.join("app")).unwrap();
        std::fs::write(one.join("app").join(crate::update::EXE), "").unwrap();
        let tools = tools_of(paths);
        let servers_are_in = |dir: &Path| {
            let mut settings = tools.store.settings();
            settings.servers_dir = dir.to_path_buf();
            tools.store.save_settings(&settings).unwrap();
        };
        servers_are_in(&servers);
        let inspected = |dir: &Path| inspect(&tools.paths, &tools.store, dir);

        let listed = servers.join("oak");
        server_folder(&listed);
        crate::store::write_config(&listed, &saved_server()).unwrap();
        inspected(&listed).unwrap();
        tools
            .store
            .relist(&listed, &Seen::of(&listed).unwrap())
            .unwrap();
        let brought = servers.join("birch");
        server_folder(&brought);
        std::fs::write(brought.join(PROPERTIES_FILE), "").unwrap();
        inspected(&brought).unwrap();

        // Nowhere else among the programs.
        let refused = |dir: &Path| {
            let told = inspected(dir).map(drop);
            assert!(
                matches!(told, Err(Error::UnsuitableFolder(_))),
                "{}: {told:?}",
                dir.display()
            );
        };
        let beside = one.join("mine");
        server_folder(&beside);
        let theirs = programs.join(r"Other\data");
        server_folder(&theirs);
        for dir in [&servers, &one, &one.join("app"), &beside, &theirs] {
            refused(dir);
        }
        // Nor through a link that leads out of the folder for servers.
        let link = servers.join("linked");
        crate::install::private::tests::junction(&link, &theirs);
        refused(&link);
        // A folder for servers that is not in the app's one folder lets nothing in.
        servers_are_in(&programs.join("Other"));
        refused(&theirs);
        servers_are_in(&one);
        refused(&beside);
    }

    /// Writes a `run.json` that says a server, which is this test, runs in `dir`.
    fn record_a_server(state: &Path, dir: &Path) {
        use windows_sys::Win32::Foundation::FILETIME;
        use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};

        // SAFETY: structures of numbers, for which zeroes are values.
        let [mut made, mut ended, mut kernel, mut user]: [FILETIME; 4] =
            unsafe { std::mem::zeroed() };
        // SAFETY: the handle stands for this process, and the four outlive the
        // call.
        let found = unsafe {
            GetProcessTimes(
                GetCurrentProcess(),
                &mut made,
                &mut ended,
                &mut kernel,
                &mut user,
            )
        };
        assert_ne!(found, 0);
        let started = u64::from(made.dwHighDateTime) << 32 | u64::from(made.dwLowDateTime);
        let record = serde_json::json!([{
            "server_id": "other",
            "pid": std::process::id(),
            "started": started,
            "dir": dir,
        }]);
        std::fs::write(state.join("run.json"), record.to_string()).unwrap();
    }

    /// Java and the network take a while, and the folder is not held meanwhile.
    #[tokio::test]
    async fn what_changed_meanwhile_is_seen_before_anything_is_written() {
        let mut missed = Vec::new();
        for case in [
            "replaced",
            "relisted",
            "gone",
            "linked",
            "unsuitable",
            "running",
        ] {
            let root = tempfile::tempdir().unwrap();
            let tools = tools(root.path());
            let dir = simplified(std::fs::canonicalize(root.path()).unwrap()).join("server");
            server_folder(&dir);
            let req = request(&dir, "bin/server.jar");
            let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
            let cancel = CancellationToken::new();
            let import = Import {
                tools: &tools,
                req: &req,
                tx: &tx,
                cancel: &cancel,
            };
            let ready = import.prepare().await.unwrap();

            match case {
                "replaced" => {
                    std::fs::rename(&dir, root.path().join("aside")).unwrap();
                    server_folder(&dir);
                }
                // The other way a folder gets listed.
                "relisted" => {
                    let saved = ServerConfig {
                        schema: 1,
                        id: "saved".to_string(),
                        name: "a".to_string(),
                        kind: ServerKind::Vanilla,
                        loader: None,
                        game: req.game.clone(),
                        build: req.game.clone(),
                        java: JavaChoice::Auto,
                        java_major: 8,
                        memory_mb: 1024,
                        jvm_args: String::new(),
                        launch: req.launch.clone(),
                        color: 0,
                        settings_ready: false,
                    };
                    crate::store::write_config(&dir, &saved).unwrap();
                    tools.store.relist(&dir, &Seen::of(&dir).unwrap()).unwrap();
                }
                "gone" => std::fs::remove_file(dir.join("bin").join("server.jar")).unwrap(),
                "linked" => {
                    let outside = root.path().join("outside");
                    std::fs::rename(dir.join("bin"), &outside).unwrap();
                    let made = std::process::Command::new("cmd")
                        .args(["/C", "mklink", "/J"])
                        .args([dir.join("bin"), outside])
                        .output()
                        .unwrap();
                    assert!(made.status.success(), "{made:?}");
                }
                "unsuitable" => {
                    let mut settings = tools.store.settings();
                    settings.servers_dir = dir.clone();
                    tools.store.save_settings(&settings).unwrap();
                }
                _ => record_a_server(&tools.paths.state, &dir),
            }
            let before = files(&dir);
            let listed = tools.store.servers();

            let added = import.write(ready);

            let seen = matches!(
                (case, &added),
                ("replaced", Err(Error::Changed { .. }))
                    | ("relisted", Err(Error::AlreadyListed(_)))
                    | ("gone", Err(Error::NothingToStart))
                    | ("linked", Err(Error::Link { .. }))
                    | ("unsuitable", Err(Error::UnsuitableFolder(_)))
                    | ("running", Err(Error::AlreadyRunning(_)))
            );
            if !seen {
                let added = added.map(|server| server.config.launch);
                missed.push(format!("{case}: {added:?}"));
                continue;
            }
            assert_eq!(files(&dir), before, "{case}");
            assert_eq!(tools.store.servers(), listed, "{case}");
        }
        assert!(missed.is_empty(), "{missed:#?}");
    }

    /// The checks can take a while, such as for a listed folder on a network.
    #[tokio::test]
    async fn a_folder_swapped_during_the_checks_is_not_written_to() {
        let root = tempfile::tempdir().unwrap();
        let tools = tools(root.path());
        let dir = simplified(std::fs::canonicalize(root.path()).unwrap()).join("server");
        server_folder(&dir);
        let req = request(&dir, "bin/server.jar");
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let cancel = CancellationToken::new();
        let import = Import {
            tools: &tools,
            req: &req,
            tx: &tx,
            cancel: &cancel,
        };
        let ready = import.prepare().await.unwrap();
        tools.store.save_settings(&tools.store.settings()).unwrap();
        let settings = tools.paths.state.join("settings.json");

        let added = std::thread::scope(|scope| {
            // While another program has the settings open, saving them waits,
            // and keeps the lock that the checks need.
            let held = std::fs::File::open(&settings).unwrap();
            let saving = scope.spawn(|| tools.store.save_settings(&tools.store.settings()));
            std::thread::sleep(Duration::from_millis(100));
            let writing = scope.spawn(|| import.write(ready));
            std::thread::sleep(Duration::from_millis(100));
            assert!(!writing.is_finished());
            std::fs::rename(&dir, root.path().join("aside")).unwrap();
            server_folder(&dir);
            drop(held);
            saving.join().unwrap().unwrap();
            writing.join().unwrap()
        });

        assert!(
            matches!(added, Err(Error::Changed { .. })),
            "{:?}",
            added.map(|server| server.dir)
        );
        assert!(!dir.join(SERVER_FILE).exists());
        assert_eq!(tools.store.servers(), []);
    }

    /// At whichever of its reads of `server.json` before the first write the
    /// folder is exchanged, nothing is written to the one that came instead.
    #[tokio::test]
    async fn a_folder_swapped_while_server_json_is_read_is_not_written_to() {
        let mut swapped = 0;
        for at in 1..=3 {
            let root = tempfile::tempdir().unwrap();
            let tools = tools(root.path());
            let dir = simplified(std::fs::canonicalize(root.path()).unwrap()).join("server");
            // Accepted already: the broken `server.json` is what is touched first.
            let make = |dir: &Path| {
                server_folder(dir);
                std::fs::write(dir.join(EULA_FILE), "eula=true\n").unwrap();
                std::fs::write(dir.join(SERVER_FILE), "{").unwrap();
            };
            make(&dir);
            let req = request(&dir, "bin/server.jar");
            let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
            let cancel = CancellationToken::new();
            let import = Import {
                tools: &tools,
                req: &req,
                tx: &tx,
                cancel: &cancel,
            };
            let ready = import.prepare().await.unwrap();

            let reads = std::rc::Rc::new(std::cell::Cell::new(0));
            let (count, chosen) = (reads.clone(), dir.clone());
            let aside = root.path().join("aside");
            ON_CONFIG_READ.set(Some(Box::new(move || {
                // Only those before anything is written.
                if chosen.join(BACKUP).exists() {
                    return;
                }
                count.set(count.get() + 1);
                if count.get() == at {
                    std::fs::rename(&chosen, &aside).unwrap();
                    make(&chosen);
                }
            })));
            let added = import.write(ready);
            ON_CONFIG_READ.set(None);

            if reads.get() < at {
                added.unwrap();
                continue;
            }
            swapped += 1;
            assert!(
                matches!(added, Err(Error::Changed { .. })),
                "read {at}: {:?}",
                added.map(|server| server.dir)
            );
            assert_eq!(std::fs::read(dir.join(SERVER_FILE)).unwrap(), b"{");
            assert!(!dir.join(BACKUP).exists(), "read {at}");
            assert_eq!(tools.store.servers(), []);
        }
        assert!(swapped > 0);
    }

    async fn check_repaired_config(earlier_writes: bool) {
        let root = tempfile::tempdir().unwrap();
        let tools = tools(root.path());
        let dir = simplified(std::fs::canonicalize(root.path()).unwrap()).join("server");
        server_folder(&dir);
        if !earlier_writes {
            std::fs::write(dir.join(EULA_FILE), "eula=true\n").unwrap();
        }
        let req = request(&dir, "bin/server.jar");
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let cancel = CancellationToken::new();
        let import = Import {
            tools: &tools,
            req: &req,
            tx: &tx,
            cancel: &cancel,
        };
        let ready = import.prepare().await.unwrap();
        let config = ServerConfig {
            schema: 1,
            id: "repaired".to_string(),
            name: "Repaired server".to_string(),
            kind: req.kind,
            loader: None,
            game: req.game.clone(),
            build: req.build.clone().unwrap(),
            java: req.java.clone(),
            java_major: 8,
            memory_mb: req.memory_mb,
            jvm_args: String::new(),
            launch: req.launch.clone(),
            color: 0,
            settings_ready: false,
        };
        let file = dir.join(SERVER_FILE);
        let bytes = config_bytes(&file, &config).unwrap();
        std::fs::write(&file, &bytes).unwrap();
        let before = files(&dir);
        // Cover a repair that leaves the file the same size as well as a larger one.
        let broken_len = if earlier_writes { bytes.len() } else { 1 };
        std::fs::write(&file, vec![b'{'; broken_len]).unwrap();

        let repair_file = file.clone();
        let mut repaired = Some(bytes);
        ON_CONFIG_READ.set(Some(Box::new(move || {
            if let Some(bytes) = repaired.take() {
                std::fs::write(&repair_file, bytes).unwrap();
            }
        })));
        let added = import.write(ready);
        ON_CONFIG_READ.set(None);

        assert!(
            matches!(&added, Err(Error::ChangedOnDisk(path)) if *path == file),
            "{added:?}"
        );
        assert_eq!(files(&dir), before);
        assert_eq!(tools.store.servers(), []);
    }

    #[tokio::test]
    async fn a_repaired_config_is_kept() {
        check_repaired_config(false).await;
    }

    #[tokio::test]
    async fn a_repaired_config_takes_back_earlier_writes() {
        check_repaired_config(true).await;
    }

    #[tokio::test]
    async fn an_import_and_a_relist_wait_for_one_another() {
        let root = tempfile::tempdir().unwrap();
        let tools = tools(root.path());
        let dir = root.path().join("server");
        server_folder(&dir);
        let req = request(&dir, "bin/server.jar");
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let cancel = CancellationToken::new();
        let import = Import {
            tools: &tools,
            req: &req,
            tx: &tx,
            cancel: &cancel,
        };
        let ready = import.prepare().await.unwrap();
        let blocked = |done: bool| {
            assert!(!done, "did not wait");
        };

        let added = std::thread::scope(|scope| {
            // As the other of the two holds it.
            let held = tools.store.listing();
            let writing = scope.spawn(|| import.write(ready));
            std::thread::sleep(Duration::from_millis(200));
            blocked(writing.is_finished());
            assert!(!dir.join(SERVER_FILE).exists());
            drop(held);
            writing.join().unwrap().unwrap()
        });
        tools.store.forget(&added.config.id).unwrap();

        std::thread::scope(|scope| {
            let held = tools.store.listing();
            let relisting = scope.spawn(|| tools.store.relist(&dir, &Seen::of(&dir).unwrap()));
            std::thread::sleep(Duration::from_millis(200));
            blocked(relisting.is_finished());
            drop(held);
            relisting.join().unwrap().unwrap();
        });
    }

    /// A server that is listed at `dir`, and its id.
    fn listed(tools: &Tools, dir: &Path) -> String {
        std::fs::create_dir(dir).unwrap();
        let config = ServerConfig {
            schema: 1,
            id: "listed".to_string(),
            name: "a".to_string(),
            kind: ServerKind::Vanilla,
            loader: None,
            game: "1.20.1".to_string(),
            build: "1.20.1".to_string(),
            java: JavaChoice::Auto,
            java_major: 17,
            memory_mb: 1024,
            jvm_args: String::new(),
            launch: LaunchSpec::Jar {
                file: "server.jar".to_string(),
            },
            color: 0,
            settings_ready: true,
        };
        tools.store.add(dir, &config).unwrap();
        config.id
    }

    #[test]
    fn a_folder_is_held_while_its_eula_is_accepted() {
        let root = tempfile::tempdir().unwrap();
        let tools = tools(root.path());
        let dir = root.path().join("server");
        let id = listed(&tools, &dir);

        let looked = std::rc::Rc::new(std::cell::Cell::new((0, 0)));
        let (seen, chosen) = (looked.clone(), dir.clone());
        let aside = root.path().join("aside");
        ON_CONFIG_READ.set(Some(Box::new(move || {
            let (reads, moves) = seen.get();
            let moved = std::fs::rename(&chosen, &aside).is_ok();
            if moved {
                std::fs::rename(&aside, &chosen).unwrap();
            }
            seen.set((reads + 1, moves + i32::from(moved)));
        })));
        let accepted = tools.store.accept_eula(&id);
        ON_CONFIG_READ.set(None);
        accepted.unwrap();

        let (reads, moves) = looked.get();
        assert!(reads > 0, "the server.json is looked at");
        assert_eq!(moves, 0, "the folder cannot be moved away meanwhile");
    }

    #[test]
    fn a_server_json_that_goes_while_listing_counts_as_changed() {
        let root = tempfile::tempdir().unwrap();
        let tools = tools(root.path());
        let dir = root.path().join("server");
        let id = listed(&tools, &dir);
        tools.store.forget(&id).unwrap();
        let shown = Seen::of(&dir).unwrap();

        let file = dir.join(SERVER_FILE);
        ON_CONFIG_READ.set(Some(Box::new(move || {
            let _ = std::fs::remove_file(&file);
        })));
        let refused = tools.store.relist(&dir, &shown);
        ON_CONFIG_READ.set(None);

        assert!(
            matches!(refused, Err(Error::ChangedOnDisk(_))),
            "{refused:?}"
        );
        assert_eq!(tools.store.servers(), []);
    }

    #[test]
    fn what_was_changed_after_it_was_written_stays() {
        let dir = tempfile::tempdir().unwrap();
        let (made, replaced) = (dir.path().join("made"), dir.path().join("replaced"));
        std::fs::write(&replaced, "before").unwrap();
        let mut changes = Changes::default();
        changes.create(made.clone(), b"ours".to_vec()).unwrap();
        changes
            .replace(replaced.clone(), b"before".to_vec(), b"ours".to_vec())
            .unwrap();
        std::fs::write(&made, "theirs").unwrap();
        std::fs::write(&replaced, "theirs").unwrap();

        drop(changes);

        assert_eq!(std::fs::read(&made).unwrap(), b"theirs");
        assert_eq!(std::fs::read(&replaced).unwrap(), b"theirs");
    }

    /// Counts how often a publisher is asked.
    fn counting(tools: &mut Tools) -> Arc<std::sync::atomic::AtomicUsize> {
        let asked = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = asked.clone();
        tools.providers = Arc::new(move |_, _| {
            count.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Box::new(Unknown)
        });
        asked
    }

    #[tokio::test]
    async fn a_server_in_a_folder_without_rights_is_refused_before_anything_is_fetched() {
        let root = tempfile::tempdir().unwrap();
        let mut tools = tools(root.path());
        let drive = crate::rights::testing::stand_in(root.path(), &mut tools.paths);
        let asked = counting(&mut tools);
        let dir = drive.join("brought");
        std::fs::write(dir.join("server.jar"), "").unwrap();
        let req = request(&dir, "server.jar");
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let _locked = crate::rights::testing::Locked::new(&drive);

        let told = import_from(&tools, req, tx, CancellationToken::new()).await;

        assert!(
            matches!(told, Err(Error::NoRights(crate::rights::Never::Server))),
            "{told:?}"
        );
        assert_eq!(rx.try_recv().ok(), None);
        assert_eq!(asked.load(std::sync::atomic::Ordering::Relaxed), 0);
        assert!(!dir.join(SERVER_FILE).exists());
        assert!(tools.store.ids().is_empty());
    }

    #[test]
    fn a_folder_without_rights_is_not_listed_again() {
        let root = tempfile::tempdir().unwrap();
        let mut paths = Paths::with_roots(&root.path().join("home"), &root.path().join("local"));
        let drive = crate::rights::testing::stand_in(root.path(), &mut paths);
        let store = Store::open(&paths).unwrap();
        let dir = drive.join("brought");
        let config = serde_json::json!({
            "schema": 1, "id": "a", "name": "a", "kind": "paper", "loader": null,
            "game": "26.4.1", "build": "1", "java": "auto", "java_major": 25,
            "memory_mb": 1024, "jvm_args": "", "launch": { "jar": { "file": "s.jar" } },
            "color": 0
        });
        std::fs::write(dir.join(SERVER_FILE), config.to_string()).unwrap();
        let (seen, _) = inspect(&paths, &store, &dir).unwrap();
        let _locked = crate::rights::testing::Locked::new(&drive);

        let told = store.relist(&dir, &seen);

        assert!(
            matches!(told, Err(Error::NoRights(crate::rights::Never::Server))),
            "{told:?}"
        );
        assert!(store.ids().is_empty());
    }
}
