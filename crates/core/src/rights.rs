//! Rights for one folder the user chose, where only an administrator may write.
//!
//! The app starts itself once more with administrator rights, see `elevated`, and
//! that run makes the folder, if it is not there, and lets the user who asked
//! write and delete in it. It does nothing else. The app, its servers and their
//! mods go on without such rights.
//!
//! Any program of the user can start that run too, with the same question of
//! Windows. So it believes nothing it is given: which folder may be given it tells
//! from the path, from what Windows says about this PC and from what it finds
//! there itself, see `policy` and `grant`. It reads no settings and writes no log.

mod grant;
mod policy;

use std::ffi::OsString;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use self::grant::{Ask, Stop};
use crate::elevated::place::{is_plain_path, on_local_drive, resolved};
use crate::elevated::{self, Ended};
use crate::files::handles::is_link;
use crate::install::private;
use crate::paths::Paths;
use crate::places::can_write;
use crate::{Error, Result};

/// What the app is started with to give a folder: this, what the folder is for,
/// the SID of the user and the path. Nothing else is taken.
const ALLOW: &str = "--allow-folder";
/// How long the run may go on giving rights. A folder that is new or empty takes
/// an instant; a server that is brought in can have some hundred thousand files.
/// What was begun is put back after that.
const DEADLINE: Duration = Duration::from_secs(120);
/// How long the app waits for its end: for the same time again, in which the run
/// puts back what it did, and so that it hears how it went.
const WAIT: Duration = Duration::from_secs(270);
/// What the run ends with if it gave nothing and it is not for one of [`Never`].
/// Apart from 1 and 101, with which a program ends that broke, and from the codes
/// of the firewall.
const FAILED: i32 = 26;

/// What a folder is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Use {
    /// New servers are made in it.
    Servers,
    /// It holds a server that is brought in. Only this one is given with files
    /// in it.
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
    /// It is in the folder of another user, or another user made it.
    OtherUser,
    /// It has files in it that are not a server being brought in, or it would be
    /// in the folder of another program.
    OthersFiles,
    /// There is a link on the way to it, or it is one.
    Link,
    /// Not on a drive of this PC.
    NotThisPc,
}

impl Never {
    const ALL: [Never; 6] = [
        Never::Drive,
        Never::System,
        Never::OtherUser,
        Never::OthersFiles,
        Never::Link,
        Never::NotThisPc,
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

    /// Whether the user can write in the folder as it is, or make it.
    fn is_writable(&self) -> bool {
        if self.full == self.above {
            can_write(&self.full)
        } else {
            can_make_folder(&self.above)
        }
    }
}

/// Makes a folder and removes it. The top of a drive takes folders from a user,
/// but no files.
fn can_make_folder(folder: &Path) -> bool {
    static TRIED: AtomicU64 = AtomicU64::new(0);
    let number = TRIED.fetch_add(1, Ordering::Relaxed);
    let name = format!(".mcsm-write-test-{}-{number}", std::process::id());
    let probe = folder.join(name);
    std::fs::create_dir(&probe).is_ok() && std::fs::remove_dir(&probe).is_ok()
}

/// What it takes to use `folder`, which need not be there. Only reads, and tries
/// to write: Windows asks nothing.
///
/// A folder the user can write to already is `Nothing` wherever it is, apart from
/// a drive itself and what is Windows' own. Right below a drive a user can make a
/// folder without rights, so that is `Nothing` too; who makes it there takes
/// [`make_private`].
///
/// `paths` is not looked at: no folder counts as the app's own for this, since the
/// run with rights could not tell that by itself.
pub fn need(_paths: &Paths, folder: &Path, what: Use) -> Need {
    let Some(spot) = Spot::of(folder) else {
        // A share can still be one the user writes to.
        return if writable_elsewhere(folder) {
            Need::Nothing
        } else {
            Need::Never(Never::NotThisPc)
        };
    };
    let sid = grant::own_sid();
    let ask = sid.as_deref().map(|sid| Ask {
        path: &spot.target,
        what,
        sid,
    });
    // Nothing is tried in a folder of Windows, whoever the user is.
    let place = ask.as_ref().map(grant::place);
    if let Some(Err(Stop::Never(why @ (Never::Drive | Never::System)))) = place {
        return Need::Never(why);
    }
    if spot.is_writable() {
        return Need::Nothing;
    }
    if spot.linked {
        return Need::Never(Never::Link);
    }
    if !is_plain_path(&spot.target) {
        return Need::Never(Never::NotThisPc);
    }
    match ask.as_ref().map(grant::look) {
        Some(Err(Stop::Never(why))) => Need::Never(why),
        // What cannot be seen from here the run with rights looks at.
        _ => Need::Rights,
    }
}

/// Whether a folder that is not on a drive of this PC can be written to, or made.
fn writable_elsewhere(folder: &Path) -> bool {
    let Ok(full) = std::path::absolute(folder) else {
        return false;
    };
    match full.ancestors().find(|path| path.is_dir()) {
        Some(above) if above == full => can_write(above),
        Some(above) => can_make_folder(above),
        None => false,
    }
}

/// Has an administrator give the user `folder`, if [`need`] says that it takes
/// one. Windows asks for it, and this waits for the end: not for the thread that
/// draws.
///
/// `Error::Cancelled` if the user said no to Windows, `Error::NoRights` for a
/// folder that is never given, and `Error::RightsNotTaken` if the folder still
/// cannot be written to afterwards, as when a virus scanner guards it.
pub fn allow(paths: &Paths, folder: &Path, what: Use) -> Result<()> {
    match need(paths, folder, what) {
        Need::Nothing => return Ok(()),
        Need::Never(why) => return Err(Error::NoRights(why)),
        Need::Rights => {}
    }
    let spot = Spot::of(folder).ok_or(Error::NoRights(Never::NotThisPc))?;
    let target = spot.target.to_str().ok_or(Error::RightsNotTaken)?;
    // The user who asks, also when another one agrees as the administrator.
    let sid = grant::own_sid().ok_or(Error::RightsNotTaken)?;
    came_to(elevated::run(&command_line(what, &sid, target), WAIT))?;
    // Only what the app itself can do counts.
    if Spot::of(folder).is_some_and(|spot| spot.is_writable()) {
        Ok(())
    } else {
        Err(Error::RightsNotTaken)
    }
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

/// The exit code, if the app was started to give a folder.
pub(crate) fn answer(args: &[OsString]) -> Option<i32> {
    let start = Instant::now();
    answer_with(args, |ask| {
        grant::give(ask, &|| start.elapsed() > DEADLINE, &mut |_, _| true)
    })
}

fn answer_with(args: &[OsString], work: impl FnOnce(&Ask) -> Result<(), Stop>) -> Option<i32> {
    let (first, rest) = args.split_first()?;
    if first.to_str() != Some(ALLOW) {
        return None;
    }
    let done = match asked(rest) {
        Some((what, sid, path)) => work(&Ask {
            path: &path,
            what,
            sid,
        }),
        None => Err(Stop::Failed),
    };
    Some(match done {
        Ok(()) => 0,
        Err(Stop::Never(why)) => why.code(),
        Err(Stop::Failed) => FAILED,
    })
}

/// What is asked for, if every part of it is as it should be.
fn asked(args: &[OsString]) -> Option<(Use, &str, PathBuf)> {
    let [what, sid, path] = args else {
        return None;
    };
    let what = what.to_str()?;
    let what = Use::ALL.into_iter().find(|known| known.word() == what)?;
    let sid = sid.to_str().filter(|sid| policy::is_user_sid(sid))?;
    let path = PathBuf::from(path);
    is_plain_path(&path).then_some((what, sid, path))
}

/// What follows the name of the program. Between quotes only a quote and the
/// backslashes before one mean something else than themselves, and the path is a
/// plain one: it holds no quote and does not end in a backslash.
fn command_line(what: Use, sid: &str, folder: &str) -> String {
    format!("{ALLOW} {} {sid} \"{folder}\"", what.word())
}

fn came_to(ended: Ended) -> Result<()> {
    match ended {
        Ended::Code(0) => Ok(()),
        Ended::Code(code) => Err(match Never::of_code(code) {
            Some(why) => Error::NoRights(why),
            None => Error::RightsNotTaken,
        }),
        Ended::Cancelled => Err(Error::Cancelled),
        Ended::NotStarted | Ended::NoAnswer => Err(Error::RightsNotTaken),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::elevated::tests::taken_apart;

    const ME: &str = "S-1-5-21-1-2-3-1001";

    #[test]
    fn what_is_asked_for_arrives_as_it_was_sent() {
        for folder in [
            r"C:\Program Files\oli",
            r"D:\내 서버 (25)\a 'x' & ^ $(a) %PATH%",
            r"C:\a  b\--allow-folder\import",
        ] {
            for what in Use::ALL {
                let args = taken_apart(&command_line(what, ME, folder));
                let mut got = None;
                let code = answer_with(&args, |ask| {
                    got = Some((ask.path.to_path_buf(), ask.what, ask.sid.to_string()));
                    Ok(())
                });
                assert_eq!(code, Some(0));
                assert_eq!(got, Some((folder.into(), what, ME.to_string())));
            }
        }
    }

    #[test]
    fn why_nothing_was_given_comes_back_through_the_exit_code() {
        let args = [ALLOW, "servers", ME, r"C:\new"].map(OsString::from);
        for why in Never::ALL {
            let code = answer_with(&args, |_| Err(Stop::Never(why))).unwrap();
            let told = came_to(Ended::Code(code));
            assert!(matches!(told, Err(Error::NoRights(told)) if told == why));
        }
        let code = answer_with(&args, |_| Err(Stop::Failed)).unwrap();
        // With a code of its own, a broken program's or the firewall's.
        for code in [code, 1, 101, 15, -1_073_741_819] {
            let told = came_to(Ended::Code(code));
            assert!(matches!(told, Err(Error::RightsNotTaken)), "{code}");
        }
        for ended in [Ended::NotStarted, Ended::NoAnswer] {
            assert!(matches!(came_to(ended), Err(Error::RightsNotTaken)));
        }
        assert!(matches!(came_to(Ended::Cancelled), Err(Error::Cancelled)));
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
                assert!(allow(&paths, &folder, what).is_ok());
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
}
