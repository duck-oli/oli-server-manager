//! Where the user has the app keep Java and what it downloads, if not in its own
//! folder below the local app data.
//!
//! In the folder the user chose the app makes one of its own, and all that it ever
//! empties or removes there is that one. Its names are common ones, so a name alone
//! never makes a folder the app's: the identity it had when the app made it does. What
//! was chosen is in `places.json` beside the other records, which never move.
//!
//! A change is written down before anything is moved, so that a start after an end at
//! any instant finds the one folder that is whole.

use std::fs::File;
use std::io::{self, ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use windows_sys::Win32::Foundation::ERROR_UNTRUSTED_MOUNT_POINT;

use crate::backup::place::{find_backups, holds_backups};
use crate::exchange::{all_recorded, left_open};
use crate::files::handles::{
    Identity, Stamp, erase_all_but, hold, id_of, is_at, is_link, keeps_id_on_rename,
    locate_directory, move_new,
};
use crate::http::long_path;
use crate::install::private;
use crate::paths::{Paths, simplified};
use crate::rights::{self, Need, Never, Use};
use crate::run::Records;
use crate::store::{
    AppSettings, Listed, NewFolders, RUN_FILE, Relation, SETTINGS_FILE, Store, find_related,
    folder_key, holds_server, is_known, listed_in, log_kept, read_json, write_json,
};
use crate::update::EXE;
use crate::{Error, Result};

/// The app's own folder where the user has it keep Java.
pub const JAVA_FOLDER: &str = "java";
/// The one for lists, temporary files and builds.
pub const CACHE_FOLDER: &str = "cache";
/// What 0.1.0 named them. A choice that says no name is in one of these, and stays
/// there until the user has it moved.
const LONG_JAVA_FOLDER: &str = "oli-server-manager-java";
const LONG_CACHE_FOLDER: &str = "oli-server-manager-cache";
const FILE: &str = "places.json";
/// The folders the installer's one folder has the program and new servers in.
const PROGRAM_FOLDER: &str = "app";
const SERVERS_FOLDER: &str = "servers";
/// What the app writes beside its folders, see the manager's `notices`.
const NOTICES: &str = "THIRD-PARTY-NOTICES.txt";
/// How long what something holds is waited for. Virus scanners do that for a while.
const HELD_LIMIT: Duration = if cfg!(test) {
    Duration::from_millis(300)
} else {
    Duration::from_secs(5)
};
const HELD_POLL: Duration = Duration::from_millis(100);

/// What the user can have kept elsewhere.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Java,
    Cache,
}

/// A place that is compared with the others.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Spot {
    /// Where the exe is.
    Program,
    /// Where new servers are made.
    Servers,
    Java,
    Cache,
    /// The app's folder below the local app data.
    App,
    /// The folder of a listed server.
    Server,
    /// A folder that the backups of a server are kept in.
    Backups,
}

/// Why a place cannot be taken.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refused {
    /// It does not say from the drive on where it is.
    NotFull(Spot),
    /// A drive itself.
    Root(Spot),
    /// Its drive is not there.
    NoDrive(Spot),
    /// Nothing can be written there, or only by an administrator.
    Locked(Spot),
    /// The first is, or lies in, the second.
    Nested(Spot, Spot),
    /// There is something in the folder the app would make, and it has its own to
    /// bring.
    Taken(Spot),
    /// This server runs, and may be using what is to be moved or removed.
    Runs(String),
}

/// `places.json`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Chosen {
    /// The chosen parent and proof of the app's child. `None` uses local app data.
    #[serde(default)]
    java: Option<Choice>,
    #[serde(default)]
    cache: Option<Choice>,
    /// What is being moved.
    #[serde(default)]
    moving: Option<Moving>,
    /// Folders of ours that are used no more and are still to be removed.
    #[serde(default)]
    old: Vec<Owned>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Choice {
    parent: PathBuf,
    id: Identity,
    /// Of the app's folder in `parent`. `None` is the long one of 0.1.0.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    name: Option<String>,
}

impl Choice {
    fn folder(&self, kind: Kind) -> PathBuf {
        let name = self.name.as_deref().unwrap_or(long_name(kind));
        self.parent.join(name)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Owned {
    path: PathBuf,
    id: Identity,
}

impl Owned {
    fn read(path: &Path) -> Result<Self> {
        let (id, real) = locate_directory(path).map_err(io_error(path))?;
        if !same_name(&real, path) {
            return Err(Error::UnsafeFolder(path.to_path_buf()));
        }
        Ok(Self {
            path: path.to_path_buf(),
            id,
        })
    }

    fn verify(&self) -> Result<PathBuf> {
        let (id, real) = locate_directory(&self.path).map_err(io_error(&self.path))?;
        if id != self.id || !same_name(&real, &self.path) {
            return Err(Error::UnsafeFolder(self.path.clone()));
        }
        Ok(real)
    }

    fn pin(&self) -> Result<File> {
        let real = self.verify()?;
        let file = hold(&real)?;
        if id_of(&file).map_err(io_error(&real))? != self.id
            || !is_at(&file, &real).map_err(io_error(&real))?
        {
            return Err(Error::UnsafeFolder(self.path.clone()));
        }
        Ok(file)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Moving {
    what: Kind,
    to: Option<PathBuf>,
    /// Identity of the unit at the source, before trying a rename.
    source: Owned,
    /// Identity expected at the destination: the source for a rename, or a
    /// directory this move exclusively created for copying.
    target: Owned,
    /// For a chosen cache, the new wrapper that contains the unit.
    wrapper: Option<Owned>,
    leaves: Vec<Owned>,
    copy: bool,
}

impl Moving {
    fn root(&self) -> &Owned {
        self.wrapper.as_ref().unwrap_or(&self.target)
    }

    /// The folder of the app that is moved into, if it is in a chosen one.
    fn comes(&self) -> Option<&Path> {
        self.to.as_ref().map(|_| self.root().path.as_path())
    }

    /// Whether `folder` is one this move is about, on either side.
    fn has(&self, folder: &Owned) -> bool {
        [&self.source, &self.target, self.root()]
            .into_iter()
            .chain(&self.leaves)
            .any(|end| end.id == folder.id && same_name(&end.path, &folder.path))
    }

    fn finish(self, app: &Path, chosen: &mut Chosen) {
        let id = self.root().id;
        let short = name_of(self.what);
        let found = self.root().path.file_name();
        let name = found
            .is_some_and(|found| found.eq_ignore_ascii_case(short))
            .then(|| short.to_string());
        let choice = self.to.map(|parent| Choice { parent, id, name });
        chosen.set(self.what, choice);
        chosen.leave(app, self.leaves);
    }
}

impl Chosen {
    fn choice(&self, kind: Kind) -> Option<&Choice> {
        match kind {
            Kind::Java => self.java.as_ref(),
            Kind::Cache => self.cache.as_ref(),
        }
    }

    fn of(&self, kind: Kind) -> Option<&Path> {
        self.choice(kind).map(|choice| choice.parent.as_path())
    }

    /// The app's folder in the chosen one.
    fn folder(&self, kind: Kind) -> Option<PathBuf> {
        self.choice(kind).map(|choice| choice.folder(kind))
    }

    fn owned(&self, kind: Kind) -> Option<Owned> {
        self.choice(kind).map(|choice| Owned {
            path: choice.folder(kind),
            id: choice.id,
        })
    }

    fn set(&mut self, kind: Kind, to: Option<Choice>) {
        match kind {
            Kind::Java => self.java = to,
            Kind::Cache => self.cache = to,
        }
    }

    /// `None` if there is no such file. One that says what cannot be is damaged.
    fn read(app: &Path) -> Result<Chosen> {
        let file = file_of(app);
        let chosen: Chosen = match read_json(&file) {
            Ok(chosen) => chosen.unwrap_or_default(),
            Err(Error::Json { .. }) => return Err(Error::PlacesDamaged),
            Err(error) => return Err(error),
        };
        let valid_move = chosen.moving.as_ref().is_none_or(|moving| {
            let Moving {
                what,
                to,
                source,
                target,
                wrapper,
                leaves,
                copy,
            } = moving;
            let destination = moving.comes();
            let current = chosen.folder(*what);
            let current = current.as_deref();
            // Under one of the two names the app has ever used.
            let named = to.as_deref().is_none_or(|parent| {
                parent.is_absolute()
                    && destination.is_some_and(|comes| {
                        [folder(*what, parent), parent.join(long_name(*what))]
                            .iter()
                            .any(|own| same_name(own, comes))
                    })
            });
            named
                && same_name(&source.path, &unit(app, *what, current))
                && same_name(&target.path, &unit(app, *what, destination))
                && (*copy || source.id == target.id)
                && match (what, to, wrapper) {
                    (Kind::Cache, Some(_), Some(_)) => true,
                    (Kind::Cache, Some(_), None) | (_, _, Some(_)) => false,
                    _ => true,
                }
                && leaves.iter().all(|old| {
                    roots(app, *what, current)
                        .iter()
                        .any(|root| same_name(root, &old.path))
                })
        });
        let well_named = |kind| {
            chosen.choice(kind).is_none_or(|choice| {
                let name = choice.name.as_deref();
                name.is_none_or(|name| name == name_of(kind))
            })
        };
        if chosen
            .java
            .iter()
            .chain(&chosen.cache)
            .all(|choice| choice.parent.is_absolute())
            && [Kind::Java, Kind::Cache].into_iter().all(well_named)
            && chosen.old.iter().all(|old| is_ours(app, &old.path))
            && valid_move
        {
            Ok(chosen)
        } else {
            Err(Error::PlacesDamaged)
        }
    }

    fn write(&self, app: &Path) -> Result<()> {
        let file = file_of(app);
        if *self == Chosen::default() && !file.exists() {
            return Ok(());
        }
        let state = file.parent().unwrap_or(app);
        std::fs::create_dir_all(state).map_err(io_error(state))?;
        write_json(&file, self)
    }

    /// Notes folders that are to be removed, but none that is in use.
    fn leave(&mut self, app: &Path, folders: Vec<Owned>) {
        for folder in folders {
            if !self.old.contains(&folder) {
                self.old.push(folder);
            }
        }
        let used: Vec<PathBuf> = [Kind::Java, Kind::Cache]
            .into_iter()
            .flat_map(|kind| roots(app, kind, self.folder(kind).as_deref()))
            .collect();
        self.old
            .retain(|old| !used.iter().any(|used| same_name(used, &old.path)));
    }
}

/// Held while a folder is moved or removed and `places.json` is changed.
fn turn() -> MutexGuard<'static, ()> {
    static TURN: Mutex<()> = Mutex::new(());
    TURN.lock().unwrap_or_else(PoisonError::into_inner)
}

fn file_of(app: &Path) -> PathBuf {
    app.join("state").join(FILE)
}

fn io_error(path: &Path) -> impl Fn(io::Error) -> Error {
    let path = path.to_path_buf();
    move |source| match source.kind() {
        ErrorKind::StorageFull => Error::DiskFull { need: None },
        _ => Error::Io {
            path: path.clone(),
            source,
        },
    }
}

/// Whether two paths are written as one.
fn same_name(a: &Path, b: &Path) -> bool {
    folder_key(a) == folder_key(b)
}

/// The name of the app's own folder in one the user chose.
pub fn name_of(kind: Kind) -> &'static str {
    match kind {
        Kind::Java => JAVA_FOLDER,
        Kind::Cache => CACHE_FOLDER,
    }
}

fn long_name(kind: Kind) -> &'static str {
    match kind {
        Kind::Java => LONG_JAVA_FOLDER,
        Kind::Cache => LONG_CACHE_FOLDER,
    }
}

/// The app's own folder that is made in one the user chose.
fn folder(kind: Kind, parent: &Path) -> PathBuf {
    parent.join(name_of(kind))
}

/// What is moved: all of Java, and of the rest what was downloaded. `chosen` is the
/// app's folder in a chosen one.
fn unit(app: &Path, kind: Kind, chosen: Option<&Path>) -> PathBuf {
    match (kind, chosen) {
        (Kind::Java, None) => app.join("java"),
        (Kind::Java, Some(own)) => own.to_path_buf(),
        (Kind::Cache, None) => app.join("cache"),
        (Kind::Cache, Some(own)) => own.join("cache"),
    }
}

/// All folders that are the app's own for one kind.
fn roots(app: &Path, kind: Kind, chosen: Option<&Path>) -> Vec<PathBuf> {
    match (kind, chosen) {
        (_, Some(own)) => vec![own.to_path_buf()],
        (Kind::Java, None) => vec![app.join("java")],
        (Kind::Cache, None) => ["cache", "tmp", "buildtools"]
            .map(|name| app.join(name))
            .to_vec(),
    }
}

/// Whether a folder can be one the app made, by its name: nothing else is ever
/// removed, whatever a file says. A name is not enough for that: only a folder with
/// the identity that was noted is removed.
fn is_ours(app: &Path, path: &Path) -> bool {
    let named = |name: &str| {
        path.file_name()
            .is_some_and(|found| found.eq_ignore_ascii_case(name))
    };
    path.is_absolute()
        && ([
            JAVA_FOLDER,
            CACHE_FOLDER,
            LONG_JAVA_FOLDER,
            LONG_CACHE_FOLDER,
        ]
        .into_iter()
        .any(named)
            || (["tmp", "buildtools"].into_iter().any(named)
                && path.parent().is_some_and(|parent| same_name(parent, app))))
}

impl Paths {
    /// Where the cores are kept. It is in the cache, so it moves with that.
    pub fn cores(&self) -> PathBuf {
        self.cache.join("cores")
    }

    /// These paths with what the user chose.
    fn with(&self, chosen: &Chosen) -> Paths {
        let mut paths = self.clone();
        paths.java = unit(&self.app, Kind::Java, chosen.folder(Kind::Java).as_deref());
        paths.cache = unit(
            &self.app,
            Kind::Cache,
            chosen.folder(Kind::Cache).as_deref(),
        );
        let beside = |name: &str| paths.cache.with_file_name(name);
        (paths.tmp, paths.buildtools) = (beside("tmp"), beside("buildtools"));
        // Nor is a server to be put where something is still to come or to go. What
        // someone else has put where one of ours was is theirs.
        let mut own: Vec<PathBuf> = chosen
            .old
            .iter()
            .filter(|old| !matches!(old.verify(), Err(Error::UnsafeFolder(_))))
            .map(|old| old.path.clone())
            .collect();
        let moving = chosen.moving.as_ref();
        let moving = moving.map(|moving| (moving.what, moving.comes().map(Path::to_path_buf)));
        let used = [Kind::Java, Kind::Cache].map(|kind| (kind, chosen.folder(kind)));
        for (kind, folder) in used.into_iter().chain(moving) {
            own.extend(roots(&self.app, kind, folder.as_deref()));
        }
        for own in own {
            if !own.starts_with(&self.app) && !paths.own.contains(&own) {
                paths.own.push(own);
            }
        }
        paths.chosen = chosen.clone();
        paths
    }

    /// The folder the user chose for this. `None` is the app's own.
    pub fn chosen(&self, kind: Kind) -> Option<&Path> {
        self.chosen.of(kind)
    }

    /// Fails if a folder the user chose is not there, such as while its drive is
    /// away, or if other accounts can change it by now: programs are started from
    /// there. It is made only when it is chosen, so nothing else can be taken for it.
    /// Asked before anything is started or downloaded.
    pub fn present(&self) -> Result<()> {
        self.kind_present(Kind::Java)?;
        self.kind_present(Kind::Cache)
    }

    pub fn kind_present(&self, kind: Kind) -> Result<()> {
        let Some(own) = self.chosen.owned(kind) else {
            return Ok(());
        };
        match own.verify() {
            Ok(real) => private::check_ours(&real),
            Err(Error::Io { source, .. })
                if matches!(
                    source.kind(),
                    ErrorKind::NotFound | ErrorKind::NotADirectory
                ) =>
            {
                Err(Error::PlaceAway(kind))
            }
            Err(error) => Err(error),
        }
    }
}

/// `base`, as [`Paths::detect`] gives it, with what the user chose. Finishes or takes
/// back what an end of the app cut off. Makes no folder.
pub fn open(base: &Paths) -> Result<Paths> {
    let _turn = turn();
    Ok(base.with(&settled(&base.app)?))
}

/// What the file says once what was cut off is settled, written down if that
/// changed it.
fn settled(app: &Path) -> Result<Chosen> {
    let before = Chosen::read(app)?;
    let mut chosen = before.clone();
    settle(app, &mut chosen);
    if chosen != before {
        chosen.write(app)?;
    }
    Ok(chosen)
}

/// Decides which folder is the whole one of a move that was cut off.
fn settle(app: &Path, chosen: &mut Chosen) {
    let Some(moving) = chosen.moving.clone() else {
        return;
    };
    if moving.copy || moving.source.verify().is_ok() {
        chosen.moving = None;
        if moving.copy {
            chosen.leave(app, vec![moving.root().clone()]);
        } else if let Some(wrapper) = moving.wrapper
            && let Ok(real) = wrapper.verify()
        {
            // A failed rename never populated this wrapper. If something
            // else got there first, leave it alone.
            let _ = std::fs::remove_dir(real);
        }
    } else if moving.root().verify().is_ok() && moving.target.verify().is_ok() {
        chosen.moving = None;
        moving.finish(app, chosen);
    }
    // Neither is there: their drive may be away, and then it is seen next time.
}

/// Removes folders that are used no more, which a change left. Takes its time, and
/// what cannot be removed now stays for the next start.
pub fn clean(paths: &Paths) {
    let _turn = turn();
    if let Ok(chosen) = Chosen::read(&paths.app)
        && !chosen.old.is_empty()
    {
        sweep(&paths.app, chosen);
    }
}

fn sweep(app: &Path, mut chosen: Chosen) {
    chosen.old.retain(|old| {
        let left = erase(app, old).is_err();
        if left {
            tracing::warn!("a folder of the app that is used no more stays for now");
        }
        left
    });
    if chosen.write(app).is_err() {
        tracing::warn!("cannot update {FILE}");
    }
}

/// Removes a folder of the app with all in it, unless a server is there. A link in it
/// is removed and not followed, and nothing is reached through one below `app`.
fn erase(app: &Path, owned: &Owned) -> Result<()> {
    let path = &owned.path;
    if path.starts_with(app) && is_a_link(app) {
        return Err(Error::Link {
            name: String::new(),
        });
    }
    let start = Instant::now();
    loop {
        let real = match owned.verify() {
            Ok(found) => found,
            // Its drive has to be there to say so.
            Err(Error::Io { source, .. })
                if source.kind() == ErrorKind::NotFound
                    && (path.starts_with(app)
                        || path.parent().is_some_and(|parent| {
                            Owned::read(parent).is_ok_and(|above| above.id.0 == owned.id.0)
                        })) =>
            {
                return Ok(());
            }
            Err(error) => return Err(error),
        };
        if holds_server(&app.join("state"), &real)? {
            log_kept();
            return Err(Error::HoldsServer(path.to_path_buf()));
        }
        refuse_backups(&real, path)?;
        // By what is there now, as with the rest.
        let kept = match *path == app.join("state") {
            true => left_open(path)?,
            false => Vec::new(),
        };
        let stamp = Stamp {
            id: owned.id,
            file: None,
        };
        match erase_all_but(&real, stamp, &kept) {
            Err(Error::InUse { .. } | Error::Io { .. }) if start.elapsed() < HELD_LIMIT => {
                std::thread::sleep(HELD_POLL);
            }
            erased => return erased,
        }
    }
}

/// Fails if the backups of a server are in the folder of the app at `real`,
/// which is to go with all in it and is written `path`.
fn refuse_backups(real: &Path, path: &Path) -> Result<()> {
    if holds_backups(real)? {
        tracing::warn!("a folder of the app stays: the backups of a server are in it");
        return Err(Error::HoldsBackups(path.to_path_buf()));
    }
    Ok(())
}

/// Runs `then` with the paths as the folders of the app are chosen right now,
/// which is not what the app started with once one was changed. No folder of
/// the app is chosen, moved or removed meanwhile.
pub(crate) fn at_present<T>(paths: &Paths, then: impl FnOnce(&Paths) -> Result<T>) -> Result<T> {
    let _turn = turn();
    then(&paths.with(&Chosen::read(&paths.app)?))
}

fn is_a_link(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|found| is_link(&found))
}

/// Whether something is in the folder at `path`, or something else is there. What
/// cannot be looked at counts too.
fn has_content(path: &Path) -> bool {
    match std::fs::read_dir(path) {
        Ok(mut entries) => entries.next().is_some(),
        Err(error) => error.kind() != ErrorKind::NotFound,
    }
}

/// Whether the folder at `path` is not one of another program: it is not there,
/// is empty, holds the program, or holds a folder of the app's own already.
fn is_nobody_elses(path: &Path) -> bool {
    let own = [
        JAVA_FOLDER,
        CACHE_FOLDER,
        LONG_JAVA_FOLDER,
        LONG_CACHE_FOLDER,
    ];
    is_apps_folder(path) || own.iter().any(|name| path.join(name).is_dir())
}

/// Whether the folder at `one` is the app's as the one folder of the installer, or
/// can become it: it holds the program, or nothing but folders under the names the
/// app gives its own, as after a removal that left the worlds. A link is none of
/// them, and an `app` without the program in it is another program's.
fn is_apps_folder(one: &Path) -> bool {
    if one.join(PROGRAM_FOLDER).join(EXE).is_file() {
        return true;
    }
    let laid = [
        PROGRAM_FOLDER,
        SERVERS_FOLDER,
        JAVA_FOLDER,
        CACHE_FOLDER,
        LONG_JAVA_FOLDER,
        LONG_CACHE_FOLDER,
    ];
    let ours = |entry: std::fs::DirEntry| {
        let name = entry.file_name();
        laid.iter().any(|laid| name.eq_ignore_ascii_case(laid))
            && std::fs::symlink_metadata(entry.path())
                .is_ok_and(|found| found.is_dir() && !is_link(&found))
            && !(name.eq_ignore_ascii_case(PROGRAM_FOLDER) && has_content(&entry.path()))
    };
    match std::fs::read_dir(one) {
        Ok(mut entries) => entries.all(|entry| entry.is_ok_and(ours)),
        Err(error) => error.kind() == ErrorKind::NotFound,
    }
}

/// A pre-existing directory may be replaced only if it is empty. A second
/// process that wins creation of the new name never grants us ownership.
fn clear_empty(path: &Path, kind: Kind) -> Result<()> {
    match std::fs::symlink_metadata(path) {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(io_error(path)(error)),
        Ok(meta) if !meta.is_dir() || is_link(&meta) || has_content(path) => {
            return Err(Error::BadPlace(Refused::Taken(kind.into())));
        }
        Ok(_) => {}
    }
    Owned::read(path)?;
    std::fs::remove_dir(path).map_err(io_error(path))
}

fn new_root(path: &Path, private: bool) -> Result<Owned> {
    if private {
        private::make_new(path).map_err(io_error(path))?;
    } else {
        std::fs::create_dir(path).map_err(io_error(path))?;
    }
    let owned = Owned::read(path)?;
    if private {
        private::check_ours(path)?;
    }
    Ok(owned)
}

fn drop_old(app: &Path, chosen: &mut Chosen, path: &Path) -> Result<()> {
    if let Some(at) = chosen
        .old
        .iter()
        .position(|old| same_name(path, &old.path) && old.verify().is_ok())
    {
        erase(app, &chosen.old[at])?;
        chosen.old.remove(at);
    }
    Ok(())
}

/// Where a folder really is, as far as it is there. The app's own is `None`. `current`
/// is the app's folder in the chosen one.
fn resolve(
    paths: &Paths,
    kind: Kind,
    parent: &Path,
    current: Option<&Path>,
) -> Result<Option<PathBuf>> {
    let full = std::path::absolute(parent).map_err(io_error(parent))?;
    let real = full.ancestors().find_map(|there| {
        let real = simplified(std::fs::canonicalize(there).ok()?);
        let rest = full.strip_prefix(there).ok()?;
        Some(if rest.as_os_str().is_empty() {
            real
        } else {
            real.join(rest)
        })
    });
    let real = real.unwrap_or(full);
    let own = std::fs::canonicalize(&paths.app).map_or_else(|_| paths.app.clone(), simplified);
    let in_app = |path: &Path| same_name(path, &own) || same_name(path, &paths.app);
    // The user can mean a folder of the app by itself: the one in use, or the usual
    // one, which are there already. Any other folder of that name is the user's.
    let meant = match real.parent() {
        Some(above) if current.is_some_and(|current| same_name(&real, current)) => {
            above.to_path_buf()
        }
        Some(above) if in_app(above) && same_name(&real, &folder(kind, above)) => {
            above.to_path_buf()
        }
        _ => real,
    };
    Ok((!in_app(&meant)).then_some(meant))
}

/// Has the app keep `kind` in `parent` from its next start on, with what there is of
/// it. The one that runs must not use any of it any more. If this fails, all is where
/// it was. `parent` is one that [`check`] did not refuse.
pub fn change(paths: &Paths, kind: Kind, parent: &Path) -> Result<()> {
    let _turn = turn();
    let app = &paths.app;
    let mut chosen = settled(app)?;
    if let Some(moving) = &chosen.moving {
        return Err(Error::PlaceAway(moving.what));
    }
    let current = chosen.folder(kind);
    let to = resolve(paths, kind, parent, current.as_deref())?;
    let now = chosen.of(kind).map(Path::to_path_buf);
    let same = match (&now, &to) {
        (None, None) => true,
        (Some(now), Some(to)) => same_name(now, to),
        _ => false,
    };
    if same {
        let Some(owned) = chosen.owned(kind) else {
            return Ok(());
        };
        let parent = now.as_deref().unwrap_or(app);
        return match owned.verify() {
            Ok(real) => private::check_ours(&real),
            Err(Error::Io { source, .. })
                if source.kind() == ErrorKind::NotFound
                    && Owned::read(parent).is_ok_and(|above| above.id.0 == owned.id.0) =>
            {
                // It can have been removed by hand on the same volume.
                let _above = Owned::read(parent)?.pin()?;
                let made = new_root(&owned.path, true)?;
                let choice = chosen.choice(kind).cloned();
                chosen.set(kind, choice.map(|of| Choice { id: made.id, ..of }));
                chosen.write(app)
            }
            Err(error) => Err(error),
        };
    }
    if let Some(server) = running(paths)? {
        return Err(Error::BadPlace(Refused::Runs(server)));
    }
    // Before anything is moved or made.
    if let Some(to) = &to {
        rights::check(paths, to, kind.into())?;
    }
    let source_roots = roots(app, kind, current.as_deref());
    let leaves = chosen.owned(kind).map_or_else(
        || -> Result<Vec<Owned>> {
            let mut owned = Vec::new();
            for root in &source_roots {
                match Owned::read(root) {
                    Ok(root) => owned.push(root),
                    Err(Error::Io { source, .. }) if source.kind() == ErrorKind::NotFound => {}
                    Err(error) => return Err(error),
                }
            }
            Ok(owned)
        },
        |owned| Ok(vec![owned]),
    )?;
    for root in &leaves {
        if let Ok(real) = root.verify() {
            if holds_server(&app.join("state"), &real)? {
                log_kept();
                return Err(Error::HoldsServer(root.path.clone()));
            }
            refuse_backups(&real, &root.path)?;
        }
    }
    let comes_to = to.as_deref().map(|parent| folder(kind, parent));
    let comes = roots(app, kind, comes_to.as_deref());
    // As the backup folders are chosen now, which may be otherwise than when
    // this place was asked for: a plan is written while no folder is taken.
    let servers = Spots::present(paths).servers;
    for root in comes.iter().filter(|root| !root.starts_with(app)) {
        match find_backups(paths, &servers, root, |_| true) {
            None => {}
            Some(Relation::Within) => {
                return Err(Error::BadPlace(Refused::Nested(Spot::Backups, kind.into())));
            }
            Some(_) => return Err(Error::BadPlace(Refused::Nested(kind.into(), Spot::Backups))),
        }
    }
    // It cannot be moved into itself.
    let into = |_, relation| relation == Relation::Around;
    let leaving: Vec<&Path> = source_roots.iter().map(PathBuf::as_path).collect();
    if comes
        .iter()
        .any(|root| find_related(root, &leaving, usize::MAX, into).is_some())
    {
        return Err(Error::BadPlace(Refused::Nested(kind.into(), Spot::App)));
    }
    // Left there by an earlier change, and still the same folder.
    for root in &comes {
        drop_old(app, &mut chosen, root)?;
    }
    let from = unit(app, kind, current.as_deref());
    let source_root = leaves
        .iter()
        .find(|root| same_name(&root.path, &source_roots[0]));
    // Hold the old wrapper while inspecting or using the unit inside it.
    let wrapper = source_root.filter(|root| !same_name(&root.path, &from));
    let _source_wrapper = wrapper.and_then(|root| root.pin().ok());
    let available = source_root.is_some_and(|root| root.verify().is_ok())
        && (wrapper.is_none() || _source_wrapper.is_some());
    let source = if available && has_content(&from) {
        Some(
            if let Some(root) = source_root.filter(|root| same_name(&root.path, &from)) {
                root.clone()
            } else {
                Owned::read(&from)?
            },
        )
    } else {
        None
    };
    let destination = &comes[0];
    let above = destination.parent().unwrap_or(app);
    let mut parents = NewFolders::default();
    parents
        .make_chosen(paths, above, kind.into())
        .map_err(io_error(above))?;
    let _above = Owned::read(above)?.pin()?;
    clear_empty(destination, kind)?;
    if let Some(source) = source {
        let target = unit(app, kind, comes_to.as_deref());
        let wrapper = if kind == Kind::Cache && to.is_some() {
            Some(new_root(destination, true)?)
        } else {
            None
        };
        let moving = Moving {
            what: kind,
            to,
            target: Owned {
                path: target,
                id: source.id,
            },
            source,
            wrapper,
            leaves,
            copy: false,
        };
        bring(app, &mut chosen, moving)?;
    } else {
        let choice = match to {
            Some(parent) => {
                let root = new_root(destination, true)?;
                let name = destination.file_name().and_then(|name| name.to_str());
                Some(Choice {
                    parent,
                    id: root.id,
                    name: name.map(str::to_string),
                })
            }
            None => None,
        };
        chosen.set(kind, choice);
        chosen.leave(app, leaves);
        chosen.write(app)?;
    }
    parents.done();
    drop(_above);
    drop(_source_wrapper);
    sweep(app, chosen);
    Ok(())
}

/// Records the identity a completed rename would have before trying it. A
/// copy is made only inside directories created and recorded by this move.
fn bring(app: &Path, chosen: &mut Chosen, mut moving: Moving) -> Result<()> {
    let made = (|| {
        let _wrapper = moving.wrapper.as_ref().map(Owned::pin).transpose()?;
        let from = &moving.source;
        let above = from.path.parent().unwrap_or(app);
        let _source_parent = Owned::read(above)?.pin()?;
        let protected_java = moving.what == Kind::Java && moving.to.is_some();
        if keeps_id_on_rename(&from.path)
            && (!protected_java || private::check_ours(&from.path).is_ok())
        {
            chosen.moving = Some(moving.clone());
            chosen.write(app)?;
            if rename(from, &moving.target.path).is_ok() {
                return Ok(());
            }
        }
        let _source = from.pin()?;
        moving.target = new_root(&moving.target.path, protected_java)?;
        moving.copy = true;
        chosen.moving = Some(moving.clone());
        chosen.write(app)?;
        let _target = moving.target.pin()?;
        copy(&from.path, &moving.target.path)?;
        compare(&from.path, &moving.target.path)
    })();
    if let Err(error) = made {
        // If journaling itself failed, the in-memory proof still identifies
        // the directory made in this process.
        chosen.moving = Some(moving);
        settle(app, chosen);
        sweep(app, chosen.clone());
        return Err(error);
    }
    moving.root().verify()?;
    moving.target.verify()?;
    chosen.moving = None;
    moving.finish(app, chosen);
    chosen.write(app)
}

/// Renames a folder to where nothing is, waiting a while for whoever holds a file.
fn rename(from: &Owned, to: &Path) -> Result<()> {
    let to = long_path(to).map_err(io_error(to))?;
    let start = Instant::now();
    loop {
        match move_new(&from.verify()?, &to) {
            // Another drive says so at once.
            Err(Error::InUse { .. }) if start.elapsed() < HELD_LIMIT => {}
            Err(Error::Io { ref source, .. })
                if source.kind() == ErrorKind::PermissionDenied && start.elapsed() < HELD_LIMIT => {
            }
            moved => return moved,
        }
        std::thread::sleep(HELD_POLL);
    }
}

/// Copies a folder with all in it, and has the disk write it before this returns.
/// Links are left out: the app makes none.
fn copy(from: &Path, to: &Path) -> Result<()> {
    let from = long_path(from).map_err(io_error(from))?;
    let to = long_path(to).map_err(io_error(to))?;
    let mut left = vec![(from, to)];
    while let Some((from, to)) = left.pop() {
        match std::fs::create_dir(&to) {
            Err(error) if error.kind() != ErrorKind::AlreadyExists => {
                return Err(io_error(&to)(error));
            }
            _ => {}
        }
        for entry in std::fs::read_dir(&from).map_err(io_error(&from))? {
            let entry = entry.map_err(io_error(&from))?;
            let (source, target) = (entry.path(), to.join(entry.file_name()));
            let kind = entry.file_type().map_err(io_error(&source))?;
            if kind.is_dir() {
                left.push((source, target));
            } else if kind.is_file() {
                let mut read = File::open(&source).map_err(io_error(&source))?;
                let mut file = File::create_new(&target).map_err(io_error(&target))?;
                io::copy(&mut read, &mut file).map_err(io_error(&target))?;
                file.sync_all().map_err(io_error(&target))?;
            }
        }
    }
    Ok(())
}

/// Fails unless both folders hold the same, byte for byte.
fn compare(from: &Path, to: &Path) -> Result<()> {
    let from = long_path(from).map_err(io_error(from))?;
    let to = long_path(to).map_err(io_error(to))?;
    let differs = |path: &Path| Error::HashMismatch {
        file: path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned(),
    };
    let mut left = vec![(from, to)];
    while let Some((from, to)) = left.pop() {
        let mut found = 0;
        for entry in std::fs::read_dir(&from).map_err(io_error(&from))? {
            let entry = entry.map_err(io_error(&from))?;
            let (source, target) = (entry.path(), to.join(entry.file_name()));
            let kind = entry.file_type().map_err(io_error(&source))?;
            if kind.is_dir() {
                left.push((source, target));
            } else if !kind.is_file() {
                continue;
            } else if !same_bytes(&source, &target).map_err(io_error(&target))? {
                return Err(differs(&source));
            }
            found += 1;
        }
        let there = std::fs::read_dir(&to).map_err(io_error(&to))?.count();
        if there != found {
            return Err(differs(&from));
        }
    }
    Ok(())
}

fn same_bytes(a: &Path, b: &Path) -> io::Result<bool> {
    let (mut a, mut b) = (File::open(a)?, File::open(b)?);
    if a.metadata()?.len() != b.metadata()?.len() {
        return Ok(false);
    }
    let (mut one, mut other) = (vec![0; 1 << 16], vec![0; 1 << 16]);
    loop {
        let read = a.read(&mut one)?;
        if read == 0 {
            return Ok(true);
        }
        b.read_exact(&mut other[..read])?;
        if one[..read] != other[..read] {
            return Ok(false);
        }
    }
}

/// The name of a server that an earlier run of the app left running, or this one runs.
fn running(paths: &Paths) -> Result<Option<String>> {
    let alive = Records::new(paths.state.join(RUN_FILE)).alive_ids()?;
    let Some(id) = alive.into_iter().next() else {
        return Ok(None);
    };
    let name = listed_in(&paths.state)
        .unwrap_or_default()
        .into_iter()
        .find_map(|listed| match listed {
            Listed::Ok(server) if server.config.id == id => Some(server.config.name),
            Listed::Broken { id: of, dir, .. } if of == id => {
                Some(dir.file_name()?.to_string_lossy().into_owned())
            }
            _ => None,
        });
    Ok(Some(name.unwrap_or(id)))
}

impl From<Kind> for Use {
    fn from(kind: Kind) -> Use {
        match kind {
            Kind::Java => Use::Java,
            Kind::Cache => Use::Cache,
        }
    }
}

impl From<Kind> for Spot {
    fn from(kind: Kind) -> Spot {
        match kind {
            Kind::Java => Spot::Java,
            Kind::Cache => Spot::Cache,
        }
    }
}

/// The places the user chooses, each as the folder they see. Where Java or the cache
/// is the app's own folder, it is with the app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Spots {
    /// The folder of the exe, for the installer only.
    pub program: Option<PathBuf>,
    pub servers: PathBuf,
    pub java: PathBuf,
    pub cache: PathBuf,
}

impl Spots {
    /// Those in use now, or what a first start would use. What cannot be read counts as
    /// not chosen, so that the user can choose anew.
    pub fn present(base: &Paths) -> Spots {
        let chosen = Chosen::read(&base.app).unwrap_or_default();
        let settings: Option<AppSettings> =
            read_json(&base.state.join(SETTINGS_FILE)).ok().flatten();
        let servers = settings
            .map(|settings| settings.servers_dir)
            .filter(|dir| !dir.as_os_str().is_empty());
        let or_app = |kind| chosen.of(kind).unwrap_or(&base.app).to_path_buf();
        Spots {
            program: None,
            servers: servers.unwrap_or_else(|| base.servers.clone()),
            java: or_app(Kind::Java),
            cache: or_app(Kind::Cache),
        }
    }

    fn of(&self, kind: Kind) -> &Path {
        match kind {
            Kind::Java => &self.java,
            Kind::Cache => &self.cache,
        }
    }

    /// These, where an empty place stays as it is in `present`: what the installer
    /// hands over for an installation that is there.
    pub fn keeping(mut self, present: &Spots) -> Spots {
        for (place, now) in [
            (&mut self.servers, &present.servers),
            (&mut self.java, &present.java),
            (&mut self.cache, &present.cache),
        ] {
            if place.as_os_str().is_empty() {
                place.clone_from(now);
            }
        }
        self
    }
}

/// The places when the installer is given one folder: the program in `app`, new servers
/// in `servers`, and Java and the cache in folders beside those. A drive is given a
/// folder called `name`, so that nothing lies about on it.
pub fn in_one_folder(folder: &Path, name: &str) -> Result<Spots> {
    let not_full = || Error::BadPlace(Refused::NotFull(Spot::Program));
    if !folder.is_absolute() {
        return Err(not_full());
    }
    let mut one = std::path::absolute(folder).map_err(|_| not_full())?;
    if one.parent().is_none() {
        one.push(name);
    }
    // Without a slash at the end.
    let one: PathBuf = one.components().collect();
    Ok(Spots {
        program: Some(one.join(PROGRAM_FOLDER)),
        servers: one.join(SERVERS_FOLDER),
        java: one.clone(),
        cache: one,
    })
}

/// Fails if the places in `wanted` cannot be taken: `BadPlace` says why, and
/// `NeedsRights` or `NoRights` that it takes an administrator to write where a
/// place is to go. Only what differs from `present` is looked at, so that what the
/// user has is never refused.
///
/// The one folder of the installer is the one the program's folder is in. Where it
/// lies right among the programs or right below a drive, the places in it are taken
/// as Java and the cache are, and it is the folder an administrator can give. A new
/// or empty one among the programs takes that also where this process has
/// administrator rights itself, see `rights::check_elevated`.
pub fn check(base: &Paths, present: &Spots, wanted: &Spots) -> Result<()> {
    let refuse = |why| Err(Error::BadPlace(why));
    // Each with the folder that is really used, and whether it is another one.
    let mut spots: Vec<(Spot, PathBuf, bool)> = Vec::new();
    if let Some(program) = &wanted.program {
        let other = present
            .program
            .as_ref()
            .is_none_or(|now| !same_name(now, program));
        // Whatever is there: a drive is never emptied, but it is no folder of ours.
        if program.is_absolute() && program.parent().is_none() {
            return refuse(Refused::Root(Spot::Program));
        }
        spots.push((Spot::Program, program.clone(), other));
    }
    spots.push((
        Spot::Servers,
        wanted.servers.clone(),
        !same_name(&present.servers, &wanted.servers),
    ));
    let chosen = Chosen::read(&base.app).unwrap_or_default();
    let mut moved = Vec::new();
    for kind in [Kind::Java, Kind::Cache] {
        let parent = wanted.of(kind);
        let other = !same_name(present.of(kind), parent);
        if !parent.is_absolute() {
            return refuse(Refused::NotFull(kind.into()));
        }
        let current = chosen.folder(kind);
        if let Some(to) = resolve(base, kind, parent, current.as_deref())? {
            // The one in use keeps the name it has.
            let kept = chosen.of(kind).is_some_and(|now| same_name(now, &to));
            let root = current.filter(|_| kept);
            let root = root.unwrap_or_else(|| folder(kind, &to));
            spots.push((kind.into(), root, other));
        }
        if other {
            moved.push(kind);
        }
    }

    // The one folder of the installer.
    let one = wanted.program.as_deref().and_then(Path::parent);
    let is_one = |folder: &Path| one.is_some_and(|one| same_name(one, folder));
    // As the installer wrote it, however a place in it was resolved since.
    let one_if = |named: &Path| one.filter(|one| same_name(one, named));
    // Where a place is to go and Windows denies it.
    let mut denied = Vec::new();
    for (spot, path, _) in spots.iter().filter(|(.., other)| *other) {
        if !path.is_absolute() {
            return refuse(Refused::NotFull(*spot));
        }
        // For Java and the cache the app makes a folder of its own in the one the
        // user chose, which is the one an administrator can give. So it is for the
        // program and the servers in the one folder of the installer.
        let given = match spot {
            Spot::Java => path
                .parent()
                .map(|parent| (one_if(&wanted.java).unwrap_or(parent), Use::Java)),
            Spot::Cache => path
                .parent()
                .map(|parent| (one_if(&wanted.cache).unwrap_or(parent), Use::Cache)),
            Spot::Program | Spot::Servers => path
                .parent()
                .filter(|parent| is_one(parent))
                .map(|parent| (parent, Use::Program)),
            _ => None,
        };
        let locked: Vec<&Path> = base.protected.locked.iter().map(PathBuf::as_path).collect();
        let inside = |_, relation| relation != Relation::Within;
        // Among the programs a folder can be given, and one that is nobody
        // else's taken. One that cannot be written to is for the question of
        // rights below.
        if find_related(path, &locked, usize::MAX, inside).is_some()
            && !given.is_some_and(|(parent, what)| {
                let ours = match what {
                    // Only right among the programs, and only the app's own.
                    Use::Program => {
                        rights::is_right_among_programs(base, parent)
                            && (is_apps_folder(parent) || rights::is_denied(parent, what))
                    }
                    _ => is_nobody_elses(parent) || rights::is_denied(parent, what),
                };
                rights::is_among_programs(base, parent) && ours
            })
        {
            // Of a one folder that is never given, the words of that say better why.
            // Asked without trying anything in a folder of Windows.
            if let Some((parent, _)) = given
                && is_one(parent)
            {
                match rights::need(base, parent, Use::Program) {
                    Need::Never(why) => return Err(Error::NoRights(why)),
                    // What could be given is a folder on the way to it: it lies
                    // deeper among the programs than what is given.
                    Need::Rights => return Err(Error::NoRights(Never::Deeper)),
                    Need::Nothing => {}
                }
            }
            return refuse(Refused::Locked(*spot));
        }
        match path.ancestors().find(|folder| folder.exists()) {
            None => return refuse(Refused::NoDrive(*spot)),
            Some(there) if !can_write(there) => {
                let Some((parent, what)) = given else {
                    return refuse(Refused::Locked(*spot));
                };
                match rights::try_folder(there) {
                    // The top of a drive takes folders from a user, and no files.
                    Ok(()) if rights::is_drive(base, there) && !same_name(there, parent) => {}
                    Err(error) if error.kind() == ErrorKind::PermissionDenied => {
                        denied.push((*spot, parent.to_path_buf(), what));
                    }
                    _ => return refuse(Refused::Locked(*spot)),
                }
            }
            Some(_) => {}
        }
        // The app would go to the Recycle Bin with the server.
        let listed = listed_in(&base.state)?;
        let servers: Vec<&Path> = listed.iter().map(Listed::dir).collect();
        if find_related(path, &servers, 1, inside).is_some() {
            return refuse(Refused::Nested(*spot, Spot::Server));
        }
        // What the app keeps for itself is moved and removed as a whole, and a
        // server made in a backup folder keeps its backups from being used. The
        // folder of the servers may hold backups: there they are at first.
        let counts = |relation| *spot != Spot::Servers || relation != Relation::Within;
        match find_backups(base, &present.servers, path, counts) {
            None => {}
            Some(Relation::Within) => return refuse(Refused::Nested(Spot::Backups, *spot)),
            Some(_) => return refuse(Refused::Nested(*spot, Spot::Backups)),
        }
    }

    spots.push((Spot::App, base.app.clone(), false));
    for (at, (one, path, new)) in spots.iter().enumerate() {
        for (other, beside, newer) in &spots[at + 1..] {
            if !(*new || *newer) {
                continue;
            }
            let how = find_related(path, &[beside.as_path()], usize::MAX, |_, _| true);
            match how.map(|(_, relation)| relation) {
                None => {}
                Some(Relation::Within) => return refuse(Refused::Nested(*other, *one)),
                Some(_) => return refuse(Refused::Nested(*one, *other)),
            }
        }
    }

    if !moved.is_empty()
        && let Some(server) = running(base)?
    {
        return refuse(Refused::Runs(server));
    }
    for kind in moved {
        let current = chosen.folder(kind);
        let to = resolve(base, kind, wanted.of(kind), current.as_deref())?;
        let same = |to: &PathBuf| chosen.of(kind).is_some_and(|now| same_name(now, to));
        let Some(root) = to.filter(|to| !same(to)).map(|to| folder(kind, &to)) else {
            continue;
        };
        let to_go = chosen
            .old
            .iter()
            .any(|old| same_name(&old.path, &root) && old.verify().is_ok());
        if !to_go && has_content(&root) {
            return refuse(Refused::Taken(kind.into()));
        }
        if !to_go && std::fs::symlink_metadata(&root).is_ok() {
            Owned::read(&root)?;
        }
    }
    // Last, so that Windows is not asked about a folder that is refused anyway.
    // The installer has it asked about its one folder alone: what another takes
    // rights for is refused, before anyone is asked anything.
    if one.is_some()
        && let Some((spot, folder, what)) = denied.iter().find(|(_, folder, _)| !is_one(folder))
    {
        if let Err(never @ Error::NoRights(_)) = rights::check(base, folder, *what) {
            return Err(never);
        }
        return refuse(Refused::Locked(*spot));
    }
    if let Some((spot, folder, what)) = denied.first() {
        rights::check(base, folder, *what)?;
        // Not a matter of rights, such as on a share.
        return refuse(Refused::Locked(*spot));
    }
    if let Some(program) = wanted.program.as_deref().filter(|path| path.is_absolute()) {
        check_program_ours(base, program)?;
    }
    match one {
        Some(one) => rights::check_elevated(base, one),
        None => Ok(()),
    }
}

/// Takes the places the user chose in the installer, with what is in those of before.
/// One that is empty stays as it is. The app must not run.
///
/// `before` is the program's folder of the installation that is there, which is not
/// refused for where it is. Without one all is checked as [`check`] does for the
/// page of the installer: setup without windows shows none.
pub fn take(base: &Paths, before: Option<&Path>, wanted: &Spots) -> Result<()> {
    take_with(base, before, wanted, || {})
}

/// `settled` runs once what was cut off has been settled, so that a test can bring a
/// drive back then.
fn take_with(
    base: &Paths,
    before: Option<&Path>,
    wanted: &Spots,
    settled: impl FnOnce(),
) -> Result<()> {
    // A move that was cut off is settled before anything is compared with what is
    // there: where that fails, no wish is taken. A damaged file has nothing to
    // settle, and is put aside below.
    let still_open = match open(base) {
        Err(Error::PlacesDamaged) => None,
        done => done?.chosen.moving.map(|moving| moving.what),
    };
    settled();
    let named = [&wanted.servers, &wanted.java, &wanted.cache]
        .iter()
        .any(|place| !place.as_os_str().is_empty());
    // A move that is still open says neither where its folder is nor where it will be.
    if let Some(what) = still_open
        && named
    {
        return Err(Error::PlaceAway(what));
    }
    let mut present = Spots::present(base);
    let given = wanted;
    let wanted = &wanted.clone().keeping(&present);
    // Not the one that is to come: it would pass for the one that is there.
    present.program = before.map(Path::to_path_buf);
    check(base, &present, wanted)?;
    let mut made = NewFolders::default();
    if let Some(program) = wanted.program.as_deref().filter(|path| path.is_absolute()) {
        make_program(base, program, &mut made)?;
    }
    if matches!(Chosen::read(&base.app), Err(Error::PlacesDamaged)) {
        // What was chosen here counts, and the other one is kept to be looked at.
        let file = file_of(&base.app);
        let aside = (1..)
            .map(|n| file.with_extension(format!("damaged-{n}.json")))
            .find(|aside| !aside.exists())
            .unwrap_or_default();
        std::fs::rename(&file, aside).map_err(io_error(&file))?;
    }
    for kind in [Kind::Java, Kind::Cache] {
        // One that is left is never handed to `change`: what settles only now would
        // be taken back, to the place it was seen in before.
        if given.of(kind).as_os_str().is_empty() {
            continue;
        }
        let parent = wanted.of(kind);
        let same = same_name(present.of(kind), parent);
        if same {
            make_parent_again(base, kind);
        }
        match change(base, kind, parent) {
            // A drive that is away now is no reason not to install.
            Err(_) if same => tracing::warn!("a folder the user chose is not there now"),
            done => done?,
        }
    }
    if !same_name(&present.servers, &wanted.servers) {
        let store = Store::open(base)?;
        let mut settings = store.settings();
        settings.servers_dir.clone_from(&wanted.servers);
        store.save_settings(&settings)?;
    }
    made.done();
    Ok(())
}

/// Makes the folder of the program before the program is laid into it: other accounts
/// of the PC could change it otherwise. The one folder it is in holds the servers
/// too, and has the rights of one for them.
fn make_program(base: &Paths, program: &Path, made: &mut NewFolders) -> Result<()> {
    let locked = |_| Error::BadPlace(Refused::Locked(Spot::Program));
    // One that is there and empty can be another account's, who knew the name. A link
    // goes, and not what it leads to.
    if program.is_dir() && !has_content(program) {
        std::fs::remove_dir(program).map_err(locked)?;
    }
    if let Some(one) = program.parent() {
        made.make_chosen(base, one, Use::Servers)
            .map_err(io_error(one))?;
    }
    made.make_chosen(base, program, Use::Program)
        .map_err(io_error(program))?;
    // Also one that was put there in this moment.
    check_program_ours(base, program)
}

/// Fails if another account made the folder of the program or the one folder it is in,
/// and the program is not there yet: who made a folder can change it at any time.
fn check_program_ours(base: &Paths, program: &Path) -> Result<()> {
    let theirs = |folder: &Path| rights::is_of_another(base, folder);
    if !program.join(EXE).is_file() && (theirs(program) || program.parent().is_some_and(theirs)) {
        return Err(Error::BadPlace(Refused::Locked(Spot::Program)));
    }
    Ok(())
}

/// A chosen folder that was empty after a removal goes with it, such as the one folder
/// of the installer. It is made again, but only on the drive the app's folder was on:
/// the drive can be away, and another can have its letter.
fn make_parent_again(base: &Paths, kind: Kind) {
    let Ok(chosen) = Chosen::read(&base.app) else {
        return;
    };
    let Some(choice) = chosen.choice(kind) else {
        return;
    };
    if choice.parent.exists() {
        return;
    }
    let there = choice.parent.ancestors().find(|there| there.exists());
    if there.is_some_and(|there| Owned::read(there).is_ok_and(|there| there.id.0 == choice.id.0)) {
        let mut made = NewFolders::default();
        match made.make_chosen(base, &choice.parent, kind.into()) {
            Ok(()) => made.done(),
            Err(_) => tracing::warn!("cannot make a folder the user chose again"),
        }
    }
}

/// What the user has removed with the app.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Removal {
    /// Java and what else was downloaded.
    pub downloads: bool,
    /// The settings, the list of servers and the logs.
    pub records: bool,
}

/// A single removal plan, checked while the server list is still available.
struct RemovalTarget {
    path: PathBuf,
    /// The recorded identity for a chosen root, or a snapshot of an existing
    /// directory in the app's fixed local app-data namespace.
    owned: Option<Owned>,
}

impl RemovalTarget {
    fn local(path: PathBuf) -> Self {
        let owned = Owned::read(&path).ok();
        Self { path, owned }
    }
}

/// What is to go, and whether a download is left out for not being found.
fn to_remove(base: &Paths, what: Removal) -> Result<(Vec<RemovalTarget>, bool)> {
    let app = &base.app;
    let mut folders = Vec::new();
    let mut owned = Vec::new();
    let mut lost = false;
    if what.downloads {
        let chosen = Chosen::read(app)?;
        for kind in [Kind::Java, Kind::Cache] {
            folders.extend(roots(app, kind, None));
            owned.extend(chosen.owned(kind));
        }
        if let Some(moving) = &chosen.moving {
            let there = moving.copy || moving.target.verify().is_ok();
            if there {
                owned.push(moving.root().clone());
            }
            // Of a move that was cut off neither end is found: where that download
            // is now is not known.
            lost = !there && moving.source.verify().is_err();
            // The chosen folder is one of them. Twice in the plan, it would be left the
            // first time and taken the second.
            for leaf in &moving.leaves {
                if !owned.contains(leaf) {
                    owned.push(leaf.clone());
                }
            }
        }
        owned.extend(chosen.old);
        folders.push(app.join("agent"));
        if let Some(shared) = &base.shared
            && private::check_ours(shared).is_ok()
            && let Ok(buildtools) = Owned::read(&shared.join("buildtools"))
            && private::check_ours(&buildtools.path).is_ok()
        {
            owned.push(buildtools);
        }
    }
    // A default being tracked by the journal must use the recorded
    // identity too. Otherwise the local app-data namespace is fixed.
    folders.retain(|path| !owned.iter().any(|root| same_name(path, &root.path)));
    let mut plan: Vec<_> = folders.into_iter().map(RemovalTarget::local).collect();
    plan.extend(owned.into_iter().map(|root| RemovalTarget {
        path: root.path.clone(),
        owned: Some(root),
    }));
    if what.records {
        // The state last: it says where the rest is and which servers there are.
        plan.push(RemovalTarget::local(app.join("logs")));
        plan.push(RemovalTarget::local(app.join("state")));
    }
    Ok((plan, lost))
}

/// Fails if something of `what` must not be removed now: a server runs, or is in it,
/// or the records are to go while a restore is unfinished.
pub fn check_removal(base: &Paths, what: Removal) -> Result<()> {
    check_removal_plan(base, &to_remove(base, what)?.0)
}

fn check_removal_plan(base: &Paths, folders: &[RemovalTarget]) -> Result<()> {
    if folders.is_empty() {
        return Ok(());
    }
    if let Some(server) = running(base)? {
        return Err(Error::BadPlace(Refused::Runs(server)));
    }
    // What a restore that was cut off has put aside is found again only by its
    // record, which is in the state: that stays until the app has finished it.
    let state = base.app.join("state");
    // A list of them that cannot be made to the last may lack one: no less.
    if folders.iter().any(|target| target.path == state) {
        let recorded = all_recorded(&state).map_err(|error| {
            tracing::warn!(kind = error.kind(), "cannot list what is being put back");
            Error::RestoreUnfinished(String::new())
        })?;
        // That of a server that is neither listed nor there is left lying, for when
        // it comes back: see `remove`.
        for id in recorded {
            if is_known(base, &id).unwrap_or(true) {
                return Err(Error::RestoreUnfinished(id));
            }
        }
    }
    for target in folders {
        if target
            .owned
            .as_ref()
            .is_some_and(|owned| owned.verify().is_ok())
        {
            if holds_server(&base.state, &target.path)? {
                return Err(Error::HoldsServer(target.path.clone()));
            }
            refuse_backups(&target.path, &target.path)?;
        }
    }
    Ok(())
}

/// Removes the app's own folders, no server and nothing it did not make. `false` if
/// something of it is left, such as on a drive that is away. The app must not run.
///
/// Where an exchange is open in the folder of a server that is neither listed nor
/// there, what tells how to take it back stays with what waits for its contents,
/// and that counts as removed: once the server is added again it is whole by that.
pub fn remove(base: &Paths, what: Removal) -> Result<bool> {
    remove_with(base, what, || {}, |_| {})
}

/// `planned` runs once what is to go has been decided, so that a test can bring a
/// drive back then. `settled_for` runs with each folder between the settling and its
/// removal, for the same.
fn remove_with(
    base: &Paths,
    what: Removal,
    planned: impl FnOnce(),
    mut settled_for: impl FnMut(&Path),
) -> Result<bool> {
    let _turn = turn();
    let app = &base.app;
    let mut moving = if what.downloads {
        Chosen::read(app)?.moving
    } else {
        None
    };
    let (plan, lost) = to_remove(base, what)?;
    planned();
    check_removal_plan(base, &plan)?;
    let (logs, state) = (app.join("logs"), app.join("state"));
    let (mut whole, mut downloads_gone) = (!lost, !lost);
    // One by one: what holds one of them does not keep the others.
    for target in plan {
        // The state says which folders are the app's: it stays while a download does.
        if !downloads_gone && target.path == state {
            continue;
        }
        // Once both ends of a move are gone, nothing could tell where it was, and no
        // installation would go through: they stay until the move is settled and that
        // is written down. What cannot be written now keeps nothing else.
        if moving.is_some()
            && let Ok(chosen) = settled(app)
        {
            moving = chosen.moving;
        }
        settled_for(&target.path);
        let record = target.path == logs || target.path == state;
        let gone = match target.owned {
            Some(owned) => {
                !moving.as_ref().is_some_and(|open| open.has(&owned)) && erase(app, &owned).is_ok()
            }
            None => std::fs::symlink_metadata(target.path)
                .is_err_and(|error| error.kind() == ErrorKind::NotFound),
        };
        whole &= gone;
        downloads_gone &= gone || record;
    }
    if what.records && !is_a_link(app) {
        let gone = std::fs::remove_file(app.join(NOTICES));
        whole &= !gone.is_err_and(|error| error.kind() != ErrorKind::NotFound);
        // Only an empty one goes: what else is in it is not ours.
        let _ = std::fs::remove_dir(app);
    }
    Ok(whole)
}

/// The resolved identity of a program directory, including through an alias.
/// Setup uses it to recognize a reinstall and guard old-location cleanup.
pub fn program_identity(path: &Path) -> Result<(u32, u64, u64)> {
    let real = match std::fs::canonicalize(path) {
        Ok(real) => real,
        Err(error) if error.raw_os_error() == Some(ERROR_UNTRUSTED_MOUNT_POINT as i32) => {
            // Inno's RedirectionGuard prevents traversing an untrusted
            // junction. Inspect its target without following the junction.
            // Setup can then choose the already registered physical path.
            program_link_target(path)?
        }
        Err(error) => return Err(io_error(path)(error)),
    };
    let (id, _) = locate_directory(&real).map_err(io_error(path))?;
    Ok(id)
}

fn program_link_target(path: &Path) -> Result<PathBuf> {
    let mut path = std::path::absolute(path).map_err(io_error(path))?;
    // Walk from the drive so an intermediate junction is always examined at
    // its own name before trying to open anything under it.
    for _ in 0..32 {
        let ancestors: Vec<_> = path
            .ancestors()
            .filter(|dir| dir.parent().is_some())
            .collect();
        let link = ancestors
            .into_iter()
            .rev()
            .find_map(|dir| std::fs::read_link(dir).ok().map(|target| (dir, target)));
        let Some((link, target)) = link else {
            return std::fs::canonicalize(&path).map_err(io_error(&path));
        };
        let target = if target.is_absolute() {
            target
        } else {
            link.parent().unwrap_or(link).join(target)
        };
        let tail = path
            .strip_prefix(link)
            .map_err(|_| Error::UnsafeFolder(path.clone()))?;
        path = std::path::absolute(target.join(tail)).map_err(io_error(link))?;
    }
    Err(Error::UnsafeFolder(path))
}

/// Whether files can be made in `folder`.
pub fn can_write(folder: &Path) -> bool {
    try_write(folder).is_ok()
}

/// Makes a file that Windows removes as soon as it is closed.
pub(crate) fn try_write(folder: &Path) -> io::Result<()> {
    use std::os::windows::fs::OpenOptionsExt as _;
    // GENERIC_WRITE and DELETE, and FILE_FLAG_DELETE_ON_CLOSE.
    const ACCESS: u32 = 0x4000_0000 | 0x0001_0000;
    const DELETE_ON_CLOSE: u32 = 0x0400_0000;
    static TRIED: AtomicU64 = AtomicU64::new(0);
    let number = TRIED.fetch_add(1, Ordering::Relaxed);
    let name = format!(".mcsm-write-test-{}-{number}", std::process::id());
    std::fs::OpenOptions::new()
        .create_new(true)
        .access_mode(ACCESS)
        .custom_flags(DELETE_ON_CLOSE)
        .open(folder.join(name))?;
    Ok(())
}

#[cfg(test)]
mod tests;
