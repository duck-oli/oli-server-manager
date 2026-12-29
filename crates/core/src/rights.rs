//! Rights for one folder the user chose, where only an administrator may write.
//!
//! The app starts itself once more with administrator rights, see `elevated`, and
//! that run makes the folder, if it is not there, and lets the user who sits at
//! the app write and delete in it. It does nothing else, and only for a folder
//! with nothing in it that lies right on a drive of this PC or right in one of
//! the two folders of the programs. The app, its servers and their mods go on
//! without such rights.
//!
//! Any program of the user can start that run too, with the same question of
//! Windows, which names the app and not the folder. So the run believes nothing
//! it is given: where a folder may be given it tells from the path and from what
//! Windows says about this PC, to whom from who is logged on, and the folder
//! itself has to be the one the app saw: see `policy` and `grant`. It reads no
//! settings and writes no log.
//!
//! The work that needs a folder asks with [`check`] before it begins.

mod accounts;
mod grant;
mod list;
mod policy;
#[cfg(test)]
mod trial;

use std::ffi::{OsString, c_void};
use std::fs::{File, OpenOptions};
use std::io::ErrorKind;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::{Component, Path, PathBuf, Prefix};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use windows_sys::Win32::Security::SE_DACL_PROTECTED;
use windows_sys::Win32::Storage::FileSystem::{
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES, READ_CONTROL,
    WRITE_DAC,
};

use self::grant::{Ask, Stop};
use self::policy::{Pc, Seen};
use crate::elevated::place::{is_plain_path, on_local_drive, resolved};
use crate::elevated::{self, Ended};
use crate::files::handles::{identity, is_link, names_of};
use crate::install::private;
use crate::paths::{Paths, simplified};
use crate::places::{can_write, try_write};
use crate::{Error, Result};

/// What the app is started with to give a folder: this, what the folder is for,
/// the SID of the user, what the app saw of the folder, and its path. Nothing
/// else is taken.
const ALLOW: &str = "--allow-folder";
/// How long the run may go on. It makes one folder or writes one list, which
/// takes an instant: after this time it changes nothing any more.
const DEADLINE: Duration = Duration::from_secs(30);
/// How long the app waits for its end: longer, so that it hears how it went.
const WAIT: Duration = Duration::from_secs(60);
/// What the run ends with if it gave nothing and it is not for one of [`Never`].
/// Apart from 1 and 101, with which a program ends that broke, and from the codes
/// of the firewall.
const FAILED: i32 = 26;
/// And if it could not take back what it had begun: something may be left.
const NOT_PUT_BACK: i32 = 29;

/// How often and how far apart the removal of a trial folder is tried.
const REMOVE_TRIES: u32 = 10;
const REMOVE_PAUSE: Duration = Duration::from_millis(20);

/// What a folder is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Use {
    /// New servers are made in it.
    Servers,
    /// It holds a server that is brought in. Such a folder is never given, as
    /// none is with anything in it: this says so in words of its own.
    Import,
    Backups,
    Java,
    Cache,
    /// The app itself is installed there.
    Program,
    Games,
}

impl Use {
    pub(crate) const ALL: [Use; 7] = [
        Use::Servers,
        Use::Import,
        Use::Backups,
        Use::Java,
        Use::Cache,
        Use::Program,
        Use::Games,
    ];

    /// How it is written for the run with rights.
    fn word(self) -> &'static str {
        match self {
            Use::Servers => "servers",
            Use::Import => "import",
            Use::Backups => "backups",
            Use::Java => "java",
            Use::Cache => "cache",
            Use::Program => "program",
            Use::Games => "games",
        }
    }
}

/// Why a folder is never given.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Never {
    /// A drive itself.
    Drive,
    /// Windows uses it: its own folder with all in it, and the folders that the
    /// programs, their data and the users are in.
    System,
    /// Another user of the PC made it.
    OtherUser,
    /// It has something in it, or a file is in its place.
    OthersFiles,
    /// There is a link on the way to it, or it is one.
    Link,
    /// Not on a drive of this PC.
    NotThisPc,
    /// It is in a folder that is there and cannot be written to. Only a folder
    /// right on a drive or right among the programs is given: deeper, it could
    /// be where a program of another account loads from.
    Deeper,
    /// It holds a server that is to be brought in, and cannot be written to: the
    /// server has to be moved first.
    Server,
}

impl Never {
    const ALL: [Never; 8] = [
        Never::Drive,
        Never::System,
        Never::OtherUser,
        Never::OthersFiles,
        Never::Link,
        Never::NotThisPc,
        Never::Deeper,
        Never::Server,
    ];

    /// What the run with administrator rights ends with.
    fn code(self) -> i32 {
        match self {
            Never::Drive => 20,
            Never::System => 21,
            Never::OtherUser => 22,
            Never::OthersFiles => 23,
            Never::Link => 24,
            Never::NotThisPc => 25,
            Never::Deeper => 27,
            Never::Server => 28,
        }
    }

    fn of_code(code: i32) -> Option<Never> {
        Never::ALL.into_iter().find(|why| why.code() == code)
    }
}

/// What it takes to write in a folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Need {
    /// The user can write there, or make the folder.
    Nothing,
    /// An administrator has to give it: see [`allow`].
    Rights,
    Never(Never),
}

/// How this process runs, which setup has to know: see [`check_elevated`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum Elevation {
    /// As the app is started: without administrator rights.
    #[default]
    AsUsual,
    /// With them, as the account that is logged on.
    Elevated,
    /// With those of another account than the one that is logged on.
    ByAnother,
}

/// Where a folder is and what of it is there.
struct Spot {
    /// The folder that would be given, by the names it really has: the folder
    /// itself, or the first one on the way to it that is not there yet. The app
    /// makes the rest in it.
    target: PathBuf,
    /// The folder as it was asked for, in full.
    full: PathBuf,
    /// The nearest folder above it that is there, or itself.
    above: PathBuf,
    /// Whether a link is on the way.
    linked: bool,
}

impl Spot {
    /// `None` if `folder` is not on a drive of this PC.
    fn of(folder: &Path) -> Option<Spot> {
        let full = std::path::absolute(folder).ok()?;
        if !on_local_drive(&full) {
            return None;
        }
        let there = |path: &&Path| std::fs::symlink_metadata(path).is_ok();
        let above = full.ancestors().find(there)?.to_path_buf();
        let linked = above
            .ancestors()
            .filter(|part| part.file_name().is_some())
            .any(|part| std::fs::symlink_metadata(part).is_ok_and(|found| is_link(&found)));
        let real = resolved(&above)?;
        let rest = full.strip_prefix(&above).ok()?;
        let target = match rest.components().next() {
            Some(first) => real.join(first),
            None => real,
        };
        Some(Spot {
            target,
            full,
            above,
            linked,
        })
    }

    /// Whether the folder that was asked for is there.
    fn is_there(&self) -> bool {
        self.full == self.above
    }

    /// Whether the user can write in the folder as it is, or make it.
    fn is_writable(&self) -> bool {
        if self.is_there() {
            can_write(&self.full)
        } else {
            try_folder(&self.above).is_ok()
        }
    }
}

/// Removes the folder that was made as a trial. A virus scanner holds what is
/// new for a moment, so it is tried for a while; one that stays is left.
fn remove_trial(folder: &Path) {
    for _ in 0..REMOVE_TRIES {
        match std::fs::remove_dir(folder) {
            Err(error) if error.kind() != ErrorKind::NotFound => std::thread::sleep(REMOVE_PAUSE),
            _ => return,
        }
    }
}

/// Makes a folder and removes it. The top of a drive takes folders from a user,
/// but no files. Only the making tells whether it can be done.
pub(crate) fn try_folder(folder: &Path) -> std::io::Result<()> {
    static TRIED: AtomicU64 = AtomicU64::new(0);
    let number = TRIED.fetch_add(1, Ordering::Relaxed);
    let name = format!(".mcsm-write-test-{}-{number}", std::process::id());
    let probe = folder.join(name);
    std::fs::create_dir(&probe)?;
    remove_trial(&probe);
    Ok(())
}

/// What it takes to use `folder`, which need not be there. Only reads, and tries
/// to write: Windows asks nothing.
///
/// A folder the user can write to already is `Nothing` wherever it is, apart from
/// a drive itself and what is Windows' own. Right below a drive a user can make a
/// folder without rights, so that is `Nothing` too; who makes it there takes
/// [`make_private`].
///
/// No folder counts as the app's own for this, since the run with rights could
/// not tell that by itself: `paths` says which PC is looked at, which only a
/// test has another of.
pub fn need(paths: &Paths, folder: &Path, what: Use) -> Need {
    need_on(folder, what, |at| pc_of(paths, at))
}

/// Asks before work begins with `folder`, which need not be there, so that
/// nothing is begun where it takes rights: `Error::NeedsRights` if an
/// administrator has to give it, `Error::NoRights` if it is never given. Tries
/// to write there: not for the thread that draws.
///
/// Only what Windows denies is a matter of rights. A folder that cannot be
/// written to for another reason, such as a full drive or a share, passes, and
/// the work tells what is wrong as it always did.
pub fn check(paths: &Paths, folder: &Path, what: Use) -> Result<()> {
    if !is_denied(folder, what) {
        return Ok(());
    }
    match need(paths, folder, what) {
        Need::Rights => Err(Error::NeedsRights {
            folder: folder.to_path_buf(),
            what,
        }),
        // A share the user may not write to is not one that could be given.
        Need::Nothing | Need::Never(Never::NotThisPc) => Ok(()),
        Need::Never(why) => Err(Error::NoRights(why)),
    }
}

/// Whether Windows denies what the work makes first: folders in the one for new
/// servers, Java and the cache, files where backups are kept or a server is
/// brought in; and where the folder is not there, the folder itself.
pub(crate) fn is_denied(folder: &Path, what: Use) -> bool {
    let Ok(full) = std::path::absolute(folder) else {
        return false;
    };
    let there = |path: &&Path| std::fs::symlink_metadata(path).is_ok();
    let Some(above) = full.ancestors().find(there) else {
        return false;
    };
    let tried = match what {
        Use::Backups | Use::Import | Use::Program if above == full => try_write(above),
        _ => try_folder(above),
    };
    tried.is_err_and(|error| error.kind() == ErrorKind::PermissionDenied)
}

/// What Windows says about the PC that `path` is on. A test can have a PC of its
/// own, in a temporary folder.
#[cfg_attr(not(test), allow(unused_variables))]
fn pc_of(paths: &Paths, path: &Path) -> Option<Pc> {
    #[cfg(test)]
    if let Some(drive) = &paths.stand_in {
        return Some(testing::pc(drive));
    }
    grant::this_pc(path)
}

/// Whether `folder` is a drive itself.
#[cfg_attr(not(test), allow(unused_variables))]
pub(crate) fn is_drive(paths: &Paths, folder: &Path) -> bool {
    #[cfg(test)]
    if let Some(drive) = &paths.stand_in {
        return folder == drive;
    }
    folder.parent().is_none()
}

/// Whether `folder` is in one of the two folders of the programs, where a folder
/// can be given although Windows uses these.
pub(crate) fn is_among_programs(paths: &Paths, folder: &Path) -> bool {
    Spot::of(folder).is_some_and(|spot| {
        let there = pc_of(paths, &spot.target).zip(spot.target.to_str());
        there.is_some_and(|(pc, target)| policy::is_among_programs(target, &pc))
    })
}

/// Whether `folder`, which need not be there, lies right in one of the two folders
/// of the programs: no deeper, and with no link on the way.
pub(crate) fn is_right_among_programs(paths: &Paths, folder: &Path) -> bool {
    Spot::of(folder).is_some_and(|spot| {
        // With more than the folder itself missing, it lies deeper.
        let here = spot.is_there() || spot.full.parent() == Some(spot.above.as_path());
        let there = pc_of(paths, &spot.target).zip(spot.target.to_str());
        !spot.linked
            && here
            && there.is_some_and(|(pc, target)| {
                policy::is_among_programs(target, &pc) && policy::place(target, &pc).is_ok()
            })
    })
}

/// For setup that runs with administrator rights, which can write where the app
/// cannot as it is started later. So a folder right among the programs that is new
/// or empty, and has not been given to the user, takes rights all the same:
/// `Error::NeedsRights`, and [`allow`] gives it, without a question of Windows.
///
/// Where the rights are those of another account than the one that is logged on,
/// the folder would be for the wrong one: `Error::RightsNotTaken`.
pub fn check_elevated(paths: &Paths, folder: &Path) -> Result<()> {
    let elevation = elevation(paths);
    let empty = || match std::fs::read_dir(folder) {
        Ok(mut entries) => entries.next().is_none(),
        Err(error) => error.kind() == ErrorKind::NotFound,
    };
    if elevation == Elevation::AsUsual
        || !is_right_among_programs(paths, folder)
        || !empty()
        || grant::is_given(folder)
    {
        return Ok(());
    }
    if elevation == Elevation::ByAnother {
        Err(Error::RightsNotTaken)
    } else {
        Err(Error::NeedsRights {
            folder: folder.to_path_buf(),
            what: Use::Program,
        })
    }
}

/// How this process runs. A test says it of its own PC.
#[cfg_attr(not(test), allow(unused_variables))]
fn elevation(paths: &Paths) -> Elevation {
    #[cfg(test)]
    if paths.stand_in.is_some() {
        return paths.elevation;
    }
    grant::elevation()
}

/// Whether somebody else can sign in on this PC. A test says it of its own PC.
#[cfg_attr(not(test), allow(unused_variables))]
fn others_sign_in(paths: &Paths) -> bool {
    #[cfg(test)]
    return !paths.alone;
    #[cfg(not(test))]
    accounts::others_sign_in()
}

/// Whether the folder at `folder`, or what it leads to as a link, belongs to another
/// account of the PC, which can then change it whatever its list says: not to the
/// user, SYSTEM or an administrator. Also if that cannot be told of one that is there.
/// Of a share, and of a drive that keeps no rights, nobody can say.
#[cfg_attr(not(test), allow(unused_variables))]
pub(crate) fn is_of_another(paths: &Paths, folder: &Path) -> bool {
    #[cfg(test)]
    if paths.of_another.as_deref() == Some(folder) {
        return true;
    }
    if !on_local_drive(folder) || std::fs::symlink_metadata(folder).is_err() {
        return false;
    }
    // SAFETY: only valid SIDs are handed in.
    let is_theirs = |path: &Path| {
        private::is_of_another(path, |sid| unsafe { accounts::is_administrator(sid) })
    };
    is_theirs(folder) || resolved(folder).is_some_and(|real| real != folder && is_theirs(&real))
}

/// Makes the folder `folder`, where none is. Right below a drive nobody but this user,
/// SYSTEM and administrators gets into it: every account of the PC could change it
/// otherwise.
///
/// Deeper, others may read the folder of the program where they could before, and
/// nothing else, as [`private::make_own`] makes one. So it is for servers and backups
/// too if somebody else can sign in on this PC. If not, these take over what the
/// folder above has: with rights for this one account they could not be used any more
/// once Windows is installed anew, or the disk is put into another PC.
pub(crate) fn make_folder(paths: &Paths, folder: &Path, what: Use) -> std::io::Result<()> {
    // By where the folder above really is: a link can lead to a share, or to the top
    // of a drive. Where Windows does not tell that, as of some drives of drivers, the
    // path as it is written has to do.
    let above = folder.parent().map(|written| {
        std::fs::canonicalize(written).map_or_else(|_| written.to_path_buf(), simplified)
    });
    let on_this_pc = |path: &Path| {
        // A drive without a letter is one of this PC.
        let named = matches!(
            path.components().next(),
            Some(Component::Prefix(prefix)) if matches!(prefix.kind(), Prefix::Verbatim(_))
        );
        named || on_local_drive(path)
    };
    // Not on a share, which says for itself who gets in.
    if !on_local_drive(folder) || above.as_ref().is_some_and(|above| !on_this_pc(above)) {
        return std::fs::create_dir(folder);
    }
    if above.is_some_and(|above| is_drive(paths, &above)) {
        private::make_new(folder)?;
    } else if what == Use::Program || others_sign_in(paths) {
        private::make_own(folder)?;
    } else {
        return std::fs::create_dir(folder);
    }
    private::check_ours(folder).map_err(|error| {
        // It would stay: only what comes back `Ok` is taken away again.
        let _ = std::fs::remove_dir(folder);
        std::io::Error::other(error)
    })
}

/// `pc` says what Windows has where: the tests have a PC of their own.
fn need_on(folder: &Path, what: Use, pc: impl Fn(&Path) -> Option<Pc>) -> Need {
    let Some(spot) = Spot::of(folder) else {
        // A share can still be one the user writes to.
        return if writable_elsewhere(folder) {
            Need::Nothing
        } else {
            Need::Never(Never::NotThisPc)
        };
    };
    match seen(&spot, what, pc, true) {
        Ok(None) => Need::Nothing,
        Ok(Some(_)) => Need::Rights,
        Err(why) => Need::Never(why),
    }
}

/// What the app sees of the folder that would be given, if it takes rights to
/// use it; `None` if it takes none. `writable_counts` is not so where this
/// process can write only because it has administrator rights.
fn seen(
    spot: &Spot,
    what: Use,
    pc: impl Fn(&Path) -> Option<Pc>,
    writable_counts: bool,
) -> Result<Option<Seen>, Never> {
    let sid = grant::own_sid();
    let asked = pc(&spot.target).zip(sid.as_deref()).map(|(pc, sid)| {
        let ask = Ask {
            path: &spot.target,
            what,
            sid,
            seen: None,
        };
        (ask, pc)
    });
    // Nothing is tried in a folder of Windows, whoever the user is.
    let place = asked.as_ref().map(|(ask, pc)| grant::place(ask, pc));
    if let Some(Err(Stop::Never(why @ (Never::Drive | Never::System)))) = place {
        return Err(why);
    }
    if writable_counts && spot.is_writable() {
        return Ok(None);
    }
    if spot.linked {
        return Err(Never::Link);
    }
    if !is_plain_path(&spot.target) {
        return Err(Never::NotThisPc);
    }
    // A server that is there is not given wherever it is: moving it helps.
    let holds_nothing =
        || std::fs::read_dir(&spot.target).is_ok_and(|mut entries| entries.next().is_none());
    if what == Use::Import && spot.is_there() && !holds_nothing() {
        return Err(Never::Server);
    }
    match asked.as_ref().map(|(ask, pc)| grant::look(ask, pc)) {
        Some(Ok(seen)) => Ok(Some(seen)),
        Some(Err(Stop::Never(why))) => Err(why),
        // It cannot be seen that nothing is in it.
        _ => Err(Never::OthersFiles),
    }
}

/// Whether a folder that is not on a drive of this PC can be written to, or made.
fn writable_elsewhere(folder: &Path) -> bool {
    let Ok(full) = std::path::absolute(folder) else {
        return false;
    };
    match full.ancestors().find(|path| path.is_dir()) {
        Some(above) if above == full => can_write(above),
        Some(above) => try_folder(above).is_ok(),
        None => false,
    }
}

/// Has an administrator give the user `folder`, if [`need`] says that it takes
/// one. Windows asks for it, in front of the window `owner`, and this waits for
/// the end: not for the thread that draws.
///
/// `Error::RightsDeclined` if the user said no to Windows, `Error::NoRights` for
/// a folder that is never given, and `Error::RightsNotTaken` if the folder still
/// cannot be written to afterwards, as when a virus scanner guards it.
///
/// What the run did is not taken back once it has ended: that would take a
/// second question of Windows. So a folder that was there keeps the entry the
/// user agreed to, also when the app cannot write to it after all. Only a folder
/// the run made new, with nothing in it, is removed again by the app, which tries
/// that once. If the run itself could not take back what it had begun, that is
/// `Error::RightsNotPutBack`.
pub fn allow(paths: &Paths, folder: &Path, what: Use, owner: Option<isize>) -> Result<()> {
    allow_with(paths, folder, what, grant::this_pc, |line| {
        elevated::run(line, WAIT, owner)
    })
}

/// [`allow`], on the PC that `pc` tells of and with what `run` starts: the tests
/// have their own, and start nothing.
fn allow_with(
    paths: &Paths,
    folder: &Path,
    what: Use,
    pc: impl Fn(&Path) -> Option<Pc>,
    run: impl FnOnce(&str) -> Ended,
) -> Result<()> {
    let spot = Spot::of(folder).ok_or(Error::NoRights(Never::NotThisPc))?;
    // With administrator rights the folder of the installer can be written to
    // although it has to be given, see `check_elevated`.
    let writable_counts = match what {
        Use::Program => match check_elevated(paths, folder) {
            Ok(()) => true,
            Err(Error::NeedsRights { .. }) => false,
            Err(error) => return Err(error),
        },
        _ => true,
    };
    let saw = match seen(&spot, what, pc, writable_counts) {
        Ok(None) => return Ok(()),
        Ok(Some(saw)) => saw,
        Err(why) => return Err(Error::NoRights(why)),
    };
    let target = spot.target.to_str().ok_or(Error::RightsNotTaken)?;
    // The user who asks, also when another one agrees as the administrator.
    let sid = grant::own_sid().ok_or(Error::RightsNotTaken)?;
    came_to(run(&command_line(what, &sid, saw, target)))?;
    settled(&spot.target, saw)
}

/// Whether the app can write to the folder that was given: only what the app
/// itself can do counts, and only in the very folder the user agreed to. A
/// folder put there meanwhile misleads this test alone: nothing with rights
/// follows it.
fn settled(target: &Path, saw: Seen) -> Result<()> {
    let same = match (saw, identity(target)) {
        (Seen::New, Ok(_)) => true,
        (Seen::There(volume, file), Ok(now)) => (now.0, now.1) == (volume, file),
        (_, Err(_)) => false,
    };
    if same && can_write(target) {
        Ok(())
    } else if same {
        Err(not_taken(target, saw))
    } else {
        Err(Error::RightsNotTaken)
    }
}

/// The folder cannot be written to after all. One that the run made is removed
/// again, if nothing is in it: tried once, and by Windows only for an empty one.
fn not_taken(target: &Path, saw: Seen) -> Error {
    if saw == Seen::New {
        let _ = std::fs::remove_dir(target);
    }
    Error::RightsNotTaken
}

/// Makes `folder`, which must not be there, so that only this user, SYSTEM and
/// administrators get into it. Needs no rights. For a folder right below a drive,
/// which every account of the PC could change otherwise.
pub fn make_private(folder: &Path) -> Result<()> {
    private::make_new(folder).map_err(|source| {
        if source.kind() == ErrorKind::AlreadyExists {
            let name = folder.file_name().unwrap_or_default();
            Error::Exists {
                name: name.to_string_lossy().into_owned(),
            }
        } else {
            Error::Io {
                path: folder.to_path_buf(),
                source,
            }
        }
    })?;
    private::check_ours(folder)
}

/// Holds a folder or file of the app's own that is there already to what
/// [`make_private`] makes of a new one: no link, and nobody but the user, SYSTEM
/// and administrators gets into it. Where the user owns it and others are let in,
/// its rights are set anew; what is in a folder keeps its own.
///
/// [`Error::UnsafeFolder`] for a link, for a file that has a second name, for what
/// is on a drive that keeps no rights, and for what others get into and is not the
/// user's. None of those is changed. Nothing for what is not there.
pub fn keep_closed(path: &Path) -> Result<()> {
    keep_on(path, 0, private::keeps_rights)
}

/// [`keep_closed`] for a folder that holds nothing secret, such as programs: other
/// accounts may read it where they can, and must not change it. One that an
/// administrator gave the user among the programs is such a one.
pub fn keep_ours(path: &Path) -> Result<()> {
    keep_on(path, private::READING, private::keeps_rights)
}

/// [`keep_closed`], on the drive that `keeps` tells of: the tests have their own.
#[cfg(test)]
fn keep_closed_on(path: &Path, keeps: fn(&File) -> std::io::Result<bool>) -> Result<()> {
    keep_on(path, 0, keeps)
}

/// Holds what is at `path` to this: no link, and other accounts do no more with it
/// than `most`.
fn keep_on(path: &Path, most: u32, keeps: fn(&File) -> std::io::Result<bool>) -> Result<()> {
    let failed = |source| Error::Io {
        path: path.to_path_buf(),
        source,
    };
    let open = match open_to_look(path, 0) {
        Ok(open) => open,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(failed(error)),
    };
    let user = private::User::current().map_err(failed)?;
    let closed = |open: &File| is_closed(path, open, &user, most, keeps);
    if closed(&open)? {
        return Ok(());
    }
    // Only what is the user's is changed, through the handle it was seen by.
    if !private::owned_by_user(open.as_raw_handle()).map_err(failed)? {
        // What Windows or an administrator made stays theirs, where it is to be
        // read by others and none of them changes it: as in Program Files.
        let safe = most != 0 && !private::others_may_change(&open).map_err(failed)?;
        return if safe {
            Ok(())
        } else {
            Err(Error::UnsafeFolder(path.to_path_buf()))
        };
    }
    let open = open_to_look(path, WRITE_DAC).map_err(failed)?;
    if !closed(&open)? {
        if !private::owned_by_user(open.as_raw_handle()).map_err(failed)? {
            return Err(Error::UnsafeFolder(path.to_path_buf()));
        }
        let new = private::private_to(&user)
            .and_then(|text| private::Descriptor::parse(&text))
            .map_err(failed)?;
        let list = new.dacl().map_err(failed)?;
        list::write(&open, list, SE_DACL_PROTECTED).map_err(failed)?;
    }
    if closed(&open)? {
        Ok(())
    } else {
        Err(Error::UnsafeFolder(path.to_path_buf()))
    }
}

/// Opens what is at `path`, a link itself, to see and `more`.
fn open_to_look(path: &Path, more: u32) -> std::io::Result<File> {
    OpenOptions::new()
        .access_mode(READ_CONTROL | FILE_READ_ATTRIBUTES | more)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)
}

/// Whether nobody else does more with it than `most`. What can never be closed is
/// refused at once: a link, a file with a second name, by which it is reached from
/// elsewhere and changed with this one, and what is on a drive that keeps no rights.
fn is_closed(
    path: &Path,
    open: &File,
    user: &private::User,
    most: u32,
    keeps: fn(&File) -> std::io::Result<bool>,
) -> Result<bool> {
    let failed = |source| Error::Io {
        path: path.to_path_buf(),
        source,
    };
    let found = open.metadata().map_err(failed)?;
    let second_name = !found.is_dir() && names_of(open).map_err(failed)? > 1;
    if is_link(&found) || second_name || !keeps(open).map_err(failed)? {
        return Err(Error::UnsafeFolder(path.to_path_buf()));
    }
    let access = private::Descriptor::of(open).map_err(failed)?;
    Ok(access.lets_others(most, user))
}

/// Who the user of this process is, as a security descriptor writes it.
pub fn user_sid() -> std::io::Result<String> {
    private::User::current()?.text()
}

/// A security descriptor that lets in only the user of this process, who owns what is
/// made with it: for what Windows makes that is no file, such as a pipe.
pub struct OnlyUser(private::Descriptor);

impl OnlyUser {
    pub fn new() -> std::io::Result<OnlyUser> {
        let user = user_sid()?;
        let text = format!("O:{user}D:P(A;;FA;;;{user})");
        private::Descriptor::parse(&text).map(OnlyUser)
    }

    /// For `SECURITY_ATTRIBUTES`, as long as this lives.
    pub fn descriptor(&self) -> *mut c_void {
        self.0.0
    }
}

/// Whether the user of this process owns what is open there, as far as Windows says.
/// What anybody else made is not to be trusted with anything.
pub fn made_by_user(open: &impl AsRawHandle) -> std::io::Result<bool> {
    private::owned_by_user(open.as_raw_handle())
}

/// The exit code, if the app was started to give a folder.
pub(crate) fn answer(args: &[OsString]) -> Option<i32> {
    let start = Instant::now();
    answer_with(args, |ask| {
        // Of this PC, and of no other: nothing that is handed in says where a
        // folder may be given.
        let pc = grant::this_pc(ask.path).ok_or(Stop::Never(Never::NotThisPc))?;
        grant::give(ask, &pc, &|| start.elapsed() > DEADLINE, &mut |_, _| true)
    })
}

fn answer_with(args: &[OsString], work: impl FnOnce(&Ask) -> Result<(), Stop>) -> Option<i32> {
    let (first, rest) = args.split_first()?;
    if first.to_str() != Some(ALLOW) {
        return None;
    }
    let done = match asked(rest) {
        Some((what, sid, seen, path)) => work(&Ask {
            path: &path,
            what,
            sid,
            seen: Some(seen),
        }),
        None => Err(Stop::Failed),
    };
    Some(match done {
        Ok(()) => 0,
        Err(Stop::Never(why)) => why.code(),
        Err(Stop::Failed) => FAILED,
        Err(Stop::NotPutBack) => NOT_PUT_BACK,
    })
}

/// What is asked for, if every part of it is as it should be.
fn asked(args: &[OsString]) -> Option<(Use, &str, Seen, PathBuf)> {
    let [what, sid, seen, path] = args else {
        return None;
    };
    let what = what.to_str()?;
    let what = Use::ALL.into_iter().find(|known| known.word() == what)?;
    let sid = sid.to_str().filter(|sid| policy::is_user_sid(sid))?;
    let seen = Seen::of_word(seen.to_str()?)?;
    let path = PathBuf::from(path);
    is_plain_path(&path).then_some((what, sid, seen, path))
}

/// What follows the name of the program. Between quotes only a quote and the
/// backslashes before one mean something else than themselves, and the path is a
/// plain one: it holds no quote and does not end in a backslash.
fn command_line(what: Use, sid: &str, seen: Seen, folder: &str) -> String {
    format!("{ALLOW} {} {sid} {} \"{folder}\"", what.word(), seen.word())
}

fn came_to(ended: Ended) -> Result<()> {
    match ended {
        Ended::Code(0) => Ok(()),
        Ended::Code(NOT_PUT_BACK) => Err(Error::RightsNotPutBack),
        Ended::Code(code) => Err(match Never::of_code(code) {
            Some(why) => Error::NoRights(why),
            None => Error::RightsNotTaken,
        }),
        Ended::Cancelled => Err(Error::RightsDeclined),
        Ended::NotStarted | Ended::NoAnswer => Err(Error::RightsNotTaken),
    }
}

/// A PC that is none: a folder that stands for a drive, in a temporary folder,
/// with what Windows has on one.
#[cfg(test)]
pub(crate) mod testing {
    use std::path::{Path, PathBuf};

    use super::policy::Pc;
    use super::{grant, resolved};
    use crate::paths::Paths;

    /// Makes the drive in `temp` and gives it back.
    pub(crate) fn drive(temp: &Path) -> PathBuf {
        let drive = resolved(temp).unwrap().join("drive");
        for folder in [
            r"Windows\System32",
            r"Program Files\Other",
            r"Program Files\empty",
            "Program Files (x86)",
            "ProgramData",
            r"Users\me",
            "empty",
            r"brought\world",
        ] {
            std::fs::create_dir_all(drive.join(folder)).unwrap();
        }
        std::fs::write(drive.join(r"Program Files\Other\theirs.dll"), "theirs").unwrap();
        std::fs::write(drive.join(r"brought\server.properties"), "motd=a").unwrap();
        drive
    }

    /// Makes the drive in `temp` and has what asks for rights take it for one.
    pub(crate) fn stand_in(temp: &Path, paths: &mut Paths) -> PathBuf {
        let drive = drive(temp);
        paths.stand_in = Some(drive.clone());
        drive
    }

    /// What Windows would say of that PC to a run that gives: a test has no
    /// rights, so a new folder is made with the user in it from the start.
    pub(super) fn giving_pc(drive: &Path) -> Pc {
        let me = grant::own_sid().unwrap();
        Pc {
            making: format!("O:{me}D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FA;;;{me})"),
            ..pc(drive)
        }
    }

    /// Gives `folder` on that drive, as the run with rights does.
    pub(crate) fn give(drive: &Path, folder: &Path) {
        let me = grant::own_sid().unwrap();
        let ask = grant::Ask {
            path: folder,
            what: super::Use::Program,
            sid: &me,
            seen: None,
        };
        let pc = giving_pc(drive);
        let seen = grant::look(&ask, &pc).unwrap();
        let ask = grant::Ask {
            seen: Some(seen),
            ..ask
        };
        grant::give(&ask, &pc, &|| false, &mut |_, _| true).unwrap();
    }

    /// What Windows would say of the PC with that drive.
    pub(super) fn pc(drive: &Path) -> Pc {
        let text = |name: &str| drive.join(name).to_str().unwrap().to_string();
        Pc {
            windows: text("Windows"),
            own: [
                "Program Files",
                "Program Files (x86)",
                "ProgramData",
                "Users",
            ]
            .map(text)
            .to_vec(),
            parents: vec![text(""), text("Program Files"), text("Program Files (x86)")],
            profiles: Some(Vec::new()),
            making: String::new(),
        }
    }

    /// Lets this user do no more than `rights` in a folder, as `icacls` writes
    /// them, until dropped; also if the test fails.
    pub(crate) struct Locked(PathBuf);

    impl Locked {
        /// Only to read it and what is in it, as where rights are needed.
        pub(crate) fn new(folder: &Path) -> Locked {
            Locked::to(folder, "(OI)(CI)RX")
        }

        pub(crate) fn to(folder: &Path, rights: &str) -> Locked {
            let me = grant::own_sid().unwrap();
            let done = std::process::Command::new("icacls")
                .arg(folder)
                .args([
                    "/inheritance:r",
                    "/grant:r",
                    &format!("*{me}:{rights}"),
                    "/Q",
                ])
                .output()
                .unwrap();
            assert!(done.status.success(), "{done:?}");
            Locked(folder.to_path_buf())
        }
    }

    impl Drop for Locked {
        fn drop(&mut self) {
            let _ = std::process::Command::new("icacls")
                .arg(&self.0)
                .args(["/reset", "/T", "/Q"])
                .output();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::testing::{self, Locked, pc as pc_of};
    use super::*;
    use crate::elevated::tests::taken_apart;
    use crate::files::handles::identity;
    use crate::install::private::tests::{access_of, is_as_new};

    const ME: &str = "S-1-5-21-1-2-3-1001";

    #[test]
    fn what_is_asked_for_arrives_as_it_was_sent() {
        for folder in [
            r"C:\Program Files\oli",
            r"D:\내 서버 (25) 'x' & ^ $(a) %PATH%",
            r"C:\--allow-folder",
        ] {
            for what in Use::ALL {
                for seen in [
                    Seen::New,
                    Seen::There(0xfeed_0001, u64::MAX),
                    Seen::There(0, 1),
                ] {
                    let args = taken_apart(&command_line(what, ME, seen, folder));
                    let mut got = None;
                    let code = answer_with(&args, |ask| {
                        got = Some((
                            ask.path.to_path_buf(),
                            ask.what,
                            ask.sid.to_string(),
                            ask.seen,
                        ));
                        Ok(())
                    });
                    assert_eq!(code, Some(0));
                    assert_eq!(got, Some((folder.into(), what, ME.to_string(), Some(seen))));
                }
            }
        }
    }

    #[test]
    fn what_the_app_saw_is_taken_in_one_spelling_only() {
        let refused = |seen: &str| {
            let args = [ALLOW, "servers", ME, seen, r"C:\new"].map(OsString::from);
            let code = answer_with(&args, |_| panic!("{seen} was taken"));
            assert_eq!(code, Some(FAILED), "{seen}");
        };
        for seen in [
            "",
            "NEW",
            "new ",
            "old",
            "0",
            "feed0001-ffffffffffffffff-",
            "feed0001ffffffffffffffff",
            "feed001-ffffffffffffffff",
            "feed0001-fffffffffffffff",
            "FEED0001-ffffffffffffffff",
            "feed0001-0xffffffffffffff",
            "+eed0001-ffffffffffffffff",
            "feed0001-ffffffffffffffff-1",
        ] {
            refused(seen);
        }
    }

    #[test]
    fn why_nothing_was_given_comes_back_through_the_exit_code() {
        let args = [ALLOW, "servers", ME, "new", r"C:\new"].map(OsString::from);
        for why in Never::ALL {
            let code = answer_with(&args, |_| Err(Stop::Never(why))).unwrap();
            let told = came_to(Ended::Code(code));
            assert!(matches!(told, Err(Error::NoRights(told)) if told == why));
        }
        // What the run began and could not take back is told apart.
        let code = answer_with(&args, |_| Err(Stop::NotPutBack)).unwrap();
        assert!(matches!(
            came_to(Ended::Code(code)),
            Err(Error::RightsNotPutBack)
        ));
        let code = answer_with(&args, |_| Err(Stop::Failed)).unwrap();
        // With a code of its own, a broken program's or the firewall's.
        for code in [code, 1, 101, 15, -1_073_741_819] {
            let told = came_to(Ended::Code(code));
            assert!(matches!(told, Err(Error::RightsNotTaken)), "{code}");
        }
        for ended in [Ended::NotStarted, Ended::NoAnswer] {
            assert!(matches!(came_to(ended), Err(Error::RightsNotTaken)));
        }
        // The user said no to Windows: not any stop of a piece of work.
        assert!(matches!(
            came_to(Ended::Cancelled),
            Err(Error::RightsDeclined)
        ));
        assert!(came_to(Ended::Code(0)).is_ok());
    }

    #[test]
    fn a_folder_the_user_can_write_to_needs_nothing() {
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths::with_roots(&temp.path().join("home"), &temp.path().join("local"));
        let there = temp.path().join("there");
        std::fs::create_dir(&there).unwrap();
        std::fs::write(there.join("theirs.txt"), "theirs").unwrap();
        for folder in [
            there.clone(),
            there.join("new"),
            there.join("new").join("deeper").join("still"),
        ] {
            for what in Use::ALL {
                assert_eq!(need(&paths, &folder, what), Need::Nothing);
                // And Windows is not asked.
                assert!(allow(&paths, &folder, what, None).is_ok());
            }
        }
        // Trying left nothing there.
        assert_eq!(std::fs::read_dir(&there).unwrap().count(), 1);
        assert_eq!(std::fs::read_dir(temp.path()).unwrap().count(), 1);
    }

    #[test]
    fn the_first_folder_that_is_not_there_is_the_one_to_give() {
        let temp = tempfile::tempdir().unwrap();
        let root = resolved(temp.path()).unwrap();
        let there = root.join("there");
        std::fs::create_dir(&there).unwrap();
        for (folder, target) in [
            (there.clone(), there.clone()),
            (there.join("new"), there.join("new")),
            (
                there.join("new").join("deeper").join("still"),
                there.join("new"),
            ),
            (root.join("THERE").join("."), there.clone()),
            (
                root.join("there.").join("x").join("..").join("New "),
                there.join("New"),
            ),
        ] {
            let spot = Spot::of(&folder).unwrap();
            assert_eq!(spot.target, target, "{}", folder.display());
            assert!(!spot.linked);
        }
        assert!(Spot::of(Path::new(r"\\pc\share\new")).is_none());
        assert!(Spot::of(Path::new(r"new")).is_some_and(|spot| spot.full.is_absolute()));
    }

    #[test]
    fn the_last_test_is_on_the_folder_that_was_given() {
        let temp = tempfile::tempdir().unwrap();
        let folder = |name: &str| {
            let folder = temp.path().join(name);
            std::fs::create_dir(&folder).unwrap();
            folder
        };
        let seen = |folder: &Path| {
            let (volume, file, _) = identity(folder).unwrap();
            Seen::There(volume, file)
        };
        // The one the app saw, or the one the run made.
        let there = folder("there");
        assert!(settled(&there, seen(&there)).is_ok());
        assert!(settled(&folder("made"), Seen::New).is_ok());
        // Another one in its place is not what the user agreed to.
        let other = folder("other");
        let told = settled(&other, seen(&there));
        assert!(matches!(told, Err(Error::RightsNotTaken)));
        assert!(other.is_dir());
        let told = settled(&temp.path().join("gone"), seen(&there));
        assert!(matches!(told, Err(Error::RightsNotTaken)));
    }

    #[test]
    fn a_new_folder_the_app_still_cannot_write_to_is_removed_again() {
        let temp = tempfile::tempdir().unwrap();
        let folder = |name: &str| {
            let folder = temp.path().join(name);
            std::fs::create_dir(&folder).unwrap();
            folder
        };
        // The run made it, and it is of no use.
        let made = folder("made");
        assert!(matches!(not_taken(&made, Seen::New), Error::RightsNotTaken));
        assert!(!made.exists());
        // One that was there keeps the rights the user agreed to, and stays.
        let there = folder("there");
        let told = not_taken(&there, Seen::There(1, 2));
        assert!(matches!(told, Error::RightsNotTaken));
        assert!(there.is_dir());
        // And nothing goes that has something in it by now.
        let used = folder("used");
        std::fs::write(used.join("theirs.txt"), "theirs").unwrap();
        assert!(matches!(not_taken(&used, Seen::New), Error::RightsNotTaken));
        assert!(used.join("theirs.txt").is_file());
    }

    /// The short name Windows has for a folder, if the drive keeps such names.
    fn short_name(folder: &Path) -> Option<PathBuf> {
        use std::os::windows::ffi::{OsStrExt, OsStringExt};

        use windows_sys::Win32::Storage::FileSystem::GetShortPathNameW;
        let long: Vec<u16> = folder.as_os_str().encode_wide().chain([0]).collect();
        let mut short = [0u16; 1024];
        // SAFETY: the path ends in a zero and the buffer has the length given.
        let length =
            unsafe { GetShortPathNameW(long.as_ptr(), short.as_mut_ptr(), short.len() as u32) };
        let short = PathBuf::from(OsString::from_wide(&short[..length as usize]));
        (length > 0 && short != folder).then_some(short)
    }

    #[test]
    fn what_belongs_to_windows_or_to_somebody_else_is_never_given() {
        let temp = tempfile::tempdir().unwrap();
        let drive = testing::drive(temp.path());
        let pc = pc_of(&drive);
        let need = |folder: &Path, what| need_on(folder, what, |_| Some(pc.clone()));
        let at = |below: &str| drive.join(below);
        let text = |below: &str| at(below).to_str().unwrap().to_string();

        // Before anything is tried there, although all of it could be written to,
        // and in any spelling.
        let mut spelled = vec![
            text("Windows"),
            text(r"Windows\new"),
            text(r"Windows\System32\new\deeper"),
            text("Program Files"),
            text("Program Files (x86)"),
            text("ProgramData"),
            text("Users"),
            text("WINDOWS"),
            text(r"windows\NEW"),
            text("Windows."),
            text(r"Windows\"),
            text(r"Windows\.\new"),
            text(r"Windows\System32\..\new"),
            text("Windows").replace('\\', "/"),
            format!(r"\\?\{}", text("Windows")),
            format!(r"\\?\{}", text(r"Windows\new")),
        ];
        // By its short name it is the same folder.
        spelled.extend(short_name(&at("Program Files")).map(|short| short.display().to_string()));
        for folder in spelled {
            for what in Use::ALL {
                let told = need(Path::new(&folder), what);
                assert_eq!(told, Need::Never(Never::System), "{folder}");
            }
        }
        assert_eq!(std::fs::read_dir(at("Windows")).unwrap().count(), 1);

        // Where the user can write, nothing is needed, wherever it is.
        for folder in [
            r"Users\me\new",
            r"Program Files\Other\new",
            "brought",
            "new",
        ] {
            assert_eq!(need(&at(folder), Use::Servers), Need::Nothing);
        }
        // Where not, only a folder right on the drive or among the programs is to
        // be had, and only one with nothing in it.
        let _locked = Locked::new(&drive);
        for (folder, told) in [
            ("oli", Need::Rights),
            (r"oli\servers\new", Need::Rights),
            ("empty", Need::Rights),
            (r"Program Files\oli", Need::Rights),
            (r"Program Files\oli\java", Need::Rights),
            (r"Program Files\empty", Need::Rights),
            (r"Program Files (x86)\oli", Need::Rights),
            (r"empty\new", Need::Never(Never::Deeper)),
            (r"Program Files\Other\new", Need::Never(Never::Deeper)),
            (r"Program Files\empty\new", Need::Never(Never::Deeper)),
            (r"ProgramData\new", Need::Never(Never::Deeper)),
            (r"Users\me\new", Need::Never(Never::Deeper)),
            (r"Users\gone\new", Need::Never(Never::Deeper)),
            (r"brought\world", Need::Never(Never::Deeper)),
            ("brought", Need::Never(Never::OthersFiles)),
            (r"Program Files\Other", Need::Never(Never::OthersFiles)),
        ] {
            for what in [Use::Servers, Use::Backups, Use::Java, Use::Program] {
                assert_eq!(need(&at(folder), what), told, "{folder}");
            }
        }
        // A server that is brought in from there has to be moved first.
        for folder in ["brought", r"Program Files\Other"] {
            let told = need(&at(folder), Use::Import);
            assert_eq!(told, Need::Never(Never::Server), "{folder}");
        }
        assert_eq!(need(&at("empty"), Use::Import), Need::Rights);
        assert!(!at("oli").exists() && !at(r"Program Files\oli").exists());
    }

    #[test]
    fn with_administrator_rights_a_new_folder_among_the_programs_is_given_all_the_same() {
        let temp = tempfile::tempdir().unwrap();
        let mut paths = Paths::with_roots(&temp.path().join("home"), &temp.path().join("local"));
        let drive = testing::stand_in(temp.path(), &mut paths);
        paths.elevation = Elevation::Elevated;
        let programs = drive.join("Program Files");
        let allow = |paths: &Paths, folder: &Path, run: &dyn Fn(&str) -> Ended| {
            allow_with(paths, folder, Use::Program, |_| Some(pc_of(&drive)), run)
        };
        // As the run that is started does it.
        let gives = |line: &str| {
            let code = answer_with(&taken_apart(line), |ask| {
                let pc = testing::giving_pc(&drive);
                grant::give(ask, &pc, &|| false, &mut |_, _| true)
            });
            Ended::Code(code.unwrap())
        };
        let never = |line: &str| -> Ended { panic!("started with {line}") };
        // All of it can be written to, which says nothing of the app as usual.
        for one in [programs.join("oli"), programs.join("empty")] {
            assert!(matches!(
                check_elevated(&paths, &one),
                Err(Error::NeedsRights { folder, what: Use::Program }) if folder == one
            ));
            allow(&paths, &one, &gives).unwrap();
            assert!(check_elevated(&paths, &one).is_ok(), "{}", one.display());
            // Given: nothing is started a second time.
            allow(&paths, &one, &never).unwrap();
        }
        // As the app is started, what can be written to needs nothing.
        paths.elevation = Elevation::AsUsual;
        allow(&paths, &programs.join("new"), &never).unwrap();
        assert!(!programs.join("new").exists());
    }

    #[test]
    fn only_what_windows_denies_is_a_matter_of_rights() {
        let temp = tempfile::tempdir().unwrap();
        let mut paths = Paths::with_roots(&temp.path().join("home"), &temp.path().join("local"));
        let drive = testing::stand_in(temp.path(), &mut paths);
        let at = |below: &str| drive.join(below);

        // What the user can write to goes on, also where nothing would be given.
        for folder in [drive.clone(), at("Windows"), at(r"Users\me\new"), at("new")] {
            for what in Use::ALL {
                assert!(check(&paths, &folder, what).is_ok(), "{}", folder.display());
            }
        }
        assert_eq!(
            need(&paths, &at("Windows"), Use::Java),
            Need::Never(Never::System)
        );

        let _locked = Locked::new(&drive);
        for what in Use::ALL {
            let folder = at(r"oli\below");
            let told = check(&paths, &folder, what);
            assert!(
                matches!(
                    &told,
                    Err(Error::NeedsRights { folder: named, what: of })
                        if *named == folder && *of == what
                ),
                "{told:?}"
            );
        }
        for (folder, what, why) in [
            (at(r"Windows\new"), Use::Servers, Never::System),
            (at("brought"), Use::Backups, Never::OthersFiles),
            (at("brought"), Use::Import, Never::Server),
            (at(r"empty\new"), Use::Java, Never::Deeper),
        ] {
            let told = check(&paths, &folder, what);
            assert!(
                matches!(told, Err(Error::NoRights(told)) if told == why),
                "{told:?}"
            );
        }
        // A file in the way is no matter of rights.
        let folder = at(r"brought\server.properties\below");
        assert!(check(&paths, &folder, Use::Servers).is_ok());
        // Asking left nothing there.
        assert!(!at("oli").exists() && !at("new").exists());
    }

    #[test]
    fn a_new_folder_on_a_drive_whose_real_path_is_not_told_is_for_this_user_alone() {
        let temp = tempfile::tempdir().unwrap();
        let above = temp.path().join("above");
        std::fs::create_dir(&above).unwrap();
        let mut paths = Paths::with_roots(&temp.path().join("home"), &temp.path().join("local"));
        let drive = testing::stand_in(&above, &mut paths);
        // Neither what the drive is may be read nor what the folder above it
        // has: Windows then tells no real path, as of some drives of drivers.
        let _drive = Locked::to(&drive, "(X,WD,AD)");
        let _above = Locked::to(&above, "(X)");
        assert!(resolved(&drive).is_none());
        make_folder(&paths, &drive.join("new"), Use::Servers).unwrap();
        let new = drive.join("new");
        assert!(is_as_new(&new), "{}", access_of(&new));
    }

    #[test]
    fn where_nobody_else_signs_in_servers_and_backups_take_what_the_drive_gives() {
        use crate::install::private::tests::{folder_for_all, others_only_read};

        let temp = tempfile::tempdir().unwrap();
        let root = resolved(temp.path()).unwrap();
        let mut paths = Paths::with_roots(&root.join("home"), &root.join("local"));
        let drive = root.join("drive");
        folder_for_all(&drive);
        let games = drive.join("games");
        std::fs::create_dir(&games).unwrap();
        let plain = access_of(&games.join("..").join("games"));
        paths.stand_in = Some(drive.clone());
        for alone in [true, false] {
            paths.alone = alone;
            for what in [Use::Servers, Use::Backups, Use::Program] {
                let made = |above: &Path| {
                    let folder = above.join(format!("{what:?} {alone}"));
                    make_folder(&paths, &folder, what).unwrap();
                    folder
                };
                let deeper = made(&games);
                if alone && what != Use::Program {
                    // As the folder beside it, which was made without the app.
                    assert_eq!(access_of(&deeper), plain);
                } else {
                    assert!(others_only_read(&deeper), "{}", access_of(&deeper));
                }
                // Right below the drive nobody else gets in, not even to read.
                let top = made(&drive);
                assert!(is_as_new(&top), "{}", access_of(&top));
            }
        }
    }

    #[test]
    fn a_folder_of_the_user_is_not_of_another() {
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths::with_roots(&temp.path().join("home"), &temp.path().join("local"));
        let link = temp.path().join("link");
        crate::install::private::tests::junction(&link, temp.path());
        for folder in [temp.path(), &link, &temp.path().join("gone")] {
            assert!(!is_of_another(&paths, folder));
        }
        // What installs Windows owns this one.
        let windows = std::env::var_os("SystemRoot").unwrap();
        assert!(is_of_another(&paths, Path::new(&windows)));
    }

    #[test]
    fn a_trial_folder_that_cannot_be_removed_is_still_one_that_was_made() {
        let temp = tempfile::tempdir().unwrap();
        let folder = temp.path().join("folder");
        std::fs::create_dir(&folder).unwrap();
        // Folders can be made, and none removed.
        let _locked = Locked::to(&folder, "(OI)(CI)(RX,AD)");
        try_folder(&folder).unwrap();
    }

    #[test]
    fn the_removal_of_a_trial_folder_is_tried_for_a_while() {
        use std::os::windows::fs::OpenOptionsExt;

        let temp = tempfile::tempdir().unwrap();
        let folder = temp.path().join("trial");
        std::fs::create_dir(&folder).unwrap();
        // As a scanner holds what is new: read and written, not to be removed.
        let held = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0x1 | 0x2)
            .custom_flags(0x0200_0000)
            .open(&folder)
            .unwrap();
        let released = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(40));
            drop(held);
        });
        remove_trial(&folder);
        released.join().unwrap();
        assert!(!folder.exists());
    }

    /// Lets whom `icacls` names by `who` into `path`.
    fn let_in(path: &Path, who: &str) {
        let done = std::process::Command::new("icacls")
            .arg(path)
            .args(["/grant", who, "/Q"])
            .output()
            .unwrap();
        assert!(done.status.success(), "{done:?}");
    }

    /// The accounts that are not the user, and could not do anything anyway.
    fn others(access: &str) -> bool {
        [";;;WD)", ";;;BU)"].iter().any(|who| access.contains(who))
    }

    #[test]
    fn what_of_the_users_lets_others_in_is_closed_again() {
        let temp = tempfile::tempdir().unwrap();
        let folder = temp.path().join("own");
        make_private(&folder).unwrap();
        let file = folder.join("file");
        std::fs::write(&file, "kept").unwrap();
        // Everyone: all of it. The users of the PC: to read it only.
        let_in(&folder, "*S-1-1-0:(OI)(CI)F");
        let_in(&file, "*S-1-5-32-545:R");
        assert!(others(&access_of(&folder)) && others(&access_of(&file)));
        keep_closed(&folder).unwrap();
        keep_closed(&file).unwrap();
        assert!(is_as_new(&folder), "{}", access_of(&folder));
        let access = access_of(&file);
        assert!(!others(&access) && access.contains("D:P"), "{access}");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "kept");
        // And once it is closed, it stays as it is.
        keep_closed(&folder).unwrap();
        keep_closed(&file).unwrap();
        assert_eq!(access_of(&file), access);
    }

    /// As an empty folder in Program Files that is there already: not the user's,
    /// and nobody but Windows and the administrators changes it.
    #[test]
    fn what_windows_holds_safely_is_left_as_it_is() {
        let folder = std::env::var_os("ProgramFiles").unwrap();
        keep_ours(Path::new(&folder)).unwrap();
        assert!(keep_closed(Path::new(&folder)).is_err());
    }

    /// What others may read is theirs to read, and what they may change is closed.
    #[test]
    fn what_others_only_read_stays_and_what_they_change_is_closed() {
        let temp = tempfile::tempdir().unwrap();
        let folder = temp.path().join("own");
        make_private(&folder).unwrap();
        let_in(&folder, "*S-1-5-32-545:(OI)(CI)RX");
        let read = access_of(&folder);
        assert!(others(&read));
        keep_ours(&folder).unwrap();
        assert_eq!(access_of(&folder), read);
        let_in(&folder, "*S-1-1-0:(OI)(CI)M");
        keep_ours(&folder).unwrap();
        assert!(is_as_new(&folder), "{}", access_of(&folder));
        // A link is none of the app's, whoever may read it.
        let link = temp.path().join("link");
        let made = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .args([&link, &folder])
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");
        assert!(matches!(keep_ours(&link), Err(Error::UnsafeFolder(_))));
        // What others change and is not the user's is never taken over.
        let theirs = std::env::var_os("PUBLIC").unwrap();
        let before = access_of(Path::new(&theirs));
        let kept = keep_ours(Path::new(&theirs));
        assert!(matches!(kept, Err(Error::UnsafeFolder(_))), "{kept:?}");
        assert_eq!(access_of(Path::new(&theirs)), before);
        keep_ours(&temp.path().join("nothing")).unwrap();
    }

    #[test]
    fn a_link_and_what_is_another_accounts_are_refused() {
        let temp = tempfile::tempdir().unwrap();
        let target = temp.path().join("target");
        std::fs::create_dir(&target).unwrap();
        let_in(&target, "*S-1-1-0:(OI)(CI)F");
        let before = access_of(&target);
        let link = temp.path().join("link");
        let made = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .args([&link, &target])
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");
        assert!(matches!(keep_closed(&link), Err(Error::UnsafeFolder(_))));
        assert_eq!(access_of(&target), before);
        let system = std::env::var_os("SystemRoot").unwrap();
        let theirs = Path::new(&system).join(r"System32\notepad.exe");
        assert!(matches!(keep_closed(&theirs), Err(Error::UnsafeFolder(_))));
        keep_closed(&temp.path().join("nothing")).unwrap();
    }

    /// Also the second name is one of the file, whatever folder it is in: its
    /// rights would change with this one's, and what is kept in it could be read
    /// there.
    #[test]
    fn a_file_with_a_second_name_is_neither_changed_nor_taken() {
        let temp = tempfile::tempdir().unwrap();
        let folder = temp.path().join("own");
        make_private(&folder).unwrap();
        let file = folder.join("file");
        std::fs::write(&file, "kept").unwrap();
        let elsewhere = temp.path().join("elsewhere");
        std::fs::hard_link(&file, &elsewhere).unwrap();
        // As closed as a new one, and yet not taken.
        keep_closed(&folder).unwrap();
        assert!(matches!(keep_closed(&file), Err(Error::UnsafeFolder(_))));
        let_in(&file, "*S-1-1-0:F");
        let before = access_of(&elsewhere);
        assert!(others(&before));
        assert!(matches!(keep_closed(&file), Err(Error::UnsafeFolder(_))));
        assert_eq!(access_of(&elsewhere), before);
        // A folder counts otherwise, with folders in it.
        std::fs::create_dir(folder.join("inner")).unwrap();
        keep_closed(&folder).unwrap();
    }

    #[test]
    fn what_is_on_a_drive_that_keeps_no_rights_is_refused() {
        let temp = tempfile::tempdir().unwrap();
        let folder = temp.path().join("own");
        make_private(&folder).unwrap();
        let file = folder.join("file");
        std::fs::write(&file, "kept").unwrap();
        for path in [&folder, &file] {
            let kept = keep_closed_on(path, |_| Ok(false));
            assert!(matches!(kept, Err(Error::UnsafeFolder(_))), "{path:?}");
        }
        keep_closed_on(&temp.path().join("nothing"), |_| Ok(false)).unwrap();
    }
}
