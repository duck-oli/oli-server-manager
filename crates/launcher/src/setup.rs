//! What `tools/launcher.iss` asks of the exe, so that which folder is offered, which
//! ones do and why one does not is decided in one place, see `place.rs`. No window is
//! opened, but for the question of Windows that `allow` brings up. The exit code says
//! how it went, and a file what to tell the friend, or the folder.
//!
//! - `--setup default <answer>` writes the folder that is offered.
//! - `--setup program-id <answer> <program>` identifies a program directory, by which
//!   setup knows an installation that is there.
//! - `--setup check <answer> <program before> <folder>` writes the one folder that
//!   comes of what was chosen, or why it does not do. It ends with 3 if an
//!   administrator has to give the folder.
//! - `--setup allow` with the words of `check`: has Windows ask for an administrator
//!   for that one folder, if `check` misses one, and checks again. Only after the
//!   friend has pressed a button.
//! - `--setup write` with the words of `check`: checks the same and makes the folder,
//!   so that no other account changes what is put there.
//!
//! `<program before>` is empty where nothing is installed yet. Over an installation
//! its folder stays, whatever is chosen, and is not looked at again.

use std::{
    ffi::OsString,
    fs::File,
    io::Write as _,
    path::{Path, PathBuf},
};

use mcsm_core::{
    Error as Core, places,
    rights::{self, Use},
};

use crate::{
    paths::Paths,
    place::{self, Pc, Why},
};

/// The exit codes.
const DONE: i32 = 0;
/// Nothing was changed, for the reason in the file.
const REFUSED: i32 = 1;
/// Nothing was changed: an administrator has to give the folder first.
const NEEDS: i32 = 3;

#[derive(Debug, PartialEq, Eq)]
enum Stop {
    Refused(Why),
    /// An administrator has to give the folder.
    Needs,
}

impl From<Why> for Stop {
    fn from(why: Why) -> Stop {
        Stop::Refused(why)
    }
}

type Said = Result<String, Stop>;

/// What the rights of a folder are asked with: those of the core, or what a test says
/// in their place, as no test has a folder that takes rights.
struct Rights<'a> {
    check: Asked<'a>,
    allow: Asked<'a>,
}

type Asked<'a> = Box<dyn Fn(&Path) -> mcsm_core::Result<()> + 'a>;

/// The exit code, if the arguments are for this.
pub fn answer(args: impl Iterator<Item = OsString>) -> Option<i32> {
    answer_with(args, Pc::real, |pc| {
        // Which PC is looked at, and nothing of its folders.
        let base = std::rc::Rc::new(Paths::under(&pc.local).core());
        let given = base.clone();
        Rights {
            check: Box::new(move |folder| {
                rights::check(&base, folder, Use::Program)?;
                rights::check_elevated(&base, folder)
            }),
            allow: Box::new(move |folder| rights::allow(&given, folder, Use::Program, None)),
        }
    })
}

fn answer_with<'a>(
    args: impl Iterator<Item = OsString>,
    pc: impl FnOnce() -> Option<Pc>,
    rights: impl FnOnce(&Pc) -> Rights<'a>,
) -> Option<i32> {
    let args: Vec<OsString> = args.collect();
    let (first, rest) = args.split_first()?;
    if first != "--setup" {
        return None;
    }
    let [how, file, rest @ ..] = rest else {
        return Some(REFUSED);
    };
    let how = how.to_str().unwrap_or_default();
    let known = matches!(
        (how, rest.len()),
        ("default", 0) | ("program-id", 1) | ("check" | "allow" | "write", 2)
    );
    if !known {
        return Some(REFUSED);
    }
    // Before anything of the PC is looked at: what is there is never written over.
    let Ok(mut file) = File::create_new(file) else {
        return Some(REFUSED);
    };
    let said = match pc() {
        Some(pc) => set_up(&pc, how, rest, &rights(&pc)),
        None => Err(Stop::Refused(Why::Closed)),
    };
    let (code, said) = match said {
        Ok(said) => (DONE, said),
        Err(Stop::Refused(why)) => (REFUSED, why.words().to_owned()),
        Err(Stop::Needs) => (NEEDS, Why::Declined.words().to_owned()),
    };
    // With the mark by which the installer knows UTF-8.
    let written = write!(file, "\u{feff}{said}").is_ok();
    Some(if written || code != DONE {
        code
    } else {
        REFUSED
    })
}

fn set_up(pc: &Pc, how: &str, args: &[OsString], rights: &Rights) -> Said {
    let args: Vec<PathBuf> = args.iter().map(PathBuf::from).collect();
    match (how, args.as_slice()) {
        ("default", []) => Ok(place::default_folder(pc).display().to_string()),
        ("program-id", [program]) => {
            let (volume, file, created) =
                places::program_identity(program).map_err(|_| Why::Closed)?;
            Ok(format!("{volume}:{file}:{created}"))
        }
        ("check" | "allow" | "write", [before, folder]) => {
            let one = match before.parent() {
                // Over an installation the folder stays, and all in it.
                Some(one) if !before.as_os_str().is_empty() => one.to_path_buf(),
                _ => {
                    let one = place::settle(pc, folder)?;
                    match told((rights.check)(&one)) {
                        Err(Stop::Needs) if how == "allow" => {
                            (rights.allow)(&one).map_err(|error| Why::of(&error))?;
                            match told((rights.check)(&one)) {
                                // Given, and still not to be written to.
                                Err(Stop::Needs) => return Err(Why::NotTaken.into()),
                                checked => checked?,
                            }
                        }
                        checked => checked?,
                    }
                    one
                }
            };
            if how == "write" {
                let made = Paths::placed(&pc.local, Some(&one)).make_place();
                made.map_err(|error| match error {
                    crate::Error::Core(error) => Why::of(&error),
                    _ => Why::Closed,
                })?;
                // By this the folder is known as one the setup took: only beside it
                // the removal takes anything.
                let mark = one.join(place::MARK);
                if !mark.is_file() {
                    std::fs::write(&mark, "").map_err(|_| Why::Closed)?;
                }
            }
            Ok(one.display().to_string())
        }
        _ => Err(Why::Closed.into()),
    }
}

/// What setup is told of the rights of the folder.
fn told(checked: mcsm_core::Result<()>) -> Result<(), Stop> {
    match checked {
        Ok(()) => Ok(()),
        Err(Core::NeedsRights { .. }) => Err(Stop::Needs),
        Err(error) => Err(Why::of(&error).into()),
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use mcsm_core::rights::Never;

    use super::*;
    use crate::place::{Drive, ROOM};

    fn pc(root: &Path) -> Pc {
        Pc {
            local: root.join("local"),
            data: root.join("data"),
            windows: root.join("Windows"),
            one_drive: Vec::new(),
            sid: "S-1-5-21-1-2-3-1001".to_owned(),
            writes: |text| text.is_ascii(),
            drive: |_| Drive::Here,
            free: |_| Some(ROOM),
        }
    }

    fn args(of: &[&str]) -> Vec<OsString> {
        of.iter().map(OsString::from).collect()
    }

    fn needs(folder: &Path) -> mcsm_core::Result<()> {
        Err(Core::NeedsRights {
            folder: folder.to_path_buf(),
            what: Use::Program,
        })
    }

    fn fine(_: &Path) -> mcsm_core::Result<()> {
        Ok(())
    }

    fn never(_: &Path) -> mcsm_core::Result<()> {
        panic!("Windows was asked")
    }

    type Asks<'a> = &'a dyn Fn(&Path) -> mcsm_core::Result<()>;

    fn rights<'a>(check: Asks<'a>, allow: Asks<'a>) -> Rights<'a> {
        Rights {
            check: Box::new(check),
            allow: Box::new(allow),
        }
    }

    /// Runs one command with these rights, and gives its code and what it wrote.
    fn ask(pc: &Pc, words: &[&str], check: Asks, allow: Asks) -> (i32, String) {
        static ASKED: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let number = ASKED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let file = pc.local.parent().unwrap().join(format!("answer-{number}"));
        let mut all = args(&["--setup", words[0]]);
        all.push(file.clone().into_os_string());
        all.extend(args(&words[1..]));
        let code = answer_with(
            all.into_iter(),
            || Some(pc.clone()),
            |_| rights(check, allow),
        );
        let said = std::fs::read_to_string(&file).unwrap();
        std::fs::remove_file(&file).unwrap();
        (
            code.unwrap(),
            said.trim_start_matches('\u{feff}').to_owned(),
        )
    }

    #[test]
    fn a_usual_start_is_none_of_this() {
        for usual in [
            &[][..],
            &["--demo"],
            &["oli-launcher:abc"],
            &["--at", "home"],
        ] {
            assert_eq!(answer(args(usual).into_iter()), None);
        }
        // Without the rest it is refused rather than taken for a start.
        for short in [&["--setup"][..], &["--setup", "check"]] {
            assert_eq!(answer(args(short).into_iter()), Some(REFUSED));
        }
    }

    #[test]
    fn an_answer_that_is_there_is_not_written_over_and_the_pc_not_looked_at() {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("answer");
        std::fs::write(&file, "keep").unwrap();
        for words in [&["default"][..], &["check", "", r"C:\oli"], &["other"]] {
            let mut all = args(&["--setup", words[0]]);
            all.push(file.clone().into_os_string());
            all.extend(args(&words[1..]));
            let looked = || panic!("the PC was looked at");
            let code = answer_with(all.into_iter(), looked, |_| rights(&fine, &never));
            assert_eq!(code, Some(REFUSED), "{words:?}");
            assert_eq!(std::fs::read(&file).unwrap(), b"keep");
        }
    }

    #[test]
    fn the_folder_that_is_offered_is_told() {
        let temp = tempfile::tempdir().unwrap();
        let pc = pc(temp.path());
        let (code, said) = ask(&pc, &["default"], &never, &never);
        let offered = temp.path().join(r"local\oli-launcher");
        assert_eq!((code, said), (DONE, offered.display().to_string()));
    }

    #[test]
    fn check_tells_the_one_folder_and_makes_nothing() {
        let temp = tempfile::tempdir().unwrap();
        let pc = pc(temp.path());
        let full = temp.path().join("full");
        std::fs::create_dir_all(full.join("photos")).unwrap();
        let wanted = full.display().to_string();
        let (code, said) = ask(&pc, &["check", "", &wanted], &fine, &never);
        let one = full.join("oli launcher");
        assert_eq!((code, said), (DONE, one.display().to_string()));
        assert!(!one.exists());
        // What does not do is said in the words of the launcher.
        let korean = temp.path().join("게임").display().to_string();
        let (code, said) = ask(&pc, &["check", "", &korean], &never, &never);
        assert_eq!((code, said.as_str()), (REFUSED, Why::Letters.words()));
    }

    #[test]
    fn write_makes_the_folder_so_that_nobody_else_changes_it() {
        let temp = tempfile::tempdir().unwrap();
        let pc = pc(temp.path());
        let one = temp.path().join(r"games\oli");
        let wanted = one.display().to_string();
        let (code, said) = ask(&pc, &["write", "", &wanted], &fine, &never);
        assert_eq!((code, said), (DONE, wanted.clone()));
        let (owner, access, user) = crate::one::tests::owner_and_access(&one);
        assert_eq!(owner, user);
        assert!(access.starts_with("D:P"), "{access}");
        // Only the folder and the mark that the setup took it: the launcher makes the
        // rest, and nothing of the friend's.
        let made: Vec<_> = std::fs::read_dir(&one).unwrap().flatten().collect();
        assert_eq!(made.len(), 1);
        assert_eq!(made[0].file_name(), place::MARK);
        assert!(!pc.local.exists());
        // Again, as over what a setup that was given up has left.
        let (code, _) = ask(&pc, &["write", "", &wanted], &fine, &never);
        assert_eq!(code, DONE);
    }

    #[test]
    fn what_the_core_refuses_is_said_in_the_words_of_the_launcher() {
        let open = Core::UnsafeFolder("a".into());
        assert_eq!(Why::of(&open), Why::Open);
        assert_eq!(Why::of(&Core::RightsDeclined), Why::Declined);
        assert_eq!(Why::of(&Core::RightsNotPutBack), Why::NotTaken);
        assert_eq!(Why::of(&Core::NoRights(Never::Deeper)), Why::Windows);
        assert_eq!(Why::of(&Core::DiskFull { need: None }), Why::Room);
        assert_eq!(Why::of(&Core::Offline), Why::Closed);
    }

    #[test]
    fn over_an_installation_the_folder_stays_whatever_is_chosen() {
        let temp = tempfile::tempdir().unwrap();
        let mut pc = pc(temp.path());
        // Nothing of it would do for a new one.
        pc.free = |_| Some(0);
        pc.drive = |_| Drive::Away;
        let one = temp.path().join("한글 폴더");
        let before = one.join("app");
        std::fs::create_dir_all(&before).unwrap();
        std::fs::write(one.join("notes.txt"), "kept").unwrap();
        let before = before.display().to_string();
        for how in ["check", "allow", "write"] {
            let (code, said) = ask(&pc, &[how, &before, r"D:\elsewhere"], &never, &never);
            assert_eq!((code, said), (DONE, one.display().to_string()), "{how}");
        }
        assert_eq!(
            std::fs::read_to_string(one.join("notes.txt")).unwrap(),
            "kept"
        );
    }

    #[test]
    fn a_folder_that_takes_rights_has_a_code_of_its_own_and_windows_asks_once() {
        let temp = tempfile::tempdir().unwrap();
        let pc = pc(temp.path());
        let one = temp.path().join("programs").join("oli");
        let wanted = one.display().to_string();
        for how in ["check", "write"] {
            let (code, said) = ask(&pc, &[how, "", &wanted], &needs, &never);
            assert_eq!(
                (code, said.as_str()),
                (NEEDS, Why::Declined.words()),
                "{how}"
            );
        }
        assert!(!one.exists());
        // Given, and all is well then.
        let asked = Cell::new(0);
        let check = |folder: &Path| match asked.get() {
            0 => needs(folder),
            _ => Ok(()),
        };
        let give = |folder: &Path| {
            assert_eq!(folder, one);
            asked.set(asked.get() + 1);
            Ok(())
        };
        let (code, said) = ask(&pc, &["allow", "", &wanted], &check, &give);
        assert_eq!((code, said, asked.get()), (DONE, wanted.clone(), 1));
        // Given, and still not to be written to: Windows is not asked again.
        asked.set(0);
        let (code, said) = ask(&pc, &["allow", "", &wanted], &needs, &give);
        assert_eq!((code, said.as_str()), (REFUSED, Why::NotTaken.words()));
        assert_eq!(asked.get(), 1);
        // Said no to.
        let declined = |_: &Path| Err(Core::RightsDeclined);
        let (code, said) = ask(&pc, &["allow", "", &wanted], &needs, &declined);
        assert_eq!((code, said.as_str()), (REFUSED, Why::Declined.words()));
        // Nothing is asked for what will do, or never will.
        let (code, _) = ask(&pc, &["allow", "", &wanted], &fine, &never);
        assert_eq!(code, DONE);
        let system = |_: &Path| Err(Core::NoRights(Never::System));
        let (code, said) = ask(&pc, &["allow", "", &wanted], &system, &never);
        assert_eq!((code, said.as_str()), (REFUSED, Why::Windows.words()));
    }

    /// Setup knows a folder that takes rights by the code, and all else by the words.
    #[test]
    fn setup_knows_the_code_of_a_folder_that_takes_rights() {
        let setup = include_str!("../../../tools/launcher.iss");
        assert_eq!(NEEDS, 3);
        assert!(setup.contains("NeedsRights = 3;"));
        assert!(setup.contains("if (Code = NeedsRights) and (How = 'check')"));
    }
}
