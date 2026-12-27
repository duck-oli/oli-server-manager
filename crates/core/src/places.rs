//! Where the user has the app keep Java and what it downloads, if not in its own
//! folder below the local app data.
//!
//! In the folder the user chose the app makes one of its own, with a name no one else
//! uses, and all that it ever empties or removes there is that one. What was chosen is
//! in `places.json` beside the other records, which never move.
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

use crate::files::handles::{Stamp, erase_resolved, is_link, locate, move_new};
use crate::http::long_path;
use crate::install::private;
use crate::paths::{Paths, simplified};
use crate::run::Records;
use crate::store::{
    AppSettings, Listed, NewFolders, RUN_FILE, Relation, SETTINGS_FILE, Store, find_related,
    folder_key, holds_server, listed_in, log_kept, read_json, write_json,
};
use crate::{Error, Result};

/// The app's own folder where the user has it keep Java.
pub const JAVA_FOLDER: &str = "oli-server-manager-java";
/// The one for lists, temporary files and builds.
pub const CACHE_FOLDER: &str = "oli-server-manager-cache";
const FILE: &str = "places.json";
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
    /// The folders the user chose, resolved. `None` is the app's own.
    #[serde(default)]
    java: Option<PathBuf>,
    #[serde(default)]
    cache: Option<PathBuf>,
    /// What is being moved.
    #[serde(default)]
    moving: Option<Moving>,
    /// Folders of ours that are used no more and are still to be removed.
    #[serde(default)]
    old: Vec<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Moving {
    what: Kind,
    to: Option<PathBuf>,
    /// It is copied: until that is over the one it comes from is the whole one.
    /// Otherwise it is renamed, and is where it is found.
    copy: bool,
}

impl Chosen {
    fn of(&self, kind: Kind) -> Option<&Path> {
        match kind {
            Kind::Java => self.java.as_deref(),
            Kind::Cache => self.cache.as_deref(),
        }
    }

    fn set(&mut self, kind: Kind, to: Option<PathBuf>) {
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
        let moving = chosen.moving.iter().filter_map(|moving| moving.to.as_ref());
        let mut parents = chosen.java.iter().chain(&chosen.cache).chain(moving);
        if parents.all(|parent| parent.is_absolute())
            && chosen.old.iter().all(|old| is_ours(app, old))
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
    fn leave(&mut self, app: &Path, folders: Vec<PathBuf>) {
        for folder in folders {
            if std::fs::symlink_metadata(&folder).is_ok() && !self.old.contains(&folder) {
                self.old.push(folder);
            }
        }
        let used: Vec<PathBuf> = [Kind::Java, Kind::Cache]
            .into_iter()
            .flat_map(|kind| roots(app, kind, self.of(kind)))
            .collect();
        self.old
            .retain(|old| !used.iter().any(|used| same_name(used, old)));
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

/// The app's own folder in one the user chose.
fn folder(kind: Kind, parent: &Path) -> PathBuf {
    parent.join(match kind {
        Kind::Java => JAVA_FOLDER,
        Kind::Cache => CACHE_FOLDER,
    })
}

/// What is moved: all of Java, and of the rest what was downloaded.
fn unit(app: &Path, kind: Kind, parent: Option<&Path>) -> PathBuf {
    match (kind, parent) {
        (Kind::Java, None) => app.join("java"),
        (Kind::Java, Some(parent)) => folder(kind, parent),
        (Kind::Cache, None) => app.join("cache"),
        (Kind::Cache, Some(parent)) => folder(kind, parent).join("cache"),
    }
}

/// All folders that are the app's own for one kind.
fn roots(app: &Path, kind: Kind, parent: Option<&Path>) -> Vec<PathBuf> {
    match (kind, parent) {
        (_, Some(parent)) => vec![folder(kind, parent)],
        (Kind::Java, None) => vec![app.join("java")],
        (Kind::Cache, None) => ["cache", "tmp", "buildtools"]
            .map(|name| app.join(name))
            .to_vec(),
    }
}

/// Whether a folder is one the app makes, by its name: nothing else is ever removed,
/// whatever a file says.
fn is_ours(app: &Path, path: &Path) -> bool {
    let named = |name: &str| {
        path.file_name()
            .is_some_and(|found| found.eq_ignore_ascii_case(name))
    };
    path.is_absolute()
        && (named(JAVA_FOLDER)
            || named(CACHE_FOLDER)
            || (["java", "cache", "tmp", "buildtools"]
                .into_iter()
                .any(named)
                && path.parent().is_some_and(|parent| same_name(parent, app))))
}

impl Paths {
    /// These paths with what the user chose.
    fn with(&self, chosen: &Chosen) -> Paths {
        let mut paths = self.clone();
        paths.java = unit(&self.app, Kind::Java, chosen.of(Kind::Java));
        paths.cache = unit(&self.app, Kind::Cache, chosen.of(Kind::Cache));
        let beside = |name: &str| paths.cache.with_file_name(name);
        (paths.tmp, paths.buildtools) = (beside("tmp"), beside("buildtools"));
        // Nor is a server to be put where something is still to come or to go.
        let mut own: Vec<PathBuf> = chosen.old.clone();
        let moving = chosen.moving.as_ref();
        let moving = moving.map(|moving| (moving.what, moving.to.as_deref()));
        let used = [Kind::Java, Kind::Cache].map(|kind| (kind, chosen.of(kind)));
        for (kind, parent) in used.into_iter().chain(moving) {
            own.extend(roots(&self.app, kind, parent));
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
        let Some(parent) = self.chosen.of(kind) else {
            return Ok(());
        };
        let own = folder(kind, parent);
        match std::fs::symlink_metadata(&own) {
            Ok(found) if found.is_dir() && !is_link(&found) => private::check_ours(&own),
            _ => Err(Error::PlaceAway(kind)),
        }
    }
}

/// `base`, as [`Paths::detect`] gives it, with what the user chose. Finishes or takes
/// back what an end of the app cut off. Makes no folder.
pub fn open(base: &Paths) -> Result<Paths> {
    let _turn = turn();
    let before = Chosen::read(&base.app)?;
    let mut chosen = before.clone();
    settle(&base.app, &mut chosen);
    if chosen != before {
        chosen.write(&base.app)?;
    }
    Ok(base.with(&chosen))
}

/// Decides which folder is the whole one of a move that was cut off.
fn settle(app: &Path, chosen: &mut Chosen) {
    let Some(Moving { what, to, copy }) = chosen.moving.clone() else {
        return;
    };
    let there = |parent: Option<&Path>| is_folder(&unit(app, what, parent));
    if there(chosen.of(what)) || copy {
        // What was made of the other one is of no use.
        chosen.moving = None;
        chosen.leave(app, roots(app, what, to.as_deref()));
    } else if there(to.as_deref()) {
        let left = roots(app, what, chosen.of(what));
        chosen.set(what, to);
        chosen.moving = None;
        chosen.leave(app, left);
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
fn erase(app: &Path, path: &Path) -> Result<()> {
    if path.starts_with(app) && is_a_link(app) {
        return Err(Error::Link {
            name: String::new(),
        });
    }
    let start = Instant::now();
    loop {
        let (id, real) = match locate(path) {
            Ok(found) => found,
            // Its drive has to be there to say so.
            Err(error)
                if error.kind() == ErrorKind::NotFound
                    && (path.starts_with(app) || path.parent().is_some_and(is_folder)) =>
            {
                return Ok(());
            }
            Err(error) => return Err(io_error(path)(error)),
        };
        if holds_server(&app.join("state"), &real, false)? {
            log_kept();
            return Err(Error::HoldsServer(path.to_path_buf()));
        }
        match erase_resolved(&real, Stamp { id, file: None }) {
            Err(Error::InUse { .. } | Error::Io { .. }) if start.elapsed() < HELD_LIMIT => {
                std::thread::sleep(HELD_POLL);
            }
            erased => return erased,
        }
    }
}

fn is_a_link(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|found| is_link(&found))
}

fn is_folder(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|found| found.is_dir())
}

/// Whether something is in the folder at `path`, or something else is there. What
/// cannot be looked at counts too.
fn has_content(path: &Path) -> bool {
    match std::fs::read_dir(path) {
        Ok(mut entries) => entries.next().is_some(),
        Err(error) => error.kind() != ErrorKind::NotFound,
    }
}

/// Makes the app's own folder in `parent`, which only this user can write to where
/// the drive can keep that apart. One that is there has to be so already.
fn make(kind: Kind, parent: &Path) -> Result<()> {
    let own = folder(kind, parent);
    let mut made = NewFolders::default();
    made.make(parent).map_err(io_error(parent))?;
    match private::make_new(&own) {
        Err(error) if error.kind() != ErrorKind::AlreadyExists => {
            return Err(io_error(&own)(error));
        }
        _ => private::check_ours(&own)?,
    }
    made.done();
    Ok(())
}

/// Where a folder really is, as far as it is there. The app's own is `None`.
fn resolve(paths: &Paths, kind: Kind, parent: &Path) -> Result<Option<PathBuf>> {
    let full = std::path::absolute(parent).map_err(io_error(parent))?;
    // The user can mean the app's own folder by it, which is there already.
    let full = match (full.parent(), full.file_name()) {
        (Some(above), Some(_)) if same_name(&full, &folder(kind, above)) => above.to_path_buf(),
        _ => full,
    };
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
    Ok((!same_name(&real, &own) && !same_name(&real, &paths.app)).then_some(real))
}

/// Has the app keep `kind` in `parent` from its next start on, with what there is of
/// it. The one that runs must not use any of it any more. If this fails, all is where
/// it was. `parent` is one that [`check`] did not refuse.
pub fn change(paths: &Paths, kind: Kind, parent: &Path) -> Result<()> {
    let _turn = turn();
    let app = &paths.app;
    let mut chosen = Chosen::read(app)?;
    settle(app, &mut chosen);
    let to = resolve(paths, kind, parent)?;
    let now = chosen.of(kind).map(Path::to_path_buf);
    let same = match (&now, &to) {
        (None, None) => true,
        (Some(now), Some(to)) => same_name(now, to),
        _ => false,
    };
    if same {
        // It can have been removed by hand.
        return to.map_or(Ok(()), |to| make(kind, &to));
    }
    if let Some(server) = running(paths)? {
        return Err(Error::BadPlace(Refused::Runs(server)));
    }
    let leaves = roots(app, kind, now.as_deref());
    for root in &leaves {
        if holds_server(&app.join("state"), root, false)? {
            log_kept();
            return Err(Error::HoldsServer(root.clone()));
        }
    }
    let comes = roots(app, kind, to.as_deref());
    // It cannot be moved into itself.
    let into = |_, relation| relation == Relation::Around;
    let leaving: Vec<&Path> = leaves.iter().map(PathBuf::as_path).collect();
    if comes
        .iter()
        .any(|root| find_related(root, &leaving, usize::MAX, into).is_some())
    {
        return Err(Error::BadPlace(Refused::Nested(kind.into(), Spot::App)));
    }
    // Left there by an earlier change. What is in the app's own folder is of no use
    // either once the user has chosen another one.
    for root in &comes {
        if to.is_none() || chosen.old.iter().any(|old| same_name(old, root)) {
            erase(app, root)?;
            chosen.old.retain(|old| !same_name(old, root));
        }
    }
    let (from, target) = (
        unit(app, kind, now.as_deref()),
        unit(app, kind, to.as_deref()),
    );
    let brings = has_content(&from) && is_folder(&from);
    if brings {
        if has_content(&comes[0]) {
            return Err(Error::BadPlace(Refused::Taken(kind.into())));
        }
        bring(app, &mut chosen, kind, &to, &from, &target)?;
    } else if let Some(to) = &to {
        make(kind, to)?;
    }

    let moved = chosen.moving.take().is_some_and(|moving| !moving.copy);
    chosen.set(kind, to);
    chosen.leave(app, leaves);
    if let Err(error) = chosen.write(app) {
        // What is on the disk still names the old place.
        if moved {
            let _ = rename(&target, &from);
        }
        return Err(error);
    }
    sweep(app, chosen);
    Ok(())
}

/// Gets what is at `from` to `target`, where nothing is. Afterwards `chosen.moving`
/// says how. If this fails, nothing of it is left there.
fn bring(
    app: &Path,
    chosen: &mut Chosen,
    kind: Kind,
    to: &Option<PathBuf>,
    from: &Path,
    target: &Path,
) -> Result<()> {
    let noted = |chosen: &mut Chosen, copy| {
        chosen.moving = Some(Moving {
            what: kind,
            to: to.clone(),
            copy,
        });
        chosen.write(app)
    };
    let mut parents = NewFolders::default();
    let above = target.parent().unwrap_or(app);
    // A folder that others may write to does not become a place of ours by its name.
    let keeps_out = kind == Kind::Cache || to.is_none() || private::check_ours(from).is_ok();
    noted(chosen, false)?;
    let renamed = keeps_out && {
        let made = match (kind, to) {
            (Kind::Cache, Some(to)) => make(kind, to),
            _ => parents.make(above).map_err(io_error(above)),
        };
        // Windows removes only an empty one.
        let _ = std::fs::remove_dir(target);
        made.is_ok() && rename(from, target).is_ok()
    };
    if renamed {
        parents.done();
        return Ok(());
    }
    let copied = noted(chosen, true)
        .and_then(|()| match to {
            Some(to) => make(kind, to),
            None => parents.make(above).map_err(io_error(above)),
        })
        .and_then(|()| copy(from, target))
        .and_then(|()| compare(from, target));
    if let Err(error) = copied {
        settle(app, chosen);
        sweep(app, chosen.clone());
        return Err(error);
    }
    parents.done();
    Ok(())
}

/// Renames a folder to where nothing is, waiting a while for whoever holds a file.
fn rename(from: &Path, to: &Path) -> Result<()> {
    let (from, to) = (
        long_path(from).map_err(io_error(from))?,
        long_path(to).map_err(io_error(to))?,
    );
    let start = Instant::now();
    loop {
        match move_new(&from, &to) {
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
}

/// Fails if the places in `wanted` cannot be taken: `BadPlace` says why. Only what
/// differs from `present` is looked at, so that what the user has is never refused.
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
    let mut moved = Vec::new();
    for kind in [Kind::Java, Kind::Cache] {
        let parent = wanted.of(kind);
        let other = !same_name(present.of(kind), parent);
        if !parent.is_absolute() {
            return refuse(Refused::NotFull(kind.into()));
        }
        if let Some(parent) = resolve(base, kind, parent)? {
            spots.push((kind.into(), folder(kind, &parent), other));
        }
        if other {
            moved.push(kind);
        }
    }

    for (spot, path, _) in spots.iter().filter(|(.., other)| *other) {
        if !path.is_absolute() {
            return refuse(Refused::NotFull(*spot));
        }
        let locked: Vec<&Path> = base.protected.locked.iter().map(PathBuf::as_path).collect();
        let inside = |_, relation| relation != Relation::Within;
        if find_related(path, &locked, usize::MAX, inside).is_some() {
            return refuse(Refused::Locked(*spot));
        }
        match path.ancestors().find(|folder| folder.exists()) {
            None => return refuse(Refused::NoDrive(*spot)),
            Some(there) if !can_write(there) => return refuse(Refused::Locked(*spot)),
            Some(_) => {}
        }
        // The app would go to the Recycle Bin with the server.
        let listed = listed_in(&base.state)?;
        let servers: Vec<&Path> = listed.iter().map(Listed::dir).collect();
        if find_related(path, &servers, 1, inside).is_some() {
            return refuse(Refused::Nested(*spot, Spot::Server));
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

    if moved.is_empty() {
        return Ok(());
    }
    if let Some(server) = running(base)? {
        return refuse(Refused::Runs(server));
    }
    let chosen = Chosen::read(&base.app).unwrap_or_default();
    for kind in moved {
        let from = unit(&base.app, kind, chosen.of(kind));
        let to = resolve(base, kind, wanted.of(kind))?;
        let same = |to: &PathBuf| chosen.of(kind).is_some_and(|now| same_name(now, to));
        let Some(root) = to.filter(|to| !same(to)).map(|to| folder(kind, &to)) else {
            continue;
        };
        let brings = is_folder(&from) && has_content(&from);
        let to_go = chosen.old.iter().any(|old| same_name(old, &root));
        if brings && !to_go && has_content(&root) {
            return refuse(Refused::Taken(kind.into()));
        }
        if std::fs::symlink_metadata(&root).is_ok() {
            private::check_ours(&root)?;
        }
    }
    Ok(())
}

/// Takes the places the user chose in the installer, with what is in those of before.
/// The app must not run.
pub fn take(base: &Paths, wanted: &Spots) -> Result<()> {
    let mut present = Spots::present(base);
    present.program.clone_from(&wanted.program);
    check(base, &present, wanted)?;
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
        let parent = wanted.of(kind);
        let same = same_name(present.of(kind), parent);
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
    Ok(())
}

/// What the user has removed with the app.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Removal {
    /// Java and what else was downloaded.
    pub downloads: bool,
    /// The settings, the list of servers and the logs.
    pub records: bool,
}

/// What of the app `what` names, but for the folder all accounts share.
fn to_remove(base: &Paths, what: Removal) -> Result<Vec<PathBuf>> {
    let app = &base.app;
    let mut folders = Vec::new();
    if what.downloads {
        let chosen = Chosen::read(app)?;
        for kind in [Kind::Java, Kind::Cache] {
            folders.extend(roots(app, kind, None));
            if let Some(parent) = chosen.of(kind) {
                folders.extend(roots(app, kind, Some(parent)));
            }
        }
        if let Some(moving) = &chosen.moving {
            folders.extend(roots(app, moving.what, moving.to.as_deref()));
        }
        folders.extend(chosen.old);
        folders.push(app.join("agent"));
    }
    if what.records {
        // The state last: it says where the rest is and which servers there are.
        folders.push(app.join("logs"));
        folders.push(app.join("state"));
    }
    Ok(folders)
}

/// Fails if something of `what` must not be removed now: a server runs, or is in it.
pub fn check_removal(base: &Paths, what: Removal) -> Result<()> {
    let folders = to_remove(base, what)?;
    if folders.is_empty() {
        return Ok(());
    }
    if let Some(server) = running(base)? {
        return Err(Error::BadPlace(Refused::Runs(server)));
    }
    for folder in folders {
        if holds_server(&base.state, &folder, false)? {
            return Err(Error::HoldsServer(folder));
        }
    }
    Ok(())
}

/// Removes the app's own folders, no server and nothing it did not make. `false` if
/// something of it is left, such as on a drive that is away. The app must not run.
pub fn remove(base: &Paths, what: Removal) -> Result<bool> {
    check_removal(base, what)?;
    let _turn = turn();
    let app = &base.app;
    let mut whole = true;
    // One by one: what holds one of them does not keep the others.
    for folder in to_remove(base, what)? {
        whole &= erase(app, &folder).is_ok();
    }
    if what.downloads
        && let Some(shared) = &base.shared
        // It can be that of another account.
        && is_folder(shared)
        && private::check_ours(shared).is_ok()
    {
        whole &= erase(app, shared).is_ok();
    }
    if what.records && !is_a_link(app) {
        let gone = std::fs::remove_file(app.join(NOTICES));
        whole &= !gone.is_err_and(|error| error.kind() != ErrorKind::NotFound);
        // Only an empty one goes: what else is in it is not ours.
        let _ = std::fs::remove_dir(app);
    }
    Ok(whole)
}

/// Makes a file that Windows removes as soon as it is closed.
pub fn can_write(folder: &Path) -> bool {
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
        .open(folder.join(name))
        .is_ok()
}

#[cfg(test)]
mod tests;
